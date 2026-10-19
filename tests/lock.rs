//! The directory lock must follow the live process, not a file on disk.

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::temp_dir;
use stratum::{Db, Error, Options};

/// Wait until another process holds the directory, so the test never races
/// the child's startup.
fn wait_until_busy(dir: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Db::open(dir, Options::default()) {
            Err(Error::Busy(_)) => return,
            Ok(db) => drop(db), // child has not locked yet
            Err(other) => panic!("unexpected error while waiting: {other}"),
        }
        assert!(Instant::now() < deadline, "child never took the lock");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_running_server_holds_the_directory() {
    let dir = temp_dir("lock-live");
    let mut child = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .arg("--path")
        .arg(&dir)
        .args(["serve", "--addr", "127.0.0.1:0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until_busy(&dir);
    // The CLI itself is refused too, with the documented non-zero exit.
    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .arg("--path")
        .arg(&dir)
        .arg("stats")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("locked"));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_killed_process_leaves_no_lock_behind() {
    let dir = temp_dir("lock-killed");
    {
        let mut db = Db::open(&dir, Options::default()).unwrap();
        db.put(b"survivor", b"yes").unwrap();
        db.sync().unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .arg("--path")
        .arg(&dir)
        .args(["serve", "--addr", "127.0.0.1:0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until_busy(&dir);
    child.kill().unwrap(); // SIGKILL: no destructors, no cleanup
    child.wait().unwrap();
    assert!(
        dir.join("LOCK").exists(),
        "the file is left behind by design"
    );
    let mut db = Db::open(&dir, Options::default()).expect("reopen after SIGKILL");
    assert_eq!(db.get(b"survivor").unwrap(), Some(b"yes".to_vec()));
}
