//! Memory footprint reductions that preserve game behavior while avoiding
//! redundant heap allocations and permanently committed scratch pages.
//!
//! - `scope_names`: interns immutable `CScopeName` (`0x218` B) instances
//!   allocated by `CScopeEffect` (`0xdd2c90`) and `CScopeTrigger` (`0xb89f60`).
//! - `trigger_switch`: stores `CTriggerSwitchEffect` (`0x69edf0`) case tokens
//!   in a compact byte arena instead of `std::vector<CToken>` (`0x208` B each).
//! - `scratch_buffer`: reserves `CApplication`'s 140 MiB scratch buffer with
//!   `VirtualAlloc(MEM_RESERVE)` and commits/decommits the contiguous 140 MiB
//!   block on demand around its scoped callers.
//! - `lazy_meshes`: defers `CPdxMeshType::Load` (`0x1589060`) at startup
//!   (`0x14dc390`) until first instantiation or direct mesh-type access.
pub(crate) mod lazy_meshes;
pub(crate) mod scope_names;
pub(crate) mod scratch_buffer;
pub(crate) mod trigger_switch;

/// Offset of the NUL-terminated raw token text (`char[512]`) inside `CToken` (`0x208` B).
pub(crate) const TOKEN_TEXT_OFFSET: usize = 0x04;
/// Capacity of `CToken`'s raw text buffer (`char[512]`, including NUL).
pub(crate) const TOKEN_TEXT_CAP: usize = 0x200;
/// Offset of `CToken::is_quoted` (`u8`) immediately following `char[512]`.
pub(crate) const TOKEN_QUOTED_OFFSET: usize = 0x204;

/// Ensures the reserved 140 MiB application scratch region is committed for
/// the duration of `f` when `ptr` points inside it.
pub(crate) fn with_scratch_for_ptr<R>(ptr: usize, f: impl FnOnce() -> R) -> R {
    scratch_buffer::with_scratch_for_ptr(ptr, f)
}
