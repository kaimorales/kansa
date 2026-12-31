#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn opencode_uses_checkout_stage_schema_and_model_and_reads_the_final_message() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let bin = dir.join("opencode");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
test "$PWD" = "$(pwd)"
test -s .kansa/pr.diff
test "$1 $2 $3 $4 $5 $6" = 'run --agent plan --format json --archived'
if test -e .kansa/candidates.json; then
    test "$#" = 6
else
    test "$7 $8" = '--model provider/model#high'
fi
cat > "$FIX/input"
grep -q 'pr.diff' "$FIX/input"
grep -q 'source_line' "$FIX/input"
cat <<'EOF'
{"type":"step_start","part":{"messageID":"first"}}
{"type":"text","part":{"messageID":"first","text":"checking"}}
{"type":"step_finish","part":{"messageID":"first","reason":"tool-calls"}}
{"type":"step_start","part":{"messageID":"last"}}
{"type":"text","part":{"messageID":"last","text":"{\"summary\":\"OK\","}}
{"type":"text","part":{"messageID":"last","text":"\"verdict\":\"approve\",\"findings\":[]}"}}
{"type":"step_finish","part":{"messageID":"last","reason":"stop"}}
EOF
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = dir.join("config.toml");
    fs::write(
        &cfg,
        format!(
            r#"
[github]
owners=['example']
[storage]
data_dir={dir:?}
[reviewer]
backend='opencode'
model='provider/model#high'
judge_model='default'
mode='verified'
"#
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null"
            ])
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["switch", "-q", "-c", "candidate"]);
    fs::write(dir.join("sample.py"), "print(42)\n").unwrap();
    git(&["add", "sample.py"]);
    git(&["commit", "-qm", "change"]);
    let result = Command::new(env!("CARGO_BIN_EXE_kansa"))
        .current_dir(&dir)
        .env("FIX", &dir)
        .env(
            "PATH",
            format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
        )
        .arg("--config")
        .arg(cfg)
        .args(["check", "--json"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let out: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(out["verdict"], "approve");
    assert!(fs::read_to_string(dir.join("input"))
        .unwrap()
        .contains("Verification pass"));
}
