use std::path::PathBuf;
use std::process::Command;

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_disktest"))
}

#[test]
fn test_cli_info_json() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(bin_path())
        .args(["info", dir.path().to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["exists"], true);
    assert_eq!(parsed["writable"], true);
    assert!(parsed["total_bytes"].as_u64().unwrap() > 0);
}

#[test]
fn test_cli_run_analyze_recover_clean_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().to_str().unwrap();

    // 1. Run test with 1 MB file size, 1 MB chunk size, 0.002 GB (~2 MB)
    let run_out = Command::new(bin_path())
        .args([
            "run",
            target,
            "--size-gb",
            "0.002",
            "--file-size-mb",
            "1",
            "--chunk-size-mb",
            "1",
            "--patterns",
            "00,ff,rnd",
            "--no-direct-io",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(dir.path().join("disktest_001.dat").exists());
    assert!(dir.path().join("disktest_002.dat").exists());

    // 2. Analyze existing files
    let analyze_out = Command::new(bin_path())
        .args([
            "analyze",
            target,
            "--file-size-mb",
            "1",
            "--chunk-size-mb",
            "1",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        analyze_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&analyze_out.stderr)
    );
    let analyzed: serde_json::Value = serde_json::from_slice(&analyze_out.stdout).unwrap();
    assert_eq!(analyzed["total_files"], 2);
    assert_eq!(analyzed["complete"], 2);
    assert_eq!(analyzed["corrupted_incomplete"], 0);

    // 3. Recover creates session file
    let recover_out = Command::new(bin_path())
        .args(["recover", target, "--file-size-mb", "1", "--json"])
        .output()
        .unwrap();
    assert!(
        recover_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&recover_out.stderr)
    );
    assert!(dir.path().join("disktest_session.json").exists());

    // 4. Clean with --include-session --yes
    let clean_out = Command::new(bin_path())
        .args(["clean", target, "--include-session", "--yes"])
        .output()
        .unwrap();
    assert!(
        clean_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&clean_out.stderr)
    );
    assert!(!dir.path().join("disktest_001.dat").exists());
    assert!(!dir.path().join("disktest_002.dat").exists());
    assert!(!dir.path().join("disktest_session.json").exists());
}
