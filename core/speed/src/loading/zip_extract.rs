//! Fast ZIP entry extraction (`0x153bce0`) for compressed saves and archives.
//!
//! Vanilla `0x153bce0(zip_reader, out_stream, entry_name)` inflates method-8
//! entries through bundled zlib 1.2.3 in chunks and verifies CRC-32 with a
//! byte-at-a-time lookup loop (`~109 ms` for CRC alone + `~57 ms` for inflate
//! on a 70 MB late-game `gamestate`).
//!
//! This replacement preserves every header, size, CRC-32, and data-descriptor
//! check of `0x153bce0` while replacing method-0 and method-8 extraction with:
//! 1. Single-shot `miniz_oxide` non-wrapping inflate directly into an
//!    exact-sized output buffer.
//! 2. Parallel 8-byte slice-by-8 CRC-32 verification across `loading::pool()`
//!    combined with `crc32_combine`.
//! 3. Pre-reservation of the destination `CMemoryStream` so writing 70 MB does
//!    not trigger repeated geometric reallocations.
//!
//! Unsupported compression methods (such as method 12 / bzip2) and malformed
//! reader states fall back to native `0x153bce0`.
use crate::pool::Work;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_base::zip::{crc32, crc32_combine, inflate, DEFLATED, STORED};
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::stream;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const EXTRACT_ENTRY: usize = 0x153bce0;

const ZIP_SOURCE_STREAM: usize = 0x00;
const ZIP_ENTRIES_PTR: usize = 0x10;
const ZIP_ENTRY_COUNT: usize = 0x32;
const ZIP_SCRATCH_BUF: usize = 0x50;

const ENTRY_VERSION: usize = 0x06;
const ENTRY_FLAGS: usize = 0x08;
const ENTRY_METHOD: usize = 0x0a;
const ENTRY_TIME: usize = 0x0c;
const ENTRY_DATE: usize = 0x0e;
const ENTRY_CRC: usize = 0x10;
const ENTRY_PACKED: usize = 0x14;
const ENTRY_UNPACKED: usize = 0x18;
const ENTRY_NAME_LEN: usize = 0x1c;
const ENTRY_LOCAL_OFFSET: usize = 0x2a;
const ENTRY_NAME_PTR: usize = 0x30;

const STREAM_READ_BYTES: usize = 0x20;
const STREAM_WRITE: usize = stream::WRITE_SLOT;
const STREAM_SEEK: usize = 0x60;
const STREAM_SIZE: usize = stream::SIZE_SLOT;

const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const DATA_DESCRIPTOR_SIG: u32 = 0x0807_4b50;
/// Cap single-shot whole-entry buffers so malformed or huge archives fall back
/// to native chunked streaming instead of risking an uncatchable allocator OOM.
const MAX_FAST_BUFFER_BYTES: usize = 512 << 20;
const PARALLEL_CRC_MIN_BYTES: usize = 2 << 20;
const PARALLEL_CRC_PARTS: usize = 16;
const POOL_TIMEOUT: Duration = Duration::from_secs(30);

type ExtractEntryFn = unsafe extern "C" fn(usize, usize, usize) -> u8;

static ORIGINAL_EXTRACT: Function<ExtractEntryFn> = Function::new();

/// Replaces `0x153bce0` ZIP entry extraction with single-shot inflate,
/// parallel slice-by-8 CRC-32, and destination stream pre-reservation.
pub const SPEED_UP: SpeedUp = SpeedUp::new("zip-extract", "loading", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            EXTRACT_ENTRY,
            "48 89 5c 24 18 48 89 54 24 10 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 d9 48 81 ec f0 00",
            "extract entry from ZIP archive",
            extract_entry as ExtractEntryFn,
            &ORIGINAL_EXTRACT,
        ),
        Point::keep(0x153bd15usize, "0f b7 79 32 85 ff 74 52 0f 1f 00 41 8b d9 4d 8b 5e 10 49 8b 04 db 4c 39 78 30", "zip central directory table and count")
            .uses(&[ZIP_ENTRY_COUNT, ZIP_ENTRIES_PTR, ENTRY_NAME_PTR]),
        Point::keep(0x153bd99usize, "49 8b 0e 48 8b 01 41 8b 55 2a ff 50 60", "zip seek to local header")
            .uses(&[ZIP_SOURCE_STREAM, ENTRY_LOCAL_OFFSET, STREAM_SEEK]),
        Point::keep(0x153bdd3usize, "49 8b 0e 48 8b 01 41 b8 1e 00 00 00 48 8d 54 24 30 ff 50 20", "zip read local header bytes")
            .uses(&[ZIP_SOURCE_STREAM, STREAM_READ_BYTES]),
        Point::keep(
            0x153be7ausize,
            "66 41 39 45 06 75 3b 41 0f b7 55 08 66 3b 54 24 36 75 2f 0f b7 44 24 38 66 41 39 45 0a 75 23 0f b7 44 24 3a 66 41 39 45 0c 75 17 0f b7 44 24 3c 66 41 39 45 0e 75",
            "zip local header field checks",
        )
        .uses(&[ENTRY_VERSION, ENTRY_FLAGS, ENTRY_METHOD, ENTRY_TIME, ENTRY_DATE]),
        Point::keep(0x153bec8usize, "8b 44 24 3e 41 39 45 10 75 18 8b 44 24 42 41 39 45 14 75 0e 8b 44 24 46 41 39 45 18 75", "zip entry crc and sizes")
            .uses(&[ENTRY_CRC, ENTRY_PACKED, ENTRY_UNPACKED]),
        Point::keep(0x153beb1usize, "66 41 39 4d 1c 75 04 b1 01 eb 07", "zip entry name length check").uses(&[ENTRY_NAME_LEN]),
        Point::keep(0x153c04eusize, "48 8b 75 6f 48 8b 06 4d 63 c1 49 8b d6 48 8b ce ff 50 50", "zip write extracted bytes").uses(&[STREAM_WRITE]),
        Point::keep(0x153c0b6usize, "4d 8b 66 58 4d 8b 7e 50", "zip reader scratch buffer pointer and size").uses(&[ZIP_SCRATCH_BUF]),
    ]
}

struct CrcWork {
    ptr: usize,
    len: usize,
    parts: usize,
    next: AtomicUsize,
    abandoned: AtomicBool,
    results: Mutex<Vec<u32>>,
}

impl Work for CrcWork {
    fn work(&self, _on_worker: bool) {
        loop {
            if self.abandoned.load(Ordering::Relaxed) {
                return;
            }
            let idx = self.next.fetch_add(1, Ordering::Relaxed);
            if idx >= self.parts {
                return;
            }
            let start = idx * self.len / self.parts;
            let end = (idx + 1) * self.len / self.parts;
            let slice = unsafe { std::slice::from_raw_parts((self.ptr + start) as *const u8, end - start) };
            let c = crc32(slice);
            let mut guard = self.results.lock().unwrap_or_else(|e| e.into_inner());
            guard[idx] = c;
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

fn crc32_parallel(data: &[u8]) -> u32 {
    if data.len() < PARALLEL_CRC_MIN_BYTES {
        return crc32(data);
    }
    let pool = crate::loading::pool();
    if pool.is_broken() {
        return crc32(data);
    }
    let parts = PARALLEL_CRC_PARTS;
    let work = Arc::new(CrcWork {
        ptr: data.as_ptr() as usize,
        len: data.len(),
        parts,
        next: AtomicUsize::new(0),
        abandoned: AtomicBool::new(false),
        results: Mutex::new(vec![0u32; parts]),
    });
    if pool.run_draining(work.clone(), POOL_TIMEOUT, "zip-extract: CRC pool timed out").is_none() {
        return crc32(data);
    }
    let guard = work.results.lock().unwrap_or_else(|e| e.into_inner());
    let mut combined = 0u32;
    for (idx, &part_crc) in guard.iter().enumerate() {
        let start = idx * data.len() / parts;
        let end = (idx + 1) * data.len() / parts;
        combined = crc32_combine(combined, part_crc, end - start);
    }
    combined
}

#[inline]
fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn entry_fits_in_stream(local_offset: usize, header_len: usize, skip_len: usize, packed_len: usize, stream_size: usize) -> bool {
    local_offset.checked_add(header_len).and_then(|n| n.checked_add(skip_len)).and_then(|n| n.checked_add(packed_len)).is_some_and(|end| end <= stream_size)
}

enum FastOutcome {
    Done(u8),
    Fallback,
}

fn extract_fast(m: Memory, zip_reader: usize, out_stream: usize, entry_name_str: usize) -> FastOutcome {
    let Ok(entry_count) = m.u16(zip_reader + ZIP_ENTRY_COUNT) else {
        return FastOutcome::Fallback;
    };
    if entry_count == 0 {
        return FastOutcome::Done(0);
    }
    let Ok(entries_ptr) = m.ptr(zip_reader + ZIP_ENTRIES_PTR) else {
        return FastOutcome::Fallback;
    };
    if entries_ptr == 0 {
        return FastOutcome::Fallback;
    }
    let wanted = unsafe { game_string::text(entry_name_str as *const u8) };

    let mut found_entry = 0usize;
    for i in 0..entry_count as usize {
        let Ok(entry) = m.ptr(entries_ptr + i * 8) else {
            return FastOutcome::Fallback;
        };
        if entry == 0 {
            return FastOutcome::Done(0);
        }
        let Ok(name_ptr) = m.ptr(entry + ENTRY_NAME_PTR) else {
            return FastOutcome::Fallback;
        };
        if name_ptr == 0 {
            return FastOutcome::Done(0);
        }
        let name = unsafe { CStr::from_ptr(name_ptr as *const i8) }.to_bytes();
        if name == wanted {
            found_entry = entry;
            break;
        }
    }
    if found_entry == 0 {
        return FastOutcome::Done(0);
    }

    let Ok(method) = m.u16(found_entry + ENTRY_METHOD) else {
        return FastOutcome::Fallback;
    };
    if method != STORED && method != DEFLATED {
        return FastOutcome::Fallback;
    }

    let (Ok(version), Ok(flags), Ok(time), Ok(date)) =
        (m.u16(found_entry + ENTRY_VERSION), m.u16(found_entry + ENTRY_FLAGS), m.u16(found_entry + ENTRY_TIME), m.u16(found_entry + ENTRY_DATE))
    else {
        return FastOutcome::Fallback;
    };
    let (Ok(expected_crc), Ok(packed_u32), Ok(unpacked_u32), Ok(name_len), Ok(local_offset)) = (
        m.u32(found_entry + ENTRY_CRC),
        m.u32(found_entry + ENTRY_PACKED),
        m.u32(found_entry + ENTRY_UNPACKED),
        m.u16(found_entry + ENTRY_NAME_LEN),
        m.u32(found_entry + ENTRY_LOCAL_OFFSET),
    ) else {
        return FastOutcome::Fallback;
    };

    // Native `0x153bce0` uses signed 32-bit lengths; fall back for edge or huge
    // sizes so malformed headers can never trigger a huge single-shot allocation.
    if (packed_u32 as i32) < 0 || (unpacked_u32 as i32) < 0 {
        return FastOutcome::Fallback;
    }
    let packed_len = packed_u32 as usize;
    let unpacked_len = unpacked_u32 as usize;
    if packed_len > MAX_FAST_BUFFER_BYTES || unpacked_len > MAX_FAST_BUFFER_BYTES {
        return FastOutcome::Fallback;
    }

    let Ok(source_stream) = m.ptr(zip_reader + ZIP_SOURCE_STREAM) else {
        return FastOutcome::Fallback;
    };
    let (Ok(seek_fn), Ok(read_fn), Ok(size_fn), Ok(write_fn)) = (
        m.vslot(source_stream, STREAM_SEEK),
        m.vslot(source_stream, STREAM_READ_BYTES),
        m.vslot(source_stream, STREAM_SIZE),
        m.vslot(out_stream, STREAM_WRITE),
    ) else {
        return FastOutcome::Fallback;
    };
    let Ok(stream_size) = m.call(size_fn, &[source_stream]) else {
        return FastOutcome::Fallback;
    };
    if (stream_size as i64) < 0 {
        return FastOutcome::Fallback;
    }

    if m.call(seek_fn, &[source_stream, local_offset as usize]).is_err() {
        return FastOutcome::Fallback;
    }
    let mut header = [0u8; 30];
    let Ok(ok) = m.call(read_fn, &[source_stream, header.as_mut_ptr() as usize, header.len()]) else {
        return FastOutcome::Fallback;
    };
    if ok as u8 == 0 || le_u32(&header, 0) != LOCAL_HEADER_SIG {
        return FastOutcome::Done(0);
    }
    let local_name_len = le_u16(&header, 26);
    let local_extra_len = le_u16(&header, 28);
    let skip_len = usize::from(local_name_len) + usize::from(local_extra_len);
    if skip_len > 0 {
        let mut skip = vec![0u8; skip_len];
        let Ok(ok) = m.call(read_fn, &[source_stream, skip.as_mut_ptr() as usize, skip_len]) else {
            return FastOutcome::Fallback;
        };
        if ok as u8 == 0 {
            return FastOutcome::Done(0);
        }
    }

    let local_version = le_u16(&header, 4);
    let local_flags = le_u16(&header, 6);
    let local_method = le_u16(&header, 8);
    let local_time = le_u16(&header, 10);
    let local_date = le_u16(&header, 12);
    let mut header_ok =
        version == local_version && flags == local_flags && method == local_method && time == local_time && date == local_date && name_len == local_name_len;
    if (flags & 8) == 0 {
        header_ok &= expected_crc == le_u32(&header, 14) && packed_u32 == le_u32(&header, 18) && unpacked_u32 == le_u32(&header, 22);
    }
    if !header_ok {
        return FastOutcome::Done(0);
    }

    if !entry_fits_in_stream(local_offset as usize, header.len(), skip_len, packed_len, stream_size) {
        return FastOutcome::Fallback;
    }

    let mut packed = Vec::new();
    if packed_len > 0 {
        if packed.try_reserve_exact(packed_len).is_err() {
            return FastOutcome::Fallback;
        }
        packed.resize(packed_len, 0);
        let Ok(ok) = m.call(read_fn, &[source_stream, packed.as_mut_ptr() as usize, packed_len]) else {
            return FastOutcome::Fallback;
        };
        if ok as u8 == 0 {
            return FastOutcome::Done(0);
        }
    }

    let unpacked = if method == STORED {
        packed
    } else {
        let Ok(out) = inflate(&packed, unpacked_len) else {
            return FastOutcome::Fallback;
        };
        drop(packed);
        if out.len() != unpacked_len {
            return FastOutcome::Fallback;
        }
        out
    };

    if crc32_parallel(&unpacked) != expected_crc {
        return FastOutcome::Done(0);
    }

    if (local_flags & 8) != 0 {
        let mut desc = [0u8; 16];
        let Ok(ok) = m.call(read_fn, &[source_stream, desc.as_mut_ptr() as usize, desc.len()]) else {
            return FastOutcome::Fallback;
        };
        if ok as u8 == 0
            || le_u32(&desc, 0) != DATA_DESCRIPTOR_SIG
            || le_u32(&desc, 4) != expected_crc
            || le_u32(&desc, 8) != packed_u32
            || le_u32(&desc, 12) != unpacked_u32
        {
            return FastOutcome::Done(0);
        }
    }

    if !unpacked.is_empty() {
        crate::saving::reserve_memory_stream(m, out_stream, unpacked.len());
        if m.call(write_fn, &[out_stream, unpacked.as_ptr() as usize, unpacked.len()]).is_err() {
            // `out_stream` may already be partially written; do not re-enter native.
            return FastOutcome::Done(0);
        }
    }

    FastOutcome::Done(1)
}

#[called_by_game]
unsafe extern "C" fn extract_entry(zip_reader: usize, out_stream: usize, entry_name_str: usize) -> u8 {
    if zip_reader == 0 || out_stream == 0 || entry_name_str == 0 {
        return unsafe { ORIGINAL_EXTRACT.get()(zip_reader, out_stream, entry_name_str) };
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let outcome = eu4_harmony_core_base::guarded("zip extract", || extract_fast(m, zip_reader, out_stream, entry_name_str));
    match outcome {
        FastOutcome::Done(v) => v,
        FastOutcome::Fallback => {
            let scratch_ptr = m.ptr(zip_reader + ZIP_SCRATCH_BUF).unwrap_or(0);
            crate::memory::with_scratch_for_ptr(scratch_ptr, || unsafe { ORIGINAL_EXTRACT.get()(zip_reader, out_stream, entry_name_str) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_crc32_matches_serial_across_sizes() {
        let buf: Vec<u8> = (0..(PARALLEL_CRC_MIN_BYTES + 123_457)).map(|i| (i.wrapping_mul(31) ^ (i >> 7)) as u8).collect();
        for &len in &[0usize, 1, 17, 1024, PARALLEL_CRC_MIN_BYTES - 1, PARALLEL_CRC_MIN_BYTES, buf.len()] {
            assert_eq!(crc32_parallel(&buf[..len]), crc32(&buf[..len]), "len={len}");
        }
    }

    #[test]
    fn entry_fits_in_stream_rejects_oversized_and_overflowing_headers() {
        assert!(entry_fits_in_stream(0, 30, 10, 100, 140));
        assert!(!entry_fits_in_stream(0, 30, 10, 101, 140));
        assert!(!entry_fits_in_stream(100, 30, 0, i32::MAX as usize, 1024));
        assert!(!entry_fits_in_stream(usize::MAX - 10, 30, 0, 1, usize::MAX));
    }
}
