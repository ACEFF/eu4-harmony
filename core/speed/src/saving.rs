//! A shorter stop for a save, the save the same (docs/game/program/saves.md).
//!
//! - `background`: a local save's entries compressed by a thread of the
//!   framework's after the game wrote them, instead of on the main thread.
//! - `stored`: the entries the game then deflates at level 0 copied into the
//!   zip's stored blocks, their CRC taken on the pool.
//! - `parallel`: the countries and provinces of the game state written on
//!   several threads at once, and the pool that takes the other parts.
//! - `sum`: the save checksum's sum taken on the pool.
//! - `update_thread`: the thread the game updates during a save woken when the
//!   save is written.
pub(crate) mod background;
pub(crate) mod parallel;
pub(crate) mod stored;
pub(crate) mod sum;
pub(crate) mod update_thread;

use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    application::functions::{VECTOR_ADOPT, VECTOR_ALLOC},
    MemoryStream, ValVec,
};

/// Extra headroom reserved beyond the current entry so central directory writes
/// do not trigger another reallocation.
const STREAM_RESERVE_SLACK: usize = 64 * 1024;

/// `MemoryStream` registers the alternate vtable via `Point::method` at
/// `ALT_VTABLE + WRITE_SLOT`, so compare against that checked address rather
/// than `m.at(ALT_VTABLE)`.
pub(crate) fn is_memory_stream_vtable(m: Memory, vtable: usize) -> bool {
    vtable == m.at(MemoryStream::VTABLE) || vtable.wrapping_add(MemoryStream::WRITE_SLOT) == m.at(MemoryStream::ALT_VTABLE + MemoryStream::WRITE_SLOT)
}

/// Pre-reserves the output `CMemoryStream`'s growing vector once so writing
/// `additional` bytes does not trigger repeated geometric reallocations in
/// `0x1718f80`.
pub(crate) fn reserve_memory_stream(m: Memory, out: usize, additional: usize) {
    let Some(stream) = MemoryStream::from_addr(out) else { return };
    let Ok(vtable) = stream.vtable(&m) else { return };
    if !is_memory_stream_vtable(m, vtable) {
        return;
    }
    let Ok(growing) = stream.growing(&m) else { return };
    let Some(growing_vec) = ValVec::<u8>::from_addr(growing) else { return };
    let (Ok(cap_fixed), Ok(at)) = (stream.capacity(&m), stream.at(&m)) else { return };
    let (Ok(cap_fixed), Ok(at)) = (usize::try_from(cap_fixed), usize::try_from(at)) else { return };
    let (Ok(begin), Ok(end), Ok(cap_end)) = (growing_vec.begin(&m), growing_vec.end(&m), growing_vec.capacity(&m)) else { return };
    let (Some(cur_len), Some(cur_cap)) = (end.checked_sub(begin), cap_end.checked_sub(begin)) else { return };
    if cur_len > cur_cap || (cur_len > 0 && begin == 0) {
        return;
    }
    let has_fixed_buf = stream.buffer(&m).ok().is_some_and(|p| p != 0);
    let fixed_rem = if has_fixed_buf { cap_fixed.saturating_sub(at) } else { 0 };
    let need_grow = additional.saturating_sub(fixed_rem);
    let Some(needed_len) = cur_len.checked_add(need_grow) else { return };
    if cur_cap >= needed_len {
        return;
    }
    let target_cap = needed_len.saturating_add(STREAM_RESERVE_SLACK);
    if target_cap > i32::MAX as usize {
        return;
    }
    let Ok(new_buf) = VECTOR_ALLOC.call(&m, [target_cap]) else { return };
    if new_buf == 0 {
        return;
    }
    if cur_len > 0 {
        let dst = unsafe { std::slice::from_raw_parts_mut(new_buf as *mut u8, cur_len) };
        if m.read_into(begin, dst).is_err() {
            let mut temp = [new_buf, new_buf, new_buf + target_cap];
            let _ = VECTOR_ADOPT.call(&m, [&raw mut temp as usize, 0, 0, 0]);
            return;
        }
    }
    let _ = VECTOR_ADOPT.call(&m, [growing_vec.addr(), new_buf, cur_len, target_cap]);
}
