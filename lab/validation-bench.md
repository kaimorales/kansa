# Run Kansa on Validation Bench

Run the [Harbor reviewer](kansa_reviewer.py) from the root of a [Validation Bench v0.1 checkout](https://github.com/greptileai/validation-bench/tree/96e5d54709397244b9b21899fdb4e7fa8e823dd3). These commands assume Kansa is checked out next to it at `../kansa`.

Use Python 3.12+ and Docker with BuildKit and Compose. Skip this install if you already have the benchmark's harness and judge active.

```sh
python3.12 -m venv .venv
. .venv/bin/activate
python -m pip install ./harness ./judge
```

Set `OPENAI_API_KEY` for Codex and `ANTHROPIC_API_KEY` for Greptile's grader in your shell. Both can incur charges. To inspect the job without building or calling either provider, append `--print-config`.

**Try one PR**

```sh
../kansa/lab/validation-bench tasks/validation-bench-assistant-ui-assistant-ui-6534-dfe9a63 --job-name kansa-one
```

**Run all 168 PRs three times and judge unmatched comments**

```sh
../kansa/lab/validation-bench tasks --job-name kansa-full -k 3 -n 8
validation-bench-judge jobs/kansa-full --tasks tasks
```

## What runs

The [launcher](validation-bench) builds the current Kansa source once per job with the locked dependencies. To reuse a build, set `KANSA_BIN` to a Linux executable compatible with the task image's architecture and Debian Bookworm. Harbor uploads the binary, review inputs and token counter into each sandbox. The task keeps its network allowlist. Codex runs read-only with web search disabled. No GitHub login or Kansa setup is needed.

The [job settings](validation-bench.yaml) select Standard with GPT-6.2 Astra at high effort, rising to xhigh on large diffs. GPT-6.2 Sol at high runs only if Astra returns no findings. Each call gets 900 seconds. The diff size filter is disabled and Kansa's default comment limits apply. To test fixed effort, append `--ak adaptive_effort=false`. To change the primary model, edit `model_name` in the job file. Use an explicit verifier model name or remove `judge_model` for a single pass. Use a distinct job name for each configuration.

Kansa checks the snapshot head and tagged merge base against the PR metadata before calling Codex. The grader receives the original PR base tip and all visible findings in `/logs/artifacts/review.json`. An empty completed review counts. Failed or mismatched reviews raise `ReviewInfraError` and the job retries up to twice without grading the failure.

## Results

Each trial's agent logs include the binary hash, CLI versions, settings, PR context and native decision. Harbor records per-model token totals when Codex reports them. Input includes cached tokens. Even on a failed attempt, Harbor keeps available per-model measurements. Trial totals stay unknown unless each Codex invocation, including retries, has a matching rollout with a completion event after its token counters. When an invocation has multiple rollout files, each needs a distinct session ID for trial totals. Duplicate cumulative snapshots count once per model within a launch. Anonymous rollouts with the same model, role and parent may undercount partial usage. An unavailable invocation log leaves totals unknown and lets the review continue. The launcher records only the model name for each invocation. The reviewer does not estimate prices or publish scores.

For an offline integration test, run `cargo build --locked --release` and `python -m unittest lab.test_kansa_reviewer` in Kansa with the harness environment active and Node 22 available. The test uses a local Git fixture and a stand-in Codex CLI.
