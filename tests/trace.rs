#![cfg(unix)]

use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=Sample",
            "-c",
            "user.email=sample@example.org",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn fixture(mode: Option<&str>) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path();
    let repo = store.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| git(&repo, args);
    git(&["init", "-b", "main"]);
    let rates = repo.join("rates.py");
    fs::write(&rates, "def rate(total):\n    return float(total)\n").unwrap();
    git(&["add", "rates.py"]);
    git(&["commit", "-m", "Preserve fractional rates"]);
    git(&["switch", "-c", "candidate"]);
    fs::write(&rates, "def rate(total):\n    return int(total)\n").unwrap();
    git(&["commit", "-am", "Change rate conversion"]);

    let script = store.join("model.sh");
    fs::write(
        &script,
        r#"set -eu
name=${1##*/}
echo "$name" >> "$FIX/calls"
cp "$1" "$FIX/$name"
cp "$2" "$FIX/$name.schema"
cat "$FIX/$name.json"
"#,
    )
    .unwrap();
    let setting = mode
        .map(|m| format!("trace_mode='{m}'"))
        .unwrap_or_default();
    fs::write(
        store.join("config.toml"),
        format!(
            r#"
[github]
owners=['example']
gh_bin='no-such-gh-cli'
[storage]
data_dir={store:?}
[reviewer]
backend='custom'
model='fixture'
custom_command=['sh',{script:?},'{{prompt_file}}','{{schema_file}}']
{setting}
"#
        ),
    )
    .unwrap();
    tmp
}

fn check(store: &Path, args: &[&str]) -> Output {
    check_with_lab(store, args, false)
}

fn check_with_lab(store: &Path, args: &[&str], lab: bool) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kansa"))
        .env("KANSA_LAB_MODES", if lab { "1" } else { "0" })
        .current_dir(store.join("repo"))
        .env("FIX", store)
        .env("RUST_LOG", "kansa=info")
        .env_remove("NO_COLOR")
        .arg("--config")
        .arg(store.join("config.toml"))
        .args(["check", "--json"])
        .args(args)
        .output()
        .unwrap()
}

fn success(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn oversized_branch_reports_an_exact_working_limit_before_review() {
    let temp = fixture(None);
    let store = temp.path();
    let cfg = store.join("config.toml");
    let settings = fs::read_to_string(&cfg).unwrap();
    let patch = Command::new("git")
        .current_dir(store.join("repo"))
        .args([
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "main...HEAD",
            "--",
        ])
        .output()
        .unwrap();
    assert!(patch.status.success());
    let size = patch.stdout.len();
    let preview = |limit| {
        let settings = settings.replace("[github]", &format!("[github]\nmax_diff_bytes = {limit}"));
        fs::write(&cfg, settings).unwrap();
        check(store, &["--explain"])
    };
    let out = preview(size - 1);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(error.contains(&format!("{size} bytes")), "{error}");
    assert!(
        error.contains(&format!("max_diff_bytes = {size} under [github]")),
        "{error}"
    );
    success(preview(size));
    success(preview(0));
    assert!(!store.join("calls").exists());
}

#[test]
fn custom_failure_capture_is_private_unique_and_opt_in() {
    use std::os::unix::fs::PermissionsExt;
    let temp = fixture(None);
    let dir = temp.path();
    let cfg = dir.join("config.toml");
    let raw = r#"{"summary":"private-source","findings":[]}"#;
    fs::write(dir.join("prompt.md.json"), raw).unwrap();
    let debug = dir.join("debug");
    fs::create_dir(&debug).unwrap();
    for capture in [false, true, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kansa"));
        cmd.current_dir(dir.join("repo"))
            .env("FIX", dir)
            .env_remove("KANSA_DEBUG_DIR");
        if capture {
            cmd.env("KANSA_DEBUG_DIR", &debug);
        }
        let out = cmd
            .arg("--config")
            .arg(&cfg)
            .args(["check", "--json"])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success());
        assert!(error.contains("verdict: missing"), "{error}");
        assert!(!error.contains("private-source"));
        assert_eq!(error.contains("Raw backend output saved"), capture);
        if !capture {
            assert_eq!(fs::read_dir(&debug).unwrap().count(), 0);
        }
    }
    let files = fs::read_dir(&debug).unwrap().collect::<Vec<_>>();
    assert_eq!(files.len(), 2);
    for file in files {
        let file = file.unwrap();
        assert_eq!(fs::read_to_string(file.path()).unwrap(), raw);
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}

#[test]
fn stage_validation_also_captures_the_custom_response() {
    let temp = fixture(Some("verify"));
    let dir = temp.path();
    let mut review = clean();
    review["traces"][0]
        .as_object_mut()
        .unwrap()
        .remove("observed");
    for field in ["traces[0].observed", "traces:"] {
        let raw = review.to_string();
        fs::write(dir.join("prompt.md.json"), &raw).unwrap();
        let debug = tempfile::tempdir().unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_kansa"))
            .current_dir(dir.join("repo"))
            .env("FIX", dir)
            .env("KANSA_DEBUG_DIR", debug.path())
            .arg("--config")
            .arg(dir.join("config.toml"))
            .args(["check", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(field));
        let saved = fs::read_dir(debug.path()).unwrap().next().unwrap().unwrap();
        assert_eq!(fs::read_to_string(saved.path()).unwrap(), raw);
        review.as_object_mut().unwrap().remove("traces");
    }
}

#[test]
fn specialist_capture_is_visible_when_primary_fails_first() {
    let tmp = fixture(None);
    let dir = tmp.path();
    let cfg = dir.join("config.toml");
    let settings = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, format!("{settings}\nspecialists=1\n")).unwrap();
    fs::write(
        dir.join("specialist-0.md.json"),
        r#"{"summary":"private","findings":[]}"#,
    )
    .unwrap();
    let debug = tempfile::tempdir().unwrap();
    let run = |path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_kansa"))
            .current_dir(dir.join("repo"))
            .env("FIX", dir)
            .env("RUST_LOG", "off")
            .env("KANSA_DEBUG_DIR", path)
            .arg("--config")
            .arg(&cfg)
            .args(["check", "--json"])
            .output()
            .unwrap()
    };
    let out = run(debug.path());
    assert!(!out.status.success());
    let saved = fs::read_dir(debug.path()).unwrap().next().unwrap().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains(&saved.path().display().to_string()),
        "{error}"
    );
    assert!(!error.contains("summary"));
    let failed = run(&debug.path().join("absent"));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("Cannot save raw backend output"));
}

fn schema(store: &Path, name: &str) -> Value {
    serde_json::from_slice(&fs::read(store.join(format!("{name}.schema"))).unwrap()).unwrap()
}

fn assert_calls(store: &Path, expected: &[&str]) {
    let calls = fs::read_to_string(store.join("calls")).unwrap();
    assert_eq!(calls.lines().collect::<Vec<_>>(), expected);
}

fn clean() -> Value {
    json!({
        "summary":"Whole rates survive", "verdict":"approve", "findings":[],
        "traces":[{
            "check":"boundaries", "input":"rate(37.0)", "intermediate":"int(37.0) = 37",
            "expected":"37", "observed":"37", "evidence":"rates.py:2",
            "outcome":"holds", "finding":0
        }]
    })
}

#[test]
fn verify_rechecks_clean_examples_and_returns_only_the_final_review() {
    let tmp = fixture(Some("verify"));
    let store = tmp.path();
    let preview = success(check(store, &["--explain"]));
    let plan = &preview["plan"];
    assert_eq!(plan["checks"].as_array().unwrap().len(), 1);
    assert_eq!(plan["checks"][0]["name"], "boundaries");
    assert_eq!(plan["parallel_calls"], 1);
    assert_eq!(plan["max_calls"], 2);
    assert!(!store.join("calls").exists());

    let verified = json!({
        "summary":"Fractional rates are truncated", "verdict":"comment",
        "findings":[{
            "path":"rates.py", "line":2, "title":"Dropped fraction", "severity":"high",
            "body":"A rate of 4.75 now returns 4.", "confidence":0.98,
            "source_line":"    return int(total)", "suggestion":null
        }],
        "traces":[{
            "check":"boundaries", "input":"rate(4.75)", "intermediate":"int(4.75) = 4",
            "expected":"4.75", "observed":"4", "evidence":"rates.py:2",
            "outcome":"fails", "finding":1
        }]
    });
    fs::write(store.join("prompt.md.json"), clean().to_string()).unwrap();
    fs::write(store.join("judge.md.json"), verified.to_string()).unwrap();
    let result = success(check(store, &[]));
    assert_calls(store, &["prompt.md", "judge.md"]);
    let prompt = fs::read_to_string(store.join("judge.md")).unwrap();
    assert!(prompt.contains("rate(37.0)"), "{prompt}");
    let primary = schema(store, "prompt.md");
    assert!(primary["required"]
        .as_array()
        .unwrap()
        .contains(&json!("traces")));
    assert_eq!(primary["properties"]["traces"]["type"], "array");
    let fields = &primary["properties"]["traces"]["items"]["properties"];
    assert_eq!(fields["check"]["enum"], json!(["boundaries"]));
    assert_eq!(fields["finding"]["type"], "integer");
    assert_eq!(schema(store, "judge.md"), primary);
    assert_eq!(result["traces"], verified["traces"]);
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["finding"]["title"], "Dropped fraction");
    assert!(result["items"][0]["withheld"].is_null());
}

#[test]
fn record_and_default_use_one_call_but_only_record_requires_traces() {
    for mode in [None, Some("record")] {
        let tmp = fixture(mode);
        let store = tmp.path();
        let preview = success(check(store, &["--explain"]));
        assert_eq!(preview["plan"]["max_calls"], 1);
        assert!(!store.join("calls").exists());
        let mut reply = clean();
        if mode.is_none() {
            reply.as_object_mut().unwrap().remove("traces");
        }
        fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
        let result = success(check(store, &[]));
        assert_calls(store, &["prompt.md"]);
        let schema = schema(store, "prompt.md");
        assert_eq!(schema["properties"].get("traces").is_some(), mode.is_some());
        assert_eq!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("traces")),
            mode.is_some()
        );
        assert_eq!(result.get("traces"), reply.get("traces"));
        assert_eq!(result["items"], json!([]));
    }
}

#[test]
fn missing_or_invalid_evidence_withholds_the_entire_review() {
    let tmp = fixture(Some("record"));
    let store = tmp.path();
    for evidence in [None, Some("rates.py:99")] {
        let mut reply = clean();
        let trace = reply["traces"][0].as_object_mut().unwrap();
        trace.remove("evidence");
        if let Some(citation) = evidence {
            trace.insert("evidence".into(), json!(citation));
        }
        fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
        let out = check(store, &[]);
        assert!(!out.status.success(), "{evidence:?}");
        assert!(out.stdout.is_empty());
    }
    assert_calls(store, &["prompt.md", "prompt.md"]);
}

#[test]
fn verify_never_falls_back_to_a_clean_primary_when_judge_omits_traces() {
    let tmp = fixture(Some("verify"));
    let store = tmp.path();
    fs::write(store.join("prompt.md.json"), clean().to_string()).unwrap();
    let mut judge = clean();
    judge.as_object_mut().unwrap().remove("traces");
    fs::write(store.join("judge.md.json"), judge.to_string()).unwrap();
    let out = check(store, &[]);
    assert_calls(store, &["prompt.md", "judge.md"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}

#[test]
fn links_survive_priority_sorting_and_confidence_filtering() {
    let temp = fixture(Some("record"));
    let store = temp.path();
    let mut reply = clean();
    let row = json!({"path":"rates.py","line":2,"severity":"low","confidence":0.5,"title":"Lost part","body":"Fractional part is discarded."});
    let mut urgent = row.clone();
    urgent["title"] = json!("Other finding");
    urgent["confidence"] = json!(0.99);
    urgent["severity"] = json!("high");
    reply["findings"] = json!([row, urgent]);
    reply["traces"][0]["outcome"] = json!("fails");
    reply["traces"][0]["observed"] = json!("37");
    reply["traces"][0]["expected"] = json!("37.9");
    reply["traces"][0]["finding"] = json!(1);
    fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
    let value = success(check(store, &[]));
    assert_eq!(value["verdict"], "comment");
    assert_eq!(value["traces"][0]["finding"], 2);
    assert_eq!(value["items"][1]["finding"]["title"], "Lost part");
    assert!(value["items"][1]["withheld"].is_string());
}

#[test]
fn unknown_is_not_approval_and_removed_evidence_must_be_a_deletion() {
    let temp = fixture(Some("record"));
    let store = temp.path();
    let mut reply = clean();
    reply["traces"][0]["outcome"] = json!("unknown");
    reply["traces"][0]["evidence"] = json!("base:rates.py:2");
    fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
    let value = success(check(store, &[]));
    assert_eq!(value["verdict"], "comment");
    assert_eq!(value["traces"][0]["outcome"], "unknown");
    reply["traces"][0]["evidence"] = json!("base:rates.py:1");
    fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
    assert!(!check(store, &[]).status.success());
}

#[test]
fn malformed_or_misassigned_examples_cannot_clear_a_review() {
    let temp = fixture(Some("verify"));
    let store = temp.path();
    let sample = clean()["traces"][0].clone();
    for examples in [
        json!([]),
        json!([sample, sample]),
        json!([["boundaries", "x", "i", "y", "z", "rates.py:2", "holds", 0]]),
    ] {
        let mut reply = clean();
        reply["traces"] = examples;
        fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
        assert!(!check(store, &[]).status.success());
    }
    for (field, value) in [
        ("finding", json!(1)),
        ("outcome", json!("fails")),
        ("check", json!("contracts")),
        ("input", json!(" ")),
        ("intermediate", json!("x".repeat(401))),
        ("evidence", json!("rates.py:0")),
    ] {
        let mut reply = clean();
        reply["traces"][0][field] = value;
        fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
        assert!(!check(store, &[]).status.success());
    }
    assert!(!store.join("judge.md").exists());
}

#[test]
fn timeouts_account_for_parallel_specialists_and_later_escalation() {
    let temp = fixture(Some("verify"));
    let dir = temp.path();
    let cfg = dir.join("config.toml");
    let settings = fs::read_to_string(&cfg).unwrap();
    fs::write(cfg,format!("{settings}\nspecialists=1\ntimeout_secs=41\n[escalation]\nenabled=true\ntimeout_secs=73\n")).unwrap();
    let preview = success(check(dir, &["--explain"]));
    let plan = &preview["plan"];
    assert_eq!(plan["parallel_calls"], 2);
    assert_eq!(plan["max_calls"], 4);
    assert_eq!(plan["stage_timeouts_secs"], json!([41, 41, 73]));
    assert!(!dir.join("calls").exists());
}

#[test]
fn trace_verification_shares_a_single_judge_with_specialists() {
    let temp = fixture(Some("verify"));
    let store = temp.path();
    let config = store.join("config.toml");
    let settings = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{settings}\nspecialists=1\n")).unwrap();
    let plan = success(check(store, &["--explain"]));
    assert_eq!(plan["plan"]["max_calls"], 3);
    let mut general = clean();
    general.as_object_mut().unwrap().remove("traces");
    fs::write(store.join("prompt.md.json"), general.to_string()).unwrap();
    for response in ["specialist-0.md.json", "judge.md.json"] {
        fs::write(store.join(response), clean().to_string()).unwrap();
    }
    let result = success(check(store, &[]));
    assert_eq!(result["traces"], clean()["traces"]);
    assert!(schema(store, "prompt.md")["properties"]
        .get("traces")
        .is_none());
    assert_eq!(schema(store, "specialist-0.md"), schema(store, "judge.md"));
    let calls = fs::read_to_string(store.join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 3);
    assert!(calls.ends_with("judge.md\n"));
}

#[test]
fn conflicting_observations_prevent_a_clean_result_without_inventing_a_bug() {
    let tmp = fixture(Some("record"));
    let store = tmp.path();
    let mut reply = clean();
    reply["traces"][0]["expected"] = json!("[2, 10]");
    reply["traces"][0]["observed"] = json!("[10, 2]");
    fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
    let result = success(check(store, &[]));
    assert_eq!(result["verdict"], "comment");
    assert_eq!(result["traces"][0]["outcome"], "unknown");
    assert_eq!(result["items"], json!([]));
}

#[test]
fn trace_settings_require_targeted_checks_and_do_not_change_legacy_schema() {
    let tmp = fixture(None);
    let store = tmp.path();
    let path = store.join("config.toml");
    let original = fs::read_to_string(&path).unwrap();
    for invalid in [
        "trace_mode='verify'\ntargeted_checks=false",
        "trace_mode='maybe'",
    ] {
        fs::write(&path, format!("{original}\n{invalid}\n")).unwrap();
        assert!(!check(store, &["--explain"]).status.success());
    }
    assert!(!store.join("calls").exists());
    fs::write(&path, original).unwrap();
    let mut response = clean();
    response["traces"] = json!([]);
    fs::write(store.join("prompt.md.json"), response.to_string()).unwrap();
    assert!(!check(store, &[]).status.success());
}

#[test]
fn a_specialist_can_leave_a_record_only_review_unresolved() {
    let temp = fixture(Some("record"));
    let dir = temp.path();
    let path = dir.join("config.toml");
    let cfg = fs::read_to_string(&path).unwrap();
    fs::write(path, format!("{cfg}\nspecialists=1\n")).unwrap();
    let mut primary = clean();
    primary.as_object_mut().unwrap().remove("traces");
    fs::write(dir.join("prompt.md.json"), primary.to_string()).unwrap();
    let mut specialist = clean();
    specialist["traces"][0]["outcome"] = json!("unknown");
    fs::write(dir.join("specialist-0.md.json"), specialist.to_string()).unwrap();
    let output = success(check(dir, &[]));
    assert_eq!(output["verdict"], "comment");
    assert_eq!(output["traces"][0]["outcome"], "unknown");
    assert!(!dir.join("judge.md").exists());
}

#[test]
fn significant_newlines_are_part_of_the_result() {
    let tmp = fixture(Some("record"));
    let store = tmp.path();
    let mut reply = clean();
    reply["traces"][0]["expected"] = json!("row\n");
    reply["traces"][0]["observed"] = json!("row");
    reply["traces"][0]["outcome"] = json!("fails");
    reply["traces"][0]["finding"] = json!(1);
    reply["findings"] = json!([{"title":"No terminator","body":"Record lacks its final newline.","severity":"medium","line":2,"path":"rates.py","confidence":0.9}]);
    fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
    let output = success(check(store, &[]));
    assert_eq!(output["traces"][0]["expected"], "row\n");
    assert_eq!(output["traces"][0]["outcome"], "fails");
    reply["traces"][0]["observed"] = json!("row\n");
    fs::write(store.join("prompt.md.json"), reply.to_string()).unwrap();
    let out = check(store, &[]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("traces[0].observed"));
}

// Run a mock named CLI through the same stdin and schema path as real Codex.
fn paired(extra: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let tmp = fixture(None);
    let dir = tmp.path();
    let bin = dir.join("model");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
test "$1" = exec
test "$2" = --model
model=$3
test "$4" = -c
test "$5" = 'model_reasoning_effort="xhigh"'
test "$6" = --output-schema
test -s "$7"
test "$8" = --sandbox
test "$9" = read-only
if [ -f .kansa/candidates.json ]; then
    cp .kansa/candidates.json "$FIX/evidence"
    echo "$model" > "$FIX/verifier"
    model=judge
elif [ "$model" = repeat ]; then
    # The CLI receives identical model IDs. Allocate separate fixture replies
    # without assuming which of the two subprocesses reached the script first.
    # Use exclusive file creation for the race, independent of mkdir's
    # implementation. Fail on a third caller instead of reusing a slot.
    if (set -C; : > "$FIX/slot") 2>/dev/null; then
        model=first
    else
        test -f "$FIX/slot"
        model=second
    fi
fi
# An extra call must fail even if it produces an identical answer.
(set -C; : > "$FIX/$model.called")
cat > "$FIX/$model.in"
test ! -e "$FIX/$model.fail"
cat "$FIX/$model.json"
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        dir.join("config.toml"),
        format!(
            r#"
[github]
owners=['example']
gh_bin='no-such-gh-cli'
[storage]
data_dir={dir:?}
[reviewer]
backend='codex'
bin={bin:?}
model='first'
second_model='second'
effort='xhigh'
{extra}
"#
        ),
    )
    .unwrap();
    for name in ["first", "second", "judge"] {
        fs::write(
            dir.join(format!("{name}.json")),
            json!({
                "summary":format!("{name} private summary"),"verdict":"approve","findings":[]
            })
            .to_string(),
        )
        .unwrap();
    }
    tmp
}

#[test]
fn two_full_reviews_always_trigger_one_evidence_check() {
    let tmp = paired("targeted_checks=false\njudge_model='independent'");
    let dir = tmp.path();
    let preview = success(check(dir, &["--explain"]));
    let plan = &preview["plan"];
    assert_eq!(plan["primary"], "first");
    assert_eq!(plan["second_model"], "second");
    assert_eq!(plan["parallel_calls"], 2);
    assert_eq!(plan["max_calls"], 3);
    assert_eq!(plan["judge"], "independent");
    assert!(!dir.join("first.in").exists());
    let out = success(check(dir, &[]));
    let question = fs::read_to_string(dir.join("judge.in")).unwrap();
    assert!(question.contains("For each rejected claim"));
    assert!(question.contains("external API/SDK contract hazards"));
    assert_eq!(out["summary"], "judge private summary");
    assert_eq!(
        out["model"],
        "first (xhigh) + second → independent verification"
    );
    assert_eq!(
        fs::read(dir.join("first.in")).unwrap(),
        fs::read(dir.join("second.in")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(dir.join("verifier")).unwrap().trim(),
        "independent"
    );
    assert_eq!(fs::read_to_string(dir.join("evidence")).unwrap(), "[]");
    assert!(fs::read_to_string(dir.join("judge.in"))
        .unwrap()
        .contains("even if no claims"));
}

fn repeated() -> tempfile::TempDir {
    let tmp = paired("");
    let cfg = tmp.path().join("config.toml");
    let contents = fs::read_to_string(&cfg)
        .unwrap()
        .replace("model='first'", "model='repeat'")
        .replace("second_model='second'", "second_model='repeat'");
    fs::write(cfg, contents).unwrap();
    tmp
}

#[test]
fn same_model_collects_two_independent_reviews_before_verifying() {
    let tmp = repeated();
    let dir = tmp.path();
    let plan = success(check(dir, &["--explain"]));
    assert_eq!(plan["plan"]["parallel_calls"], 2);
    assert_eq!(plan["plan"]["max_calls"], 3);
    assert_eq!(plan["plan"]["judge"], "repeat");
    for (name, title) in [("first", "A"), ("second", "B")] {
        let claim = json!({
            "path":"rates.py","line":2,"title":title,"severity":"medium",
            "body":"Fractional rate is lost","confidence":0.9
        });
        fs::write(
            dir.join(format!("{name}.json")),
            json!({
                "summary":"Private first pass","verdict":"comment","findings":[claim]
            })
            .to_string(),
        )
        .unwrap();
    }
    let out = success(check(dir, &[]));
    assert_eq!(out["model"], "repeat (xhigh) ×2 → repeat verification");
    assert_eq!(out["summary"], "judge private summary");
    assert_eq!(out["items"], json!([]));
    assert_eq!(
        fs::read(dir.join("first.in")).unwrap(),
        fs::read(dir.join("second.in")).unwrap()
    );
    let evidence: Value = serde_json::from_slice(&fs::read(dir.join("evidence")).unwrap()).unwrap();
    assert_eq!(evidence.as_array().unwrap().len(), 2);
    assert_eq!(evidence[0]["title"], "A");
    assert_eq!(evidence[1]["title"], "B");
}

#[test]
fn repeated_review_keeps_clean_verification_and_never_returns_a_partial_review() {
    for failed in [None, Some("first"), Some("second"), Some("judge")] {
        let tmp = repeated();
        let dir = tmp.path();
        if let Some(model) = failed {
            fs::write(dir.join(format!("{model}.fail")), "").unwrap();
        }
        let out = check(dir, &[]);
        if failed.is_none() {
            assert_eq!(success(out)["summary"], "judge private summary");
            assert_eq!(fs::read_to_string(dir.join("evidence")).unwrap(), "[]");
        } else {
            assert!(!out.status.success() && out.stdout.is_empty());
            assert_eq!(dir.join("judge.called").exists(), failed == Some("judge"));
        }
    }
}

#[test]
fn paired_verification_blinds_and_deduplicates_evidence_without_losing_distinct_claims() {
    let tmp = paired("");
    let dir = tmp.path();
    let item = |title: &str| {
        json!({"path":"rates.py","line":2,"severity":"high",
        "confidence":0.89,"title":title,"body":"Check fractional rates","source_line":"    return int(total)",
        "suggestion":"private suggestion"})
    };
    for (model, claims) in [
        ("first", vec![item("Z")]),
        ("second", vec![item("A"), item("Z")]),
    ] {
        fs::write(
            dir.join(format!("{model}.json")),
            json!({
                "summary":"private summary","verdict":"request_changes","findings":claims
            })
            .to_string(),
        )
        .unwrap();
    }
    let out = success(check(dir, &[]));
    assert_eq!(out["items"], json!([]));
    assert_eq!(out["verdict"], "comment");
    assert_eq!(
        fs::read_to_string(dir.join("verifier")).unwrap().trim(),
        "first"
    );
    let evidence: Value = serde_json::from_slice(&fs::read(dir.join("evidence")).unwrap()).unwrap();
    assert_eq!(evidence.as_array().unwrap().len(), 2);
    for (i, title) in ["A", "Z"].iter().enumerate() {
        assert_eq!(
            evidence[i],
            json!({"path":"rates.py","line":2,"title":title,"body":"Check fractional rates"})
        );
    }
}

#[test]
fn paired_failures_never_publish_partial_answers() {
    for phase in ["first", "second", "judge"] {
        let tmp = paired("");
        let dir = tmp.path();
        fs::write(dir.join(format!("{phase}.fail")), "").unwrap();
        let out = check(dir, &[]);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert_eq!(dir.join("verifier").exists(), phase == "judge");
    }
}

#[test]
fn second_reviews_keep_trace_indices_and_share_the_verifier() {
    let tmp = paired("trace_mode='verify'");
    let dir = tmp.path();
    let mut found = clean();
    found["verdict"] = json!("comment");
    found["findings"] = json!([{"path":"rates.py","line":2,"severity":"high","confidence":0.9,"title":"Truncated","body":"4.5 returns 4."}]);
    found["traces"][0]["outcome"] = json!("fails");
    found["traces"][0]["expected"] = json!("4.5");
    found["traces"][0]["observed"] = json!("4");
    found["traces"][0]["finding"] = json!(1);
    for model in ["first", "second", "judge"] {
        fs::write(dir.join(format!("{model}.json")), found.to_string()).unwrap();
    }
    let out = success(check(dir, &[]));
    assert_eq!(out["items"].as_array().unwrap().len(), 1);
    let evidence: Value = serde_json::from_slice(&fs::read(dir.join("evidence")).unwrap()).unwrap();
    assert_eq!(evidence["traces"][0]["finding"], 1);
    assert_eq!(evidence["traces"][1]["finding"], 2);
}

fn enable_adaptive(dir: &Path) {
    let cfg = dir.join("config.toml");
    let contents = fs::read_to_string(&cfg).unwrap();
    fs::write(cfg, format!("{contents}\nadaptive=true\n")).unwrap();
}

fn ask() -> Value {
    json!({"path":"rates.py","symbol":"rate","question":"Does converting 4.75 lose a fraction used in an invoice?"})
}

fn initial(questions: Value) -> Value {
    json!({"summary":"Check the caller","verdict":"comment","findings":[],"questions":questions})
}

#[test]
fn adaptive_empty_request_consumes_one_call_and_still_accepts_a_direct_finding() {
    let tmp = fixture(None);
    let dir = tmp.path();
    enable_adaptive(dir);
    let plan = success(check(dir, &["--explain"]));
    assert_eq!(plan["plan"]["adaptive_questions"], 3);
    assert_eq!(plan["plan"]["max_calls"], 2);
    assert!(!dir.join("calls").exists());
    let mut reply = initial(json!([]));
    reply["findings"] = json!([{"path":"rates.py","line":2,"severity":"high","confidence":0.99,"title":"Lost precision","body":"A rate of 2.5 returns 2."}]);
    fs::write(dir.join("prompt.md.json"), reply.to_string()).unwrap();
    let result = success(check(dir, &[]));
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_calls(dir, &["prompt.md"]);
    assert_eq!(
        schema(dir, "prompt.md")["properties"]["questions"]["maxItems"],
        3
    );
}

#[test]
fn adaptive_question_can_find_a_regression_after_an_empty_first_pass() {
    let tmp = fixture(None);
    let dir = tmp.path();
    enable_adaptive(dir);
    let repo = dir.join("repo");
    fs::write(
        repo.join("invoice.py"),
        "def charge(amount): return rate(amount)\n",
    )
    .unwrap();
    git(&repo, &["add", "invoice.py"]);
    git(&repo, &["commit", "-m", "Use the new rate"]);
    fs::write(repo.join("rates.py"), "uncommitted data").unwrap();
    fs::write(
        dir.join("prompt.md.json"),
        initial(json!([ask()])).to_string(),
    )
    .unwrap();
    let judge = json!({"summary":"Invoices truncate fractions","verdict":"comment","findings":[{"path":"rates.py","line":2,"title":"Lost precision","severity":"high","confidence":0.98,"body":"charge(4.75) now bills 4."}]});
    fs::write(dir.join("judge.md.json"), judge.to_string()).unwrap();
    let result = success(check(dir, &[]));
    assert_eq!(result["summary"], judge["summary"]);
    assert!(result["items"][0]["withheld"].is_null());
    assert_eq!(result["items"][0]["finding"]["title"], "Lost precision");
    assert_calls(dir, &["prompt.md", "judge.md"]);
    assert!(schema(dir, "judge.md")["properties"]
        .get("questions")
        .is_none());
    let prompt = fs::read_to_string(dir.join("judge.md")).unwrap();
    let packet: Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
    let evidence = &packet["evidence"]["investigations"][0];
    assert!(evidence["before"]
        .as_str()
        .unwrap()
        .contains("return float(total)"));
    assert!(evidence["after"]
        .as_str()
        .unwrap()
        .contains("return int(total)"));
    assert!(evidence["possible_references"][0]
        .as_str()
        .unwrap()
        .contains("invoice.py:1"));
    assert!(evidence["earlier_changes"][0]
        .as_str()
        .unwrap()
        .contains("Preserve fractional rates"));
    assert!(!prompt.contains("uncommitted data"));
    assert!(!result.to_string().contains("Does converting"));
}

#[test]
fn invalid_or_recursive_requests_cannot_publish_partial_answers() {
    let tmp = fixture(None);
    let dir = tmp.path();
    enable_adaptive(dir);
    let mut bad_path = ask();
    bad_path["path"] = json!("other.py");
    let mut bad_symbol = ask();
    bad_symbol["symbol"] = json!("rate(2)");
    for question in [
        Value::Null,
        json!([bad_path]),
        json!([bad_symbol]),
        json!([ask(), ask(), ask(), ask()]),
        json!([["rates.py", "rate", "why"]]),
    ] {
        fs::write(dir.join("prompt.md.json"), initial(question).to_string()).unwrap();
        let out = check(dir, &[]);
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(!dir.join("judge.md").exists());
    }
    let mut reply = initial(json!([ask()]));
    reply["findings"] = json!([{"path":"rates.py","line":2,"severity":"high","confidence":0.99,"title":"Lost precision","body":"A rate of 2.5 returns 2."}]);
    fs::write(dir.join("prompt.md.json"), reply.to_string()).unwrap();
    let failed = check(dir, &[]);
    assert!(!failed.status.success() && failed.stdout.is_empty());
    fs::write(dir.join("judge.md.json"), reply.to_string()).unwrap();
    let recursive = check(dir, &[]);
    assert!(!recursive.status.success() && recursive.stdout.is_empty());
}

#[test]
fn adaptive_reuses_trace_and_peer_verification() {
    let tmp = paired("adaptive=true\ntrace_mode='verify'");
    let dir = tmp.path();
    let mut first = clean();
    first["questions"] = json!([ask()]);
    fs::write(dir.join("first.json"), first.to_string()).unwrap();
    for response in ["second.json", "judge.json"] {
        fs::write(dir.join(response), clean().to_string()).unwrap();
    }
    assert_eq!(success(check(dir, &["--explain"]))["plan"]["max_calls"], 3);
    let result = success(check(dir, &[]));
    assert_eq!(result["traces"], clean()["traces"]);
    let packet: Value = serde_json::from_slice(&fs::read(dir.join("evidence")).unwrap()).unwrap();
    assert_eq!(packet["evidence"]["investigations"][0]["request"], ask());
    assert_eq!(packet["candidates"]["traces"].as_array().unwrap().len(), 2);
    for file in ["second.in", "judge.in"] {
        assert!(!fs::read_to_string(dir.join(file))
            .unwrap()
            .contains("Return questions: []"));
    }
}

#[test]
fn adaptive_handles_a_pure_rename_and_preserves_same_file_callers() {
    let tmp = fixture(None);
    let dir = tmp.path();
    let repo = dir.join("repo");
    enable_adaptive(dir);
    let git = |args: &[&str]| git(&repo, args);
    git(&["switch", "main"]);
    fs::write(
        repo.join("rates.py"),
        format!(
            "def rate(total):\n    return float(total)\n{}def caller(): return rate(7)\n",
            "\n".repeat(20)
        ),
    )
    .unwrap();
    git(&["commit", "-am", "Track the invoice caller"]);
    git(&["switch", "-c", "rename"]);
    git(&["mv", "rates.py", "new rates.py"]);
    git(&["commit", "-m", "Move the functions"]);
    let mut query = ask();
    query["path"] = json!("new rates.py");
    fs::write(
        dir.join("prompt.md.json"),
        initial(json!([query])).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("judge.md.json"),
        json!({"summary":"The conversion already existed.","verdict":"approve","findings":[]})
            .to_string(),
    )
    .unwrap();
    let result = success(check(dir, &[]));
    assert_eq!(result["verdict"], "approve");
    let prompt = fs::read_to_string(dir.join("judge.md")).unwrap();
    let packet: Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
    let row = &packet["evidence"]["investigations"][0];
    assert_eq!(row["previous_path"], "rates.py");
    assert_eq!(row["before"], row["after"]);
    assert!(row["before"].as_str().unwrap().contains("float(total)"));
    assert_eq!(
        row["possible_references"],
        json!(["HEAD:new rates.py:23:def caller(): return rate(7)"])
    );
}

#[test]
fn adaptive_plain_text_reports_the_verifiers_uncertainty() {
    let tmp = fixture(None);
    let dir = tmp.path();
    enable_adaptive(dir);
    fs::write(
        dir.join("prompt.md.json"),
        initial(json!([ask()])).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("judge.md.json"),
        json!({"summary":"Rounding policy remains unresolved.","verdict":"comment","findings":[]})
            .to_string(),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kansa"))
        .current_dir(dir.join("repo"))
        .env("FIX", dir)
        .arg("--config")
        .arg(dir.join("config.toml"))
        .arg("check")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout)
        .unwrap()
        .contains("comment · Rounding policy remains unresolved."));
}

#[test]
fn questions_require_explicit_opt_in_and_history() {
    let tmp = fixture(None);
    let dir = tmp.path();
    fs::write(
        dir.join("prompt.md.json"),
        initial(json!([ask()])).to_string(),
    )
    .unwrap();
    let out = check(dir, &[]);
    assert!(!out.status.success() && out.stdout.is_empty());
    enable_adaptive(dir);
    let cfg = dir.join("config.toml");
    let contents = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, format!("{contents}\nhistory_context=false\n")).unwrap();
    let out = check(dir, &["--explain"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("require history_context"));
    assert_calls(dir, &["prompt.md"]);
}

fn lab_check(store: &Path, args: &[&str]) -> Output {
    check_with_lab(store, args, true)
}

#[test]
fn legacy_settings_migrate_without_losing_the_configured_primary_effort() {
    for preset in ["verified", "deep"] {
        let tmp = review_mode(preset);
        let dir = tmp.path();
        let path = dir.join("config.toml");
        let cfg = fs::read_to_string(&path).unwrap().replace("xhigh", "high");
        fs::write(&path, format!("{cfg}judge_effort='high'\n")).unwrap();
        let output = check(dir, &["--explain"]);
        assert!(String::from_utf8_lossy(&output.stderr).contains("now uses Standard"));
        let plan = &success(output)["plan"];
        assert_eq!(plan["mode"], "standard");
        assert_eq!(plan["effort"], "high");
        assert_eq!(plan["max_calls"], 1);
        // Follow the warning and remove only the preset, leaving judge_effort in place.
        let saved = fs::read_to_string(&path).unwrap();
        let migrated = saved.replace(&format!("mode='{preset}'\n"), "");
        assert_ne!(saved, migrated);
        fs::write(&path, migrated).unwrap();
        let reloaded = success(check(dir, &["--explain"]));
        let overridden = success(check(dir, &["--mode", preset, "--explain"]));
        for field in [
            "mode",
            "primary",
            "effort",
            "judge",
            "max_calls",
            "stage_timeouts_secs",
        ] {
            assert_eq!(reloaded["plan"][field], plan[field]);
            assert_eq!(overridden["plan"][field], plan[field]);
        }
    }
}

fn review_mode(mode: &str) -> tempfile::TempDir {
    let tmp = repeated();
    let cfg = tmp.path().join("config.toml");
    let contents = fs::read_to_string(&cfg)
        .unwrap()
        .replace("second_model='repeat'\n", "");
    assert!(!contents.contains("second_model"));
    fs::write(cfg, format!("{contents}mode='{mode}'\n")).unwrap();
    tmp
}

#[test]
fn planned_timeouts_match_the_limits_sent_to_antigravity() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = fixture(None);
    let dir = tmp.path();
    let cfg = dir.join("config.toml");
    let bin = dir.join("agy");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
while [ "$1" != "--print-timeout" ]; do shift; done
echo "$2" >> "$FIX/limits"
echo '{"summary":"OK","verdict":"approve","findings":[]}'
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let base = fs::read_to_string(&cfg)
        .unwrap()
        .replace("backend='custom'", &format!("backend='agy'\nbin={bin:?}"));
    for (mode, effort, judge, extra, limits) in [
        ("verified", "high", "high", "", [300, 300]),
        ("verified", "high", "xhigh", "", [300, 900]),
        ("verified", "xhigh", "high", "", [900, 300]),
        ("deep", "high", "high", "", [900, 900]),
        ("deep", "high", "high", "timeout_secs=41", [41, 41]),
    ] {
        fs::write(
            &cfg,
            format!("{base}\neffort='{effort}'\njudge_effort='{judge}'\n{extra}\n"),
        )
        .unwrap();
        let plan = success(lab_check(dir, &["--mode", mode, "--explain"]));
        assert_eq!(plan["plan"]["stage_timeouts_secs"], json!(limits));
        let log = dir.join("limits");
        fs::write(&log, "").unwrap();
        success(lab_check(dir, &["--mode", mode]));
        assert_eq!(
            fs::read_to_string(log).unwrap(),
            format!("{}s\n{}s\n", limits[0], limits[1])
        );
    }
}

#[test]
fn previews_report_only_effort_forwarded_to_each_backend() {
    let tmp = fixture(None);
    let dir = tmp.path();
    let cfg = dir.join("config.toml");
    let base = fs::read_to_string(&cfg).unwrap();
    for (backend, effort, expected) in [
        ("custom", "high", Value::Null),
        ("claude", "high", Value::Null),
        ("agy", " high ", json!("high")),
        ("codex", "  ", Value::Null),
    ] {
        let text = base.replace("backend='custom'", &format!("backend='{backend}'"));
        fs::write(&cfg, format!("{text}\neffort='{effort}'\n[escalation]\nenabled=true\nbackend='codex'\neffort='low'\n")).unwrap();
        let out = success(lab_check(dir, &["--explain"]));
        let plan = &out["plan"];
        assert_eq!(plan["backend"], backend);
        assert_eq!(plan.get("effort"), Some(&expected));
        assert_eq!(plan["escalation_backend"], "codex");
        assert_eq!(plan["escalation_effort"], "low");
    }
    assert!(!dir.join("calls").exists());
    fs::write(&cfg, format!("{base}\neffort='xhigh'\n")).unwrap();
    fs::write(
        dir.join("prompt.md.json"),
        json!({"summary":"OK","verdict":"approve","findings":[]}).to_string(),
    )
    .unwrap();
    assert_eq!(success(lab_check(dir, &[]))["model"], "fixture");
}

#[test]
fn text_preview_distinguishes_fast_mode_from_model_and_effort() {
    let tmp = review_mode("deep");
    let dir = tmp.path();
    let out = Command::new(env!("CARGO_BIN_EXE_kansa"))
        .current_dir(dir.join("repo"))
        .arg("--config")
        .arg(dir.join("config.toml"))
        .args(["check", "--mode", "fast", "--explain"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("Standard · Codex · repeat · effort xhigh"),
        "{text}"
    );
    assert!(text.lines().any(|line| line == "1 model call"));
}

#[test]
fn review_modes_plan_saved_settings_and_cli_overrides_without_persisting() {
    let cases = [
        ("standard", 1, 1, Value::Null),
        ("verified", 1, 2, json!("repeat")),
        ("deep", 1, 2, json!("repeat")),
    ];
    for (i, (mode, parallel, max, judge)) in cases.iter().enumerate() {
        let saved = cases[(i + 1) % cases.len()].0;
        let tmp = review_mode(saved);
        let dir = tmp.path();
        let cfg = dir.join("config.toml");
        let before = fs::read(&cfg).unwrap();
        let preview = success(lab_check(dir, &["--explain", "--mode", mode]));
        let plan = &preview["plan"];
        assert_eq!(plan["mode"], *mode);
        assert_eq!(plan["backend"], "codex");
        assert_eq!(plan["effort"], "xhigh");
        assert!(plan.get("escalation_backend").is_none());
        assert!(plan.get("escalation_effort").is_none());
        assert_eq!(plan["parallel_calls"], *parallel);
        assert_eq!(plan["max_calls"], *max);
        let stages = if *mode == "standard" {
            json!([900])
        } else {
            json!([900, 900])
        };
        assert_eq!(plan["stage_timeouts_secs"], stages);
        assert_eq!(plan["judge"], *judge);
        for marker in ["first.called", "second.called", "judge.called"] {
            assert!(!dir.join(marker).exists());
        }
        let run = lab_check(dir, &["--mode", mode]);
        let log = String::from_utf8_lossy(&run.stderr);
        assert!(!log.contains('\x1b'));
        let timings: Vec<_> = log
            .lines()
            .filter(|l| l.contains("reviewer call finished"))
            .collect();
        assert_eq!(timings.len(), *max);
        assert!(timings
            .iter()
            .all(|l| l.contains("elapsed_ms=") && l.contains("parsed=true")));
        assert!(timings.iter().any(|l| l.contains("primary")));
        assert!(!timings.iter().any(|l| l.contains("peer")));
        assert_eq!(
            timings.iter().any(|l| l.contains("verification")),
            *mode != "standard"
        );
        let out = success(run);
        assert_eq!(out["mode"], *mode);
        assert!(dir.join("first.called").exists());
        assert!(!dir.join("second.called").exists());
        assert_eq!(dir.join("judge.called").exists(), *mode != "standard");
        assert_eq!(
            out["summary"],
            if *mode == "standard" {
                "first private summary"
            } else {
                "judge private summary"
            }
        );
        assert_eq!(fs::read(&cfg).unwrap(), before);
        assert_eq!(
            success(lab_check(dir, &["--explain"]))["plan"]["mode"],
            saved
        );
    }
}

#[test]
fn verified_mode_rechecks_clean_reviews_once_and_fails_without_a_judge() {
    let tmp = review_mode("verified");
    let dir = tmp.path();
    let verified = json!({
        "summary": "Fractional rates are truncated",
        "verdict": "comment",
        "findings": [{
            "path": "rates.py",
            "line": 2,
            "title": "Dropped fraction",
            "severity": "high",
            "body": "A rate of 4.75 now returns 4.",
            "confidence": 0.98,
            "source_line": "    return int(total)",
            "suggestion": null
        }]
    });
    fs::write(dir.join("judge.json"), verified.to_string()).unwrap();

    let out = success(lab_check(dir, &[]));
    assert!(dir.join("first.called").exists());
    assert!(!dir.join("second.called").exists());
    assert!(dir.join("judge.called").exists());
    assert_eq!(
        fs::read_to_string(dir.join("verifier")).unwrap().trim(),
        "repeat"
    );
    assert_eq!(fs::read_to_string(dir.join("evidence")).unwrap(), "[]");
    let judge_prompt = fs::read_to_string(dir.join("judge.in")).unwrap();
    assert!(judge_prompt.contains("even if no claims"));
    assert!(!judge_prompt.contains("first private summary"));
    assert_eq!(out["summary"], verified["summary"]);
    assert_eq!(out["mode"], "verified");
    assert_eq!(out["model"], "repeat (xhigh) → repeat verification");
    assert_eq!(out["items"].as_array().unwrap().len(), 1);
    assert_eq!(out["items"][0]["finding"]["title"], "Dropped fraction");
    assert!(out["items"][0]["withheld"].is_null());

    for failed in ["first", "judge"] {
        let tmp = review_mode("verified");
        let dir = tmp.path();
        fs::write(dir.join(format!("{failed}.fail")), "").unwrap();
        let out = lab_check(dir, &[]);
        assert!(!out.status.success() && out.stdout.is_empty());
        let log = String::from_utf8_lossy(&out.stderr);
        let mut errors = log.lines().filter(|l| l.contains("parsed=false"));
        let error = errors.next().expect("time the failed stage");
        assert!(error.contains("elapsed_ms="));
        assert!(error.contains(if failed == "first" {
            "primary"
        } else {
            "verification"
        }));
        assert!(errors.next().is_none());
        assert!(
            log.contains(if failed == "first" {
                "Primary review failed"
            } else {
                "Verifying review evidence"
            }),
            "{log}"
        );
        assert!(!log.contains("primary reviewer failed"), "{log}");
        assert!(!log.contains("private summary"));
        assert!(dir.join("first.called").exists());
        assert!(!dir.join("second.called").exists());
        assert_eq!(dir.join("judge.called").exists(), failed == "judge");
    }
}

#[test]
fn rejected_claims_stay_local_even_when_the_final_count_is_unchanged() {
    let tmp = fixture(None);
    let dir = tmp.path();
    let claim = |title: &str| json!({"path":"rates.py","line":2,"title":title,"body":"Check rates","confidence":0.98,"severity":"high","source_line":null,"suggestion":null});
    fs::write(
        dir.join("prompt.md.json"),
        json!({"summary":"lead","verdict":"request_changes","findings":[claim("A"),claim("B")]})
            .to_string(),
    )
    .unwrap();
    let mut verified = json!({"summary":"checked","verdict":"comment","findings":[claim("renamed B"),claim("other")],
        "dispositions":[{"candidate":2,"finding":1,"reason":""},{"candidate":1,"finding":0,"reason":"The caller rounds before conversion."}]});
    let run = |v: &Value| {
        fs::write(dir.join("judge.md.json"), v.to_string()).unwrap();
        lab_check(dir, &["--mode", "verified"])
    };
    let result = success(run(&verified));
    assert_eq!(result["items"].as_array().unwrap().len(), 2);
    assert_eq!(result["pruned"].as_array().unwrap().len(), 1);
    assert_eq!(result["pruned"][0]["finding"], claim("A"));
    assert_eq!(
        result["pruned"][0]["reason"],
        verified["dispositions"][1]["reason"]
    );
    assert_eq!(
        schema(dir, "judge.md")["properties"]["dispositions"]["minItems"],
        2
    );
    assert!(schema(dir, "prompt.md")["properties"]
        .get("dispositions")
        .is_none());
    for (field, bad) in [
        ("candidate", json!(2)),
        ("candidate", json!(0)),
        ("finding", json!(3)),
        ("finding", json!(1)),
        ("reason", json!(" ")),
    ] {
        let mut invalid = verified.clone();
        invalid["dispositions"][1][field] = bad;
        assert!(!run(&invalid).status.success());
    }
    let mut contradictory = verified.clone();
    contradictory["findings"][0] = claim("A");
    for path in ["rates.py", "./rates.py", "b/rates.py"] {
        contradictory["findings"][0]["path"] = json!(path);
        assert!(!run(&contradictory).status.success(), "{path}");
    }
    fs::write(dir.join("judge.md.json"), verified.to_string()).unwrap();
    let text = Command::new(env!("CARGO_BIN_EXE_kansa"))
        .env("KANSA_LAB_MODES", "1")
        .current_dir(dir.join("repo"))
        .env("FIX", dir)
        .arg("--config")
        .arg(dir.join("config.toml"))
        .args(["check", "--mode", "verified"])
        .output()
        .unwrap();
    assert!(text.status.success());
    let printed = String::from_utf8(text.stdout).unwrap();
    assert!(printed.contains("Withheld by verification"));
    assert!(printed.contains("The caller rounds before conversion."));
    verified["dispositions"][1]["finding"] = json!(1);
    verified["dispositions"][1]["reason"] = json!("");
    assert!(success(run(&verified)).get("pruned").is_none());
}

#[test]
fn verified_mode_sorts_deduplicates_and_blinds_proposals_for_the_judge() {
    let tmp = review_mode("verified");
    let dir = tmp.path();
    let claim = |title: &str, severity: &str, confidence: f64| {
        json!({
            "path": "rates.py",
            "line": 2,
            "severity": severity,
            "confidence": confidence,
            "title": title,
            "body": "Check fractional rates",
            "source_line": "    return int(total)",
            "suggestion": "private suggestion"
        })
    };
    fs::write(
        dir.join("first.json"),
        json!({
            "summary": "first private summary",
            "verdict": "request_changes",
            "findings": [
                claim("Z", "low", 0.91),
                claim("A", "high", 0.77),
                claim("Z", "high", 0.89)
            ]
        })
        .to_string(),
    )
    .unwrap();

    let out = success(lab_check(dir, &[]));
    assert!(dir.join("first.called").exists());
    assert!(!dir.join("second.called").exists());
    assert!(dir.join("judge.called").exists());
    assert_eq!(out["summary"], "judge private summary");
    assert_eq!(out["verdict"], "comment");
    assert_eq!(out["items"], json!([]));
    assert_eq!(out["pruned"].as_array().unwrap().len(), 2);
    assert_eq!(out["pruned"][1]["finding"]["severity"], "high");
    assert!(out["pruned"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("No disposition"));

    let evidence_raw = fs::read_to_string(dir.join("evidence")).unwrap();
    let evidence: Value = serde_json::from_str(&evidence_raw).unwrap();
    assert_eq!(
        evidence,
        json!([
            {"path": "rates.py", "line": 2, "title": "A", "body": "Check fractional rates"},
            {"path": "rates.py", "line": 2, "title": "Z", "body": "Check fractional rates"}
        ])
    );
    let judge_prompt = fs::read_to_string(dir.join("judge.in")).unwrap();
    // Two proposals can share a source line without sharing a fix.
    assert!(judge_prompt.contains("one focused fix"));
    assert!(judge_prompt.contains("Keep independent fixes separate even on the same line"));
    assert!(!fs::read_to_string(dir.join("first.in"))
        .unwrap()
        .contains("one focused fix"));
    for secret in ["first private summary", "private suggestion"] {
        assert!(!evidence_raw.contains(secret), "{secret}");
        assert!(!judge_prompt.contains(secret), "{secret}");
    }
}

#[test]
fn deep_mode_checks_clean_results_and_never_publishes_a_partial_pass() {
    for failed in [None, Some("first"), Some("judge")] {
        let tmp = review_mode("deep");
        let dir = tmp.path();
        if let Some(model) = failed {
            fs::write(dir.join(format!("{model}.fail")), "").unwrap();
        }
        let out = lab_check(dir, &[]);
        if failed.is_none() {
            assert_eq!(success(out)["summary"], "judge private summary");
            assert_eq!(fs::read_to_string(dir.join("evidence")).unwrap(), "[]");
            assert!(dir.join("first.called").exists());
            assert!(!dir.join("second.called").exists());
            assert!(dir.join("judge.called").exists());
        } else {
            assert!(!out.status.success() && out.stdout.is_empty());
            assert_eq!(dir.join("judge.called").exists(), failed == Some("judge"));
            let log = String::from_utf8_lossy(&out.stderr);
            assert!(!log.contains("primary reviewer failed"), "{log}");
            let stage = log.lines().find(|l| l.contains("parsed=false")).unwrap();
            let cause = if failed == Some("judge") {
                assert!(stage.contains("verification"));
                "Verifying review evidence"
            } else {
                assert!(stage.contains("primary"));
                "Primary review failed"
            };
            assert!(log.contains(cause), "{log}");
        }
    }
}

#[test]
fn standard_mode_runs_judge_only_when_primary_is_clean() {
    // Non-empty Stage 1 in standard mode skips the judge completely.
    let tmp = review_mode("standard");
    let dir = tmp.path();
    let cfg_path = dir.join("config.toml");
    let mut cfg = fs::read_to_string(&cfg_path).unwrap();
    cfg.push_str("judge_model = \"sol-verifier\"\n");
    fs::write(&cfg_path, &cfg).unwrap();

    let claim = json!({
        "path": "rates.py",
        "line": 2,
        "severity": "high",
        "confidence": 0.90,
        "title": "Dropped fraction",
        "body": "A rate of 4.75 now returns 4.",
        "source_line": "    return int(total)",
        "suggestion": null
    });
    fs::write(
        dir.join("first.json"),
        json!({"summary": "found one", "verdict": "comment", "findings": [claim]}).to_string(),
    )
    .unwrap();
    let out = success(lab_check(dir, &[]));
    assert!(dir.join("first.called").exists());
    assert!(!dir.join("judge.called").exists());
    assert_eq!(out["summary"], "found one");
    assert_eq!(out["items"].as_array().unwrap().len(), 1);

    // Empty Stage 1 in standard mode triggers the second-look judge.
    let tmp2 = review_mode("standard");
    let dir2 = tmp2.path();
    let cfg_path2 = dir2.join("config.toml");
    let mut cfg2 = fs::read_to_string(&cfg_path2).unwrap();
    cfg2.push_str("judge_model = \"sol-verifier\"\n");
    fs::write(&cfg_path2, &cfg2).unwrap();
    let out2 = success(check(dir2, &[]));
    assert!(dir2.join("first.called").exists());
    assert!(dir2.join("judge.called").exists());
    assert_eq!(out2["summary"], "judge private summary");
}

#[test]
fn verified_mode_supports_separate_judge_model_and_effort() {
    let tmp = review_mode("verified");
    let dir = tmp.path();
    let cfg_path = dir.join("config.toml");
    let mut cfg = fs::read_to_string(&cfg_path).unwrap();
    cfg.push_str("judge_model = \"sol-verifier\"\njudge_effort = \"high\"\n");
    fs::write(&cfg_path, cfg).unwrap();
    // Allow this test's mock CLI to accept and record the judge's distinct effort.
    let bin = dir.join("model");
    let script = fs::read_to_string(&bin).unwrap().replace(
        "test \"$5\" = 'model_reasoning_effort=\"xhigh\"'",
        "if [ -f .kansa/candidates.json ]; then echo \"$5\" > \"$FIX/verifier_effort\"; else test \"$5\" = 'model_reasoning_effort=\"xhigh\"'; fi",
    );
    fs::write(&bin, script).unwrap();

    let claim = json!({
        "path": "rates.py",
        "line": 2,
        "severity": "high",
        "confidence": 0.60,
        "title": "Dropped fraction",
        "body": "A rate of 4.75 now returns 4.",
        "source_line": "    return int(total)",
        "suggestion": null
    });
    fs::write(
        dir.join("first.json"),
        json!({"summary": "lead", "verdict": "comment", "findings": [claim]}).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("judge.json"),
        json!({"summary": "confirmed", "verdict": "comment", "findings": [claim]}).to_string(),
    )
    .unwrap();

    let plan = success(lab_check(dir, &["--explain"]))["plan"].clone();
    assert_eq!(plan["judge"], "sol-verifier");
    assert_eq!(plan["judge_effort"], "high");
    assert_eq!(plan["stage_timeouts_secs"], json!([900, 300]));

    let out = success(lab_check(dir, &[]));
    assert_eq!(
        fs::read_to_string(dir.join("verifier")).unwrap().trim(),
        "sol-verifier"
    );
    assert_eq!(
        fs::read_to_string(dir.join("verifier_effort"))
            .unwrap()
            .trim(),
        "model_reasoning_effort=\"high\""
    );
    let first_prompt = fs::read_to_string(dir.join("first.in")).unwrap();
    let judge_prompt = fs::read_to_string(dir.join("judge.in")).unwrap();
    assert!(first_prompt.contains("Stage-1 discovery goal:"));
    assert!(judge_prompt.contains("Keep distinct failure scenarios"));
    assert!(judge_prompt.contains("Never split a single submitted candidate"));
    // 0.60 confidence survives verified mode's 0.50 default threshold.
    assert_eq!(out["items"].as_array().unwrap().len(), 1);
    assert!(out["items"][0]["withheld"].is_null());
}

#[test]
fn large_diffs_and_custom_commands_get_extended_deadlines_unless_overridden() {
    let tmp = fixture(None);
    let dir = tmp.path();
    let cfg = dir.join("config.toml");
    let custom = fs::read_to_string(&cfg).unwrap();
    let named = custom.replace("backend='custom'", "backend='claude'");
    let limits = || {
        success(lab_check(dir, &["--mode", "verified", "--explain"]))["plan"]["stage_timeouts_secs"]
            .clone()
    };
    assert_eq!(limits(), json!([900, 900]));
    fs::write(&cfg, &named).unwrap();
    assert_eq!(limits(), json!([300, 300]));
    let repo = dir.join("repo");
    fs::write(repo.join("lines.txt"), "x\n".repeat(700)).unwrap();
    git(&repo, &["add", "lines.txt"]);
    git(&repo, &["commit", "-m", "Large but compact patch"]);
    assert_eq!(limits(), json!([900, 900]));
    for settings in [named, custom] {
        fs::write(&cfg, format!("{settings}\ntimeout_secs=87\n")).unwrap();
        assert_eq!(limits(), json!([87, 87]));
    }
}

#[test]
fn adaptive_effort_steps_up_on_large_diffs_unless_disabled_or_fixed() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = fixture(None);
    let dir = tmp.path();
    let repo = dir.join("repo");
    let cfg = dir.join("config.toml");
    let bin = dir.join("codex");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
effort=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -c) effort="$2"; shift 2 ;;
    *) shift ;;
  esac
done
cat >/dev/null
echo "$effort" >> "$FIX/efforts"
printf '%s\n' '{"summary":"OK","verdict":"approve","findings":[]}'
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();

    let write_cfg = |backend: &str, extra: &str| {
        fs::write(
            &cfg,
            format!(
                "[github]\nowners=['example']\ngh_bin='no-such-gh-cli'\n[storage]\ndata_dir={dir:?}\n[reviewer]\nbackend='{backend}'\nbin={bin:?}\nmodel='gpt-6.2-astra'\n{extra}\n"
            ),
        )
        .unwrap();
    };

    // The historical Deep lab preset forces only its discovery pass to xhigh.
    write_cfg("codex", "effort='medium'\nadaptive_effort=false");
    let deep = success(lab_check(dir, &["--mode", "deep", "--explain"]))["plan"].clone();
    assert_eq!(deep["effort"], "xhigh");
    assert_eq!(deep["judge_effort"], "medium");
    success(lab_check(dir, &["--mode", "deep"]));
    assert_eq!(
        fs::read_to_string(dir.join("efforts")).unwrap(),
        "model_reasoning_effort=\"xhigh\"\nmodel_reasoning_effort=\"medium\"\n"
    );
    fs::write(dir.join("efforts"), "").unwrap();

    // Small diff (1 file, small bytes): stays at configured effort and 10-comment cap.
    write_cfg("codex", "effort='high'");
    let small_plan = success(check(dir, &["--explain"]))["plan"].clone();
    assert_eq!(small_plan["effort"], "high");
    assert_eq!(small_plan["stage_timeouts_secs"], json!([300]));
    assert_eq!(small_plan["max_comments"], json!(10));
    success(check(dir, &[]));
    assert_eq!(
        fs::read_to_string(dir.join("efforts")).unwrap().trim(),
        "model_reasoning_effort=\"high\""
    );

    // Unset effort on a small diff stays null (backend default).
    write_cfg("codex", "");
    assert_eq!(
        success(check(dir, &["--explain"]))["plan"]["effort"],
        Value::Null
    );

    // Trigger large diff via byte size (>30,000 bytes) with only 1 changed file.
    let big_body = format!(
        "def rate(total):\n    # {}\n    return int(total)\n",
        "a".repeat(31_000)
    );
    fs::write(repo.join("rates.py"), big_body).unwrap();
    git(&repo, &["commit", "-am", "Large single-file diff"]);

    write_cfg("codex", "effort='high'");
    let bytes_plan = success(check(dir, &["--explain"]))["plan"].clone();
    assert_eq!(bytes_plan["effort"], "xhigh");
    assert_eq!(bytes_plan["stage_timeouts_secs"], json!([900]));
    assert_eq!(bytes_plan["max_comments"], Value::Null);

    let text_explain = Command::new(env!("CARGO_BIN_EXE_kansa"))
        .current_dir(&repo)
        .arg("--config")
        .arg(&cfg)
        .args(["check", "--explain"])
        .output()
        .unwrap();
    assert!(text_explain.status.success());
    let text = String::from_utf8(text_explain.stdout).unwrap();
    assert!(text.contains("effort xhigh"), "{text}");
    assert!(
        text.contains("Comment limit · uncapped (large diff)"),
        "{text}"
    );

    // Reset to a small diff and trigger large diff via file count (>=10 files, <30 KB).
    git(&repo, &["reset", "--hard", "HEAD~1"]);
    for i in 1..=9 {
        fs::write(repo.join(format!("extra_{i}.py")), format!("x = {i}\n")).unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "Ten changed files"]);

    write_cfg("codex", "effort='high'");
    let files_plan = success(check(dir, &["--explain"]))["plan"].clone();
    assert_eq!(files_plan["effort"], "xhigh");
    assert_eq!(files_plan["stage_timeouts_secs"], json!([900]));
    assert_eq!(files_plan["max_comments"], Value::Null);

    fs::write(dir.join("efforts"), "").unwrap();
    success(check(dir, &[]));
    assert_eq!(
        fs::read_to_string(dir.join("efforts")).unwrap().trim(),
        "model_reasoning_effort=\"xhigh\""
    );

    // The empty first pass invokes the verifier. Check the actual backend arguments.
    for (settings, expected) in [
        ("judge_model='second'", "xhigh"),
        ("effort='high'\njudge_model='second'", "xhigh"),
        ("judge_model='second'\njudge_effort='high'", "high"),
    ] {
        write_cfg("codex", settings);
        assert_eq!(
            success(check(dir, &["--explain"]))["plan"]["judge_effort"],
            expected
        );
        fs::write(dir.join("efforts"), "").unwrap();
        success(check(dir, &[]));
        assert_eq!(
            fs::read_to_string(dir.join("efforts")).unwrap(),
            format!("model_reasoning_effort=\"xhigh\"\nmodel_reasoning_effort=\"{expected}\"\n")
        );
    }

    // Unset effort also steps up to xhigh on large diffs.
    write_cfg("codex", "");
    assert_eq!(
        success(check(dir, &["--explain"]))["plan"]["effort"],
        json!("xhigh")
    );

    // Explicit adaptive_effort = false disables automatic step-up.
    write_cfg("codex", "effort='high'\nadaptive_effort=false");
    assert_eq!(
        success(check(dir, &["--explain"]))["plan"]["effort"],
        json!("high")
    );
    write_cfg("codex", "adaptive_effort=false");
    assert_eq!(
        success(check(dir, &["--explain"]))["plan"]["effort"],
        Value::Null
    );

    // Explicit non-high effort overrides stay fixed even with adaptive_effort enabled.
    for fixed in ["low", "medium"] {
        write_cfg("codex", &format!("effort='{fixed}'"));
        assert_eq!(
            success(check(dir, &["--explain"]))["plan"]["effort"],
            json!(fixed)
        );
    }

    // Backends without forwarded effort keep effort = null while lifting the comment cap.
    write_cfg("claude", "effort='high'");
    let claude_plan = success(check(dir, &["--explain"]))["plan"].clone();
    assert_eq!(claude_plan["effort"], Value::Null);
    assert_eq!(claude_plan["max_comments"], Value::Null);
}

#[test]
fn comment_cap_lifts_on_large_diffs_and_respects_explicit_override_and_severity() {
    let tmp = fixture(None);
    let dir = tmp.path();
    let repo = dir.join("repo");
    let cfg = dir.join("config.toml");
    let base_cfg = fs::read_to_string(&cfg).unwrap();

    // 15 lines in one changed file so every finding has a verified inline source line.
    let mut lines = String::new();
    for i in 1..=15 {
        lines.push_str(&format!("value_{i} = compute({i})\n"));
    }
    fs::write(repo.join("rates.py"), lines).unwrap();
    git(&repo, &["commit", "-am", "Fifteen candidate lines"]);

    // Return findings in reverse severity order: 5 low, 5 medium, 4 high, 1 critical.
    let findings: Vec<Value> = (1..=15)
        .map(|i| {
            let severity = match i {
                1..=5 => "low",
                6..=10 => "medium",
                11..=14 => "high",
                _ => "critical",
            };
            let confidence = 0.80 + (i as f64) * 0.01;
            json!({
                "path": "rates.py",
                "line": i,
                "severity": severity,
                "confidence": confidence,
                "title": format!("Bug {i}"),
                "body": format!("Concrete failure on line {i}."),
                "source_line": format!("value_{i} = compute({i})"),
                "suggestion": null
            })
        })
        .collect();
    fs::write(
        dir.join("prompt.md.json"),
        json!({"summary": "Multiple issues", "verdict": "request_changes", "findings": findings})
            .to_string(),
    )
    .unwrap();

    // Small diff (1 file): default 10-comment cap keeps critical + high + medium and drops low.
    let small = success(check(dir, &[]));
    let items = small["items"].as_array().unwrap();
    let eligible: Vec<_> = items.iter().filter(|i| i["withheld"].is_null()).collect();
    let capped: Vec<_> = items
        .iter()
        .filter(|i| i["withheld"].as_str() == Some("Comment limit"))
        .collect();
    assert_eq!(eligible.len(), 10);
    assert_eq!(capped.len(), 5);
    assert!(eligible
        .iter()
        .all(|i| i["finding"]["severity"].as_str() != Some("low")));
    assert!(capped
        .iter()
        .all(|i| i["finding"]["severity"].as_str() == Some("low")));

    // Expand to 10 changed files (large diff): default cap lifts so all 15 findings survive.
    for i in 1..=9 {
        fs::write(repo.join(format!("mod_{i}.py")), format!("n = {i}\n")).unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "Expand to ten files"]);

    let large = success(check(dir, &[]));
    let large_items = large["items"].as_array().unwrap();
    assert_eq!(
        large_items
            .iter()
            .filter(|i| i["withheld"].is_null())
            .count(),
        15
    );

    // Explicit max_comments still applies on large diffs and preserves highest severities first.
    fs::write(&cfg, format!("{base_cfg}\nmax_comments = 5\n")).unwrap();
    assert_eq!(
        success(check(dir, &["--explain"]))["plan"]["max_comments"],
        json!(5)
    );
    let overridden = success(check(dir, &[]));
    let kept: Vec<_> = overridden["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["withheld"].is_null())
        .collect();
    assert_eq!(kept.len(), 5);
    assert!(kept
        .iter()
        .all(|i| matches!(i["finding"]["severity"].as_str(), Some("critical" | "high"))));
}
