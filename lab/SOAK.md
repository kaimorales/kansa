# Offline worker stress tests

From the repository root on Linux or macOS, build the exact binary you want to test. The harness needs Python 3.9+, Git 2.28+ and a POSIX shell.

```sh
cargo build --locked --release
python3 lab/soak.py --verdict target/release/verdict
```

Each scenario creates a disposable Git repository, an isolated home and a fresh SQLite store. Git can use only the file transport. A local executable supplies both GitHub CLI responses and scripted model output. The test starts by polling an empty repository, then exposes a new PR. It checks the real CLI's exit status, database records, submitted JSON and subprocess counts.

| Scenario | Expected behavior |
| --- | --- |
| Kill during inference | The next worker removes the abandoned checkout, leaves an unrelated directory intact and retries the interrupted review. |
| SQLite write errors | Injected transaction failures block the POST before journaling and preserve the pending record after submission. Recovery sends no duplicate and SQLite reports a clean integrity check. |
| Kill during submission | A competing worker refuses the busy store. The daemon is killed after the simulated server reads the POST but before the response. Restarting with a missing marker leaves the delivery pending. Incorrect author, commit, delivery or review state cannot confirm it. The real marker reconciles it without another POST, and the next push remembers the finding. |
| Lost response and late confirmation | A newer fix gets reviewed while an older submission remains unresolved. When the old receipt appears, the same bug reintroduced on a third revision is still reported. |
| Operator recovery | Malformed receipts stay pending. The CLI rejects a mismatched SHA and failed lookup. A remote match overrides a release request. Explicit recovery never posts. A forced retry that finds its previous delivery stops after confirmation. |
| Rate limit | Three consecutive marker lookup failures yield failed poll exits and stop requests for subsequent PRs. After recovery the unchanged head gets reviewed. |
| Oversized diff | A patch larger than the configured limit bypasses the model. A smaller follow-up is eligible. |
| Missing patches | An empty response, missing file patch or truncated hunk blocks inference. A complete response can retry on the same revision. |
| Truncated model output | Two failures stop further inference on that head. The next push gets a fresh budget. |
| Conflicting traces | A claimed success with conflicting values stays quiet with clean posts enabled. A consistent follow-up can post without including local examples. |
| Repeated polls | Each revision runs the model once. Duplicate polls and unchanged findings across pushes produce no extra submissions. |

For a longer run, increase the number of revisions or include a real, continuously running daemon.

```sh
python3 lab/soak.py --verdict target/release/verdict --cycles 100 --daemon-cycles 10
```

Each revision adds two fresh `once` processes. The optional daemon test waits for the next discovery after the requested cycles, adding about 15 seconds per cycle. It checks that a stable PR triggers a single inference and submission. All selected scenarios must pass for exit code zero.

These tests model failures against one shared store on a local filesystem. They do not establish behavior across independent stores, live GitHub consistency delays, external model quality or multi-day resource usage. For review accuracy, see the separate [regression lab](README.md).
