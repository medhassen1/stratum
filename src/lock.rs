//! Advisory lock preventing two processes from opening the same directory.
//!
//! The lock is an exclusive `flock` on a `LOCK` file inside the directory,
//! taken with [`std::fs::File::try_lock`]. The operating system drops it when
//! the holder exits for any reason, including `kill -9`, so a crash can never
//! leave a lock behind. An earlier design stored a process id in the file and
//! checked whether that process was alive; that broke in containers, where
//! the server is always process 1 and a restarted container could not tell
//! its predecessor's leftover file from its own live lock.
//!
//! The file is never deleted. Removing a lock file while others may be
//! opening it lets two processes lock different inodes at the same time.
//! The process id written into it is informational only.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

pub const LOCK_NAME: &str = "LOCK";

#[derive(Debug)]
pub struct DirLock {
    /// Held open for the lifetime of the lock; closing it releases the lock.
    file: File,
    path: PathBuf,
}

impl DirLock {
    pub fn acquire(dir: &Path) -> Result<DirLock> {
        let path = dir.join(LOCK_NAME);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(Error::Busy(format!(
                    "{} is locked by another process",
                    dir.display()
                )));
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        // We hold the lock, so rewriting the note cannot race another owner.
        file.set_len(0)?;
        writeln!(file, "{}", std::process::id())?;
        Ok(DirLock { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        // Closing the descriptor releases the lock either way; unlocking
        // explicitly makes the hand-off immediate even if a clone of the
        // descriptor were still open.
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
        let _again = DirLock::acquire(&d).unwrap();
    }

    #[test]
    fn lock_file_stays_after_release() {
        let d = dir("stays");
        drop(DirLock::acquire(&d).unwrap());
        assert!(
            d.join(LOCK_NAME).exists(),
            "the lock file must not be deleted"
        );
    }

    #[test]
    fn leftover_file_naming_this_very_process_is_not_a_lock() {
        // A restarted container runs as pid 1 again, so a file left by the
        // previous run names the same pid as the new process.
        let d = dir("same-pid");
        fs::write(d.join(LOCK_NAME), format!("{}\n", std::process::id())).unwrap();
        let lock = DirLock::acquire(&d).unwrap();
        let contents = fs::read_to_string(lock.path()).unwrap();
        assert_eq!(contents.trim(), std::process::id().to_string());
    }

    #[test]
    fn leftover_file_with_any_content_is_not_a_lock() {
        for (i, junk) in ["", "not a pid", "4000000000\n", "1\n", "\u{0}\u{0}\u{0}"]
            .iter()
            .enumerate()
        {
            let d = dir(&format!("junk-{i}"));
            fs::write(d.join(LOCK_NAME), junk).unwrap();
            let lock = DirLock::acquire(&d).unwrap();
            assert_eq!(
                fs::read_to_string(lock.path()).unwrap().trim(),
                std::process::id().to_string()
            );
        }
    }

    #[test]
    fn note_is_rewritten_without_trailing_bytes() {
        let d = dir("shrink");
        fs::write(d.join(LOCK_NAME), "9".repeat(200)).unwrap();
        let lock = DirLock::acquire(&d).unwrap();
        let text = fs::read_to_string(lock.path()).unwrap();
        assert_eq!(text, format!("{}\n", std::process::id()));
    }

    #[test]
    fn missing_directory_is_an_io_error() {
        let d = dir("missing").join("nope");
        assert!(matches!(DirLock::acquire(&d), Err(Error::Io(_))));
    }
}
