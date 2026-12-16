# Threads


No thread name reaches Windows (no `SetThreadDescription`, no `0x406D1388` exception). The names below are the game's own, kept in a registry at `0x23268b0` that the crash reporter reads.

| Thread | Made at | What it does |
| --- | --- | --- |
| Main | the process | Everything in the frame: input, commands, the game state, the interface, drawing; above normal priority, pinned to one CPU (not with the framework) |
| LoadingThread | `0x878043`, entry `0x874010` | The startup load; it registers itself as "Main Thread" too |
| "Short Task" ×max(cores − 1, 1) | `0x1712f50`, entry `0x1712d40` | The engine's parallel work: fork-join parallel stages (`0x1798a0` allocates a work-set implementation via `0x17a070`, stores it at `work_set+0x10`, pushes `0x17a200(&impl)` tasks onto the pool, and joins in `0x179e90`), database loading, and some map/frame work (`0xe0fe50`, `0x10a74c0`, `0x169bd80`) |
| "Long Task" ×max(cores − 1, 1) | the same | Longer jobs at below normal priority: parts of InitGame, out-of-sync saves |
| AudioUpdateThread | `0x16a6a8a` | Refills the sounds' buffers |
| SDL's audio device thread | inside SDL | Mixes (the callback is `0x16a6c20`) |
| SaveSessionUpdateThread, RNWSessionUpdateThread | `0x776b90` and nearby; `0xd84490` | Keep the session's network polled every 50 ms while a save is written or read, or a random new world is made (inferred: so multiplayer peers do not time out) |
| TBB's workers | `tbb.dll` | `tbb::parallel_for` in about ten places (history loading `0x7ea2c0`, map and graphics code); the engine's work sets are used instead unless two switches allow it (`[0x2357b34]`, `[0x1fd10f2]`; inferred) |
| libcurl's resolver | `_beginthreadex` | One short thread per name lookup |

Which thread draws the loading screen while a save loads from the main menu ([safe-points.md](safe-points.md)) was not found.

## Parallel work set (`0x1798a0` / `0x179e90` / `0x17a200`)

`0x1798a0` allocates a `0xc0`-byte work-set implementation via `0x17a070` inside a `0xd0`-byte `std::shared_ptr` control block and stores `(impl, ctrl)` at `work_set+0x10` / `+0x18`:

| Offset | Type | Role |
| --- | --- | --- |
| `+0x38` | `void*` | Optional completion callback functor (null for the AI stage `0x77d8a0`) |
| `+0x40` | `i32` | Start index |
| `+0x44` | `AtomicI32` | Next unclaimed item index (`lock xadd` in `0x179f3a` and `0x17a238`) |
| `+0x48` | `AtomicI32*` | Pointer to completed item count (`lock xadd` after each item) |
| `+0x50` | `u8` | Exhausted flag: set to `1` once `next_idx >= end_idx` |
| `+0x58` | `AtomicI32*` | Pointer to callback-done flag (set to `1` after optional callback) |
| `+0x60` | `AtomicI32*` | Pointer to cancellation flag |
| `+0xa8` | `i32` | End index (completion requires `*done_count >= end_idx`) |
| `+0xb0` | `AtomicI32*` | Pointer to finished-worker counter |
| `+0xb8` | `i32` | Worker count |

In `0x179e90`, the waiting thread takes the work set's spin lock (`0x1581820`), helps claim and run items while `impl+0x50 != 1`, and once `impl+0x50 == 1` loops back to `0x179eb3` cloning and releasing the shared control block refcount (`[rbx+8]`) on every iteration until `(impl+0x38 == 0 || *cb_done != 0) && *done_count >= end_idx`. `0x17a200` is only queued from `0x1798a0` (`0x1799b8`, `0x179d9f`).
