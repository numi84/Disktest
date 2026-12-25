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
    assert!(
        parsed["drive_type_label"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "drive_type_label missing or empty: {parsed}"
    );
    assert!(
        parsed["recommended_patterns"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "recommended_patterns missing or empty: {parsed}"
    );
    assert!(
        parsed["recommendation_reason"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "recommendation_reason missing or empty: {parsed}"
    );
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

#[test]
fn test_cli_run_resume_preserves_saved_patterns_and_chunk_size() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().to_str().unwrap();

    // Prepare a paused session with only pattern "55" and custom chunk_size = 1 MB
    let mut session = disktest_core::SessionData::new(
        target,
        2.0 / 1024.0,
        2.0 / 1024.0,
        1,
        vec![disktest_core::PatternType::Alt55],
        123,
    );
    session.chunk_size = Some(1024 * 1024);
    session.current_pattern_name = "55".to_string();
    disktest_core::SessionManager::new(dir.path())
        .save(&session)
        .unwrap();

    let out = Command::new(bin_path())
        .args(["run", target, "--resume", "--no-direct-io", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "resume failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let patterns_started: Vec<String> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| v["event"] == "pattern_changed")
        .filter_map(|v| v["code"].as_str().map(String::from))
        .collect();
    assert_eq!(patterns_started, vec!["55".to_string()]);
}

#[test]
fn test_cli_probe_json_and_profile_ssd() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().to_str().unwrap();

    // 1. Probe 2 MB with 1 MB blocks
    let probe_out = Command::new(bin_path())
        .args([
            "probe",
            target,
            "--size-gb",
            "0.002",
            "--block-size-mb",
            "1",
            "--no-direct-io",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        probe_out.status.success(),
        "probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&probe_out.stdout),
        String::from_utf8_lossy(&probe_out.stderr)
    );
    let probe_json: serde_json::Value = serde_json::from_slice(&probe_out.stdout).unwrap();
    assert_eq!(probe_json["suspected_fake"], false);
    assert_eq!(probe_json["ok_blocks"], 2);

    // 2. Run with --profile ssd (must default to single RND pattern)
    let run_out = Command::new(bin_path())
        .args([
            "run",
            target,
            "--profile",
            "ssd",
            "--size-gb",
            "0.001",
            "--file-size-mb",
            "1",
            "--chunk-size-mb",
            "1",
            "--no-direct-io",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "run --profile ssd failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let patterns_started: Vec<String> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| v["event"] == "pattern_changed")
        .filter_map(|v| v["code"].as_str().map(String::from))
        .collect();
    assert_eq!(patterns_started, vec!["RND".to_string()]);
}

#[test]
fn test_cli_run_auto_detection_prints_recommendation() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().to_str().unwrap();

    let run_out = Command::new(bin_path())
        .args([
            "run",
            target,
            "--profile",
            "auto",
            "--size-gb",
            "0.001",
            "--file-size-mb",
            "1",
            "--chunk-size-mb",
            "1",
            "--no-direct-io",
        ])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "run --profile auto failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(
        stdout.contains("Laufwerk:"),
        "missing 'Laufwerk:' in output: {stdout}"
    );
    assert!(
        stdout.contains("Empfehlung:"),
        "missing 'Empfehlung:' in output: {stdout}"
    );
    assert!(
        stdout.contains("Auswahl:"),
        "missing 'Auswahl:' in output: {stdout}"
    );
}
