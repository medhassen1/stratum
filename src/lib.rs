//! Stratum: an embedded log-structured key-value storage engine.
//!
//! The crate is organised bottom-up. Low-level modules (`checksum`,
//! `encoding`) know nothing about databases; `wal`, `memtable` and `sstable`
//! each own one on-disk or in-memory structure; `db` composes them into the
//! public [`Db`] type.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

pub mod batch;
pub mod bloom;
pub mod checksum;
pub mod db;
pub mod encoding;
pub mod error;
pub mod files;
pub mod lock;
pub mod memtable;
pub mod options;
pub mod sstable;
pub mod wal;

pub use batch::WriteBatch;
pub use db::{Db, Stats, TableInfo};
pub use error::{Error, Result};
pub use options::Options;
pub use wal::SyncMode;
