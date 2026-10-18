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

fn seed(dir: &std::path::Path) {
    let input = dir.join("seed.txt");
    let text: String = (0..60)
        .map(|i| format!("user:{i:03}={}\n", i * 2))
        .collect::<String>()
        + "post:001=hello\npost:002=world\n";
    std::fs::write(&input, text).unwrap();
    assert_eq!(stratum(dir, &["import", input.to_str().unwrap()]).0, 0);
}

#[test]
fn scan_prints_a_bounded_range() {
    let dir = temp_dir("cli-scan");
    seed(&dir);
    let (code, out, err) = stratum(&dir, &["scan", "--from", "user:010", "--to", "user:013"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "user:010=20\nuser:011=22\nuser:012=24\n");
    let (_, out, _) = stratum(&dir, &["scan", "--prefix", "post:", "--keys-only"]);
    assert_eq!(out, "post:001\npost:002\n");
    let (_, out, _) = stratum(
        &dir,
        &["scan", "--prefix", "user:05", "--limit", "2", "--reverse"],
    );
    assert_eq!(out, "user:059=118\nuser:058=116\n");
}

#[test]
fn scan_rejects_conflicting_options() {
    let dir = temp_dir("cli-scan-bad");
    seed(&dir);
    let (code, _, err) = stratum(&dir, &["scan", "--prefix", "a", "--from", "b"]);
    assert_eq!(code, 3);
    assert!(err.contains("--prefix cannot be combined"), "{err}");
    let (code, _, err) = stratum(&dir, &["scan", "--from", "z", "--to", "a"]);
    assert_eq!(code, 3);
    assert!(err.contains("scan start is after scan end"), "{err}");
}

#[test]
fn manifest_and_compact_commands() {
    let dir = temp_dir("cli-compact");
    seed(&dir);
    for _ in 0..3 {
        assert_eq!(stratum(&dir, &["--no-compaction", "flush"]).0, 0);
        assert_eq!(stratum(&dir, &["--no-compaction", "put", "k", "v"]).0, 0);
    }
    let (code, out, _) = stratum(&dir, &["manifest"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("generation: "), "{out}");
    assert!(out.contains("level  table"), "{out}");
    let (code, out, _) = stratum(&dir, &["compact", "--full"]);
    assert_eq!(code, 0);
    assert!(out.contains("at level 3"), "{out}");
    let (_, out, _) = stratum(&dir, &["manifest"]);
    assert!(
        out.lines().filter(|l| l.starts_with("3 ")).count() >= 1,
        "{out}"
    );
    assert!(!out.lines().any(|l| l.starts_with("0 ")), "{out}");
    let (_, out, _) = stratum(&dir, &["compact"]);
    assert_eq!(out, "ran 0 compactions\n");
    let (_, out, _) = stratum(&dir, &["stats"]);
    assert!(out.contains("compactions:"), "{out}");
    assert!(out.contains("block cache:"), "{out}");
}

#[test]
fn backup_verify_restore_round_trip() {
    let dir = temp_dir("cli-backup");
    stratum(&dir, &["put", "a", "1"]);
    stratum(&dir, &["put", "b", "2"]);
    stratum(&dir, &["flush"]);
    stratum(&dir, &["put", "c", "3"]);

    let (code, out, _) = stratum(&dir, &["verify"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("tables checked:  1") && out.trim_end().ends_with("ok"),
        "{out}"
    );

    let backup = dir.join("backups").join("one");
    let (code, out, err) = stratum(&dir, &["backup", backup.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("backed up 1 tables"), "{out}");
    assert_eq!(stratum(&backup, &["verify"]).0, 0);

    let restored = temp_dir("cli-restored").join("r");
    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .args([
            "restore",
            backup.to_str().unwrap(),
            restored.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(stratum(&restored, &["dump"]).1, "a=1\nb=2\nc=3\n");

    // A second restore onto the same target must refuse.
    let again = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .args([
            "restore",
            backup.to_str().unwrap(),
            restored.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(3));
}

#[test]
fn verify_reports_damage_with_exit_code_four() {
    let dir = temp_dir("cli-verify-bad");
    stratum(&dir, &["put", "a", "1"]);
    stratum(&dir, &["flush"]);
    let table = dir.join("000001.sst");
    let mut bytes = std::fs::read(&table).unwrap();
    bytes[2] ^= 0xFF;
    std::fs::write(&table, bytes).unwrap();
    let (code, out, _) = stratum(&dir, &["verify"]);
    assert_eq!(code, 4, "{out}");
    assert!(out.contains("ERROR") && out.contains("CORRUPT"), "{out}");
}

#[test]
fn trace_flag_reports_recovery_and_flushes_on_stderr() {
    let dir = temp_dir("cli-trace");
    stratum(&dir, &["put", "a", "1"]);
    let out = Command::new(env!("CARGO_BIN_EXE_stratum"))
        .args(["--path", dir.to_str().unwrap(), "--trace", "flush"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("stratum: opened") && err.contains("recovered 1 records"),
        "{err}"
    );
    assert!(err.contains("stratum: flushed table 1"), "{err}");
    let (_, stats, _) = stratum(&dir, &["stats"]);
    assert!(stats.contains("write amplification:"), "{stats}");
}
