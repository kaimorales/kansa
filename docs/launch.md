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

Keep the note below the chart explaining how the internal sample and judges differ from [Validation Bench](https://validationbench.com/#leaderboard). When publishing new internal results, commit the report and per-PR counts first. Update the revision, report links, sample and counts in [Methodology](../site/index.html) and the internal counts in [site.js](../site/site.js), including the P0/P1 total. Check both F1 scores in the table against the unrounded counts.

To refresh the published scores, update the Greptile and base model rows in the same script. Use the highest tested effort for Astra 6.3, Fable 5.2 and Gemini 4 Neon and record each setting in Methodology. Check the sample size, benchmark version and snapshot date on the page. Once Greptile publishes a Kansa result, replace the pending note with a direct link.

## Suggested announcement

I built Kansa, an open-source code reviewer that uses your existing AI CLI. It follows changes into callers and Git history to catch bugs outside the diff.

In my local test on 25 PRs, Kansa found 79 of 167 labeled issues. Stock Codex found 74. Kansa also took longer. I published the settings and per-PR counts so you can judge the difference.

Try `kansa demo` without an account, then run it on a change you know well. I’d love to see what it misses.

https://github.com/kaimorales/kansa
