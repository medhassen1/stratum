mod common;

use common::temp_dir;
use std::process::Command;

fn stratum(dir: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .arg("--path")
        .arg(dir)
        .args(args)
        .output()
        .expect("run binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn put_get_delete_round_trip() {
    let dir = temp_dir("cli");
    assert_eq!(stratum(&dir, &["put", "greeting", "hello"]).0, 0);
    let (code, out, _) = stratum(&dir, &["get", "greeting"]);
    assert_eq!(code, 0);
    assert_eq!(out, "hello\n");
    assert_eq!(stratum(&dir, &["delete", "greeting"]).0, 0);
    assert_eq!(stratum(&dir, &["get", "greeting"]).0, 1);
}

#[test]
fn dump_and_stats_and_flush() {
    let dir = temp_dir("cli-dump");
    stratum(&dir, &["put", "b", "2"]);
    stratum(&dir, &["put", "a", "1"]);
    let (_, dump, _) = stratum(&dir, &["dump"]);
    assert_eq!(dump, "a=1\nb=2\n");
    assert_eq!(stratum(&dir, &["flush"]).0, 0);
    let (code, stats, _) = stratum(&dir, &["stats"]);
    assert_eq!(code, 0);
    assert!(stats.contains("sstables:           1"), "{stats}");
    let (_, dump, _) = stratum(&dir, &["dump"]);
    assert_eq!(dump, "a=1\nb=2\n");
}

#[test]
fn usage_errors_exit_two() {
    let dir = temp_dir("cli-usage");
    let (code, _, err) = stratum(&dir, &["frobnicate"]);
    assert_eq!(code, 2);
    assert!(err.contains("usage:"));
    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .arg("help")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("commands:"));
}

#[test]
fn import_export_round_trip_and_tables() {
    let dir = temp_dir("cli-import");
    let input = dir.join("in.txt");
    std::fs::write(&input, "# comment\nalpha=1\n\nbeta=two\ngamma=3=3\n").unwrap();
    let (code, out, err) = stratum(&dir, &["import", input.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "imported 3 entries\n");
    assert_eq!(stratum(&dir, &["get", "gamma"]).1, "3=3\n");

    let output = dir.join("out.txt");
    assert_eq!(stratum(&dir, &["export", output.to_str().unwrap()]).0, 0);
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        "alpha=1\nbeta=two\ngamma=3=3\n"
    );

    stratum(&dir, &["flush"]);
    let (code, tables, _) = stratum(&dir, &["tables"]);
    assert_eq!(code, 0);
    assert!(tables.contains("000001.sst"), "{tables}");
    assert!(tables.contains("gamma"), "{tables}");
}

#[test]
fn import_rejects_malformed_lines_atomically() {
    let dir = temp_dir("cli-import-bad");
    let input = dir.join("bad.txt");
    std::fs::write(&input, "good=1\nno equals sign\n").unwrap();
    let (code, _, err) = stratum(&dir, &["import", input.to_str().unwrap()]);
    assert_eq!(code, 3);
    assert!(err.contains("line 2"), "{err}");
    assert_eq!(
        stratum(&dir, &["get", "good"]).0,
        1,
        "nothing should be imported"
    );
}

#[test]
fn keys_version_and_sync_flag() {
    let dir = temp_dir("cli-keys");
    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("stratum {}", env!("CARGO_PKG_VERSION"))
    );

    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .args(["--path", dir.to_str().unwrap(), "--sync", "put", "z", "26"])
        .output()
        .unwrap();
    assert!(out.status.success());
    stratum(&dir, &["put", "y", "25"]);
    assert_eq!(stratum(&dir, &["keys"]).1, "y\nz\n");
    assert_eq!(stratum(&dir, &["del", "y"]).0, 0);
    assert_eq!(stratum(&dir, &["keys"]).1, "z\n");
}
