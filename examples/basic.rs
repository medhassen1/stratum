//! Minimal usage: open, write, read, reopen.
//!
//! Run with `cargo run --example basic`.

use stratum::{Db, Options};

fn main() -> stratum::Result<()> {
    let dir = std::env::temp_dir().join("stratum-example-basic");
    let _ = std::fs::remove_dir_all(&dir);

    {
        let mut db = Db::open(&dir, Options::default())?;
        db.put(b"language", b"rust")?;
        db.put(b"engine", b"lsm")?;
        db.delete(b"language")?;
        db.close()?;
    }

    let mut db = Db::open(&dir, Options::default())?;
    println!("engine   = {:?}", db.get(b"engine")?.map(String::from_utf8));
    println!("language = {:?}", db.get(b"language")?);
    println!(
        "recovered {} records from the log",
        db.stats().recovered_records
    );
    Ok(())
}
