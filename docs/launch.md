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
- [ ] Confirm that `https://github.com/kaimorales/kansa/releases/latest` serves Kansa binaries, then publish the contents of [site](../site/) as static files at `https://kansa.sh`. No build or server runtime is required. Test both actions and the Methodologies link on the public domain. Check that the chart identifies the [replay estimate](benchmark.md#replaying-the-citation-fix) and links to the original result. Expand the delivery protocol and try each push scenario.
- [ ] Share the offline demo, benchmark limitations and GitHub link. Ask for small reproducible reports of missed bugs and incorrect findings. Keep any future official results separate.

## Updating the landing page

Keep the note below the chart explaining how our sample and judges differ from [Validation Bench](https://validationbench.com/#leaderboard). Before changing an internal score, commit the report and per-PR counts. Link the [chart note](../site/index.html) to that report revision and update the sample size.

Use the counts in [site.js](../site/site.js) to calculate Kansa's scores. Check F1 against the unrounded counts in the report and confirm that each chart metric sorts from highest to lowest.

When refreshing the published rows, record the sample size, benchmark version and date. Use the highest tested effort for each base model. Keep the [leaderboard](https://validationbench.com/#leaderboard) and [benchmark repository](https://github.com/greptileai/validation-bench) linked under the chart. Once Greptile publishes an official Kansa result, replace the pending note with a direct link.

## Suggested announcement

I built Kansa to catch bugs in files I didn't edit. It uses your AI CLI to follow a change into its callers and look up earlier fixes in Git history.

I ran Kansa and stock Codex on the same 25 pull requests. Kansa found 79 of 167 labeled issues and Codex found 74. After a citation fix, replaying the saved reviews recovered one more issue. I published the original counts and the replay estimate separately.

You can try `kansa demo` without an account. If you run it on a change you know well, I'd love to hear what it missed.

https://github.com/kaimorales/kansa
