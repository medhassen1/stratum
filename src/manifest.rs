//! The MANIFEST: the authoritative list of live SSTables.
//!
//! Before day 2 the set of tables was whatever `*.sst` files happened to be in
//! the directory, which cannot express levels and is unsafe across a crash in
//! the middle of a compaction. The manifest is rewritten atomically (write a
//! temporary file, fsync, rename over `MANIFEST`, fsync the directory) every
//! time the set of live tables changes, so on open the database sees either
//! the old set or the new one, never a mixture. Any `*.sst` file not listed
//! is an orphan from an interrupted flush or compaction and is deleted.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use crate::checksum::{masked_crc32c, unmask};
use crate::encoding::{put_bytes, put_u32, put_u64, put_varint, Reader};
use crate::error::{Error, Result};

pub const MANIFEST_NAME: &str = "MANIFEST";
pub const MANIFEST_TMP_NAME: &str = "MANIFEST.tmp";
pub const MANIFEST_MAGIC: u32 = 0x5354_4D46; // "STMF"
pub const MANIFEST_VERSION: u32 = 1;

/// Everything the database needs to know about one live table without opening it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableMeta {
    pub number: u64,
    pub level: u32,
    pub file_size: u64,
    pub num_entries: u64,
    pub smallest: Vec<u8>,
    pub largest: Vec<u8>,
}

impl TableMeta {
    // @@META_IMPL
}

/// The full set of live tables plus the counters that must survive restarts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    /// Incremented on every save; useful for debugging and tests.
    pub generation: u64,
    pub next_file_number: u64,
    pub tables: Vec<TableMeta>,
}

/// A change to the live set, applied and saved as one unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionEdit {
    pub added: Vec<TableMeta>,
    pub removed: Vec<u64>,
}

impl Manifest {
    pub fn new() -> Self {
        Manifest { generation: 0, next_file_number: 1, tables: Vec::new() }
    }

    // @@MANIFEST_IMPL
}

#[cfg(test)]
mod tests {
    use super::*;

    // @@MANIFEST_TESTS
}
