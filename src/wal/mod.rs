//! Write-ahead log.
//!
//! Every mutation is appended here before it is applied to the memtable, so
//! that a crash can be recovered by replaying the log on the next open.

mod reader;
mod record;
mod writer;

pub use reader::{read_all, read_from_bytes, Replay};
pub use record::Record;
pub use writer::{SyncMode, Writer};

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("stratum-wal-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("000001.wal")
    }

    #[test]
    fn write_then_read_file() {
        let path = temp_path("rw");
        {
            let mut w = Writer::open(&path, SyncMode::None).unwrap();
            w.append(&Record::Put {
                key: b"k1".to_vec(),
                value: b"v1".to_vec(),
            })
            .unwrap();
            w.append(&Record::Delete {
                key: b"k1".to_vec(),
            })
            .unwrap();
            w.sync().unwrap();
            assert!(!w.is_empty());
        }
        let replay = read_all(&path).unwrap();
        assert_eq!(replay.records.len(), 2);
        assert_eq!(replay.truncated_at, None);
    }

    #[test]
    fn reopen_appends() {
        let path = temp_path("reopen");
        {
            let mut w = Writer::open(&path, SyncMode::Always).unwrap();
            w.append(&Record::Put {
                key: b"a".to_vec(),
                value: b"1".to_vec(),
            })
            .unwrap();
        }
        {
            let mut w = Writer::open(&path, SyncMode::None).unwrap();
            assert!(!w.is_empty());
            w.append(&Record::Put {
                key: b"b".to_vec(),
                value: b"2".to_vec(),
            })
            .unwrap();
            w.flush().unwrap();
        }
        let replay = read_all(&path).unwrap();
        assert_eq!(replay.records.len(), 2);
        assert_eq!(replay.records[1].key(), b"b");
    }

    #[test]
    fn batch_append() {
        let path = temp_path("batch");
        let records: Vec<Record> = (0..50)
            .map(|i| Record::Put {
                key: format!("k{i}").into(),
                value: vec![i as u8; 10],
            })
            .collect();
        {
            let mut w = Writer::open(&path, SyncMode::None).unwrap();
            w.append_batch(&records).unwrap();
            w.sync().unwrap();
        }
        let replay = read_all(&path).unwrap();
        assert_eq!(replay.records, records);
    }

    #[test]
    fn survives_torn_write_on_disk() {
        let path = temp_path("torn");
        {
            let mut w = Writer::open(&path, SyncMode::None).unwrap();
            w.append(&Record::Put {
                key: b"a".to_vec(),
                value: b"1".to_vec(),
            })
            .unwrap();
            w.append(&Record::Put {
                key: b"b".to_vec(),
                value: b"2".to_vec(),
            })
            .unwrap();
            w.sync().unwrap();
        }
        let mut bytes = fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 2);
        fs::write(&path, &bytes).unwrap();
        let replay = read_all(&path).unwrap();
        assert_eq!(replay.records.len(), 1);
        assert!(replay.truncated_at.is_some());
    }
}
