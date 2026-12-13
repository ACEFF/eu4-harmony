# Roadmap

This document records Harmony's direction, boundaries and non-goals starting from the **1.4.0 ("Constantinople")** baseline. It is not a dated schedule, a per-task backlog, or a promise of a specific release number. Routine bug fixes and urgent regressions are handled continuously as maintenance rather than listed here.

## Boundaries and non-goals

- **No third-party native DLL loading.** Harmony's `version.dll` proxy will not load `plugins/*.dll` or chain-load another proxy DLL ([ADR version-proxy-injection](adr/2026-10-27-version-proxy-injection.md), [ADR extensions-are-lua-in-a-sandbox](adr/2026-11-03-extensions-are-lua-in-a-sandbox.md)). Native code from arbitrary mods breaks the sandbox and makes hook conflicts and crashes impossible to isolate.
- **No raw memory or arbitrary hooking for extensions.** Extensions interact with the game only through framework capabilities ([ADR extensions-use-capabilities-only](adr/2026-10-27-extensions-use-capabilities-only.md)).
- **No synchronous calls into extension scripts on rendering or concurrent hot paths.** Per-frame drawing, map rendering, interface layout and parallel simulation inner loops stay in Rust, reading declarative state prepared at safe points rather than calling into extension scripts mid-pass. Low-frequency, bounded, single-threaded points (such as future script-system integration) remain open to careful evaluation only under strict reentrancy and time-limit guarantees.
- **Non-invasive installation and vanilla reversibility.** `eu4.exe` stays untouched on disk, and uninstalling Harmony returns the game to vanilla without breaking vanilla-compatible saves.

## Parallel tracks

Work advances across four parallel tracks rather than toward an artificial major-version milestone.

### 1. Performance and speed-ups

Through 1.4.0, Harmony has shipped speed-ups across startup (localisation loading, trigger profiles, parameterized scripts, lazy 3D mesh loading), local saves and save lists, save loading, war-declaration refreshes, large-mod runtime caches, top-bar alerts, off-main-thread simulation, and framework heap budgets.

Further work stays measured, independently toggleable for A/B verification, and faithful to game answers ([ADR speed-ups-preserve-game-answers](adr/2026-11-28-speed-ups-preserve-game-answers.md)):

- **Late-game and large-mod daily ticks**: reducing day-to-day time in late campaigns (1650+) and total-conversion mods.
- **Monthly tick stalls**: smoothing the pause on the first day of each month.
- **Very large mod startup**: trimming remaining startup bottlenecks in heavy mods.
- **Slow in-game actions**: investigating and speeding up specific player actions that cause noticeable pauses, similar to war declarations in 1.4.0.
- **End-to-end responsiveness measurement**: adding measurement for action response and frame hitches to complement the window metrics in [performance.md](performance.md).

### 2. Expanding extension boundaries

Today's capability catalogue mostly treats the game as a black box: reading snapshots, hearing signals, posting commands, running script effects, and hosting extension windows or spliced buttons. Expanding what extensions can build—so fewer ideas require native DLLs—proceeds in parallel across four fronts:

- **Map presentation**: declarative capabilities for political map coloring, display-ownership grouping (such as merging subject colors, map names and borders into an overlord), and custom map modes, replacing the temporary unrest-mode stripe path.
- **Vanilla interface and tooltips**: expanding `host window` coverage beyond `single_unitpanel`, exposing host-window open/close state and context, appending dynamic lines to vanilla tooltips, and letting extensions safely inspect, adjust and trigger native controls (enabling QoL mods on vanilla dialogs and panels such as declare-war ally selection or HRE reform support views).
- **Script-system interop**: letting Paradox scripts (events, decisions, missions, triggers and effects) exchange values with and invoke Harmony extensions cleanly.
- **Capability coverage**: filling missing game state reads and commands as real mods need them.

Alongside capability expansion, two runtime-layer items are tracked:

- **Direct host marshalling**: removing intermediate `serde_json::Value` allocations on capability calls to cut overhead for large queries and frequent calls without breaking existing extensions.
- **Sandboxed runtime evaluation (open)**: while the extension ecosystem is still young, evaluate whether Lua 5.4 (paired with direct marshalling and generated type definitions) is sufficient long-term or whether a faster sandboxed runtime (such as Luau with JIT and gradual types, or WebAssembly) justifies its trade-offs. No switch is committed. If Harmony ever adopts a new runtime, it will ship **at least one minor release with both runtimes active** so existing extensions can migrate cleanly.

### 3. Harmony infrastructure and built-in player features

Capabilities and speed-ups depend on a solid player-facing framework and developer toolchain:

- **Large-mod and UI compatibility**: keeping framework UI, spliced host-window elements, fonts and layout adaptation reliable across major total conversions and UI overhaul mods.
- **Native repairs**: continuing to repair vanilla crashes, memory leaks and longstanding game defects cleanly under `core/repairs/`.
- **Text, fonts and framework UI**: ongoing polish of multi-language typography, CJK text handling, the settings window and troubleshooting-file export.
- **Mod developer tooling**: improving `eu4-harmony` CLI workflows, fake-game testing, `eu4-harmony wiki`, shipped skills and static type hints for extensions.

### 4. Official Harmony mods

Official Harmony mods live in their own repositories ([ADR ports-live-outside-framework-repo](adr/2026-10-27-ports-live-outside-framework-repo.md)) and iterate on their own schedules. Beyond serving players directly, they act as the primary proving ground for new framework capabilities—exercising newly opened boundaries (such as map presentation or tooltip extensions) in real play before those interfaces settle.
