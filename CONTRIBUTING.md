# Contributing to Kansa

You can [open a PR](https://github.com/kaimorales/kansa/compare) directly. Documentation fixes, examples and tests are welcome. If you'd like feedback on a larger change before you start, [open an issue](https://github.com/kaimorales/kansa/issues/new/choose).

## What to include

- Keep the PR focused on one change. Describe what someone running Kansa will notice.
- For a bug fix, include a way to reproduce the problem and a regression test. For changes to review decisions, show which findings Kansa should post or withhold.
- List the checks you ran and their results. Mention anything you couldn't verify.
- If you used AI, name the tools and models, describe their role and say what you checked yourself. If a tool picked the model automatically and didn't show its name, say so.

A sentence or two is enough.

> I used Codex with GPT-6.2 Astra to draft the parser tests. I checked the expected output against the GitHub response and ran the tests before and after the fix.

Keep credentials, private code, PR text and personal details out of examples and logs. A small public fixture is usually enough to demonstrate a missed bug or a false positive.

## Run the checks

For Rust changes, use stable Rust with `rustfmt` and `clippy`, plus Git. These checks run without a GitHub account or a model.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

Commit changes to `Cargo.lock` alongside dependency changes in `Cargo.toml`. For documentation changes, check the links and run the examples you touched.

| When you change | What to run |
| --- | --- |
| CLI output | `cargo run --locked -- demo` |
| Review fixtures or scoring | `python3 lab/bench.py --self-test` |
| Benchmark results | `python3 scripts/benchmark.py` |
| Polling or delivery | [Offline stress tests](lab/SOAK.md) |
| Homepage or docs | `python3 -m http.server 4173 --bind 127.0.0.1 --directory site` |

The [review lab](lab/README.md) pairs regressions with changes that should pass. To try a real review, preview a trusted PR with `kansa review owner/repo#42 --dry-run`. The configured provider may receive source code and charge for the call.

Maintainers can follow the [release guide](docs/releasing.md) after CI passes.
