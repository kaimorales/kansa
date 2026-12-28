#![cfg(unix)]

use std::{fs, path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.org",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn check_ordinary_shallow_history() {
    check_shallow(false);
}

#[test]
fn check_grafted_head_with_missing_parent_and_tagged_shallow_base() {
    check_shallow(true);
}

fn check_shallow(graft: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let seed = dir.join("seed");
    git(dir, &["init", "-b", "candidate", "seed"]);
    git(&seed, &["commit", "--allow-empty", "-m", "Root"]);
    for message in ["Base", "Intermediate", "Head"] {
        fs::write(seed.join("sample"), format!("{message}\n")).unwrap();
        git(&seed, &["add", "sample"]);
        git(&seed, &["commit", "-m", message]);
    }
    let oid = |rev| git(&seed, &["rev-parse", rev]).trim().to_owned();
    let head = oid("HEAD");
    let parent = oid("HEAD^");
    let base = oid("HEAD^^");
    git(&seed, &["tag", "review-base", &base]);
    let patch = git(&seed, &["diff", &base, &head]);
    assert!(patch.ends_with('\n'));
    fs::write(dir.join("expected.diff"), patch).unwrap();

    // Fetch only local objects, without configuring a remote.
    let repo = dir.join("repo");
    git(dir, &["init", "-b", "candidate", "repo"]);
    let run = |args: &[&str]| git(&repo, args);
    if graft {
        run(&[
            "fetch",
            "--depth=1",
            "../seed",
            "candidate",
            "tag",
            "review-base",
        ]);
    } else {
        run(&["fetch", "--depth=3", "--no-tags", "../seed", "candidate"]);
    }
    run(&["reset", "--hard", "FETCH_HEAD"]);
    let shallow = repo.join(".git/shallow");
    let base_ref = if graft {
        // Only the base stays shallow. Git must follow HEAD's graft instead
        // of trying to read its unavailable original parent.
        assert!(!run(&[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)"
        ])
        .lines()
        .any(|id| id == parent));
        fs::write(&shallow, format!("{base}\n")).unwrap();
        run(&["replace", "--graft", "HEAD", "review-base"]);
        "review-base"
    } else {
        &base
    };
    assert_eq!(run(&["remote"]), "");
    assert_eq!(run(&["rev-parse", "--is-shallow-repository"]), "true\n");
    let refs = run(&["show-ref"]);
    let boundary = fs::read(&shallow).unwrap();
    fs::write(repo.join("sample"), "Staged\n").unwrap();
    run(&["add", "sample"]);
    fs::write(repo.join("sample"), "Unstaged\n").unwrap();

    let reviewer = dir.join("review.sh");
    fs::write(
        &reviewer,
        r#"set -eu
test "$(git rev-parse HEAD)" = "$EXPECTED_HEAD"
test "$(git rev-parse --is-shallow-repository)" = true
test "$(git merge-base "$BASE_REF" HEAD)" = "$EXPECTED_BASE"
test "$(cat sample)" = Head
git diff "$BASE_REF...HEAD" -- > "$FIXTURE/observed.diff"
cmp "$FIXTURE/expected.diff" "$FIXTURE/observed.diff"
cmp "$FIXTURE/expected.diff" .verdict/pr.diff
echo '{"summary":"Checked shallow checkout","verdict":"approve","findings":[]}'
"#,
    )
    .unwrap();
    let cfg = dir.join("config.toml");
    fs::write(
        &cfg,
        format!(
            r#"[github]
owners = ["example"]
gh_bin = "no-such-gh-cli"
[reviewer]
backend = "custom"
model = "fixture"
custom_command = ["sh", {reviewer:?}]
"#
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_verdict"))
        .current_dir(&repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("FIXTURE", dir)
        .env("EXPECTED_HEAD", &head)
        .env("BASE_REF", base_ref)
        .env("EXPECTED_BASE", &base)
        .arg("--config")
        .arg(cfg)
        .args(["check", "--base", base_ref, "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let decision: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(decision["head"], head);
    assert_eq!(decision["summary"], "Checked shallow checkout");
    assert_eq!(run(&["show-ref"]), refs);
    assert_eq!(run(&["branch", "--show-current"]), "candidate\n");
    assert_eq!(fs::read(shallow).unwrap(), boundary);
    assert_eq!(run(&["show", ":sample"]), "Staged\n");
    assert_eq!(
        fs::read_to_string(repo.join("sample")).unwrap(),
        "Unstaged\n"
    );
    assert!(!repo.join(".verdict").exists());
}

#[test]
fn shallow_boundary_is_not_line_history_but_a_real_root_is() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let seed = dir.join("seed");
    git(dir, &["init", "-b", "main", "seed"]);
    for (message, body) in [
        ("Original price calculation", "    return qty * rate"),
        (
            "Explain the inputs",
            "    # Units sold\n    return qty * rate",
        ),
        (
            "Validate quantity",
            "    assert qty >= 0\n    return qty * rate",
        ),
        ("Use flat pricing", "    assert qty >= 0\n    return rate"),
    ] {
        fs::write(
            seed.join("price.py"),
            format!("def cost(qty, rate):\n{body}\n"),
        )
        .unwrap();
        git(&seed, &["add", "price.py"]);
        git(&seed, &["commit", "-m", message]);
    }
    git(
        dir,
        &["clone", "--no-local", "--depth=3", "seed", "partial"],
    );
    let cfg = dir.join("config.toml");
    fs::write(
        &cfg,
        "[github]\nowners=['example']\n[reviewer]\nbackend='agy'\nmodel='fixture'\n",
    )
    .unwrap();
    let evidence = |repo: &Path| {
        let output = Command::new(env!("CARGO_BIN_EXE_verdict"))
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("--config")
            .arg(&cfg)
            .args(["check", "--base", "HEAD^", "--explain", "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let decision: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        decision["plan"]["evidence"].as_str().unwrap().to_owned()
    };
    let complete = evidence(&seed);
    assert!(
        complete.contains("Lines introduced previously")
            && complete.contains("Original price calculation"),
        "{complete}"
    );
    let partial = evidence(&dir.join("partial"));
    assert!(partial.contains("Validate quantity"), "{partial}");
    assert!(!partial.contains("Explain the inputs"), "{partial}");
    assert!(
        !partial.contains("Lines introduced previously"),
        "{partial}"
    );
}
