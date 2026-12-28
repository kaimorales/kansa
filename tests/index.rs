use std::{fs, path::Path, process::Command};

fn git(root: &Path, args: &[&str]) {
    let o = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=Sample",
            "-c",
            "user.email=sample@example.com",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}
fn setup(root: &Path) {
    git(root, &["init", "-b", "main"]);
    fs::write(
        root.join("rates.py"),
        "def amount(total):\n    return total * 2\n",
    )
    .unwrap();
    fs::write(
        root.join("invoices.py"),
        "def invoice(total):\n    return amount(total)\n",
    )
    .unwrap();
    fs::write(
        root.join("print.py"),
        "def receipt(total):\n    return invoice(total)\n",
    )
    .unwrap();
    fs::write(
        root.join("strings.py"),
        "example = 'amount(total)'\n# amount(total)\n",
    )
    .unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "Initial app"]);
}
fn context(root: &Path, store: &Path) -> String {
    let cfg = store.join("config.toml");
    fs::write(&cfg,format!("[github]\nowners=['example']\n[storage]\ndata_dir={store:?}\n[reviewer]\nbackend='agy'\nmodel='fixture'\n")).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_verdict"))
        .current_dir(root)
        .arg("--config")
        .arg(cfg)
        .args(["context", "rates.py"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn warm_index_uses_committed_tree_and_drops_removed_callers() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let cache = tempfile::tempdir().unwrap();
    setup(root);
    let cold = context(root, cache.path());
    assert!(cold.contains("4 parsed, 0 reused"), "{cold}");
    let graph = cold
        .split("Tree-sitter symbol leads")
        .nth(1)
        .unwrap()
        .split("Earlier changes")
        .next()
        .unwrap();
    assert!(graph.contains("invoices.py:2  invoice → amount"), "{graph}");
    assert!(
        graph.contains("print.py:2  receipt → invoice → amount"),
        "{graph}"
    );
    assert!(!graph.contains("strings.py"));
    fs::write(
        root.join("invoices.py"),
        "def invoice(total): return total\n",
    )
    .unwrap();
    let warm = context(root, cache.path());
    assert!(
        warm.contains("0 parsed, 4 reused") && warm.contains("receipt → invoice → amount"),
        "{warm}"
    );
    git(root, &["commit", "-am", "Stop doubling invoices"]);
    let current = context(root, cache.path());
    assert!(current.contains("1 parsed, 3 reused"), "{current}");
    assert!(!current.contains("invoice → amount"));
    git(root, &["rm", "invoices.py"]);
    git(root, &["commit", "-m", "Retire invoices"]);
    let deleted = context(root, cache.path());
    assert!(deleted.contains("0 parsed, 3 reused"), "{deleted}");
    assert!(!deleted.contains("invoice → amount"));
}

#[cfg(unix)]
#[test]
fn scoped_feedback_and_specialist_proposals_require_verification() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let cache = tempfile::tempdir().unwrap();
    let store = cache.path();
    setup(root);
    git(root, &["switch", "-c", "feature"]);
    fs::write(
        root.join("rates.py"),
        "def amount(total):\n    return int(total)\n",
    )
    .unwrap();
    git(root, &["commit", "-am", "Change conversion"]);
    let fake = store.join("model.sh");
    fs::write(&fake,r#"set -eu
echo "${1##*/}" >> "$FIX/calls"
case "${1##*/}" in
prompt.md)
 grep -q 'invoice → amount' "$1"
 if [ -f "$FIX/expect" ]; then grep -q 'integer fixtures' "$1"; else ! grep -q 'integer fixtures' "$1" || exit 68; fi
 ;;
specialist-*.md)
 grep -q 'Specialist investigation: boundaries' "$1"
 test ! -e "$FIX/fail-specialist"
 echo '{"summary":"candidate","verdict":"comment","findings":[{"title":"Dropped fraction","body":"invoice changes","severity":"high","line":2,"path":"rates.py","confidence":0.95}]}'
 exit 0;;
judge.md)
 grep -q 'Verification pass' "$1"
 grep -q 'Dropped fraction' .verdict/candidates.json
 grep -q "Dropped fraction" "$1"
 test ! -e "$FIX/fail-judge"
 ;;
*) exit 69;;
esac
echo '{"summary":"verified clean","verdict":"approve","findings":[]}'
"#).unwrap();
    let cfg = store.join("config.toml");
    fs::write(&cfg,format!("[github]\nowners=['example']\n[storage]\ndata_dir={store:?}\n[reviewer]\nbackend='custom'\nmodel='fixture'\nspecialists=1\ncustom_command=['sh',{fake:?},'{{prompt_file}}']\n")).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_verdict"))
            .current_dir(root)
            .env("FIX", store)
            .arg("--config")
            .arg(&cfg)
            .args(args)
            .output()
            .unwrap()
    };
    let note = run(&[
        "feedback",
        "add",
        "example/rates",
        "convention",
        "Keep integer fixtures",
        "--path",
        "rates.py",
        "--evidence",
        "test_rounding",
    ]);
    assert!(note.status.success(), "{:?}", note.stderr);
    let args = ["check", "--repo", "example/rates", "--json"];
    fs::write(store.join("expect"), "").unwrap();
    let preview = run(&["check", "--repo", "example/rates", "--explain", "--json"]);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(plan["plan"]["parallel_calls"], 2);
    assert_eq!(plan["plan"]["max_calls"], 3);
    assert!(plan["plan"]["evidence"]
        .as_str()
        .unwrap()
        .contains("integer fixtures"));
    assert!(!store.join("calls").exists());
    let out = run(&args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["items"], serde_json::json!([]));
    let calls = fs::read_to_string(store.join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 3);
    assert!(calls.ends_with("judge.md\n"));
    fs::remove_file(store.join("expect")).unwrap();
    assert!(run(&["check", "--repo", "example/other", "--json"])
        .status
        .success());
    for fault in ["fail-judge", "fail-specialist"] {
        fs::write(store.join(fault), "").unwrap();
        let failed = run(&["check", "--json"]);
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        fs::remove_file(store.join(fault)).unwrap();
    }
    assert!(!root.join(".verdict").exists());
}
