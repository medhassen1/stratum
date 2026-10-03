mod common;

use common::temp_dir;
use std::process::Command;

fn stratum(dir: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .arg("--path")
        .arg(dir)
        .args(args)
        .output()
        .expect("run binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn put_get_delete_round_trip() {
    let dir = temp_dir("cli");
    assert_eq!(stratum(&dir, &["put", "greeting", "hello"]).0, 0);
    let (code, out, _) = stratum(&dir, &["get", "greeting"]);
    assert_eq!(code, 0);
    assert_eq!(out, "hello\n");
    assert_eq!(stratum(&dir, &["delete", "greeting"]).0, 0);
    assert_eq!(stratum(&dir, &["get", "greeting"]).0, 1);
}

#[test]
fn dump_and_stats_and_flush() {
    let dir = temp_dir("cli-dump");
    stratum(&dir, &["put", "b", "2"]);
    stratum(&dir, &["put", "a", "1"]);
    let (_, dump, _) = stratum(&dir, &["dump"]);
    assert_eq!(dump, "a=1\nb=2\n");
    assert_eq!(stratum(&dir, &["flush"]).0, 0);
    let (code, stats, _) = stratum(&dir, &["stats"]);
    assert_eq!(code, 0);
    assert!(stats.contains("sstables:           1"), "{stats}");
    let (_, dump, _) = stratum(&dir, &["dump"]);
    assert_eq!(dump, "a=1\nb=2\n");
}

#[test]
fn usage_errors_exit_two() {
    let dir = temp_dir("cli-usage");
    let (code, _, err) = stratum(&dir, &["frobnicate"]);
    assert_eq!(code, 2);
    assert!(err.contains("usage:"));
    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .arg("help")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("commands:"));
}
