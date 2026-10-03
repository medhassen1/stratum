//! Naming of files inside a database directory.

use std::path::{Path, PathBuf};

use crate::error::Result;

pub const WAL_NAME: &str = "wal.log";
pub const SST_EXT: &str = "sst";

pub fn wal_path(dir: &Path) -> PathBuf {
    dir.join(WAL_NAME)
}

pub fn sst_path(dir: &Path, number: u64) -> PathBuf {
    dir.join(format!("{number:06}.{SST_EXT}"))
}

/// Parse `000123.sst` into `Some(123)`; anything else is `None`.
pub fn parse_sst_number(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(&format!(".{SST_EXT}"))?;
    if stem.len() != 6 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

/// List SSTable numbers present in `dir`, ascending.
pub fn list_sst_numbers(dir: &Path) -> Result<Vec<u64>> {
    let mut numbers = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if let Some(n) = entry.file_name().to_str().and_then(parse_sst_number) {
            numbers.push(n);
        }
    }
    numbers.sort_unstable();
    Ok(numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_table_names() {
        assert_eq!(parse_sst_number("000001.sst"), Some(1));
        assert_eq!(parse_sst_number("123456.sst"), Some(123_456));
        assert_eq!(parse_sst_number("1.sst"), None);
        assert_eq!(parse_sst_number("000001.wal"), None);
        assert_eq!(parse_sst_number("00000a.sst"), None);
        assert_eq!(parse_sst_number("wal.log"), None);
    }

    #[test]
    fn builds_paths() {
        let dir = Path::new("/db");
        assert_eq!(sst_path(dir, 7), PathBuf::from("/db/000007.sst"));
        assert_eq!(wal_path(dir), PathBuf::from("/db/wal.log"));
    }

    #[test]
    fn large_numbers_widen_past_six_digits() {
        let dir = Path::new("/db");
        let p = sst_path(dir, 1_234_567);
        assert_eq!(p, PathBuf::from("/db/1234567.sst"));
        // Such names are not re-parsed today; the roadmap's manifest will lift this.
        assert_eq!(parse_sst_number("1234567.sst"), None);
    }

    #[test]
    fn lists_numbers_sorted() {
        let dir = std::env::temp_dir().join(format!("stratum-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["000010.sst", "000002.sst", "junk.txt", "wal.log"] {
            std::fs::write(dir.join(n), b"").unwrap();
        }
        assert_eq!(list_sst_numbers(&dir).unwrap(), vec![2, 10]);
    }
}
