//! Appends records to a log file.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use super::record::Record;
use crate::error::Result;

/// How durable each append should be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    /// Leave flushing to the operating system; fastest, may lose recent writes on power loss.
    None,
    /// `fsync` after every append; slowest, survives power loss.
    Always,
}

#[derive(Debug)]
pub struct Writer {
    path: PathBuf,
    file: BufWriter<File>,
    bytes_written: u64,
    sync_mode: SyncMode,
    scratch: Vec<u8>,
}

impl Writer {
    /// Open (or create) a log file for appending.
    pub fn open(path: impl AsRef<Path>, sync_mode: SyncMode) -> Result<Writer> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes_written = file.metadata()?.len();
        Ok(Writer {
            path,
            file: BufWriter::with_capacity(64 * 1024, file),
            bytes_written,
            sync_mode,
            scratch: Vec::with_capacity(4096),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Bytes in the file including anything not yet flushed.
    pub fn len(&self) -> u64 {
        self.bytes_written
    }

    pub fn is_empty(&self) -> bool {
        self.bytes_written == 0
    }

    /// Append one record. Honour the configured sync mode.
    pub fn append(&mut self, record: &Record) -> Result<()> {
        self.scratch.clear();
        record.encode(&mut self.scratch);
        self.file.write_all(&self.scratch)?;
        self.bytes_written += self.scratch.len() as u64;
        if self.sync_mode == SyncMode::Always {
            self.sync()?;
        }
        Ok(())
    }

    /// Append several records and sync once at the end if configured.
    pub fn append_batch<'a>(
        &mut self,
        records: impl IntoIterator<Item = &'a Record>,
    ) -> Result<()> {
        for r in records {
            self.scratch.clear();
            r.encode(&mut self.scratch);
            self.file.write_all(&self.scratch)?;
            self.bytes_written += self.scratch.len() as u64;
        }
        if self.sync_mode == SyncMode::Always {
            self.sync()?;
        }
        Ok(())
    }

    /// Flush buffers to the OS without forcing them to disk.
    pub fn flush(&mut self) -> Result<()> {
        self.file.flush()?;
        Ok(())
    }

    /// Flush and `fsync`.
    pub fn sync(&mut self) -> Result<()> {
        self.file.flush()?;
        self.file.get_ref().sync_data()?;
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.file.flush();
    }
}
