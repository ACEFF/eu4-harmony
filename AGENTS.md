# Working in this repository

These rules hold for everyone who changes this repository, people and coding agents alike. What the project is and how it is laid out is in [README.md](README.md).

## Language

- Code, comments, documentation, commit messages, logs and the startup report are in English.
- Non-English text appears only in translated READMEs ([README.zh-CN.md](README.zh-CN.md), [README.ja.md](README.ja.md), [README.ko.md](README.ko.md)), in localisation files (`*_l_<language>.yml`), in what the Steam Workshop shows in each language (`workshop/description.<language>.bbcode`), and as data: test inputs and in-game text quoted in notes. When you change `README.md`, keep its translated counterparts in sync, and the same for each language's file in `workshop/`.
- In Chinese localisation files (`*_l_simp_chinese.yml` and `*_l_trad_chinese.yml`), use corner brackets (`「」`, `『』`) for quotation marks, never single or double quotes (`“”`, `‘’`, `"`, `'`).
- Use the terms in [GLOSSARY.md](GLOSSARY.md), and none of the words it lists under _Avoid_.
- Spelling is American (color, neighbor, initialize), as in the code, except "localisation", which follows the game.

## Documentation

- [README.md](README.md) and its translated counterparts introduce the project, installation and first steps. Update them when that guidance changes, not for every visible change. Capability reference comes from `eu4-harmony wiki`; procedures live in the shipped [skills](cli/skills/); implementation belongs in code comments.
- [docs/README.md](docs/README.md) links useful entry pages, not every document. [docs/game/](docs/game/) holds the game's known logic, organized by system and topic, with RVAs, callers, state, ownership and explicit unknowns. System entries navigate rather than repeat their topics.
- [docs/research/](docs/research/) keeps independently useful investigation and measurement evidence. Extract established game logic into its topic; do not leave it buried in an incident narrative or duplicate it in both places.
- [docs/roadmap.md](docs/roadmap.md) keeps the project's direction, boundaries and non-goals rather than dated schedules or per-task backlogs.
- [docs/adr/](docs/adr/) records costly, non-obvious decisions with real alternatives. Use `YYYY-MM-DD-<decision>.md`, without numbering; cite `ADR <decision>`. Preserve merged ADR names; a changed decision gets a superseding ADR.
- Ordinary builds, unit tests and routine regressions are reported in the PR description. Do not add permanent run transcripts or screenshots for them. Keep only durable findings the code/tests do not already preserve, summarized by topic with setup, results, significant failures and limits. Keep an image only if it supplies irreplaceable evidence. No per-run document or central run list is required.

## Building and checking

```powershell
cargo fmt --all
cargo build --release
cargo test -q
cargo test -q --features eu4-harmony-core/dev
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --features eu4-harmony-core/dev-test-games -- -D warnings
cargo clippy --workspace --all-targets --features eu4-harmony-core/dev -- -D warnings
```

- Run `cargo xtask offline-check` when the game is installed to verify every dependency point's bytes and observer argument counts against `eu4.exe`.
- Fix clippy warnings rather than allowing them. Where the code is right as it is, use `#[expect(clippy::…, reason = "…")]` explaining why.
- CI passes `--locked` and runs tests in the release profile; commit `Cargo.lock` whenever a change updates it.
- Other repository and development tools live in `xtask/` (`cargo xtask --help`, [docs/dev-tools.md](docs/dev-tools.md)).

## Design rules

- Design capabilities for any mod. The regional combat port lives in its own repository and must not shape the framework's interface ([ADR ports-live-outside-framework-repo](docs/adr/2026-10-27-ports-live-outside-framework-repo.md), [ADR extensions-use-capabilities-only](docs/adr/2026-10-27-extensions-use-capabilities-only.md)).
- Every place in the game the framework relies on is a dependency point, with the bytes expected there: a game function, a hook site, a field offset (checked against an instruction that uses it). A different game build then fails at startup instead of misbehaving, and startup succeeds or fails as a whole ([ADR framework-succeeds-or-fails-as-a-whole](docs/adr/2026-10-27-framework-succeeds-or-fails-as-a-whole.md)).
- Write new mid-function hooks with `mid_hook!` / `Point::mid_hook` and passthrough function wrappers with `replace_hook!` / `Point::replace_hook` instead of hand-written `#[unsafe(naked)]` + `call_rust!` stubs; use `Point::write` for pure-skip byte patches, and reserve explicit naked assembly for stack-frame rewrites, shared multi-entry dispatch tables, and benchmark-proven million-iteration pure-assembly hot paths.
- Any framework UI spliced into or aligned with a vanilla window must derive its coordinates, spacing, orientation, and sizing from anchor elements in the effective `.gui` file loaded through PhysFS (and reconcile against live native elements where dynamic layout such as `if_resolution` applies), keeping vanilla pixel constants only as a fallback. Match target windows across `interface/*.gui` rather than assuming a single vanilla filename, and scale only framework- or mod-supplied fixed-size textures rather than vanilla sprites that UI overhaul mods already scale.
- Work things out from the game itself. Do not copy code from other EU4 patches or plugins, and do not name them in this repository.
- Understand the game's code before reasoning about changing it: what it works out, why, what it reads/writes, who calls it and how often. Read it to its end and through relevant callees. Whether stretches can run side by side is argued from their reads, writes and shared state, not runtime tricks.
- Before reading game code or locating dependency points, follow [.agents/skills/game-analysis](.agents/skills/game-analysis/SKILL.md). [docs/game/addresses.toml](docs/game/addresses.toml) links only game topics, including nested ones; keep it updated with `cargo xtask addresses`, and preserve existing addresses and names (including partial leads) during consolidation.
- Separate distinct coordinate spaces, address spaces, and multi-field return values across module boundaries with dedicated types or named structs rather than bare primitives, arrays, or same-type tuples (for example `ClientCursor`, `GameCursor`, `GuiPos`, `FrameSize`, `EnvoyCount`). Keep raw primitives at FFI and game-memory boundaries only, and convert once there.
- Every game path offloaded to the simulation thread must be audited for Win32/SDL thread-affinity side effects (windows, cursors, focus, input) in addition to D3D9/GUI crossings, every visual element touched by both full and L1 frames must read one authoritative state idempotently across transitions, and every non-presenting main-loop return path must remain interruptibly paced rather than busy-spinning.
- Keep the framework's own heap small and bounded: never store per-province, per-country, or multi-kilobyte lookup tables in `thread_local!` on paths called from EU4's worker pools (share them through chunked lock-free seqlock tables or `HazardCell`), never leak replaced lock-free snapshots permanently via `Box::into_raw` (reclaim them via `HazardCell::replace` / `clear`), and tie startup- or load-scoped caches to teardown, `on_world_reset`, or `on_game_frame` so transient buffers release promptly.
- A setting in the interface says what it does in its label, with no explanation beneath it: explanations go unread and go stale. Where a label cannot say it, change the label. What the player must know of a change (that it takes effect at the next start) shows where and while it applies.

## Testing in the game

- Run agent verification in an isolated test game via [.agents/skills/game-test](.agents/skills/game-test/SKILL.md), and interactive launches for the user via [.agents/skills/game-launch](.agents/skills/game-launch/SKILL.md). Never start `eu4.exe` directly, touch the player's user folder or installed framework, or end a game that is not your own.
- Never install into the game folder while the player or a test game runs, and only when the user asks.
- Leave nothing behind: remove scratch files and stop any test game you started for verification when done.

## Commits

One change per commit. The summary line says what the change does, in plain words without a prefix ("Keep the windows mods may splice into in one table"); the body says why, when that is not obvious.

Changes reach master through pull requests; master takes no direct pushes. A pull request is merged with a merge commit, which keeps its commits as they are and takes the pull request's title and description as its summary and body, so the title follows the same rule as a summary line.
