//! E11 (ADR 0101): one scheduled run measures, exports and compares, and
//! the system task is only planned without --apply.
#![cfg(feature = "inventory-report")]
use std::{fs, path::Path, process::Command};

fn run(args: &[&std::ffi::OsStr]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_bunny-and-size-cli"))
        .args(args)
        .output()
        .unwrap()
}

fn last_json(stdout: &[u8]) -> serde_json::Value {
    let text = std::str::from_utf8(stdout).unwrap();
    serde_json::from_str(text.lines().last().unwrap()).unwrap()
}

fn listing(dir: &Path, suffix: &str) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(suffix))
        .collect();
    names.sort();
    names
}

#[test]
fn two_runs_measure_export_and_compare_without_overwriting() {
    let t = tempfile::tempdir().unwrap();
    let source = t.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("clip.mp4"), [0; 10]).unwrap();
    fs::write(source.join("note.txt"), [0; 2000]).unwrap();
    let templates = t.path().join("search-templates-v1.json");
    fs::write(
        &templates,
        r#"{"format":"bunny-search-templates-v1","templates":[
          {"name":"Vidéos","panel":{"extensions":"mp4"},
           "criteria":{"format":"bunny-criteria-v1","expression":{"extension":{"values":["mp4"]}}}}]}"#,
    )
    .unwrap();
    let out = t.path().join("reports");
    let state = t.path().join("measures");
    let args = |extra: &[&str]| {
        let mut a: Vec<std::ffi::OsString> = vec![
            "schedule".into(),
            "run".into(),
            source.clone().into(),
            "--name".into(),
            "media".into(),
            "--output-dir".into(),
            out.clone().into(),
            "--directory".into(),
            state.clone().into(),
            "--template".into(),
            "Vidéos".into(),
            "--templates-file".into(),
            templates.clone().into(),
            "--compare".into(),
            "--work-disk-bytes".into(),
            "67108864".into(),
        ];
        a.extend(extra.iter().map(Into::into));
        a
    };
    let first = run(&args(&[]).iter().map(|a| a.as_os_str()).collect::<Vec<_>>());
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let record = last_json(&first.stdout);
    assert_eq!(record["status"], "ok");
    assert_eq!(record["compare"], "no_previous_measure");
    let export = listing(&out, "-export.jsonl");
    assert_eq!(export.len(), 1);
    let exported = fs::read_to_string(out.join(&export[0])).unwrap();
    assert!(exported.contains("clip.mp4") && !exported.contains("note.txt"));
    assert_eq!(listing(&out, "-statistics.json").len(), 1);

    // The second run, at least one second later, compares with the first.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::write(source.join("new.mp4"), [0; 30]).unwrap();
    let second = run(&args(&[]).iter().map(|a| a.as_os_str()).collect::<Vec<_>>());
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let diffs = listing(&out, "-diff.jsonl");
    assert_eq!(diffs.len(), 1);
    assert!(
        fs::read_to_string(out.join(&diffs[0]))
            .unwrap()
            .contains("new.mp4")
    );
    assert_eq!(
        listing(&out, "-export.jsonl").len(),
        2,
        "nothing overwritten"
    );
    let journal = fs::read_to_string(out.join("media-runs.jsonl")).unwrap();
    assert_eq!(journal.lines().count(), 2);
    assert!(
        listing(&out, "")
            .iter()
            .all(|n| !n.starts_with(".bunny-schedule-tmp-")),
        "temporary folders removed"
    );
}

#[test]
fn a_failed_step_is_journaled_and_keeps_the_previous_reference() {
    let t = tempfile::tempdir().unwrap();
    let out = t.path().join("reports");
    let missing = t.path().join("absent");
    let r = run(&[
        "schedule".as_ref(),
        "run".as_ref(),
        missing.as_os_str(),
        "--name".as_ref(),
        "x".as_ref(),
        "--output-dir".as_ref(),
        out.as_os_str(),
        "--directory".as_ref(),
        t.path().join("m").as_os_str(),
    ]);
    assert!(!r.status.success());
    let record = last_json(&r.stdout);
    assert_eq!(
        (record["status"].as_str(), record["failed_step"].as_str()),
        (Some("failed"), Some("measure"))
    );
    assert!(!out.join(".bunny-schedule-x.json").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn install_and_remove_only_plan_without_apply() {
    let t = tempfile::tempdir().unwrap();
    let config = t.path().join("config");
    let output = Command::new(env!("CARGO_BIN_EXE_bunny-and-size-cli"))
        .env("XDG_CONFIG_HOME", &config)
        .args([
            "schedule",
            "install",
            "--name",
            "docs",
            "--every",
            "weekly",
            "--at",
            "04:30",
            "--weekday",
            "sun",
        ])
        .arg(t.path())
        .arg("--output-dir")
        .arg(t.path().join("reports"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan = last_json(&output.stdout);
    assert_eq!(plan["applied"], false);
    assert!(
        plan["files"][1]["content"]
            .as_str()
            .unwrap()
            .contains("OnCalendar=Sun *-*-* 04:30:00")
    );
    assert!(!config.exists(), "nothing written without --apply");
    // Nothing of ours to remove: refused, and nothing touched.
    let removed = Command::new(env!("CARGO_BIN_EXE_bunny-and-size-cli"))
        .env("XDG_CONFIG_HOME", &config)
        .args(["schedule", "remove", "--name", "docs"])
        .output()
        .unwrap();
    assert!(!removed.status.success());
}

#[cfg(windows)]
#[test]
fn windows_install_and_remove_only_plan_schtasks_without_apply() {
    // A path far beyond the 261 characters of `schtasks /TR`: the XML
    // definition has no such limit.
    let output_dir = format!("C:\\BunnyPlan\\{}", "x".repeat(300));
    let output = Command::new(env!("CARGO_BIN_EXE_bunny-and-size-cli"))
        .args([
            "schedule",
            "install",
            "--name",
            "essai",
            "--every",
            "daily",
            "--at",
            "02:30",
            "C:\\",
            "--output-dir",
            &output_dir,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan = last_json(&output.stdout);
    assert_eq!(plan["system"], "windows-task-scheduler");
    assert_eq!(plan["applied"], false);
    let command: Vec<&str> = plan["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        &command[..4],
        ["schtasks", "/Create", "/TN", "Bunny and Size\\essai"]
    );
    assert!(command.ends_with(&["/XML", "<task_xml>"]));
    let xml = plan["task_xml"].as_str().unwrap();
    assert!(xml.contains("T02:30:00</StartBoundary>"));
    assert!(xml.contains("<DaysInterval>1</DaysInterval>"));
    assert!(xml.contains(&format!("--output-dir {output_dir}")));
    assert!(
        !Path::new("C:\\BunnyPlan").exists(),
        "nothing created without --apply"
    );
    let removed = Command::new(env!("CARGO_BIN_EXE_bunny-and-size-cli"))
        .args(["schedule", "remove", "--name", "essai"])
        .output()
        .unwrap();
    assert!(removed.status.success());
    assert_eq!(last_json(&removed.stdout)["applied"], false);
}
