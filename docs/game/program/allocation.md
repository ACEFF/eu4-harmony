# The world in a second process (W2, W3)

## Where the game's memory comes from

- **One heap for everything.** The game's `operator new` (`0x1a332d4`) calls the C runtime's `malloc` (`0x1a4963c` → `0x1a6837c`), which is `HeapAlloc([0x233d850], 0, size)` (`0x1a683ba`); `0x233d850` is set from `GetProcessHeap()` at `0x1a72e98`. The C runtime is linked into `eu4.exe`: the executable imports no `ucrtbase` or `vcruntime`. Its `free` (`0x1a6833c`), `calloc` (`0x1a6989c`), `realloc` (`0x1a6dd98`) and `_msize` (`0x1a706f4`) use the same handle; nothing else in `eu4.exe` calls `HeapAlloc`, `HeapReAlloc` or `HeapCreate`. So the world, the databases loaded at startup, the interface's windows and the graphics' wrappers are all blocks of the process's default heap, made by the same function on the same thread.
- **The others in the same heap.** `tbb.dll` allocates through `ucrtbase` (it imports `api-ms-win-crt-heap-l1-1-0`), which is the same process heap by another path: the game calls TBB's allocator at 31 places (`?allocate_via_handler_v3`, from `0x7dbd5` on) and its cache-aligned one at 7 (`?NFS_Allocate`). Direct3D's runtime and the driver keep most of theirs outside the heaps. The memory account listed six heaps at the main menu and after the 1780.7.1 save was loaded, the process's holding all but some 100 KB; the framework's own allocations are blocks of the process heap too.
- **The large blocks** are the heap's own. The game's only `VirtualAlloc` (`0x171f571`, in `0x171f530`) serves 24 objects of 0x48 bytes (`0x212cd0` and its neighbors, each in a page of its own that `VirtualProtect` makes read-only after it is filled, `0x212c18`), not the world's arrays. The two blocks of about 55 MB that M1 found outside the heap's regions, the countries' and the provinces' arrays, are therefore `HeapAlloc`'s large blocks, which the heap takes from `NtAllocateVirtualMemory` itself (_inferred_ from the absence of another allocator; the heap's list of its large blocks was not walked).
- **How much.** At the main menu, the game's heap held 1.80 GB (2.04 GB committed). With the 1780.7.1 save loaded: 2.08 GB (2.36 GB committed) of a process's 4.35 GB of private bytes, and 1.99 GB outside the heaps. So a late world adds some 0.3 GB to a heap already holding 1.8 GB of what the startup loaded, which the world's objects point into (their types, cultures, religions and the rest).

## Application scratch buffer

- **`CApplication::Init` (`0x14c02b0`, `0x14c02e3`)** allocates a single `0x8c00000`-byte (140 MiB) block via `operator new`, zeroes it with `memset`, stores the base at `[app + 0x340]` (`app = [0x242bf50]`), and exposes two halves:
  - `[app + 0x330]` (50 MiB, `0x3200000`): shared with `CTextureHandler + 0x68` (`+0x70 = 0x3200000`) in `CGraphics::Init` (`0x14d9a20`, `0x14daaf9`) and borrowed inside 15 scoped callers: `0x5c58c0` (cloud save upload), `0x87b9e0` (`INIT_MAP_LOGIC`), `0x89ed90` (terrain generation), `0x8a0a70` (map generator pass), `0xd7aad0` (file transfer zip build), `0xd81c50` (file copy helper), `0xd84b80` (save load decompression), `0x10b2b70` (flag atlas load, wrapping `0x10c7280`), `0x10b6c50` (minimap redraw), `0x10d9aa0` (front-end F10 screenshot; called every main-menu frame from `0x10d2e80` at `0x10d3d42` and returns immediately at `0x10d9ad4` when `[rcx + 0x7bc] <= 0`), `0x1115350` (gamesetup transfer receive), `0x11c0930` (save description parser), `0x12eebf0`, `0x1301190`, and `0x1301330` (map texture builders). Because the entire 140 MiB block is contiguous and committed in vanilla, `0x12eebf0` (`pdxmaptexturegeneration.cpp:435`, writing `width * height * 4` bytes starting at `[app + 0x330]`, 44.0 MiB on vanilla `5632 x 2048`) spills past the nominal 50 MiB split into the unused trailing 90 MiB on larger maps (for example 62.5 MiB on a `6400 x 2560` map).
  - `[app + 0x338]` (90 MiB, `0x5a00000`): borrowed by 3 callers: `0x5cd120` (compressed save read), `0x5ce5f0` (compressed save write), and `0x812b10` (in-game F10 map screenshot).
- **Texture handler readers of `+0x68`**: `CTextureHandler::LoadTexture` (`0x16c2980`) checks `[handler + 0x68] != 0 && *(int*)(handler + 0x70) >= size` and falls back to exact-size `operator new`/`operator delete` otherwise; `CTextureHandler::ReloadTexture` (`0x16c4220`) reads `[rdi + 0x68]` at `0x16c43ab` without a null check and keeps zero-copy decoded image pointers into it from `PHYSFS_read` (`0x19f8150`) through D3D9 texture upload (`0x16c45d4`) when `file_size < 0x1000000`.
- **Teardown**: `CApplication::~CApplication` (`0x14c0010`) checks `[rbx + 0x340] != 0` (`0x14c010d`) before passing it to `operator delete`.


## Other recorded addresses

Recorded sites and partially understood addresses; a listing is not a complete function account.

| RVA | Kind | Known role or scope |
| --- | --- | --- |
| `0x158097a` | code | a posted command read back |


## Limits of the reading

The heap was not walked to prove that the observed 55 MB arrays were large heap blocks. World pointers were not proved to remain inside that heap; TBB, aligned allocation and Windows allocation coverage were incomplete. No second process was started against a live world, and image-base observations covered two games, one boot and one machine.
