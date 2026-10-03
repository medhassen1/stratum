//! Word frequency counter: reads stdin, stores counts, prints the top ten.
//!
//! Run with `echo "a b a c b a" | cargo run --example counter`.

use std::collections::HashMap;
use std::io::Read;

use stratum::{Db, Options, WriteBatch};

fn main() -> stratum::Result<()> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;

    let mut counts: HashMap<&str, u64> = HashMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word).or_default() += 1;
    }

    let dir = std::env::temp_dir().join("stratum-example-counter");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::open(&dir, Options::new().memtable_bytes(64 * 1024))?;

    let mut batch = WriteBatch::new();
    for (word, n) in &counts {
        batch.put(word.as_bytes(), &n.to_le_bytes());
    }
    db.write(&batch)?;
    db.flush()?;

    let mut rows: Vec<(String, u64)> = db
        .dump()?
        .into_iter()
        .map(|(k, v)| {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&v);
            (
                String::from_utf8_lossy(&k).into_owned(),
                u64::from_le_bytes(buf),
            )
        })
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (word, n) in rows.iter().take(10) {
        println!("{n:>6}  {word}");
    }
    println!(
        "stored {} words in {} sstable(s)",
        rows.len(),
        db.stats().num_tables
    );
    Ok(())
}
