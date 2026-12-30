# Releasing Kansa

## Verify the candidate

1. Set the package version in `Cargo.toml` and update `Cargo.lock`. Check the [migration notes](operations.md#upgrade-and-rollout) if the release changes configuration or stored data.
2. Run the [local checks](../CONTRIBUTING.md#run-the-checks) and the [offline stress tests](../lab/SOAK.md). Confirm that [CI](https://github.com/kaimorales/kansa/actions/workflows/ci.yml) passed on Linux, macOS and Windows for the exact commit you intend to tag.
3. Follow the [installation instructions](../README.md#try-it) in a clean environment. Check `kansa --version` and `kansa demo`.
4. On a trusted branch, run `kansa check --base main --explain` and then `kansa check --base main`. Preview a trusted PR with `kansa review owner/project#42 --dry-run`. Check the cited lines and confirm GitHub received no comments.

## Publish the release

Pushing a `vX.Y.Z` tag starts the [release workflow](../.github/workflows/release.yml). Tag the verified commit. The tag must match the version in `Cargo.toml`.

The workflow builds Linux x86-64, Windows x86-64 and macOS arm64 binaries. It runs the tests, checks the CLI commands and generates third-party notices and SHA-256 checksums.

Download the assets from the [release page](https://github.com/kaimorales/kansa/releases/latest). Verify the binaries and `LICENSES.txt` against `SHA256SUMS.txt`, then run `kansa --version` and `kansa demo` on each target system.

## Publish the site

Serve [site/](../site/) as static files. No build step is required. Keep the install link pointed at the source instructions until the latest release contains Kansa binaries. Check the install and GitHub links, the Docs menu, the ClickHouse walkthrough and the review diagram on desktop and mobile.

When updating the [benchmark](benchmark.md), run `python3 scripts/benchmark.py`. Check the chart, no-script fallback and docs against the output. Calculate F1 from unrounded ratios. Keep the sample sizes and source links visible.

For the external scores, record the [leaderboard](https://validationbench.com/#leaderboard) version, retrieval date and effort settings in [site.js](../site/site.js). Keep any official Kansa results distinct from the internal evaluation.
