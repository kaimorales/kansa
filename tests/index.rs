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

fn explain(root: &Path, store: &Path, options: &str) -> String {
    let cfg = store.join("inspect.toml");
    fs::write(&cfg,format!("[github]\nowners=['example']\n[storage]\ndata_dir={store:?}\n[reviewer]\nbackend='agy'\nmodel='fixture'\nbin='not-a-model'\n{options}\n")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_verdict"))
        .current_dir(root)
        .arg("--config")
        .arg(cfg)
        .args(["check", "--base", "main", "--explain", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["plan"]["max_calls"], 1);
    result["plan"]["evidence"].as_str().unwrap().to_owned()
}

#[test]
fn contracts_pair_a_return_change_with_the_committed_caller_and_guard() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let store = tempfile::tempdir().unwrap();
    setup(dir);
    git(dir, &["switch", "-c", "branch"]);
    fs::write(
        dir.join("rates.py"),
        "def amount(total):\n    if total < 0:\n        return None\n    return total * 2\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Handle cancellations"]);
    fs::write(
        dir.join("invoices.py"),
        "def invoice(total): return local_uncommitted(total)\n",
    )
    .unwrap();
    let read = || explain(dir, store.path(), "");
    let plan = read();
    let (_, links) = plan.split_once("Cross-file contracts").unwrap();
    assert!(links.contains("amount (definition edited)"), "{links}");
    assert!(
        links.contains("rates.py:1 | def amount(total):\n    2 |     if total < 0:\n    3 |         return None\n    4 |     return total * 2"),
        "{links}"
    );
    assert!(
        links.contains("invoices.py:1 | def invoice(total):\n    2 |     return amount(total)"),
        "{links}"
    );
    assert!(!links.contains("uncommitted"));
    assert_eq!(read().split_once("Cross-file contracts").unwrap().1, links);
    for opt in ["syntax_index=false", "history_context=false"] {
        assert!(!explain(dir, store.path(), opt).contains("Cross-file contracts"));
    }
    fs::write(
        dir.join("invoices.py"),
        "def invoice(total): return amount(total) or 0\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Handle empty charges"]);
    assert!(!read().contains("amount (definition edited)"));
}

#[test]
fn contracts_find_a_multiline_argument_and_exclude_ambiguous_names() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let store = tempfile::tempdir().unwrap();
    git(dir, &["init", "-b", "main"]);
    fs::write(
        dir.join("report.py"),
        "def report(rows):\n    return subtotal(\n        rows,\n    )\n",
    )
    .unwrap();
    fs::write(
        dir.join("rates.py"),
        "def subtotal(rows):\n    return sum(rows) + len(rows)\n",
    )
    .unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Report"]);
    git(dir, &["switch", "-c", "branch"]);
    fs::write(
        dir.join("report.py"),
        "def report(rows):\n    return subtotal(\n        iter(rows),\n    )\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Stream rows"]);
    let read = || explain(dir, store.path(), "");
    let plan = read();
    let (_, links) = plan.split_once("Cross-file contracts").unwrap();
    assert!(links.contains("subtotal (call edited)"), "{links}");
    assert!(
        links
            .contains("rates.py:1 | def subtotal(rows):\n    2 |     return sum(rows) + len(rows)"),
        "{links}"
    );
    assert!(
        links.contains("report.py:1 | def report(rows):\n    2 |     return subtotal(\n    3 |         iter(rows),\n    4 |     )"),
        "{links}"
    );
    fs::write(
        dir.join("other.py"),
        "def subtotal(rows): return sum(rows)\n",
    )
    .unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Duplicate name"]);
    assert!(!read().contains("Cross-file contracts"));
}

#[test]
fn a_receiver_method_is_not_paired_with_a_namesake_in_another_package() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let store = tempfile::tempdir().unwrap();
    git(dir, &["init", "-b", "main"]);
    fs::create_dir(dir.join("warehouse")).unwrap();
    fs::write(dir.join("warehouse/shelf.go"), "package warehouse\ntype Shelf struct{}\nfunc (s *Shelf) Lock(location string) error { return nil }\n").unwrap();
    fs::write(dir.join("counter.go"), "package orders\nimport \"sync\"\nvar mu sync.Mutex\nvar orders int\nfunc Count() int { return orders }\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Count orders"]);
    git(dir, &["switch", "-c", "feature"]);
    fs::write(dir.join("counter.go"), "package orders\nimport \"sync\"\nvar mu sync.Mutex\nvar orders int\nfunc Count() int {\n    mu.Lock()\n    defer mu.Unlock()\n    return orders\n}\n").unwrap();
    git(dir, &["commit", "-am", "Read count under mutex"]);
    let plan = explain(dir, store.path(), "");
    assert!(!plan.contains("Cross-file contracts"), "{plan}");
}

#[test]
fn excerpt_budget_preserves_complete_pairs_and_unicode_boundaries() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let store = tempfile::tempdir().unwrap();
    git(dir, &["init", "-b", "main"]);
    let producers = |token: &str| {
        (0..10)
            .map(|n| format!("def label{n}():\n    return '{token}'\n"))
            .collect::<String>()
    };
    let usage = (0..10)
        .map(|n| format!("def report{n}():\n    return label{n}()\n"))
        .collect::<String>();
    fs::write(
        dir.join("localized_descriptions_for_print_and_digital_catalogue_labels.py"),
        producers("previous"),
    )
    .unwrap();
    fs::write(dir.join("report.py"), usage).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Start"]);
    git(dir, &["switch", "-c", "feature"]);
    for (token, expected) in [("current".to_owned(), 3), ("🟢".repeat(250), 2)] {
        fs::write(
            dir.join("localized_descriptions_for_print_and_digital_catalogue_labels.py"),
            producers(&token),
        )
        .unwrap();
        git(dir, &["commit", "-am", "Update labels"]);
        let plan = explain(dir, store.path(), "");
        let (_, pairs) = plan
            .split_once("A changed contract alone is not a bug.")
            .unwrap();
        assert!(pairs.len() <= 1800);
        assert_eq!(pairs.matches("definition edited").count(), expected);
        assert_eq!(pairs.matches("report.py:").count(), expected);
        assert_eq!(pairs.matches("labels.py:").count(), expected);
        assert_eq!(pairs.contains('…'), token.len() > 120);
    }
}

#[test]
fn compact_contracts_expand_the_smallest_enclosing_caller_and_keep_other_pairs() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let store = tempfile::tempdir().unwrap();
    git(dir, &["init", "-b", "main"]);
    let provider = |value: u32| {
        format!(
        "def convert(x):\n    # {}\n    return x * {value}\n\ndef discount(x):\n    if x <= 0:\n        return 0\n    return x / {value}\n",
        "long ".repeat(410)
    )
    };
    fs::write(dir.join("costs.py"), provider(2)).unwrap();
    fs::write(dir.join("receipts.py"),"def outer():\n    def format_line(x):\n        if x is None:\n            return None\n        value = convert(x)\n\n        return round(value)\n    return format_line\n\ndef subtotal(x):\n    return discount(x)\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Seed"]);
    git(dir, &["switch", "-c", "update"]);
    fs::write(dir.join("costs.py"), provider(3)).unwrap();
    git(dir, &["commit", "-am", "Change rates"]);
    let plan = explain(dir, store.path(), "");
    let (_, pairs) = plan
        .split_once("A changed contract alone is not a bug.")
        .unwrap();
    assert!(pairs.len() <= 1800);
    assert_eq!(pairs.matches("definition edited").count(), 2);
    for expected in [
        "def convert(x):",
        "return x * 3",
        "def format_line(x):",
        "if x is None:",
        "return round(value)",
        "if x <= 0:",
        "return x / 3",
        "def subtotal(x):",
    ] {
        assert!(pairs.contains(expected), "{expected}: {pairs}");
    }
    for excluded in ["long long", "def outer():", "return format_line"] {
        assert!(!pairs.contains(excluded), "{pairs}");
    }
}
