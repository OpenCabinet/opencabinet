<!--
SPDX-FileCopyrightText: 2026 OpenCabinet contributors
SPDX-License-Identifier: CC-BY-SA-4.0
-->

# Releasing

A release is prepared by a pull request and published by a maintainer by
hand. Nothing reaches users until a person presses **Publish**.

1. **Prepare.** In one pull request, set `version` in the workspace's
   `Cargo.toml` (SemVer; `-beta.N` for a test release) and move the
   changes under `## [Unreleased]` in `CHANGELOG.md` to a section
   `## [X.Y.Z] - YYYY-MM-DD`, with the link definitions at the end of the
   file. Merge it as usual.
2. **Tag.** On the merged `main`, push the version tag:

   ```bash
   git tag -a v0.1.0-beta.1 -m "OpenCabinet Designer 0.1.0-beta.1"
   ```

   ```bash
   git push origin v0.1.0-beta.1
   ```

3. **Draft.** The **Release** workflow checks that the tag matches
   `Cargo.toml` and has notes, builds and tests the Windows installer,
   packs the sample kitchen as `sample-kitchen.ocab`, writes
   `SHA256SUMS.txt`, and creates a **draft** release with them and the
   version's notes. Versions with a `-` are marked as pre-releases.
4. **Publish.** A maintainer reads the draft on the
   [releases page](https://github.com/OpenCabinet/opencabinet/releases),
   installs the installer from it on a Windows computer, and publishes
   it.

If the workflow fails, fix the cause in a pull request, delete the tag
(`git push origin :refs/tags/v0.1.0-beta.1` and `git tag -d v0.1.0-beta.1`)
and push it again on the fixed `main`.

## OpenCabinet Review

Review has releases and a version of its own (RFC-0004 §1), apart from
the designer's: the `version` in `crates/opencabinet-review-app/Cargo.toml`,
which its session server, `crates/opencabinet-review-server`, shares. The
steps are the same, with these differences:

1. **Prepare.** Set both versions, and move Review's changes to a section
   `## [Review X.Y.Z] - YYYY-MM-DD` in `CHANGELOG.md`, with its link
   definition.
2. **Tag** with `review-v`:

   ```bash
   git tag -a review-v1.0.0-beta.1 -m "OpenCabinet Review 1.0.0-beta.1"
   ```

   ```bash
   git push origin review-v1.0.0-beta.1
   ```

   Without git, from the browser: **Actions → Review release → Run
   workflow**, keep the branch on `main`, type the version (such as
   `1.0.0-beta.1`) and press **Run workflow**. It builds `main` as it is
   and makes the tag itself once everything built.

3. **Draft.** The **Review release** workflow checks the tag against both
   versions and the notes, builds and tests Review's Windows installer and
   macOS disk image (each installed, started and updated to a later test
   version), builds and checks the session server for Linux and Windows,
   and creates a draft release with them, the update packages
   (`*.nupkg`, `releases.review-win.json`, `releases.review-osx.json`,
   with a delta from the release before), `SHA256SUMS.txt` and the notes. It never
   marks itself as the latest release, which stays the designer's.
4. **Publish** after installing Review from the draft and opening a
   drawing with it. Publishing is what sends the update: from then on,
   every installed copy finds it when it opens. Do not delete or rename
   the update packages of a published release, which later deltas and
   updates start from.
