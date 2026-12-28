#![cfg(unix)]

use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn fixture(mode: Option<&str>) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path();
    let repo = store.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&repo)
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
    };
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
    Command::new(env!("CARGO_BIN_EXE_verdict"))
        .current_dir(store.join("repo"))
        .env("FIX", store)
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
if [ -f .verdict/candidates.json ]; then
    cp .verdict/candidates.json "$FIX/evidence"
    echo "$model" > "$FIX/verifier"
    model=judge
fi
# An extra call must fail even if it produces an identical answer.
mkdir "$FIX/$model.called"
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
    assert!(question.contains("unresolved"));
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
    assert_eq!(out["verdict"], "approve");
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
