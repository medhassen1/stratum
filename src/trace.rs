//! Optional hooks for observing what the engine does.
//!
//! Install a [`Tracer`] with [`crate::Options::tracer`] and it is told about
//! flushes, compactions, recovery and background failures as they happen. The
//! hook runs on the thread that did the work, so it must be quick and must not
//! call back into the database.

use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;

/// Something notable that the engine did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A database finished opening.
    Opened {
        path: PathBuf,
        tables: usize,
        recovered_records: usize,
        torn_wal: bool,
        orphans_removed: usize,
    },
    /// A memtable became a level 0 table.
    Flushed {
        table: u64,
        entries: u64,
        bytes: u64,
        micros: u64,
    },
    /// Tables were merged into new ones.
    Compacted {
        input_level: u32,
        output_level: u32,
        tables_in: usize,
        tables_out: usize,
        bytes_in: u64,
        bytes_out: u64,
        micros: u64,
    },
    /// A backup was written.
    BackedUp { dest: PathBuf, tables: usize },
    /// A background task failed; writes are refused until it is cleared.
    BackgroundFailed { message: String },
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::Opened {
                path,
                tables,
                recovered_records,
                torn_wal,
                orphans_removed,
            } => write!(
                f,
                "opened {} with {tables} tables; recovered {recovered_records} records{}{}",
                path.display(),
                if *torn_wal { " (torn log tail dropped)" } else { "" },
                if *orphans_removed > 0 {
                    format!("; removed {orphans_removed} orphan files")
                } else {
                    String::new()
                }
            ),
            Event::Flushed {
                table,
                entries,
                bytes,
                micros,
            } => write!(f, "flushed table {table}: {entries} entries, {bytes} bytes in {micros}us"),
            Event::Compacted {
                input_level,
                output_level,
                tables_in,
                tables_out,
                bytes_in,
                bytes_out,
                micros,
            } => write!(
                f,
                "compacted L{input_level}->L{output_level}: {tables_in} tables ({bytes_in} bytes) into {tables_out} ({bytes_out} bytes) in {micros}us"
            ),
            Event::BackedUp { dest, tables } => {
                write!(f, "backed up {tables} tables to {}", dest.display())
            }
            Event::BackgroundFailed { message } => write!(f, "background task failed: {message}"),
        }
    }
}

/// Receives [`Event`]s. Implementations must be cheap and must not panic.
pub trait Tracer: Send + Sync + fmt::Debug {
    fn event(&self, event: &Event);
}

/// Keeps every event in memory; handy in tests.
#[derive(Debug, Default)]
pub struct CollectingTracer {
    events: Mutex<Vec<Event>>,
}

impl CollectingTracer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Events seen so far, oldest first.
    pub fn events(&self) -> Vec<Event> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn clear(&self) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

impl Tracer for CollectingTracer {
    fn event(&self, event: &Event) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event.clone());
    }
}

/// Prints one line per event to standard error.
#[derive(Debug, Default)]
pub struct StderrTracer;

impl Tracer for StderrTracer {
    fn event(&self, event: &Event) {
        eprintln!("stratum: {event}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collecting_tracer_records_in_order() {
        let t = CollectingTracer::new();
        t.event(&Event::BackgroundFailed {
            message: "boom".into(),
        });
        t.event(&Event::BackedUp {
            dest: "/b".into(),
            tables: 2,
        });
        assert_eq!(t.events().len(), 2);
        assert!(matches!(t.events()[0], Event::BackgroundFailed { .. }));
        t.clear();
        assert!(t.events().is_empty());
    }

    #[test]
    fn events_render_readably() {
        let e = Event::Flushed {
            table: 3,
            entries: 10,
            bytes: 400,
            micros: 12,
        };
        assert_eq!(
            e.to_string(),
            "flushed table 3: 10 entries, 400 bytes in 12us"
        );
        let e = Event::Compacted {
            input_level: 0,
            output_level: 1,
            tables_in: 4,
            tables_out: 1,
            bytes_in: 4000,
            bytes_out: 3500,
            micros: 99,
        };
        assert!(e.to_string().starts_with("compacted L0->L1: 4 tables"));
        let e = Event::Opened {
            path: "/d".into(),
            tables: 1,
            recovered_records: 5,
            torn_wal: true,
            orphans_removed: 2,
        };
        let s = e.to_string();
        assert!(
            s.contains("torn log tail") && s.contains("2 orphan files"),
            "{s}"
        );
    }

    #[test]
    fn trait_objects_are_shareable_across_threads() {
        let t: std::sync::Arc<dyn Tracer> = std::sync::Arc::new(CollectingTracer::new());
        let t2 = std::sync::Arc::clone(&t);
        std::thread::spawn(move || {
            t2.event(&Event::BackgroundFailed {
                message: "x".into(),
            })
        })
        .join()
        .unwrap();
    }
}
