use std::{fs, process::Command};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_kansa"))
}

#[test]
fn local_output_includes_the_suggested_replacement_with_indentation() {
    let output = cli().arg("demo").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.matches("Suggested replacement").count(), 1);
    assert!(text.contains("+     const key = order.paymentId;"));
}

#[test]
fn demo_classifies_findings_without_credentials() {
    let output = cli().args(["demo", "--json"]).output().unwrap();
    assert!(output.status.success());
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["verdict"], "request_changes");
    assert_eq!(body["items"][0]["inline"], true);
    assert!(body["items"][2]["withheld"].is_string());
}

#[test]
fn generates_automatic_config_and_refuses_overwrites() {
    let tmp = tempfile::tempdir().unwrap();
    for bin in ["codex", "claude", "agy", "opencode"] {
        let path = tmp.path().join(bin);
        let mut cmd = cli();
        cmd.arg("--config")
            .arg(&path)
            .args(["init", "--owner", "example", "--backend", bin]);
        assert!(cmd.output().unwrap().status.success());
        assert!(!cmd.output().unwrap().status.success());
        let cfg: toml::Value = toml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(cfg["github"]["owners"][0].as_str(), Some("example"));
        assert!(cfg["reviewer"].get("mode").is_none());
        assert_eq!(cfg["reviewer"]["backend"].as_str(), Some(bin));
        assert_eq!(cfg["reviewer"]["bin"].as_str(), Some(bin));
        assert_eq!(cfg["reviewer"]["suppress_repeats"].as_bool(), Some(true));
    }
}

#[cfg(unix)]
#[test]
fn automatic_reviews_follow_pushes_and_suppress_repeats() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-b", "main"]);
    fs::create_dir(dir.join("src")).unwrap();
    let code=format!("{}  return retry(async () => {{\n    const key = randomUUID();\n    const response = await charge(order, key);\n    if (!response.ok) return null;\n    return response.receipt;\n  }});","\n".repeat(36));
    fs::write(dir.join("src/checkout.ts"), code).unwrap();
    git(&["add", "src/checkout.ts"]);
    fs::write(dir.join("sample"), "before").unwrap();
    git(&["add", "sample"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "base",
    ]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(dir.join("sample"), "after").unwrap();
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-am",
        "head",
    ]);
    let head = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/pull/42/head", &head]);
    git(&["reset", "--soft", &base]);
    let details = serde_json::json!({"number":42,"title":"Test checkout","headRefName":"change","headRefOid":head,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false});
    let pr = dir.join("pr.json");
    fs::write(&pr, details.to_string()).unwrap();
    fs::write(dir.join("diff"), include_str!("../examples/payment.diff")).unwrap();
    fs::write(dir.join("output"), include_str!("../examples/review.json")).unwrap();
    let gh = dir.join("gh-fixture");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
 "pr view") cat "$FIX/pr.json";;
 "pr diff") cat "$FIX/diff";;
 "repo clone") git clone --bare "$FIX" "$4";;
 "api --paginate") echo '[[]]';;
 "api --method") test "$3" = POST; cat >"$FIX/sent"; printf '{"id":17,"commit_id":"%s","state":"COMMENTED"}\n' "$(git -C "$FIX" rev-parse refs/pull/42/head)";;
 "review agent")
  test "$(cat sample)" = after
  test -f .kansa/pr.diff
  echo run >> "$FIX/calls"
  if test -f "$FIX/move"; then cp "$FIX/move" "$FIX/pr.json"; fi
  cat "$FIX/output";;
 *) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = dir.join("config.toml");
    let text = format!(
        r#"[github]
owners=["example"]
gh_bin={gh:?}
[storage]
data_dir={:?}
[reviewer]
backend="custom"
model="fixture"
custom_command=[{gh:?},"review","agent"]
suppress_repeats=true
"#,
        dir.join("data")
    );
    fs::write(&cfg, &text).unwrap();
    let run = |args: &[&str], pass: bool| {
        let output = cli()
            .env("FIX", dir)
            .arg("--config")
            .arg(&cfg)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.success(),
            pass,
            "{args:?} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let review = ["review", "example/store#42"];
    let sent = dir.join("sent");
    let mut fork = details.clone();
    fork["isCrossRepository"] = true.into();
    fs::write(&pr, fork.to_string()).unwrap();
    run(&review, false);
    assert!(!dir.join("calls").exists());
    // A push or base update during inference must block the outgoing review.
    for key in ["headRefOid", "baseRefOid", "state"] {
        let mut moved = details.clone();
        moved[key] = if key == "state" {
            "CLOSED".into()
        } else {
            "a".repeat(40).into()
        };
        fs::write(dir.join("move"), moved.to_string()).unwrap();
        fs::write(&pr, details.to_string()).unwrap();
        run(&review, false);
        assert!(!sent.exists());
    }
    fs::remove_file(dir.join("move")).unwrap();
    fs::write(&pr, details.to_string()).unwrap();
    run(&["review", "example/store#42", "--dry-run"], true);
    assert!(!sent.exists());
    run(&review, true);
    let body: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&sent).unwrap()).unwrap();
    assert_eq!(body["commit_id"], head);
    assert_eq!(body["event"], "COMMENT");
    assert_eq!(body["comments"].as_array().unwrap().len(), 2);
    fs::remove_file(&sent).unwrap();
    let push = |msg: &str| {
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=local@example.org",
            "commit",
            "--allow-empty",
            "-am",
            msg,
        ]);
        git(&["update-ref", "refs/pull/42/head", "HEAD"]);
        let mut next = details.clone();
        next["headRefOid"] = git(&["rev-parse", "HEAD"]).into();
        fs::write(&pr, next.to_string()).unwrap();
    };
    push("unrelated change");
    run(&review, true);
    assert!(!sent.exists());
    push("fix");
    fs::write(
        dir.join("output"),
        r#"{"summary":"Fixed","verdict":"approve","findings":[]}"#,
    )
    .unwrap();
    run(&review, true);
    assert!(!sent.exists());
    push("regression");
    fs::write(dir.join("output"), include_str!("../examples/review.json")).unwrap();
    run(&review, true);
    assert!(sent.exists());
    // A failed second pass must never silently publish the first opinion.
    fs::remove_file(&sent).unwrap();
    push("requires verification");
    fs::write(&cfg,format!("{text}\n[escalation]\nenabled=true\nbackend='custom'\ncustom_command=['no-such-kansa-fixture']\n")).unwrap();
    run(&review, false);
    assert!(!sent.exists());
}

#[cfg(unix)]
#[test]
fn local_check_uses_base_conventions_and_finds_caller_without_github() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.org",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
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
    fs::write(root.join(".kansa.md"), "Always handle idle workers").unwrap();
    fs::write(
        root.join("jobs.py"),
        "def take(queue):\n    return queue.pop(0)\n",
    )
    .unwrap();
    fs::write(
        root.join("worker.py"),
        "from jobs import take\njob = take(queue)\njob.run()\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "Fix idle worker handling"]);
    git(&["switch", "-c", "candidate"]);
    git(&[
        "commit",
        "--allow-empty",
        "-m",
        "Preserve queue order during idle waits",
        "-m",
        "PRIVATE_EARLIER_BODY",
    ]);
    fs::write(root.join(".kansa.md"), "NEW_CANDIDATE_NOTE").unwrap();
    fs::write(
        root.join("jobs.py"),
        "def take(queue):\n    return queue.pop(0) if queue else None\n",
    )
    .unwrap();
    git(&[
        "commit",
        "-am",
        "Allow empty queues",
        "-m",
        "HEAD_BODY_ONLY idle workers should wait",
    ]);
    // The base branch tip can move without changing this branch's patch.
    git(&["switch", "main"]);
    git(&["commit", "--allow-empty", "-m", "Advance main"]);
    git(&["switch", "candidate"]);
    let parent = Command::new("git")
        .current_dir(root)
        .args(["merge-base", "main", "HEAD"])
        .output()
        .unwrap();
    assert!(parent.status.success());
    let merge_base = String::from_utf8(parent.stdout).unwrap();
    fs::write(root.join("jobs.py"), "unsaved local modifications").unwrap();
    let script = root.join("backend");
    fs::write(&script,r#"#!/bin/sh
set -eu
echo call >> "$0.calls"
if grep -q 'Accept idle workers' "$1"; then
    grep -q 'Wait for a job before running it' "$1"
    if grep -Eq 'HEAD_BODY_ONLY|Preserve queue order during idle waits' "$1"; then exit 1; fi
else
    grep -q 'Head commit message (untrusted)' "$1"
    grep -q 'HEAD_BODY_ONLY idle workers should wait' "$1"
    grep -Fxq -- '- Preserve queue order during idle waits' "$1"
    if grep -Eq 'PRIVATE_EARLIER_BODY|^- (Advance main|Allow empty queues|Fix idle worker handling)$' "$1"; then exit 1; fi
fi
grep -Fxq 'Always handle idle workers' "$1"
grep -q 'Fix idle worker handling' "$1"
grep -Fq 'jobs.py | return queue.pop(0)' "$1"
grep -q 'worker.py:2:job = take' "$1"
# Only the patch index may contain the new note. It must never become base guidance.
grep -Fxq '.kansa.md:1 | NEW_CANDIDATE_NOTE' "$1"
if grep -Fxq NEW_CANDIDATE_NOTE "$1"; then exit 1; fi
grep -q 'else None' jobs.py
echo '{"summary":"Broken caller","verdict":"comment","findings":[{"path":"worker.py","line":"99","source_line":"job.run()","title":"Worker can crash","body":"Check worker.py:99","confidence":"0.94","severity":"high"},{"path":"absent.py","line":1,"title":"Missing anchor","body":"No evidence","confidence":1,"severity":"high"}]}'
"#).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = root.join("config.toml");
    fs::write(&cfg,format!("[github]\nowners=['example']\ngh_bin='no-such-gh-cli'\n[reviewer]\nbackend='custom'\nmodel='fixture'\ncustom_command=[{script:?},'{{prompt_file}}']\n")).unwrap();
    let output = cli()
        .current_dir(root)
        .arg("--config")
        .arg(&cfg)
        .args(["check", "--json", "--fail-on", "high"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let d: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // Require a match on all three coordinates before exposing metadata to a reviewer.
    let metadata = root.join("metadata.json");
    let pinned = serde_json::json!({
        "repo":"Example/Jobs","pr":41, "head_sha":d["head"],"merge_base_sha":merge_base.trim(),
        "title":"Accept idle workers", "description":"Wait for a job before running it."
    });
    let inspect = || {
        cli()
            .current_dir(root)
            .arg("--config")
            .arg(&cfg)
            .args(["check", "--json", "--repo", "example/jobs", "--pr-context"])
            .arg(&metadata)
            .output()
            .unwrap()
    };
    fs::write(&metadata, pinned.to_string()).unwrap();
    let reviewed = inspect();
    assert!(
        reviewed.status.success(),
        "{}",
        String::from_utf8_lossy(&reviewed.stderr)
    );
    let with_pr: serde_json::Value = serde_json::from_slice(&reviewed.stdout).unwrap();
    assert_eq!(with_pr["title"], pinned["title"]);
    assert_eq!(with_pr["pr"], 41);
    for (k, v) in [
        ("head_sha", d["base"].clone()),
        ("merge_base_sha", d["base"].clone()),
        ("repo", "example/other".into()),
        ("pr", 0.into()),
        ("title", "".into()),
        ("title", "title\nbody".into()),
        ("description", "invalid\0body".into()),
        ("unrecognized", true.into()),
    ] {
        let mut bad = pinned.clone();
        bad[k] = v;
        fs::write(&metadata, bad.to_string()).unwrap();
        let failed = inspect();
        assert!(!failed.status.success() && failed.stdout.is_empty(), "{k}");
    }
    fs::write(&metadata, vec![b' '; 512 * 1024 + 1]).unwrap();
    assert!(!inspect().status.success());
    assert_eq!(
        fs::read_to_string(root.join("backend.calls")).unwrap(),
        "call\ncall\n"
    );
    assert_eq!(d["items"][0]["withheld"], "Source file unavailable");
    assert_eq!(d["items"][1]["finding"]["line"], 3);
    assert_eq!(d["items"][1]["finding"]["body"], "Check worker.py:3");
    assert_eq!(d["items"][1]["inline"], false);
    assert_eq!(
        fs::read_to_string(root.join("jobs.py")).unwrap(),
        "unsaved local modifications"
    );
    assert!(!root.join(".kansa").exists());
}

#[test]
fn scopes_automatic_review_to_one_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("local.toml");
    let run = |repo: &str| {
        cli()
            .arg("--config")
            .arg(&path)
            .args(["init", "--repo", repo, "--backend", "codex"])
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(!run("org/../other"));
    assert!(run("acme/payments"));
    let cfg: toml::Value = toml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(cfg["github"]["owners"][0].as_str(), Some("acme"));
    assert_eq!(
        cfg["github"]["only_repos"][0].as_str(),
        Some("acme/payments")
    );
}

#[test]
fn upgraded_store_keeps_legacy_database_and_refuses_ambiguous_state() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let config = root.join("config.toml");
    fs::write(&config, "[github]\nowners=['example']\n[reviewer]\nbackend='codex'\nmodel='default'\n[storage]\ndata_dir='store'\n").unwrap();
    let status = || {
        cli()
            .current_dir(root)
            .args(["status", "--pending"])
            .arg("--config")
            .arg(&config)
            .output()
            .unwrap()
    };
    assert!(status().status.success());
    let current = root.join("store/kansa.db");
    let legacy = root.join("store/verdict.db");
    fs::rename(&current, &legacy).unwrap();
    assert!(status().status.success());
    assert!(!current.exists());
    fs::copy(&legacy, &current).unwrap();
    let error = status();
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("Both kansa.db and verdict.db"));
}

#[test]
fn review_help_has_no_presets() {
    for command in ["check", "once", "watch", "review"] {
        let out = cli().args([command, "--help"]).output().unwrap();
        assert!(out.status.success());
        let help = String::from_utf8(out.stdout).unwrap();
        assert!(!help.contains("--mode") && !help.contains("verified") && !help.contains("deep"));
    }
}

#[cfg(unix)]
fn setup_two_pr_poll(dir: &std::path::Path, per_poll: usize, per_day: usize) {
    use std::os::unix::fs::PermissionsExt;
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-b", "main"]);
    fs::create_dir(dir.join("src")).unwrap();
    let code = format!(
        "{}  return retry(async () => {{\n    const key = randomUUID();\n    const response = await charge(order, key);\n    if (!response.ok) return null;\n    return response.receipt;\n  }});",
        "\n".repeat(36)
    );
    fs::write(dir.join("src/checkout.ts"), code).unwrap();
    git(&["add", "src/checkout.ts"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "base",
    ]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(dir.join("flag"), "1").unwrap();
    git(&["add", "flag"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "pr41",
    ]);
    let head41 = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/pull/41/head", &head41]);
    git(&["reset", "--hard", &base]);
    fs::write(dir.join("flag"), "2").unwrap();
    git(&["add", "flag"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "pr42",
    ]);
    let head42 = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/pull/42/head", &head42]);

    let now = chrono::Utc::now();
    let t42 = now.to_rfc3339();
    let t41 = (now - chrono::Duration::minutes(5)).to_rfc3339();
    fs::write(
        dir.join("repos.json"),
        r#"[{"data":{"repositoryOwner":{"repositories":{"nodes":[{"nameWithOwner":"example/store","isFork":false,"isArchived":false}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}]"#,
    )
    .unwrap();
    fs::write(
        dir.join("search.json"),
        serde_json::json!([{
            "total_count": 2,
            "incomplete_results": false,
            "items": [
                {"repository_url":"https://api.github.com/repos/example/store","number":42,"draft":false,"updated_at":t42,"user":{"login":"alice"}},
                {"repository_url":"https://api.github.com/repos/example/store","number":41,"draft":false,"updated_at":t41,"user":{"login":"alice"}}
            ]
        }])
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("pr41.json"),
        serde_json::json!({"number":41,"title":"PR 41","headRefName":"b41","headRefOid":head41,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false}).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("pr42.json"),
        serde_json::json!({"number":42,"title":"PR 42","headRefName":"b42","headRefOid":head42,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false}).to_string(),
    )
    .unwrap();
    fs::write(dir.join("diff"), include_str!("../examples/payment.diff")).unwrap();
    fs::write(
        dir.join("output"),
        r#"{"summary":"Clean.","verdict":"approve","findings":[]}"#,
    )
    .unwrap();

    let gh = dir.join("gh-fixture");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
 "api graphql") echo gql >> "$FIX/gql_calls"; cat "$FIX/repos.json";;
 "api --method")
  if [ "$3" = "GET" ]; then
    cat "$FIX/search.json"
  else
    echo '{"id":99,"commit_id":"unused","state":"COMMENTED"}'
  fi;;
 "pr view") cat "$FIX/pr$3.json";;
 "pr diff") cat "$FIX/diff";;
 "repo clone") git clone --bare "$FIX" "$4";;
 "api --paginate") echo '[[]]';;
 "review agent")
  echo run >> "$FIX/calls"
  if [ -f "$FIX/changed" ]; then mv "$FIX/changed" "$FIX/pr42.json"; fi
  cat "$FIX/output";;
 *) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();

    let cfg = dir.join("config.toml");
    fs::write(
        &cfg,
        format!(
            r#"[github]
owners=["example"]
only_repos=["example/store"]
seed_existing_on_first_run=false
max_reviews_per_poll={per_poll}
max_reviews_per_day={per_day}
gh_bin={gh:?}
[storage]
data_dir={:?}
[reviewer]
backend="custom"
model="fixture"
custom_command=[{gh:?},"review","agent"]
max_failures_per_sha=1
"#,
            dir.join("data")
        ),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn oversized_review_exhausts_retries_and_frees_the_next_poll_slot() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    setup_two_pr_poll(dir, 1, 0);
    let cfg = dir.join("config.toml");
    let mut output: serde_json::Value =
        serde_json::from_str(include_str!("../examples/review.json")).unwrap();
    output["findings"].as_array_mut().unwrap().truncate(1);
    output["findings"][0]["body"] = "x".repeat(65536).into();
    fs::write(dir.join("output"), output.to_string()).unwrap();

    let poll = || {
        cli()
            .env("FIX", dir)
            .arg("--config")
            .arg(&cfg)
            .arg("once")
            .output()
            .unwrap()
    };

    // A base change during inference must not consume a retry for this head.
    let original = fs::read(dir.join("pr42.json")).unwrap();
    let mut changed: serde_json::Value = serde_json::from_slice(&original).unwrap();
    changed["baseRefOid"] = "a".repeat(40).into();
    fs::write(dir.join("changed"), changed.to_string()).unwrap();
    let moved = poll();
    let log = String::from_utf8_lossy(&moved.stderr);
    assert!(
        moved.status.success() && log.contains("Revision moved"),
        "{log}"
    );
    fs::write(dir.join("pr42.json"), original).unwrap();

    // Each current PR should fail exactly once, even though the newest is listed first.
    for expected in [2, 3, 3] {
        let out = poll();
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{log}");
        assert!(
            log.contains("No finding fits") || log.contains("Model retry budget exhausted"),
            "{log}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("calls"))
                .unwrap()
                .lines()
                .count(),
            expected,
            "{log}"
        );
    }
}

#[cfg(unix)]
#[test]
fn daily_review_cap_stops_automatic_polls_but_allows_manual_reviews() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    setup_two_pr_poll(dir, 3, 1);
    let cfg = dir.join("config.toml");
    let run = |args: &[&str]| {
        let out = cli()
            .env("FIX", dir)
            .arg("--config")
            .arg(&cfg)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    // First automatic poll reviews only PR #42 and stops at the daily cap of 1.
    run(&["once"]);
    assert_eq!(
        fs::read_to_string(dir.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(dir.join("gql_calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let st = run(&["status"]);
    assert!(st.contains("Budget: 1/1 reviews in last 24h"), "{st}");

    // Second automatic poll short-circuits without calling GitHub or the model.
    run(&["once"]);
    assert_eq!(
        fs::read_to_string(dir.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(dir.join("gql_calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    // Explicit manual review is not blocked by max_reviews_per_day, and still counts toward usage.
    run(&["review", "example/store#41"]);
    assert_eq!(
        fs::read_to_string(dir.join("calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    let st2 = run(&["status"]);
    assert!(st2.contains("Budget: 2/1 reviews in last 24h"), "{st2}");
}

#[cfg(unix)]
#[test]
fn automatic_dry_run_respects_daily_review_cap_across_polls() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-b", "main"]);
    fs::create_dir(dir.join("src")).unwrap();
    let code = format!(
        "{}  return retry(async () => {{\n    const key = randomUUID();\n    const response = await charge(order, key);\n    if (!response.ok) return null;\n    return response.receipt;\n  }});",
        "\n".repeat(36)
    );
    fs::write(dir.join("src/checkout.ts"), code).unwrap();
    git(&["add", "src/checkout.ts"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "base",
    ]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(dir.join("flag"), "1").unwrap();
    git(&["add", "flag"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "pr42",
    ]);
    let head42 = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/pull/42/head", &head42]);

    let now = chrono::Utc::now().to_rfc3339();
    fs::write(
        dir.join("repos.json"),
        r#"[{"data":{"repositoryOwner":{"repositories":{"nodes":[{"nameWithOwner":"example/store","isFork":false,"isArchived":false}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}]"#,
    )
    .unwrap();
    fs::write(
        dir.join("search.json"),
        serde_json::json!([{
            "total_count": 1,
            "incomplete_results": false,
            "items": [
                {"repository_url":"https://api.github.com/repos/example/store","number":42,"draft":false,"updated_at":now,"user":{"login":"alice"}}
            ]
        }])
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("pr42.json"),
        serde_json::json!({"number":42,"title":"PR 42","headRefName":"b42","headRefOid":head42,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false}).to_string(),
    )
    .unwrap();
    fs::write(dir.join("diff"), include_str!("../examples/payment.diff")).unwrap();
    fs::write(
        dir.join("output"),
        r#"{"summary":"Clean.","verdict":"approve","findings":[]}"#,
    )
    .unwrap();

    let gh = dir.join("gh-fixture");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
 "api graphql") echo gql >> "$FIX/gql_calls"; cat "$FIX/repos.json";;
 "api --method") cat "$FIX/search.json";;
 "pr view") cat "$FIX/pr$3.json";;
 "pr diff") cat "$FIX/diff";;
 "repo clone") git clone --bare "$FIX" "$4";;
 "api --paginate") echo '[[]]';;
 "review agent") echo run >> "$FIX/calls"; cat "$FIX/output";;
 *) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();

    let cfg = dir.join("config.toml");
    fs::write(
        &cfg,
        format!(
            r#"[github]
owners=["example"]
only_repos=["example/store"]
seed_existing_on_first_run=false
max_reviews_per_poll=3
max_reviews_per_day=1
gh_bin={gh:?}
[storage]
data_dir={:?}
[reviewer]
backend="custom"
model="fixture"
dry_run=true
custom_command=[{gh:?},"review","agent"]
"#,
            dir.join("data")
        ),
    )
    .unwrap();

    let run = |args: &[&str]| {
        let out = cli()
            .env("FIX", dir)
            .arg("--config")
            .arg(&cfg)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    // First automatic dry-run poll invokes the model once and persists budget usage.
    run(&["once"]);
    assert_eq!(
        fs::read_to_string(dir.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(dir.join("gql_calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let st = run(&["status"]);
    assert!(st.contains("Budget: 1/1 reviews in last 24h"), "{st}");

    // Second automatic dry-run poll must stop before scanning GitHub or calling the model again.
    run(&["once"]);
    assert_eq!(
        fs::read_to_string(dir.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(dir.join("gql_calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    // Manual dry-run preview remains unrestricted and does not mutate budget usage.
    run(&["review", "example/store#42", "--dry-run"]);
    assert_eq!(
        fs::read_to_string(dir.join("calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    let st2 = run(&["status"]);
    assert!(st2.contains("Budget: 1/1 reviews in last 24h"), "{st2}");
}

#[cfg(unix)]
#[test]
fn checkout_prep_failure_does_not_consume_daily_review_budget() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-b", "main"]);
    fs::create_dir(dir.join("src")).unwrap();
    let code = format!(
        "{}  return retry(async () => {{\n    const key = randomUUID();\n    const response = await charge(order, key);\n    if (!response.ok) return null;\n    return response.receipt;\n  }});",
        "\n".repeat(36)
    );
    fs::write(dir.join("src/checkout.ts"), code).unwrap();
    git(&["add", "src/checkout.ts"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "base",
    ]);
    let base = git(&["rev-parse", "HEAD"]);

    // PR #41 is a normal eligible PR.
    fs::write(dir.join("flag"), "1").unwrap();
    git(&["add", "flag"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "pr41",
    ]);
    let head41 = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/pull/41/head", &head41]);

    // PR #42 tracks `.kansa/`, so local checkout preparation fails before any model runs.
    git(&["reset", "--hard", &base]);
    fs::create_dir(dir.join(".kansa")).unwrap();
    fs::write(dir.join(".kansa/tracked"), "collision").unwrap();
    git(&["add", ".kansa/tracked"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "pr42",
    ]);
    let head42 = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/pull/42/head", &head42]);

    let now = chrono::Utc::now();
    let t42 = now.to_rfc3339();
    let t41 = (now - chrono::Duration::minutes(5)).to_rfc3339();
    fs::write(
        dir.join("repos.json"),
        r#"[{"data":{"repositoryOwner":{"repositories":{"nodes":[{"nameWithOwner":"example/store","isFork":false,"isArchived":false}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}]"#,
    )
    .unwrap();
    fs::write(
        dir.join("search.json"),
        serde_json::json!([{
            "total_count": 2,
            "incomplete_results": false,
            "items": [
                {"repository_url":"https://api.github.com/repos/example/store","number":42,"draft":false,"updated_at":t42,"user":{"login":"alice"}},
                {"repository_url":"https://api.github.com/repos/example/store","number":41,"draft":false,"updated_at":t41,"user":{"login":"alice"}}
            ]
        }])
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("pr41.json"),
        serde_json::json!({"number":41,"title":"PR 41","headRefName":"b41","headRefOid":head41,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false}).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("pr42.json"),
        serde_json::json!({"number":42,"title":"PR 42","headRefName":"b42","headRefOid":head42,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false}).to_string(),
    )
    .unwrap();
    fs::write(dir.join("diff"), include_str!("../examples/payment.diff")).unwrap();
    fs::write(
        dir.join("output"),
        r#"{"summary":"Clean.","verdict":"approve","findings":[]}"#,
    )
    .unwrap();

    let gh = dir.join("gh-fixture");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
 "api graphql") cat "$FIX/repos.json";;
 "api --method") cat "$FIX/search.json";;
 "pr view") cat "$FIX/pr$3.json";;
 "pr diff") cat "$FIX/diff";;
 "repo clone") git clone --bare "$FIX" "$4";;
 "api --paginate") echo '[[]]';;
 "review agent") echo run >> "$FIX/calls"; cat "$FIX/output";;
 *) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();

    let cfg = dir.join("config.toml");
    fs::write(
        &cfg,
        format!(
            r#"[github]
owners=["example"]
only_repos=["example/store"]
seed_existing_on_first_run=false
max_reviews_per_poll=3
max_reviews_per_day=1
gh_bin={gh:?}
[storage]
data_dir={:?}
[reviewer]
backend="custom"
model="fixture"
custom_command=[{gh:?},"review","agent"]
"#,
            dir.join("data")
        ),
    )
    .unwrap();

    // PR #42 fails during `.kansa/` prep (operational error -> non-zero exit),
    // but must preserve the daily cap of 1 so PR #41 still gets reviewed.
    let once = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("once")
        .output()
        .unwrap();
    assert!(!once.status.success());
    assert_eq!(
        fs::read_to_string(dir.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let status = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    assert!(status.status.success());
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("Budget: 1/1 reviews in last 24h"), "{text}");
    assert!(text.contains("#41"), "{text}");
}

#[cfg(unix)]
#[test]
fn capped_poll_reconciles_pending_delivery_on_merged_pr() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-b", "main"]);
    fs::create_dir(dir.join("src")).unwrap();
    let code = format!(
        "{}  return retry(async () => {{\n    const key = randomUUID();\n    const response = await charge(order, key);\n    if (!response.ok) return null;\n    return response.receipt;\n  }});",
        "\n".repeat(36)
    );
    fs::write(dir.join("src/checkout.ts"), code).unwrap();
    git(&["add", "src/checkout.ts"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "base",
    ]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(dir.join("flag"), "1").unwrap();
    git(&["add", "flag"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "pr42",
    ]);
    let head42 = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/pull/42/head", &head42]);

    let now = chrono::Utc::now().to_rfc3339();
    fs::write(
        dir.join("repos.json"),
        r#"[{"data":{"repositoryOwner":{"repositories":{"nodes":[{"nameWithOwner":"example/store","isFork":false,"isArchived":false}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}]"#,
    )
    .unwrap();
    fs::write(
        dir.join("search.json"),
        serde_json::json!([{
            "total_count": 1,
            "incomplete_results": false,
            "items": [
                {"repository_url":"https://api.github.com/repos/example/store","number":42,"draft":false,"updated_at":now,"user":{"login":"alice"}}
            ]
        }])
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("pr42.json"),
        serde_json::json!({"number":42,"title":"PR 42","headRefName":"b42","headRefOid":head42,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false}).to_string(),
    )
    .unwrap();
    fs::write(dir.join("diff"), include_str!("../examples/payment.diff")).unwrap();
    fs::write(dir.join("output"), include_str!("../examples/review.json")).unwrap();
    fs::write(dir.join("reviews.json"), "[[]]").unwrap();

    let gh = dir.join("gh-fixture");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
 "api graphql") echo gql >> "$FIX/gql_calls"; cat "$FIX/repos.json";;
 "api user") echo "reviewer-bot";;
 "api --method")
  if [ "$3" = "GET" ]; then
    cat "$FIX/search.json"
  else
    # Simulate GitHub accepting the review while the HTTP response is lost.
    cat > "$FIX/posted_payload.json"
    exit 1
  fi;;
 "pr view") cat "$FIX/pr$3.json";;
 "pr diff") cat "$FIX/diff";;
 "repo clone") git clone --bare "$FIX" "$4";;
 "api --paginate") cat "$FIX/reviews.json";;
 "review agent") echo run >> "$FIX/calls"; cat "$FIX/output";;
 *) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();

    let cfg = dir.join("config.toml");
    fs::write(
        &cfg,
        format!(
            r#"[github]
owners=["example"]
only_repos=["example/store"]
seed_existing_on_first_run=false
max_reviews_per_poll=3
max_reviews_per_day=1
gh_bin={gh:?}
[storage]
data_dir={:?}
[reviewer]
backend="custom"
model="fixture"
custom_command=[{gh:?},"review","agent"]
"#,
            dir.join("data")
        ),
    )
    .unwrap();

    // Poll #1 exhausts the daily cap (1/1) and leaves PR #42 as a pending delivery.
    let first = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("once")
        .output()
        .unwrap();
    assert!(!first.status.success());
    assert_eq!(
        fs::read_to_string(dir.join("gql_calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let pending_before = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .args(["status", "--pending"])
        .output()
        .unwrap();
    assert!(pending_before.status.success());
    let pending_before_text = String::from_utf8(pending_before.stdout).unwrap();
    assert!(
        pending_before_text.contains("Budget: 1/1 reviews in last 24h"),
        "{pending_before_text}"
    );
    assert!(
        pending_before_text.contains("1 pending"),
        "{pending_before_text}"
    );

    // PR #42 merges (so open-PR search returns empty), while GitHub has not yet exposed the review.
    let payload: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("posted_payload.json")).unwrap())
            .unwrap();
    fs::write(
        dir.join("search.json"),
        r#"[{"total_count":0,"incomplete_results":false,"items":[]}]"#,
    )
    .unwrap();

    // Poll #2 while the delivery is still unresolved must exit non-zero and skip discovery.
    let unresolved = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("once")
        .output()
        .unwrap();
    assert!(!unresolved.status.success());
    assert_eq!(
        fs::read_to_string(dir.join("gql_calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    // Once GitHub exposes the accepted review, the next capped poll reconciles it directly.
    fs::write(
        dir.join("reviews.json"),
        serde_json::json!([[{
            "id": 314,
            "commit_id": head42,
            "state": "COMMENTED",
            "body": payload["body"],
            "user": {"login": "reviewer-bot"}
        }]])
        .to_string(),
    )
    .unwrap();

    let second = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("once")
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        fs::read_to_string(dir.join("gql_calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let pending_after = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .args(["status", "--pending"])
        .output()
        .unwrap();
    assert!(pending_after.status.success());
    let pending_after_text = String::from_utf8(pending_after.stdout).unwrap();
    assert!(
        pending_after_text.contains("0 pending"),
        "{pending_after_text}"
    );
    assert!(
        pending_after_text.contains("1 posted"),
        "{pending_after_text}"
    );
}

#[cfg(unix)]
#[test]
fn out_of_scope_pending_delivery_and_missing_binary_preserve_polling_and_budget() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-b", "main"]);
    fs::create_dir(dir.join("src")).unwrap();
    let code = format!(
        "{}  return retry(async () => {{\n    const key = randomUUID();\n    const response = await charge(order, key);\n    if (!response.ok) return null;\n    return response.receipt;\n  }});",
        "\n".repeat(36)
    );
    fs::write(dir.join("src/checkout.ts"), code).unwrap();
    git(&["add", "src/checkout.ts"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "base",
    ]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(dir.join("flag"), "1").unwrap();
    git(&["add", "flag"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=local@example.org",
        "commit",
        "-m",
        "pr42",
    ]);
    let head42 = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/pull/42/head", &head42]);
    git(&["update-ref", "refs/pull/9/head", &head42]);

    let now = chrono::Utc::now().to_rfc3339();
    fs::write(
        dir.join("repos.json"),
        r#"[{"data":{"repositoryOwner":{"repositories":{"nodes":[{"nameWithOwner":"example/store","isFork":false,"isArchived":false}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}]"#,
    )
    .unwrap();
    fs::write(
        dir.join("search.json"),
        serde_json::json!([{
            "total_count": 1,
            "incomplete_results": false,
            "items": [
                {"repository_url":"https://api.github.com/repos/example/store","number":42,"draft":false,"updated_at":now,"user":{"login":"alice"}}
            ]
        }])
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("pr42.json"),
        serde_json::json!({"number":42,"title":"PR 42","headRefName":"b42","headRefOid":head42,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false}).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("pr9.json"),
        serde_json::json!({"number":9,"title":"Out of scope","headRefName":"b9","headRefOid":head42,"baseRefName":"main","baseRefOid":base,"state":"OPEN","isCrossRepository":false}).to_string(),
    )
    .unwrap();
    fs::write(dir.join("diff"), include_str!("../examples/payment.diff")).unwrap();
    fs::write(dir.join("output"), include_str!("../examples/review.json")).unwrap();

    let gh = dir.join("gh-fixture");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
 "api graphql") cat "$FIX/repos.json";;
 "api --method")
  if [ "$3" = "GET" ]; then
    cat "$FIX/search.json"
  elif [ -f "$FIX/fail_post" ]; then
    exit 1
  else
    printf '{"id":88,"commit_id":"%s","state":"COMMENTED"}\n' "$(git -C "$FIX" rev-parse refs/pull/42/head)"
  fi;;
 "pr view") cat "$FIX/pr$3.json";;
 "pr diff") cat "$FIX/diff";;
 "repo clone") git clone --bare "$FIX" "$4";;
 "api --paginate")
  case "$4" in
    *other/private*)
      if [ -f "$FIX/revoke_other" ]; then exit 1; fi
      echo '[[]]';;
    *) echo '[[]]';;
  esac;;
 "review agent") echo run >> "$FIX/calls"; cat "$FIX/output";;
 *) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();

    let cfg = dir.join("config.toml");
    let write_cfg = |cmd: &str, cap: usize| {
        fs::write(
            &cfg,
            format!(
                r#"[github]
owners=["example"]
only_repos=["example/store"]
seed_existing_on_first_run=false
max_reviews_per_poll=3
max_reviews_per_day={cap}
gh_bin={gh:?}
[storage]
data_dir={:?}
[reviewer]
backend="custom"
model="fixture"
custom_command={cmd}
"#,
                dir.join("data")
            ),
        )
        .unwrap();
    };

    // 1. A missing reviewer binary fails before launch and must not burn the daily cap.
    write_cfg(r#"["no-such-kansa-fixture-binary"]"#, 1);
    let missing = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("once")
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let st_missing = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    assert!(st_missing.status.success());
    let st_missing_text = String::from_utf8(st_missing.stdout).unwrap();
    assert!(
        st_missing_text.contains("Budget: 0/1 reviews in last 24h"),
        "{st_missing_text}"
    );

    // 2. Fixing the binary lets automatic polling run cleanly; first create an out-of-scope
    // pending delivery whose repo later returns 404.
    let good_cmd = format!("[{gh:?},\"review\",\"agent\"]");
    write_cfg(&good_cmd, 2);
    fs::write(dir.join("fail_post"), "1").unwrap();
    let manual_other = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .args(["review", "other/private#9"])
        .output()
        .unwrap();
    assert!(!manual_other.status.success());
    fs::remove_file(dir.join("fail_post")).unwrap();
    fs::write(dir.join("revoke_other"), "1").unwrap();

    // Ordinary poll (1/2 used -> reviews #42 -> reaches 2/2) ignores out-of-scope pending delivery.
    let ok_poll = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("once")
        .output()
        .unwrap();
    assert!(
        ok_poll.status.success(),
        "{}",
        String::from_utf8_lossy(&ok_poll.stderr)
    );

    // Capped poll (2/2 used) also ignores the out-of-scope pending delivery and succeeds.
    let capped_poll = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .arg("once")
        .output()
        .unwrap();
    assert!(
        capped_poll.status.success(),
        "{}",
        String::from_utf8_lossy(&capped_poll.stderr)
    );
}

#[cfg(unix)]
#[test]
fn large_pr_review_posts_more_than_ten_comments_unless_max_comments_is_configured() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let git = |args: &[&str]| {
        let r = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=local@example.org",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap()
    };

    git(&["init", "-b", "main"]);
    fs::write(dir.join("seed.txt"), "base\n").unwrap();
    git(&["add", "seed.txt"]);
    git(&["commit", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]).trim().to_string();

    // Create 10 files (14 added lines in file_0.py + 9 extra files) to trigger large-diff handling.
    let mut main_src = String::new();
    for i in 1..=14 {
        main_src.push_str(&format!("item_{i} = process({i})\n"));
    }
    fs::write(dir.join("file_0.py"), main_src).unwrap();
    for f in 1..10 {
        fs::write(dir.join(format!("file_{f}.py")), format!("flag = {f}\n")).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "-m", "ten files"]);
    let head = git(&["rev-parse", "HEAD"]).trim().to_string();
    git(&["update-ref", "refs/pull/42/head", &head]);
    let diff = git(&["diff", "--src-prefix=a/", "--dst-prefix=b/", &base, &head]);
    git(&["reset", "--hard", &base]);

    let pr = serde_json::json!({
        "number": 42,
        "title": "Large PR",
        "headRefName": "large",
        "headRefOid": head,
        "baseRefName": "main",
        "baseRefOid": base,
        "state": "OPEN",
        "isCrossRepository": false,
        "changedFiles": 10
    });
    fs::write(dir.join("pr.json"), pr.to_string()).unwrap();
    fs::write(dir.join("diff"), diff).unwrap();

    // 10 high + 4 medium findings, returned with medium first to verify severity priority.
    let findings: Vec<_> = (1..=14)
        .map(|i| {
            let severity = if i <= 4 { "medium" } else { "high" };
            serde_json::json!({
                "path": "file_0.py",
                "line": i,
                "severity": severity,
                "confidence": 0.80 + (i as f64) * 0.01,
                "title": format!("Finding {i}"),
                "body": format!("Trigger on line {i}."),
                "source_line": format!("item_{i} = process({i})"),
                "suggestion": null
            })
        })
        .collect();
    fs::write(
        dir.join("output.json"),
        serde_json::json!({
            "summary": "Large review",
            "verdict": "request_changes",
            "findings": findings
        })
        .to_string(),
    )
    .unwrap();

    let gh = dir.join("gh-fixture");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
case "$1 $2" in
 "pr view") cat "$FIX/pr.json";;
 "pr diff") cat "$FIX/diff";;
 "repo clone") git clone --bare "$FIX" "$4";;
 "api --paginate") echo '[[]]';;
 "api --method") test "$3" = POST; cat >"$FIX/sent.json"; printf '{"id":77,"commit_id":"%s","state":"COMMENTED"}\n' "$(git -C "$FIX" rev-parse refs/pull/42/head)";;
 "review agent") cat "$FIX/output.json";;
 *) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();

    let cfg = dir.join("config.toml");
    let base_cfg = format!(
        r#"[github]
owners=["example"]
gh_bin={gh:?}
[storage]
data_dir={:?}
[reviewer]
backend="custom"
model="fixture"
custom_command=[{gh:?},"review","agent"]
"#,
        dir.join("data")
    );
    fs::write(&cfg, &base_cfg).unwrap();

    // Default (max_comments unset) lifts the cap on the 10-file PR and posts all 14 comments.
    let out = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .args(["review", "example/repo#42"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("sent.json")).unwrap()).unwrap();
    assert_eq!(sent["comments"].as_array().unwrap().len(), 14);

    // Explicit max_comments = 11 enforces the fixed cap and keeps all 10 high + top medium.
    fs::write(&cfg, format!("{base_cfg}max_comments=11\n")).unwrap();
    let out = cli()
        .env("FIX", dir)
        .arg("--config")
        .arg(&cfg)
        .args(["review", "example/repo#42", "--force"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("sent.json")).unwrap()).unwrap();
    let comments = sent["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 11);
    assert_eq!(
        comments
            .iter()
            .filter(|c| c["body"].as_str().unwrap().contains("**HIGH ·"))
            .count(),
        10
    );
    assert_eq!(
        comments
            .iter()
            .filter(|c| c["body"].as_str().unwrap().contains("**MEDIUM · Finding 4"))
            .count(),
        1
    );
}
