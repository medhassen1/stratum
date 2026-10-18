//! Stratum: an embedded log-structured key-value storage engine.
//!
//! The crate is organised bottom-up. Low-level modules (`checksum`,
//! `encoding`) know nothing about databases; `wal`, `memtable` and `sstable`
//! each own one on-disk or in-memory structure; `db` composes them into the
//! public [`Db`] type.
//!
//! ```
//! use stratum::{Db, Options};
//!
//! let dir = std::env::temp_dir().join(format!("stratum-doc-{}", std::process::id()));
//! let _ = std::fs::remove_dir_all(&dir);
//! let mut db = Db::open(&dir, Options::default())?;
//! db.put(b"answer", b"42")?;
//! assert_eq!(db.get(b"answer")?, Some(b"42".to_vec()));
//! db.delete(b"answer")?;
//! assert_eq!(db.get(b"answer")?, None);
//! # Ok::<(), stratum::Error>(())
//! ```
//!
//! Range scans merge the memtable with every table, newest version first:
//!
//! ```
//! use stratum::{Db, Options};
//!
//! let dir = std::env::temp_dir().join(format!("stratum-doc-scan-{}", std::process::id()));
//! let _ = std::fs::remove_dir_all(&dir);
//! let mut db = Db::open(&dir, Options::default())?;
//! for k in ["apple", "banana", "blueberry", "cherry"] {
//!     db.put(k.as_bytes(), b"fruit")?;
//! }
//! db.flush()?;
//! db.delete(b"banana")?;
//! let keys: Vec<Vec<u8>> = db
//!     .scan_prefix(b"b")?
//!     .map(|row| row.map(|(k, _)| k))
//!     .collect::<Result<_, _>>()?;
//! assert_eq!(keys, vec![b"blueberry".to_vec()]);
//! # Ok::<(), stratum::Error>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

pub mod backup;
pub mod batch;
pub mod bloom;
pub mod cache;
pub mod checksum;
pub mod client;
pub mod commands;
pub mod compaction;
pub mod db;
pub mod encoding;
pub mod error;
pub mod files;
pub mod iter;
pub mod lock;
pub mod manifest;
pub mod memtable;
pub mod metrics;
pub mod options;
pub mod protocol;
pub mod server;
pub mod shared;
pub mod snapshot;
pub mod sstable;
pub mod trace;
pub mod verify;
pub mod wal;

pub use backup::{restore, BackupReport, RestoreReport};
pub use batch::WriteBatch;
pub use db::{CompactionReport, Db, Stats, TableInfo};
pub use error::{Error, Result};
pub use iter::Scan;
pub use manifest::{Manifest, TableMeta};
pub use metrics::{Histogram, LatencySummary, Metrics, MetricsSnapshot};
pub use options::Options;
pub use server::{Server, ServerConfig, ServerHandle, ServerStats};
pub use shared::SharedDb;
pub use snapshot::Snapshot;
pub use trace::{CollectingTracer, Event, StderrTracer, Tracer};
pub use verify::{verify_dir, VerifyReport};
pub use wal::SyncMode;
