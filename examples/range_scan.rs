//! Time-series style keys scanned by prefix and by range.
//!
//! Run with `cargo run --example range_scan`.

use stratum::{Db, Options};

fn main() -> stratum::Result<()> {
    let dir = std::env::temp_dir().join("stratum-example-range-scan");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::open(&dir, Options::new().memtable_bytes(4096))?;

    // Keys are `<sensor>/<timestamp>` so one sensor's readings are contiguous.
    for sensor in ["north", "south", "west"] {
        for t in 0..50u32 {
            let key = format!("{sensor}/{:06}", 1_000 + t * 60);
            db.put(
                key.as_bytes(),
                format!("{:.1}", 15.0 + (t % 10) as f64 * 0.5).as_bytes(),
            )?;
        }
    }
    db.delete(b"south/001600")?;

    let readings = db.scan_prefix(b"south/")?.count();
    println!("south readings: {readings}");

    println!("west between t=1600 and t=1900:");
    for row in db.scan(Some(b"west/001600"), Some(b"west/001900"))? {
        let (k, v) = row?;
        println!(
            "  {} = {}",
            String::from_utf8_lossy(&k),
            String::from_utf8_lossy(&v)
        );
    }

    let latest = db.scan_reverse(Some(b"north/"), Some(b"north0"))?;
    if let Some((k, v)) = latest.first() {
        println!(
            "latest north: {} = {}",
            String::from_utf8_lossy(k),
            String::from_utf8_lossy(v)
        );
    }

    let first_three: Vec<String> = db
        .scan(None, None)?
        .limit(3)
        .map(|r| r.map(|(k, _)| String::from_utf8_lossy(&k).into_owned()))
        .collect::<stratum::Result<_>>()?;
    println!("first keys: {first_three:?}");
    println!("{}", db.stats());
    Ok(())
}
