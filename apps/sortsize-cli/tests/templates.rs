//! Saved searches of the Atelier, replayed by the command line (ADR 0097, E09).
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bunny-and-size-cli"))
}

/// The file as the GUI writes it: the panel stays opaque to the command line.
fn templates(dir: &Path) -> std::path::PathBuf {
    let file = dir.join("search-templates-v1.json");
    fs::write(
        &file,
        r#"{"format":"bunny-search-templates-v1","templates":[
          {"name":"Vidéos","panel":{"extensions":"mp4"},
           "criteria":{"format":"bunny-criteria-v1","expression":{"extension":{"values":["mp4"]}}}},
          {"name":"Vieux ou gros","panel":{},
           "criteria":{"format":"bunny-criteria-v1","expression":{"any":[
             {"modified":{"min_age_s":31536000}},{"logical_size":{"min":1000}}]}}}]}"#,
    )
    .unwrap();
    file
}

fn lines(stdout: &[u8]) -> Vec<serde_json::Value> {
    std::str::from_utf8(stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn list_reads_the_profile_file_strictly_and_never_rewrites_it() {
    let t = TempDir::new().unwrap();
    let file = templates(t.path());
    let out = binary()
        .args(["templates", "list", "--file"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let records = lines(&out.stdout);
    assert_eq!(records[0]["record"], "header");
    assert_eq!(records[0]["templates"], 2);
    assert_eq!(records[1]["name"], "Vidéos");
    assert_eq!(records[1]["criteria"]["format"], "bunny-criteria-v1");
    assert_eq!(
        records[1]["criteria"]["expression"]["extension"]["values"][0],
        "mp4"
    );
    assert_eq!(records[2]["name"], "Vieux ou gros");

    // A missing file is an empty library, as in the GUI.
    let missing = binary()
        .args(["templates", "list", "--file"])
        .arg(t.path().join("absent.json"))
        .output()
        .unwrap();
    assert!(missing.status.success());
    assert_eq!(lines(&missing.stdout)[0]["templates"], 0);

    // An unknown criterion makes the whole file unreadable; it is kept as is.
    let broken = fs::read_to_string(&file)
        .unwrap()
        .replace("logical_size", "logical_weight");
    fs::write(&file, &broken).unwrap();
    let refused = binary()
        .args(["templates", "list", "--file"])
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("pas modifi"));
    assert_eq!(fs::read_to_string(&file).unwrap(), broken);
}

#[test]
fn analyze_replays_a_template_with_the_other_filters() {
    let t = TempDir::new().unwrap();
    let file = templates(t.path());
    let source = t.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("clip.mp4"), [0; 10]).unwrap();
    fs::write(source.join("CLIP2.MP4"), [0; 20]).unwrap();
    fs::write(source.join("note.txt"), [0; 2000]).unwrap();
    let run = |args: &[&str]| {
        let out = binary()
            .arg("analyze")
            .arg(&source)
            .args(args)
            .arg("--templates-file")
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    // Case aside in the name; extension compared without case by default.
    let videos = run(&["--template", "vidéos"]);
    assert_eq!(videos["search"]["matching_entries"], 2);
    // Its criteria join the fields in one ALL.
    let small = run(&["--template", "Vidéos", "--max-bytes", "15"]);
    assert_eq!(small["search"]["matching_entries"], 1);
    // ANY of an age from the measurement and a size: the big file only.
    let old_or_big = run(&["--template", "Vieux ou gros", "--kind", "file"]);
    assert_eq!(old_or_big["search"]["matching_entries"], 1);

    let unknown = binary()
        .arg("analyze")
        .arg(&source)
        .args(["--template", "Absent", "--templates-file"])
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("Absent"));
}

/// A saved measure replays a template; its ages count from the measurement.
#[cfg(feature = "inventory-report")]
#[test]
fn inventory_replays_a_template_on_a_saved_measure() {
    let t = TempDir::new().unwrap();
    let file = templates(t.path());
    let source = t.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("clip.mp4"), [0; 10]).unwrap();
    fs::write(source.join("note.txt"), [0; 2000]).unwrap();
    let state = t.path().join("state");
    let scratch = t.path().join("scratch");
    fs::create_dir(&scratch).unwrap();
    let measured = binary()
        .args(["cache", "measure"])
        .arg(&source)
        .arg("--directory")
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        measured.status.success(),
        "{}",
        String::from_utf8_lossy(&measured.stderr)
    );
    let store = fs::read_dir(&state)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("inv-"))
        })
        .unwrap()
        .path();
    let statistics = |template: &str, extra: &[&str]| {
        let out = binary()
            .arg("inventory")
            .arg(&store)
            .arg("--root")
            .arg(&source)
            .arg("--temporary-directory")
            .arg(&scratch)
            .args(["--template", template, "--templates-file"])
            .arg(&file)
            .args(extra)
            .output()
            .unwrap();
        // Code 2: the root folder has no logical size, a gap for the size
        // condition, so the statistics are partial.
        assert!(
            matches!(out.status.code(), Some(0 | 2)),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let videos = statistics("Vidéos", &[]);
    assert_eq!(videos["complete"], true);
    assert_eq!(videos["totals"]["files"], "1", "{videos}");
    // Ages: from the measurement nothing is a year old, the big file matches.
    let old_or_big = statistics("Vieux ou gros", &[]);
    assert_eq!(old_or_big["query_matches"], "1", "{old_or_big}");
    assert_eq!(old_or_big["query_gaps"]["unknown_sizes"], "1");
    // An explicit reference two years later makes every file old enough.
    let later = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 2 * 366 * 86_400;
    let aged = statistics("Vieux ou gros", &["--reference-unix", &later.to_string()]);
    // The folder is old enough too: true OR unknown is true.
    assert_eq!(aged["query_matches"], "3", "{aged}");
    assert_eq!(aged["complete"], true);
}

/// Leftovers of a forced stop are listed, then removed only on request.
#[cfg(feature = "inventory-report")]
#[test]
fn cache_residues_lists_then_cleans_on_confirmation() {
    let t = TempDir::new().unwrap();
    let parent = t.path().join("parent");
    fs::create_dir(&parent).unwrap();
    let run = |extra: &[&str]| {
        let out = binary()
            .args(["cache", "residues", "--parent"])
            .arg(&parent)
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        lines(&out.stdout)
    };
    assert_eq!(run(&[]).last().unwrap()["count"], 0);
    let leftover = parent
        .join(".bunny-and-size-work-v2")
        .join("bunny-direct-view-old");
    fs::create_dir(&leftover).unwrap();
    fs::write(leftover.join("data"), [0; 64]).unwrap();
    let listed = run(&[]);
    assert_eq!(listed[0]["record"], "residue");
    assert_eq!(listed[0]["logical_bytes"], "64");
    assert_eq!(listed[1]["count"], 1);
    assert!(leftover.exists());
    let refused = binary()
        .args(["cache", "residues", "--clean", "--parent"])
        .arg(&parent)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(leftover.exists());
    let cleaned = run(&["--clean", "--confirm"]);
    assert_eq!(cleaned.last().unwrap()["removed"], 1);
    assert!(!leftover.exists());
}
