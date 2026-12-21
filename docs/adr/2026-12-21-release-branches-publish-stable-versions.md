# Publish stable versions from a single active release branch

`master` is the continuous integration trunk where features, optimizations, large refactorings, and bug fixes land without waiting on the stable release schedule. Stable versions (`X.Y.Z`) are published only from a dedicated `release/<major>.<minor>.x` branch, never directly from `master`.

**Minor releases**: when `master` reaches a freeze point for the next minor version, cut `release/<major>.<minor>.x` from that commit, raise the workspace version in `Cargo.toml` / `Cargo.lock` to `<major>.<minor>.0` with `CHANGELOG.md` and 8-language `core/release_notes.json` notes, and merge that version PR into `release/<major>.<minor>.x`. Merging a version increase into `release/<major>.<minor>.x` triggers `.github/workflows/release.yml` to run CI, build and check the player ZIPs, create the immutable `v<major>.<minor>.0` tag, and publish the GitHub Release; the public Steam Workshop upload (`cargo xtask workshop-upload`) then uploads from that exact tagged commit on `release/<major>.<minor>.x`.

**Patch releases**: every bug fix lands on `master` first so the trunk never loses fixes, then is cherry-picked onto the single currently active `release/<major>.<minor>.x` branch. Merging a patch version PR (`<major>.<minor>.<patch+1>`) into `release/<major>.<minor>.x` publishes the patch without pulling in unrelated features or large refactorings that have landed on `master`.

**Single active release line**: Steam Workshop players update automatically to the latest version and manual downloaders track the latest release as well, so players do not run multiple minor versions in parallel. Only the highest minor line (`release/<major>.<minor>.x`) receives patch backports. Once the next minor release line is published and stable, the previous `release/<major>.<minor-1>.x` branch is deleted; immutable `vX.Y.Z` tags preserve full history.

**Release notes and Beta**:
- After publishing from `release/<major>.<minor>.x`, sync the version commit (`Cargo.toml`, `Cargo.lock`, `CHANGELOG.md`, and `core/release_notes.json`) back to `master` so `master` keeps consistent version/release-notes metadata, Beta builds report the latest baseline version, and the next minor branch cut from `master` inherits an unbroken changelog (pushing to `master` never triggers public publication).
- The Steam Workshop Beta channel (`--channel beta`) continues to roll directly from clean `origin/master` commits so upcoming features and large refactorings can soak with testers ahead of the next minor branch cut (`--allow-branch` remains available for testing a `release/<major>.<minor>.x` branch before tagging).
- `.github/scripts/release_request.py`, `.github/scripts/release.mjs`, and `cargo xtask release-check` enforce that published versions match their branch's `<major>.<minor>` (`release/X.Y.x`), that newly created release branches (`before == 0000...`) do not publish accidentally on branch creation, and that pushes to `master` never trigger public publication.

## Considered Options

- **Keep publishing patches directly from `master` and stage next-minor work on a long-lived `release/X.Y.0` branch**: whenever a large refactoring or early next-minor work lands on `master`, urgent patch releases are blocked or forced to carry wide, unsoaked diffs; maintainers also have to keep forwarding every `master` hotfix into the staging branch with repeated merge conflicts.
- **Maintain multiple simultaneous `release/X.Y.x` lines with backports to older minors**: adds recurring cherry-pick and QA cost for old minor lines that neither Steam Workshop nor manual players stay on.
- **Publish from tags pushed manually instead of branch merges**: weakens the existing PR-only + required-CI governance on protected branches and reintroduces manual tag-placement mistakes.

## Consequences

- `master` stays open for continuous merges (including broad refactorings) without risking urgent patch releases.
- Cutting a new minor or shipping a patch requires keeping one `release/<major>.<minor>.x` branch under the existing `release/*` ruleset (PR-only, required `ci` check, no force-push) and retiring it once the next minor ships.
- `CHANGELOG.md` and `core/release_notes.json` entries written on `release/<major>.<minor>.x` must be synced back to `master` so future minor branches keep complete player-visible release history.
- Maintainers keep their main checkout on `master` for daily work and Beta uploads, and run `release/<major>.<minor>.x` backports, packaging, and public Workshop uploads from a dedicated worktree or clean tag checkout.
