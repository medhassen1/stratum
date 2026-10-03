//! Advisory lock preventing two processes from opening the same directory.
//!
//! The lock is a file created with `create_new`, holding the owner's process
//! id. A stale lock left by a crashed process is detected by checking whether
//! that pid is still alive (Linux only; elsewhere stale locks must be removed
//! by hand).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

pub const LOCK_NAME: &str = "LOCK";

#[derive(Debug)]
pub struct DirLock {
    path: PathBuf,
}

impl DirLock {
    pub fn acquire(dir: &Path) -> Result<DirLock> {
        let path = dir.join(LOCK_NAME);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                writeln!(f, "{}", std::process::id())?;
                Ok(DirLock { path })
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if Self::holder_is_dead(&path) {
                    fs::remove_file(&path)?;
                    return Self::acquire(dir);
                }
                Err(Error::Busy(format!(
                    "{} is locked by another process",
                    dir.display()
                )))
            }
            Err(e) => Err(e.into()),
        }
    }

    fn holder_is_dead(path: &Path) -> bool {
        let Ok(contents) = fs::read_to_string(path) else {
            return false;
        };
        let Ok(pid) = contents.trim().parse::<u32>() else {
            return false;
        };
        if pid == std::process::id() {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            !Path::new(&format!("/proc/{pid}")).exists()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("stratum-lock-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn second_acquire_is_busy_until_dropped() {
        let d = dir("busy");
        let first = DirLock::acquire(&d).unwrap();
        assert!(first.path().exists());
        match DirLock::acquire(&d) {
            Err(Error::Busy(_)) => {}
            other => panic!("expected Busy, got {other:?}"),
        }
        drop(first);
        assert!(!d.join(LOCK_NAME).exists());
        let _again = DirLock::acquire(&d).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stale_lock_from_dead_pid_is_reclaimed() {
        let d = dir("stale");
        fs::write(d.join(LOCK_NAME), "4000000000\n").unwrap();
        let lock = DirLock::acquire(&d).unwrap();
        let contents = fs::read_to_string(lock.path()).unwrap();
        assert_eq!(contents.trim(), std::process::id().to_string());
    }

    #[test]
    fn garbage_lock_file_is_respected() {
        let d = dir("garbage");
        fs::write(d.join(LOCK_NAME), "not a pid").unwrap();
        assert!(matches!(DirLock::acquire(&d), Err(Error::Busy(_))));
    }
}
