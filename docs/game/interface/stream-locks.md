# AI stream helpers and lock lifetime

The native stream initializer `0x1a14f0` initializes state flags, formatting fields, the associated buffer and locale state. Its error paths name `ios_base::badbit`, `failbit` and `eofbit`. Calling the shared state a locale implementation is inferred from its use, not a recovered original symbol.

## Getter and guard

At `0x1a1553` the initializer calls `0x1a0c408` with a true flag and returns to `0x1a1558`. The getter constructs numbered guard zero through `0x1a0c750`, reads cached state `0x233b2e0`, initializes it if absent, conditionally retains it through a virtual method, destroys its guard through `0x1a0c7c8` and returns the shared state.

Guard zero enters the critical section at `0x233cdd0` through `0x1a5f504` and IAT slot `0x1b66750`. Its destructor uses `0x1a5f520` and IAT slot `0x1b66758`; the imports identify `EnterCriticalSection` and `LeaveCriticalSection`. `0x1a5f504` is the sole reference to `0x233cdd0` in `eu4.exe`, and `0x1a0c750` is its sole caller. Across all 175 callers of `0x1a0c750` (including the 15 `std::use_facet` templates outside the CRT), every path touches only MSVC STL locale/facet internals and heap allocation; none reaches EU4 graphics, the renderer table, or any crossing. `0x233cdd0` is therefore a leaf lock with respect to Harmony's presentation lock. Once-only initialization and all exceptional paths were not exhaustively reconstructed.

## UCRT static lock table

The MSVC UCRT static lock table `__acrt_lock_table` occupies `0x233cd30..0x233cf60`: 14 `CRITICAL_SECTION` slots of `0x28` bytes each, followed by the initialized-slot count `u32` at `0x233cf60`. `__acrt_initialize_locks` (`0x1a5f44c`) initializes slots `0..14` via `0x1a6cc20`, `__acrt_uninitialize_locks` (`0x1a5f4b0`) deletes them in reverse order, and `__acrt_lock` (`0x1a5f494`) / `__acrt_unlock` (`0x1a5f4e8`) index `0x233cd30 + index * 0x28` and tail-jump to IAT slots `0x1b66750` (`EnterCriticalSection`) and `0x1b66758` (`LeaveCriticalSection`).

All 29 callers of `0x1a5f494` in `eu4.exe` live inside CRT internals (`0x1a472d0..0x1a742a0`: heap, signal, locale, mbcp, time, lowio, stdio, environment, and atexit registration). None reaches EU4 graphics, the renderer table, or any Harmony crossing while the simulation thread is running, so every slot in `0x233cd30..0x233cf60` is a strict leaf lock with respect to Harmony's presentation lock:

- **Slot 4 (`0x233cdd0`)**: also entered directly by `_Lockit(0)` via `0x1a5f504` / `0x1a5f520` (above).
- **Slot 6 (`0x233ce20`, `__acrt_time_lock`)**: entered via `0x1a6ba18` / `0x1a6ba58` inside `_localtime64` (`0x1a47c98` ← `0x1a47f94`) whenever timestamped logging (`param_2 == 0x301`) runs inside `0x1562be0` (note: untimestamped `error.log` entries such as `0x15a04b2` pass `0x1000` and take the `else` branch without calling `_localtime64`).

## Other leaf critical sections

- **SDL audio device `mixer_lock`**: `SDL_LockAudioDevice` (`0x17350b0` → `0x172e910` → `0x1741cb0`) indexes the 16-slot open-device table at `0x2334b10` and dispatches to `0x1741490`, which loads `[device + 0xf0]` and calls `SDL_LockMutex` (`0x1755a30` → `EnterCriticalSection`). Both main-thread presentation (`0x8183b0` → `0x6e7a50` → `0x6e84c0` → `0x16a7d00`) and simulation audio playback acquire this lock solely to update audio slot arrays and channel floats; it never reaches D3D9, the renderer table, or any crossing.
- **`PHYSFS_STATE_LOCK` (`[0x2339238]`)**: entered through `0x1a05e60` (`EnterCriticalSection`) for pure archive/file I/O. It never reaches D3D9, the renderer table, or any crossing.

## AI caller context

Observed return addresses follow `0x1a0c764` → `0x1a0c42a` → `0x1a1558` → `0xa3829` → `0xb21f4` → `0x75ba18` → `0x75c313` → `0x758af4`. They connect naval-doctrine work `0xa3620` to country task `0xb0fa0` in AI phase `0x75b4b0`. These are recorded caller sites, not function starts inferred from a stack alone.

The initializer then acquires the same lock in a [second lookup](stream-initialization.md). [Formatting helpers](stream-formatting.md) describe the full known chain. Harmony's presentation-lock lifetime, invalidation and map-name eligibility are separate framework behavior; their measured effects are in [performance evidence](../../research/performance-evidence.md#frame-pacing-and-lock-ownership).
