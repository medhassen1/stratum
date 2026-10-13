mod common;

use common::temp_dir;
use stratum::{Db, Options};

fn manual() -> Options {
    Options::new().l0_compaction_trigger(0)
}

#[test]
fn snapshot_ignores_later_writes() {
    let dir = temp_dir("snap-writes");
    let mut db = Db::open(&dir, manual()).unwrap();
    db.put(b"a", b"1").unwrap();
    let snap = db.snapshot();
    db.put(b"a", b"2").unwrap();
    db.put(b"b", b"new").unwrap();
    assert_eq!(snap.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(snap.get(b"b").unwrap(), None);
    assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
    assert_eq!(db.get(b"b").unwrap(), Some(b"new".to_vec()));
}
