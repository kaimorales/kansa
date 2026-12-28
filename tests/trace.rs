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
