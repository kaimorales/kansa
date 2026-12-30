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
- [ ] Confirm that `https://github.com/kaimorales/kansa/releases/latest` serves Kansa binaries, then publish the contents of [site](../site/) as static files at `https://kansa.sh`. No build or server runtime is required. Test both actions and the Methodology link on the public domain.
- [ ] Share the offline demo, benchmark limitations and GitHub link. Ask for small reproducible reports of missed bugs and incorrect findings. Keep any future official results separate.

## Updating the landing page

Keep the public numbers tied to one dated run. Routine code contributions do not change that snapshot. When publishing new scores, commit the report and per-PR counts first. In [the page](../site/index.html), update the tested revision, report and CSV links, sample, score labels, counts, percentages and bar widths together. Replace the pending note once an official result is available and link directly to the published result.

## Suggested announcement

I built Kansa, an open-source code reviewer that uses your existing AI CLI. It follows changes into callers and Git history to catch bugs outside the diff.

In my local test on 25 PRs, Kansa Standard found 79 of 167 labeled issues. Stock Codex found 74. Kansa also took longer. I published the settings and per-PR counts so you can judge the difference.

Try `kansa demo` without an account, then run it on a change you know well. I’d love to see what it misses.

https://github.com/kaimorales/kansa
