# Kansa v0.2.0 launch checklist

## Release candidate

- [x] Keep the MIT license and Kai Morales copyright. Use `kansa` in the CLI, examples, package metadata, CI and release filenames.
- [x] Document [migration](operations.md#upgrade-from-verdict) and test the existing review store and receipt format.
- [x] Run formatting, Clippy, Rust tests, lab fixtures, agent snapshot tests, export tests and the offline worker stress suite locally.
- [x] Recalculate the [local benchmark](benchmark.md) from the archived matches. Keep the sample, tested revision and configuration differences visible.
- [x] Generate license notices for all release targets. Include the notices and checksums in the release workflow.
- [x] Reserve `kansa.sh` and prepare [wordmarks, favicons, profile pictures and a social preview](brand/README.md).

## Before publishing

- [ ] Confirm the GitHub name and check for conflicting software names.
- [ ] Review the outgoing commits. Keep personal configs, generated reviews and local experiment directories out of the release.
- [ ] Rename the existing GitHub repository to `kaimorales/kansa`, update the Git remote and push the reviewed commit. Check the README links, light and dark wordmarks, CI badge and repository description. Upload the [social preview](brand/social.png) to the repository settings.
- [ ] Wait for CI on Linux, macOS and Windows. Install from the public Git URL in the README and run `kansa --version` and `kansa demo`.
- [ ] On a trusted branch with an authenticated backend, run `kansa check --base main --explain` and `kansa check --base main`. Preview one trusted GitHub PR with `--dry-run`. Check the citations, model settings and absence of posted comments.

## Release and announce

- [ ] Tag the tested commit `v0.2.0` only when ready to publish. Pushing a version tag triggers a public GitHub Release.
- [ ] Download the Linux x86-64, Windows x86-64 and macOS arm64 assets, `LICENSES.txt` and `SHA256SUMS.txt`. Verify checksums and smoke-test the downloads on their target systems.
- [ ] If publishing on crates.io, recheck the package name, inspect `cargo package --list` and run `cargo publish --dry-run --locked`. Add a registry install command only after publication.
- [ ] Confirm that `https://github.com/kaimorales/kansa/releases/latest` serves Kansa binaries, then publish the contents of [site](../site/) as static files at `https://kansa.sh`. No build or server runtime is required. Test both actions and the [Docs](../site/docs/index.html) link on the public domain. Open a direct link to the ClickHouse walkthrough and check the mobile contents menu. Check the [v1 benchmark](benchmark.md) against all three chart metrics, the text fallback and the sample note. Try each push scenario under How it works.
- [ ] Share the offline demo, benchmark limitations and GitHub link. Ask for small reproducible reports of missed bugs and incorrect findings. Keep any future official results separate.

## Updating the landing page

Keep the note below the chart explaining how our sample and judges differ from [Validation Bench](https://validationbench.com/#leaderboard). Before changing an internal score, commit the report and per-PR counts. Link the [chart note](../site/index.html) to that report revision and update the sample size.

Use the December 30 replay as the v1 baseline. Keep the original archive and its grading decisions intact. Compute F1 in [site.js](../site/site.js) from the unrounded P0/P1 recall and judged precision in the [report](benchmark.md). Confirm that each chart metric sorts from highest to lowest.

When refreshing the published rows, record the sample size, benchmark version and date. Use the highest tested effort for each base model. Keep the [leaderboard](https://validationbench.com/#leaderboard) and [benchmark repository](https://github.com/greptileai/validation-bench) linked under the chart. Once Greptile publishes an official Kansa result, replace the pending note with a direct link.

## Suggested announcement

I built Kansa to catch bugs in files I didn't edit. It uses your AI CLI to follow a change into its callers and look up earlier fixes in Git history.

I tested Kansa on 25 pull requests across 11 repositories. In the v1 replay, it caught 25 of 31 high-priority issues. I published the per-PR counts and how I scored the reviews, including one match assessed after grading.

You can try `kansa demo` without an account. If you run it on a change you know well, I'd love to hear what it missed.

https://github.com/kaimorales/kansa
