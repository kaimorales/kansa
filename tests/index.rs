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
    let o = Command::new(env!("CARGO_BIN_EXE_kansa"))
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
 grep -q 'Dropped fraction' .kansa/candidates.json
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
        Command::new(env!("CARGO_BIN_EXE_kansa"))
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
        let log = String::from_utf8_lossy(&failed.stderr);
        assert!(!log.contains("primary reviewer failed"), "{log}");
        assert!(
            log.contains(if fault == "fail-specialist" {
                "Specialist review failed (boundaries)"
            } else {
                "Verifying review evidence"
            }),
            "{log}"
        );
        fs::remove_file(store.join(fault)).unwrap();
    }
    assert!(!root.join(".kansa").exists());
}

fn explain(root: &Path, store: &Path, options: &str) -> String {
    explain_plan(root, store, options)["evidence"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn explain_plan(root: &Path, store: &Path, options: &str) -> serde_json::Value {
    let cfg = store.join("inspect.toml");
    fs::write(&cfg,format!("[github]\nowners=['example']\n[storage]\ndata_dir={store:?}\n[reviewer]\nbackend='agy'\nmodel='fixture'\nbin='not-a-model'\n{options}\n")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kansa"))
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
    result["plan"].clone()
}

#[test]
fn sibling_parity_tracks_public_bindings_when_exports_move_or_disappear() {
    let local = "function connect() {}\nfunction query() {}\n";
    let listed = format!("{local}export {{ connect, query }};\n");
    let direct = local.replace("function", "export function");
    let aliased = "function dial() {}\nfunction execute() {}\n";
    let reordered = format!("{aliased}export {{ execute as query, dial as connect }};\n");
    for (filename, local, clause, unchanged, sibling) in [
        ("client.js", local, "connect, query", &direct, &listed),
        (
            "client.ts",
            aliased,
            "dial as connect, execute as query",
            &reordered,
            &direct,
        ),
    ] {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        let store = tempfile::tempdir().unwrap();
        git(root, &["init", "-b", "main"]);
        fs::create_dir(root.join("native")).unwrap();
        let client = root.join(filename);
        fs::write(&client, format!("{local}export {{ {clause} }};\n")).unwrap();
        fs::write(root.join("native").join(filename), sibling).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "Export both clients"]);
        git(root, &["switch", "-c", "topic"]);
        for (source, expected) in [(unchanged.as_str(), false), (local, true)] {
            fs::write(&client, source).unwrap();
            git(root, &["commit", "-am", "Update exports"]);
            let plan = explain_plan(root, store.path(), "compare_base=false");
            let checks = plan["checks"].as_array().unwrap();
            assert_eq!(
                checks.iter().any(|c| c["name"] == "parity"),
                expected,
                "{clause}: {checks:?}"
            );
        }
    }
}

#[test]
fn deleting_a_runtime_file_checks_the_untouched_sibling_at_head() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let store = tempfile::tempdir().unwrap();
    git(root, &["init", "-b", "main"]);
    fs::create_dir(root.join("native")).unwrap();
    let client = "function connect() {}\nfunction query() {}\n";
    fs::write(root.join("client.js"), format!("// client\n{client}")).unwrap();
    fs::write(root.join("native/client.js"), client).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "Add both clients"]);
    git(root, &["switch", "-c", "topic"]);
    // A rename with a removed comment loads the old path, but keeps both methods.
    git(root, &["mv", "client.js", "moved.js"]);
    fs::write(root.join("moved.js"), client).unwrap();
    git(root, &["commit", "-am", "Move the client"]);
    let moved = explain(root, store.path(), "compare_base=false");
    assert!(!moved.contains("parallel definitions"), "{moved}");

    git(root, &["rm", "moved.js"]);
    git(root, &["commit", "-m", "Remove the client"]);
    for options in ["compare_base=false", "compare_base=true"] {
        let plan = explain_plan(root, store.path(), options);
        let evidence = plan["evidence"].as_str().unwrap();
        assert!(
            evidence.contains("HEAD native/client.js:1  parallel definitions (connect, query) also edited in client.js"),
            "{evidence}"
        );
        let checks = plan["checks"].as_array().unwrap();
        assert!(checks.iter().any(|c| c["name"] == "parity"), "{checks:?}");
    }
}

#[test]
fn hunks_inside_committed_literals_keep_only_executable_operations() {
    for (name, statement) in [
        ("db.go", "retry(parse(q))"),
        ("db.ts", "return retry(parse(q))"),
    ] {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let store = tempfile::tempdir().unwrap();
        git(root, &["init", "-b", "main"]);
        let path = root.join(name);
        let text = "const q = `SELECT\n one\n two\n three\n four\n LIMIT 1`\n";
        fs::write(&path, text).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "Query"]);
        git(root, &["switch", "-c", "topic"]);
        fs::write(&path, format!("{text}{statement}\n")).unwrap();
        git(root, &["commit", "-am", "Execute query"]);
        fs::write(&path, "uncommitted local changes\n").unwrap();
        let plan = explain_plan(root, store.path(), "syntax_index=false");
        let checks = plan["checks"].as_array().unwrap();
        for expected in ["recovery", "boundaries"] {
            assert!(
                checks.iter().any(|c| c["name"] == expected),
                "{name} {checks:?}"
            );
        }
    }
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

#[test]
fn an_unrelated_edit_in_the_opposite_file_keeps_the_contract_visible() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let store = tempfile::tempdir().unwrap();
    setup(dir);
    git(dir, &["switch", "-c", "branch"]);
    let read = || explain(dir, store.path(), "");
    for (rates, invoices, expected) in [
        (
            "def amount(total):\n    return total * 3\n",
            "def invoice(total):\n    return amount(total)\n\ndef label(): return 'due'\n",
            "amount (definition edited)",
        ),
        (
            "def amount(total):\n    return total * 2\n\ndef tax(): return 4\n",
            "def invoice(total):\n    return amount(total + 1)\n",
            "amount (call edited)",
        ),
    ] {
        fs::write(dir.join("rates.py"), rates).unwrap();
        fs::write(dir.join("invoices.py"), invoices).unwrap();
        git(dir, &["commit", "-am", "Update calculation and helper"]);
        let plan = read();
        let (_, links) = plan.split_once("Cross-file contracts").unwrap();
        assert!(links.contains(expected), "{links}");
        assert!(
            !links.contains("def label") && !links.contains("def tax"),
            "{links}"
        );
    }
}

#[test]
fn spare_slots_go_to_distinct_consumers_without_repeating_the_definition() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let store = tempfile::tempdir().unwrap();
    setup(dir);
    for name in ["archive", "receipt", "shipping", "test_archive"] {
        fs::write(
            dir.join(format!("{name}.py")),
            format!(
                "def {name}(price):\n    value = amount(price)\n    return value or amount(0)\n"
            ),
        )
        .unwrap();
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Add users of the shared rate"]);
    git(dir, &["switch", "-c", "branch"]);
    fs::write(
        dir.join("rates.py"),
        "def amount(total):\n    return total * 3\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Change rate"]);
    let plan = explain(dir, store.path(), "");
    let (_, links) = plan
        .split_once("A changed contract alone is not a bug.")
        .unwrap();
    assert_eq!(
        links.matches("amount (additional caller)").count(),
        2,
        "{links}"
    );
    for name in ["rates", "archive", "invoices", "receipt"] {
        assert_eq!(links.matches(&format!("{name}.py:")).count(), 1, "{links}");
    }
    assert!(!links.contains("test_archive") && !links.contains("shipping"));
    assert!(links.len() <= 1800);
    assert!(explain(dir, store.path(), "").ends_with(links));
}

#[test]
fn busy_changed_files_cannot_exhaust_the_search_before_untouched_callers() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let store = tempfile::tempdir().unwrap();
    git(dir, &["init", "-b", "main"]);
    let rates = |factor| {
        (0..70)
            .map(|i| format!("def rate{i}(x): return x * {factor}\n"))
            .collect::<String>()
            + &format!("def amount(total): return total * {factor}\n")
    };
    fs::write(dir.join("rates.py"), rates(2)).unwrap();
    let calls = (0..70)
        .map(|i| format!("x{i} = rate{i}(5)\n"))
        .collect::<String>();
    fs::write(dir.join("batch.py"), &calls).unwrap();
    fs::write(
        dir.join("invoices.py"),
        "def invoice(total): return amount(total)\n",
    )
    .unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Initial rates"]);
    git(dir, &["switch", "-c", "branch"]);
    fs::write(dir.join("rates.py"), rates(3)).unwrap();
    fs::write(dir.join("batch.py"), calls + "label = 'estimate'\n").unwrap();
    git(dir, &["commit", "-am", "Update rates and label"]);
    let plan = explain(dir, store.path(), "");
    let (_, links) = plan.split_once("Cross-file contracts").unwrap();
    assert!(links.contains("amount (definition edited)"), "{links}");
    assert!(links.contains("invoices.py:1"), "{links}");
}

#[test]
fn a_link_between_two_modified_files_cannot_shorten_the_first_pair() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let store = tempfile::tempdir().unwrap();
    setup(dir);
    let rates = |n| {
        format!(
        "def amount(total):\n    # {}\n    return total * {n}\n\ndef adjust(total): return total + {n}\n",
        "a".repeat(1590)
    )
    };
    fs::write(dir.join("rates.py"), rates(2)).unwrap();
    fs::write(dir.join("other.py"), "def extra(x): return adjust(x)\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Add adjustment"]);
    git(dir, &["switch", "-c", "branch"]);
    fs::write(dir.join("rates.py"), rates(3)).unwrap();
    fs::write(
        dir.join("other.py"),
        "def extra(x): return adjust(x)\nlabel = 3\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Update pricing and label"]);
    let plan = explain(dir, store.path(), "");
    let (_, links) = plan
        .split_once("A changed contract alone is not a bug.")
        .unwrap();
    assert!(links.len() <= 1800);
    assert!(links.contains(&"a".repeat(1590)));
    assert!(links.contains("invoices.py:1"));
    assert!(!links.contains("adjust (definition edited)"));
}

#[test]
fn earlier_source_uses_the_fork_point_even_after_main_moves() {
    let repo = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let dir = repo.path();
    setup(dir);
    git(dir, &["branch", "feature"]);
    fs::write(
        dir.join("rates.py"),
        "def amount(total):\n    return total * 77\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Later main behavior"]);
    git(dir, &["switch", "feature"]);
    fs::write(
        dir.join("rates.py"),
        "def amount(total):\n    if total < 0: return 0\n    return total * 2\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Add a guard"]);
    fs::write(dir.join("rates.py"), "never read the uncommitted file").unwrap();
    let read = |opts| explain(dir, store.path(), opts);
    for opt in [
        "",
        "compare_base=true\nhistory_context=false",
        "compare_base=true\nsyntax_index=false",
    ] {
        assert!(!read(opt).contains("Earlier source at merge base"));
    }
    let evidence = read("compare_base=true");
    let old = evidence
        .split_once("Earlier source at merge base ")
        .unwrap()
        .1;
    assert!(
        old.contains("rates.py:1 | def amount(total):\n    2 |     return total * 2"),
        "{old}"
    );
    assert!(!old.contains("total * 77") && !old.contains("uncommitted"));
    assert_eq!(evidence, read("compare_base=true"));
}

#[test]
fn earlier_source_keeps_old_paths_and_skips_brand_new_files() {
    let repo = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let dir = repo.path();
    setup(dir);
    let original = "def convert(n):\n    # retain these lines for rename detection\n    scale = 10\n    return n * scale\n";
    fs::write(dir.join("old prices.py"), original).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Old prices"]);
    git(dir, &["switch", "-c", "move"]);
    git(dir, &["mv", "old prices.py", "prices.py"]);
    fs::write(
        dir.join("prices.py"),
        original.replace("scale = 10", "scale = 12"),
    )
    .unwrap();
    fs::write(dir.join("new.py"), "def new_only(): return 15\n").unwrap();
    git(dir, &["rm", "rates.py"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Move and adjust"]);
    let evidence = explain(dir, store.path(), "compare_base=true");
    let old = evidence
        .split_once("Earlier source at merge base ")
        .unwrap()
        .1
        .split("Cross-file contracts")
        .next()
        .unwrap();
    assert!(
        old.contains("old prices.py:1 | def convert(n):") && old.contains("scale = 10"),
        "{old}"
    );
    assert!(old.contains("rates.py:1 | def amount(total):"));
    assert!(!old.contains("new.py"));
}

#[test]
fn earlier_source_limits_large_functions_and_skips_tests() {
    let repo = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let dir = repo.path();
    git(dir, &["init", "-b", "main"]);
    let source = format!(
        "def amount(n):\n{}    return n * 2\n",
        "    n += 1\n".repeat(300)
    );
    for file in ["a.py", "b.py", "c.py", "d.py", "0.test.js"] {
        fs::write(
            dir.join(file),
            if file.ends_with("js") {
                "function fixture(){return 2;}"
            } else {
                &source
            },
        )
        .unwrap();
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Initial"]);
    git(dir, &["switch", "-c", "adjust"]);
    for file in ["a.py", "b.py", "c.py", "d.py"] {
        fs::write(dir.join(file), source.replace("n * 2", "n * 4")).unwrap();
    }
    fs::write(dir.join("0.test.js"), "function fixture(){return 4;}").unwrap();
    git(dir, &["commit", "-am", "Adjust"]);
    let evidence = explain(dir, store.path(), "compare_base=true");
    let old = evidence
        .split_once("Earlier source at merge base ")
        .unwrap()
        .1
        .split_once('\n')
        .unwrap()
        .1
        .split("Cross-file contracts")
        .next()
        .unwrap();
    assert_eq!(old.matches("302 |     return n * 2").count(), 3, "{old}");
    assert!(!old.contains("0.test.js") && !old.contains("d.py") && old.len() <= 1800);
}

#[test]
fn branch_removing_an_old_guard_recovers_its_origin_at_the_merge_base() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let store = tempfile::tempdir().unwrap();
    setup(dir);
    let guard = "    if total is None: return 0";
    let guarded = format!("def amount(total):\n{guard}\n    return total * 2\n");
    fs::write(dir.join("rates.py"), &guarded).unwrap();
    git(
        dir,
        &[
            "commit",
            "-am",
            "Prevent pending invoices failing before settlement",
        ],
    );
    // Age the fix beyond both the eight displayed commits and the 32 scanned.
    for n in 0..33 {
        fs::write(dir.join("rates.py"), format!("{guarded}# revision {n}\n")).unwrap();
        git(
            dir,
            &["commit", "-am", "Refresh unrelated accounting notes"],
        );
    }
    git(dir, &["switch", "-c", "branch"]);
    git(dir, &["mv", "rates.py", "prices.py"]);
    fs::write(
        dir.join("prices.py"),
        "def amount(total):\n    return total * 2\n# revision 32\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Simplify invoice calculations"]);
    // The current base tip no longer has the old line at this location.
    git(dir, &["switch", "main"]);
    fs::write(dir.join("rates.py"), format!("# moved on main\n{guarded}")).unwrap();
    git(dir, &["commit", "-am", "Move rates on main"]);
    git(dir, &["switch", "branch"]);
    let plan = explain(dir, store.path(), "syntax_index=false");
    let origin = "Prevent pending invoices failing before settlement";
    assert!(plan.contains(origin), "{plan}");
    assert!(
        plan.contains("rates.py:2 | if total is None: return 0"),
        "{plan}"
    );
    assert!(!explain(dir, store.path(), "history_context=false").contains(origin));
}

#[test]
fn ownership_hint_requires_unchanged_precedent_and_uses_committed_head() {
    let repo = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let dir = repo.path();
    git(dir, &["init", "-b", "main"]);
    let previous = ["a", "b", "c"]
        .map(|name| format!("final {name} = Channel();\nregister({name}.close);\n"))
        .join("");
    let file = dir.join("example_test.dart");
    fs::write(&file, &previous).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Keep channels until cleanup"]);
    git(dir, &["switch", "-c", "branch"]);
    let changed = format!("{previous}readAll(\n  Channel(),\n);\n");
    fs::write(&file, &changed).unwrap();
    git(dir, &["commit", "-am", "Read a temporary channel"]);
    fs::write(&file, "working tree only").unwrap();
    let read = |opts| explain(dir, store.path(), opts);
    let plan = read("");
    assert!(
        plan.contains("Ownership check at HEAD example_test.dart:8"),
        "{plan}"
    );
    assert!(plan.contains("L1 / L2, L3 / L4"));
    assert!(!read("history_context=false").contains("Ownership check"));
    fs::write(&file, changed.replace("b.close", "b.start")).unwrap();
    git(dir, &["commit", "-am", "Change another caller"]);
    assert!(!read("").contains("Ownership check"));
    fs::write(
        &file,
        format!("{changed}{}", "// unrelated\n".repeat(11000)),
    )
    .unwrap();
    git(dir, &["commit", "-am", "Grow beyond the context budget"]);
    assert!(!read("").contains("Ownership check"));
}

#[test]
fn a_shared_receiver_links_the_edited_read_to_a_unique_method_in_the_caller() {
    let project = tempfile::tempdir().unwrap();
    let dir = project.path();
    let store = tempfile::tempdir().unwrap();
    git(dir, &["init", "-b", "main"]);
    fs::write(
        dir.join("view.py"),
        "def panel(board):\n    return lambda: board.cards[0]\n",
    )
    .unwrap();
    // erase only writes the field. A read on the right-hand side would
    // hide missing assignment-target evidence when linking the method.
    fs::write(dir.join("screen.py"), "from view import panel\ndef screen(board, other):\n    read = panel(board)\n    other.advance()\n    board.erase()\n    return read()\n").unwrap();
    fs::write(dir.join("board.py"), "class Board:\n    def erase(self):\n        self.cards = []\n    def advance(self):\n        self.cards = self.cards[1:]\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Show the first card"]);
    git(dir, &["switch", "-c", "branch"]);
    fs::write(
        dir.join("view.py"),
        "def panel(board):\n    return board.cards.__getitem__\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Bind the lookup"]);
    fs::write(dir.join("board.py"), "uncommitted replacement\n").unwrap();
    let read = || explain(dir, store.path(), "");
    let cold = read();
    let links = cold.split_once("Cross-file contracts").unwrap().1;
    assert!(
        links.contains("board.py:2 |     def erase(self):"),
        "{links}"
    );
    assert!(links.contains("self.cards = []"));
    assert!(!links.contains("def advance") && !links.contains("uncommitted"));
    assert!(links.len() < 1800);
    assert!(read().ends_with(links));
    assert!(!explain(dir, store.path(), "syntax_index=false").contains("Possible related method"));
    fs::write(
        dir.join("second.py"),
        "class Folder:\n    def erase(self):\n        self.cards.sort()\n",
    )
    .unwrap();
    git(dir, &["add", "second.py"]);
    git(dir, &["commit", "-m", "A second method with the same name"]);
    let ambiguous = read();
    assert!(ambiguous.contains("panel (definition edited)"));
    assert!(!ambiguous.contains("Possible related method"));
}

#[test]
fn related_method_needs_real_matching_field_access_and_must_fit_whole() {
    let project = tempfile::tempdir().unwrap();
    let dir = project.path();
    let store = tempfile::tempdir().unwrap();
    git(dir, &["init", "-b", "main"]);
    fs::write(
        dir.join("badge.ts"),
        "export function badge(cart: Cart) { return cart.total; }\n",
    )
    .unwrap();
    fs::write(dir.join("view.ts"), "function view(cart: Cart) {\n  const first = badge(cart);\n  cart.refresh();\n  return first;\n}\n").unwrap();
    fs::write(
        dir.join("cart.ts"),
        "class Cart { refresh() { this.total = 1; } }\n",
    )
    .unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "Display a total"]);
    git(dir, &["switch", "-c", "branch"]);
    fs::write(
        dir.join("badge.ts"),
        "export function badge(cart: Cart) { return () => cart.total; }\n",
    )
    .unwrap();
    git(dir, &["commit", "-am", "Read the total later"]);
    let read = || explain(dir, store.path(), "");
    let initial = read();
    assert!(initial.contains("Possible related method"), "{initial}");
    fs::write(
        dir.join("cart.ts"),
        "class Cart { refresh() { ({ total: this.total } = readTotals()); } }\n",
    )
    .unwrap();
    git(
        dir,
        &["commit", "-am", "Assign total through destructuring"],
    );
    let destructured = read();
    assert!(
        destructured.contains("Possible related method"),
        "{destructured}"
    );
    assert!(destructured.contains("({ total: this.total } = readTotals());"));
    for body in [
        "this.total = (x => x);".to_owned(),
        "this.subtotal = 0; // this.total".to_owned(),
        format!("this.total = 1; // {}", "x".repeat(1900)),
    ] {
        fs::write(
            dir.join("cart.ts"),
            format!("class Cart {{\n  refresh() {{\n    {body}\n  }}\n}}\n"),
        )
        .unwrap();
        git(dir, &["commit", "-am", "Update refresh"]);
        let plan = read();
        assert!(plan.contains("badge (definition edited)"));
        assert!(!plan.contains("Possible related method"));
    }
}

#[test]
fn caller_search_reaches_code_past_large_changelogs_and_literal_matches() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let cache = tempfile::tempdir().unwrap();
    setup(root);
    fs::write(
        root.join("CHANGELOG.md"),
        "Updated amount(total)\n".repeat(9000),
    )
    .unwrap();
    fs::write(root.join("comments.py"), "# amount(value)\n").unwrap();
    fs::write(
        root.join("alternate.py"),
        "def amount(value):\n    return value\n",
    )
    .unwrap();
    fs::write(
        root.join("test_rates.py"),
        "def test_receipt():\n    assert amount(3) == 6\n",
    )
    .unwrap();
    git(root, &["add", "."]);
    git(
        root,
        &["commit", "-m", "Add release notes and test coverage"],
    );
    let review = context(root, cache.path());
    let refs = review
        .split_once("Possible callers and tests at the reviewed commit\n")
        .unwrap()
        .1;
    assert!(
        refs.contains("invoices.py:2:") && refs.contains("test_rates.py:2:"),
        "{refs}"
    );
    for unrelated in ["CHANGELOG.md", "comments.py", "strings.py", "alternate.py"] {
        assert!(!refs.contains(unrelated), "{refs}");
    }
}

#[test]
fn nested_rust_comments_do_not_report_references() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let cache = tempfile::tempdir().unwrap();
    git(root, &["init", "-b", "main"]);
    fs::write(root.join("lib.rs"), "fn helper() {}\n").unwrap();
    fs::write(
        root.join("client.rs"),
        "/* outer /* inner */ helper(); */\n/* outer\n/* inner */ helper();\n/* inner */ helper();\n*/\nfn run() { helper(); }\n",
    )
    .unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "Initial helpers"]);
    git(root, &["switch", "-c", "topic"]);
    fs::write(root.join("lib.rs"), "fn helper() { run(); }\n").unwrap();
    git(root, &["commit", "-am", "Adjust helper"]);
    let evidence = explain(root, cache.path(), "syntax_index=false");
    let refs = evidence
        .split_once("Possible callers and tests at the reviewed commit\n")
        .unwrap()
        .1;
    assert_eq!(refs.trim(), "client.rs:6:fn run() { helper(); }");
}

#[test]
fn references_cross_js_extensions_and_keep_the_committed_call_over_imports() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = tempfile::tempdir().unwrap();
    git(root, &["init", "-b", "main"]);
    for path in ["src", "src/vendor", "node_modules"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    fs::write(
        root.join("src/cart.ts"),
        "export function calculateCart() { return 1; }\n",
    )
    .unwrap();
    let calls = "import { calculateCart } from './cart';\nconst one = calculateCart();\nconst two = calculateCart();\n";
    for i in 0..34 {
        fs::write(
            root.join(format!("src/a{i:02}_import.ts")),
            "// header\nimport { calculateCart } from './cart';\n",
        )
        .unwrap();
    }
    for path in [
        "src/z_checkout view.jsx",
        "src/vendor/vendor.js",
        "node_modules/bundle.js",
        "output.min.js",
        "other.py",
    ] {
        fs::write(root.join(path), calls).unwrap();
    }
    git(root, &["add", "-f", "."]);
    git(root, &["commit", "-m", "Add checkout"]);
    git(root, &["switch", "-c", "topic"]);
    fs::write(
        root.join("src/cart.ts"),
        "export function calculateCart() { return 2; }\n",
    )
    .unwrap();
    git(root, &["commit", "-am", "Adjust cart"]);
    fs::write(root.join("src/z_checkout view.jsx"), "const one = 0;\n").unwrap();
    let evidence = explain(root, cache.path(), "syntax_index=false");
    let refs = evidence
        .split_once("Possible callers and tests at the reviewed commit\n")
        .unwrap()
        .1;
    let lines: Vec<_> = refs.trim().lines().collect();
    assert_eq!(
        &lines[..2],
        [
            "src/z_checkout view.jsx:2:const one = calculateCart();",
            "src/z_checkout view.jsx:3:const two = calculateCart();",
        ]
    );
}

#[test]
fn trailing_block_and_line_comments_keep_a_bare_command_visible() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let store = tempfile::tempdir().unwrap();
    git(root, &["init", "-b", "main"]);
    let guide = root.join("guide.md");
    fs::write(&guide, "book list\n").unwrap();
    fs::write(
        root.join("client.ts"),
        "book('list') /* legacy */ // TODO\n",
    )
    .unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "Document the default"]);
    git(root, &["switch", "-c", "topic"]);
    fs::write(guide, "book list --long\n").unwrap();
    git(root, &["commit", "-am", "Document the long option"]);
    let evidence = explain(root, store.path(), "");
    assert!(evidence.contains("client.ts:1:book('list')"), "{evidence}");
}

#[test]
fn a_new_command_option_surfaces_committed_consumers_across_languages() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let store = tempfile::tempdir().unwrap();
    setup(root);
    let guide = root.join("guide.md");
    fs::write(&guide, "Use `parcel pack` for the delivery kit.\n").unwrap();
    for (path, text) in [
        ("nightly.sh", "set -e\nparcel pack\n"),
        ("preview.ts", "await parcel('pack');\n"),
        ("comment.ts", "run(/* ['parcel', 'pack'] */ ['a', 'b']);\n"),
        ("leading.ts", "/* ['parcel', 'pack'] */ run(a, b)\n"),
        ("weekly.py", "run(['parcel', 'pack'])\n"),
        ("manual.py", "parcel('pack', '--receipt')\n"),
        (
            "other.sh",
            "parcel package\nother-parcel pack\n# parcel pack\n",
        ),
        ("notes.ts", "const sample = 'parcel pack';\n"),
    ] {
        fs::write(root.join(path), text).unwrap();
    }
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "Add packing jobs"]);
    git(root, &["switch", "-c", "topic"]);
    fs::write(guide, "Use `parcel pack --receipt` for the delivery kit.\n").unwrap();
    git(root, &["commit", "-am", "Make printed receipts optional"]);
    fs::write(root.join("nightly.sh"), "parcel pack --receipt\n").unwrap();

    let evidence = explain(root, store.path(), "");
    for present in [
        "nightly.sh:2:parcel pack",
        "preview.ts:1:await parcel('pack');",
        "weekly.py:1:run(['parcel', 'pack'])",
    ] {
        assert!(evidence.contains(present), "{evidence}");
    }
    for absent in [
        "manual.py:",
        "other.sh:",
        "notes.ts:",
        "guide.md:1:",
        "comment.ts:",
        "leading.ts:",
    ] {
        assert!(!evidence.contains(absent), "{evidence}");
    }
    assert!(!explain(root, store.path(), "history_context=false").contains("nightly.sh:"));
}

#[test]
fn removing_an_argument_reveals_the_unchanged_default_but_not_adjacent_calls() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let store = tempfile::tempdir().unwrap();
    git(root, &["init", "-b", "main"]);
    let provider = root.join("formats.py");
    fs::write(&provider, "def render_rows(rows, *, headers=False):\n    return (['labels'] if headers else []) + rows\n\ndef archive(rows):\n    return rows\n").unwrap();
    let caller = root.join("sheet.py");
    let initial = "from formats import archive, render_rows\n\ndef report(rows):\n    result = render_rows(\n        rows,\n        headers=True,\n    )\n    # Save the sheet.\n    return archive(\n        result,\n    )\n";
    fs::write(&caller, initial).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "Export labeled sheets"]);
    git(root, &["switch", "-c", "branch"]);
    fs::write(
        &caller,
        initial
            .replace("        headers=True,\n", "")
            .replace("    # Save the sheet.\n", ""),
    )
    .unwrap();
    git(root, &["commit", "-am", "Use shared options"]);
    fs::write(&provider, "def render_rows(rows, *, headers=True): pass\n").unwrap();
    let plan = explain(root, store.path(), "");
    assert!(plan.contains("render_rows (call edited)"), "{plan}");
    assert!(plan.contains("headers=False"), "{plan}");
    assert!(!plan.contains("archive (call edited)"), "{plan}");
    assert!(
        !plan
            .split_once("Cross-file contracts")
            .unwrap()
            .1
            .contains("headers=True"),
        "{plan}"
    );
}

#[test]
fn deleting_a_provider_guard_keeps_its_untouched_consumer_in_the_plan() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let store = tempfile::tempdir().unwrap();
    setup(root);
    fs::write(
        root.join("rates.py"),
        "def amount(total):\n    if total < 0:\n        return 0\n    return total * 2\n",
    )
    .unwrap();
    git(root, &["commit", "-am", "Handle returns"]);
    git(root, &["switch", "-c", "branch"]);
    fs::write(
        root.join("rates.py"),
        "def amount(total):\n    return total * 2\n",
    )
    .unwrap();
    git(root, &["commit", "-am", "Simplify calculation"]);
    let plan = explain(root, store.path(), "");
    assert!(plan.contains("amount (definition edited)"), "{plan}");
    assert!(plan.contains("return amount(total)"), "{plan}");
}

#[test]
fn deletion_leads_fill_spare_slots_after_explicit_edits() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let store = tempfile::tempdir().unwrap();
    git(root, &["init", "-b", "main"]);
    let source = root.join("prices.py");
    let original = "def alpha(x):\n    x = round(x)\n    return x\n\ndef bravo(x): return x + 1\ndef charlie(x): return x + 1\ndef delta(x): return x + 1\n";
    fs::write(&source, original).unwrap();
    fs::write(root.join("receipt.py"), "from prices import alpha, bravo, charlie, delta\n\ndef total(x):\n    return alpha(x) + bravo(x) + charlie(x) + delta(x)\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "Print four columns"]);
    git(root, &["switch", "-c", "branch"]);
    fs::write(
        &source,
        original
            .replace("    x = round(x)\n", "")
            .replace("+ 1", "+ 2"),
    )
    .unwrap();
    git(root, &["commit", "-am", "Update adjustments"]);
    let plan = explain(root, store.path(), "");
    for name in ["bravo", "charlie", "delta"] {
        assert!(
            plan.contains(&format!("{name} (definition edited)")),
            "{plan}"
        );
    }
    assert!(!plan.contains("alpha (definition edited)"), "{plan}");
}

#[test]
fn unchanged_readers_of_a_changed_return_shape_survive_a_crowded_plan() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let store = tempfile::tempdir().unwrap();
    git(root, &["init", "-b", "main"]);
    let initial = "export function alpha(x) { return x + 1; }\nexport function bravo(x) { return x + 1; }\nexport function delta(x) { return x + 1; }\nexport function ledger(cost) {\n  return {\n    cost,\n    tax: 1,\n    paid: true,\n    fees: 2,\n  };\n}\n";
    fs::write(root.join("ledger.js"), initial).unwrap();
    fs::write(root.join("reader.js"), "import {alpha, bravo, delta, ledger} from './ledger.js';\nexport function read(x) {\n  const { cost } = ledger(x);\n  return { cost, total: alpha(x) + bravo(x) + delta(x) };\n}\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "Read ledger"]);
    git(root, &["switch", "-c", "feature"]);
    fs::write(
        root.join("ledger.js"),
        initial
            .replace("+ 1", "+ 2")
            .replace("fees: 2,", "fees: 2,\n\n    energy: 7,"),
    )
    .unwrap();
    git(root, &["commit", "-am", "Return energy"]);
    for _ in 0..2 {
        let plan = explain(root, store.path(), "");
        let (_, links) = plan.split_once("Cross-file contracts").unwrap();
        assert!(links.contains("ledger (definition edited)"), "{links}");
        assert!(links.contains("const { cost } = ledger(x)"), "{links}");
        assert!(links.contains("energy: 7"), "{links}");
        assert!(links.contains("stored versions"), "{links}");
    }
}
