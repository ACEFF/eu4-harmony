//! What the save checksum (GLOSSARY) of a save loaded in a session reads, in
//! vanilla too: the in-game load reads the save from disk, and a file's
//! stream sums its bytes otherwise than the memory stream the save was
//! written from, so such a save never matched and turned achievements off.
//! The file is summed as the save was.
use eu4_harmony_core_native::objects::MemoryStream;
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::save_sum::SaveSum;
use std::sync::atomic::{AtomicUsize, Ordering};

/// In the save checksum (`0x14e3390(out, stream, cut, salt, salt length)`),
/// the stream's sum of its bytes: `call r12`, the stream in `rbx`, how many
/// bytes in `edx` (-1 for all of them).
const SAVE_CHECKSUM_SUM: usize = 0x14e33f9;
const SAVE_CHECKSUM_SUM_DONE: usize = 0x14e3403;
/// A file's stream (vtable [`MemoryStream::FILE_VTABLE`]): its sum of its bytes, its
/// method at `+0x98`, and where it keeps the file.
const FILE_STREAM_SUM: usize = 0x1710c00;
const FILE_STREAM_SUM_METHOD: usize = 0x98;
const FILE_STREAM_FILE: usize = 0x38;

/// The game's file stream's sum, for the stub to tell a file's stream by.
static FILE_STREAM_SUM_AT: AtomicUsize = AtomicUsize::new(0);

/// A file's stream's sum of `count` of its bytes (-1 for all), as the memory
/// stream the save was written from summed them; the game's own sum when
/// the file cannot be read.
fn file_stream_sum(stream: usize, count: i32) -> u32 {
    let m = eu4_harmony_core_native::hooked_memory();
    let mut sum = SaveSum::default();
    let read = m
        .ptr(stream + FILE_STREAM_FILE)
        .and_then(|holder| m.ptr(holder))
        .and_then(|file| eu4_harmony_core_native::physfs::read_from_start(file, u64::try_from(count).ok(), |bytes| sum.add(bytes)));
    match read {
        Ok(()) => sum.value(),
        Err(e) => {
            log!("repairs: the save checksum of a file is summed by the game, which never matches the save's: {e}");
            m.call(FILE_STREAM_SUM_AT.load(Ordering::Relaxed), &[stream, count as u32 as usize]).map_or(0, |v| v as u32)
        }
    }
}

mid_hook! {
    /// Replaces the save checksum's sum of the stream's bytes: a file's stream
    /// is summed by [`file_stream_sum`], any other by its own method.
    SAVE_CHECKSUM_SUM_HOOK(ctx) -> Done = SAVE_CHECKSUM_SUM_DONE => {
        let stream = ctx.rbx;
        let count = ctx.edx() as i32;
        ctx.rcx = stream;
        let sum = if ctx.r12 == FILE_STREAM_SUM_AT.load(Ordering::Relaxed) {
            file_stream_sum(stream, count)
        } else {
            let method: unsafe extern "C" fn(usize, i32, usize, usize) -> u32 = unsafe { std::mem::transmute(ctx.r12) };
            unsafe { method(stream, count, ctx.r8, ctx.r9) }
        };
        ctx.set_eax(sum);
        unsafe { *(ctx.frame_addr(-0x38) as *mut u8) = 0 };
        Exit::Done
    }
}

/// The repair as the world reset sees it ([`super::REPAIRS`]): it counts
/// nothing.
pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

pub(super) fn points() -> Vec<Point> {
    vec![
        // The save checksum calls the stream's sum, its method at +0x98; a
        // file's stream sums its file, which it keeps at +0x38, from a holder.
        Point::keep(0x14e33d5usize, "4c 8b a0 98 00 00 00", "save checksum stream sum method").uses(&[FILE_STREAM_SUM_METHOD]),
        Point::mid_hook(SAVE_CHECKSUM_SUM, "48 8b cb 41 ff d4 c6 45 c8 00", "save checksum stream sum", &SAVE_CHECKSUM_SUM_HOOK),
        Point::keep(SAVE_CHECKSUM_SUM_DONE, "45 33 e4 4c 89 64 24 70", "save checksum after the sum"),
        Point::method(MemoryStream::FILE_VTABLE, FILE_STREAM_SUM_METHOD, FILE_STREAM_SUM, "file stream sum method"),
        Point::keep(FILE_STREAM_SUM, "48 8b 49 38 e9 a7 ed ff ff", "file stream sum").uses(&[FILE_STREAM_FILE]).recorded(&FILE_STREAM_SUM_AT),
        Point::keep(0x170f9e0usize, "48 8b 09 e8 d8 74 2e 00", "file stream sum's file"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_is_summed_as_a_memory_stream_sums_it_in_any_pieces() {
        let bytes = [&[0xff; 300][..], b"checksum="].concat();
        let mut whole = SaveSum::default();
        whole.add(&bytes);
        // Past 0xffff a memory stream shifts right by 16, where a file's
        // stream would give 0x2e6541f9.
        assert_eq!(whole.value(), 0x2d67b397);
        let mut pieces = SaveSum::default();
        for piece in bytes.chunks(7) {
            pieces.add(piece);
        }
        assert_eq!(pieces.value(), whole.value());
    }
}
