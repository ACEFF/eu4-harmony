//! A local save's entries copied into its zip's stored blocks
//! .
//!
//! During a local save the game deflates its entries at level 0
//! (`super::background`), which still passes the data through zlib and takes
//! its CRC a byte at a time, a quarter of an autosave's stop
//! (docs/game/program/saves.md, "Where a save's zip goes"). So at level 0 the
//! framework copies an entry's data into the zip's stored blocks itself: the
//! same entry, framed in blocks of its own, its CRC taken in parts by the
//! threads that write the game state (`super::parallel`) and combined.
use super::background::COPY_LEVEL;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_base::zip::{crc32, crc32_combine};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::stream;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;

/// `(zip, data stream, buffer, its size, &crc, level) -> bytes written`: an
/// entry's data deflated into the zip's stream (`[zip]`), from the start of
/// the data stream to its size, its CRC carried in the register at `crc`
/// (`!0` at the start), which it leaves inverted. Where it reads the stream's
/// size, moves to a place in it and reads it, and where it writes.
const DEFLATE: usize = 0x153c790;
const DEFLATE_READS: usize = 0x153c834;
const DEFLATE_WRITES: usize = 0x153c8f2;
/// A stream's methods: its size, a move to a place, a read, a write.
const STREAM_SIZE: usize = stream::SIZE_SLOT;
const STREAM_SEEK: usize = 0x60;
const STREAM_READ: usize = 0x20;
const STREAM_WRITE: usize = stream::WRITE_SLOT;

/// A stored block holds at most this many bytes; the framework reads and
/// writes sixteen at a time.
pub(super) const STORED_BLOCK: usize = 0xffff;
const STORED_BATCH: usize = 16 * STORED_BLOCK;

/// Left to the game, its deflate copies at level 0, through zlib.
pub const SPEED_UP: SpeedUp = SpeedUp::new("stored-copy", "saving", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::replace(DEFLATE, "48 8b c4 48 89 58 10 48 89 68 18 48 89 70 20 48", "zip deflate", deflate as Deflate, &ORIGINAL_DEFLATE),
        Point::keep(
            DEFLATE_READS,
            "49 8b 1e 49 8b ce ff 93 88 00 00 00 2b c7 49 8b ce 8b d0 ff 53 60 49 8b 06 41 3b fc 41 8b dc 48 8b d5 0f 4c df 49 8b ce 44 8b c3 ff 50 20",
            "zip deflate reads its data",
        )
        .uses(&[STREAM_SIZE, STREAM_SEEK, STREAM_READ]),
        Point::keep(DEFLATE_WRITES, "48 8b 84 24 d0 00 00 00 49 8d 14 2c 03 f3 4c 63 c3 48 8b 08 48 8b 01 ff 50 50", "zip deflate writes")
            .uses(&[STREAM_WRITE]),
    ]
}

type Deflate = extern "C" fn(usize, usize, usize, usize, *mut u32, i32) -> u32;
static ORIGINAL_DEFLATE: Function<Deflate> = Function::new();

/// The game's deflate, but at the level a local save's entries get, which
/// copies, the framework's copy into stored blocks.
#[called_by_game]
extern "C" fn deflate(zip: usize, data: usize, buffer: usize, size: usize, crc: *mut u32, level: i32) -> u32 {
    if level != COPY_LEVEL as i32 {
        return ORIGINAL_DEFLATE.get()(zip, data, buffer, size, crc, level);
    }
    eu4_harmony_core_base::guarded("zip deflate", || match store(eu4_harmony_core_native::hooked_memory(), zip, data, crc) {
        Ok(written) => written,
        Err(e) => {
            // What the game's deflate answers when zlib fails.
            log!("saves: an entry could not be stored: {e}");
            0
        }
    })
}

/// Returns `(part1_ptr, part1_len, part2_ptr, part2_len)` for a native
/// `CMemoryStream` whose fixed + growing storage matches `expected_size`.
fn memory_stream_parts(m: Memory, s: usize, expected_size: usize) -> Option<(usize, usize, usize, usize)> {
    let vtable = m.ptr(s).ok()?;
    if !super::is_memory_stream_vtable(m, vtable) {
        return None;
    }
    let kept = usize::try_from(m.i32(s + stream::KEPT).ok()?).ok()?;
    let cap_fixed = usize::try_from(m.i32(s + stream::CAPACITY).ok()?).ok()?;
    let buf = if kept > 0 {
        let p = m.ptr(s + stream::BUFFER).ok()?;
        if p == 0 {
            return None;
        }
        p
    } else {
        0
    };
    let growing = m.ptr(s + stream::GROWING).ok()?;
    let (grow_ptr, grow_len) = if growing != 0 {
        let begin = m.ptr(growing).ok()?;
        let end = m.ptr(growing + 8).ok()?;
        let len = end.checked_sub(begin)?;
        if len > 0 && begin == 0 {
            return None;
        }
        (begin, len)
    } else {
        (0, 0)
    };
    if kept > 0 && grow_len > 0 && kept != cap_fixed {
        return None;
    }
    if kept.checked_add(grow_len)? != expected_size {
        return None;
    }
    Some((buf, kept, grow_ptr, grow_len))
}

/// Exact number of bytes emitted by deflate stored-block framing for `size`
/// input bytes.
fn stored_framed_len(size: usize) -> usize {
    if size == 0 {
        5
    } else {
        size + size.div_ceil(STORED_BLOCK) * 5
    }
}

/// Copies the data stream into the zip's stream as stored blocks; the bytes
/// written.
fn store(m: Memory, zip: usize, data: usize, crc: *mut u32) -> Result<u32> {
    let size = (m.call(m.vslot(data, STREAM_SIZE)?, &[data])? as i32).max(0) as usize;
    let out = m.ptr(zip)?;
    let write = m.vslot(out, STREAM_WRITE)?;
    let framed_len = stored_framed_len(size);
    super::reserve_memory_stream(m, out, framed_len);

    if let Some((p1, l1, p2, l2)) = memory_stream_parts(m, data, size) {
        let s1 = if l1 > 0 { unsafe { std::slice::from_raw_parts(p1 as *const u8, l1) } } else { &[] };
        let s2 = if l2 > 0 { unsafe { std::slice::from_raw_parts(p2 as *const u8, l2) } } else { &[] };
        let entry_crc = match (s1.is_empty(), s2.is_empty()) {
            (true, true) => 0,
            (false, true) => crc_on_threads(s1),
            (true, false) => crc_on_threads(s2),
            (false, false) => crc32_combine(crc_on_threads(s1), crc_on_threads(s2), s2.len()),
        };
        unsafe { *crc = crc32_combine(!*crc, entry_crc, size) };
        let written = write_stored_from_slices(s1, s2, |buf| {
            m.call(write, &[out, buf.as_ptr() as usize, buf.len()])?;
            Ok(())
        })?;
        // Leave `data` positioned at EOF, matching the native deflate loop.
        m.call(m.vslot(data, STREAM_SEEK)?, &[data, size])?;
        return u32::try_from(written).map_err(|_| "an entry of 4 GB or more".to_string());
    }

    m.call(m.vslot(data, STREAM_SEEK)?, &[data, 0])?;
    let read = m.vslot(data, STREAM_READ)?;
    let mut all = vec![0u8; size];
    for batch in all.chunks_mut(STORED_BATCH) {
        m.call(read, &[data, batch.as_mut_ptr() as usize, batch.len()])?;
    }
    // The register carried in, as the CRC of what came before.
    unsafe { *crc = crc32_combine(!*crc, crc_on_threads(&all), size) };
    let written = write_stored_from_slices(&all, &[], |buf| {
        m.call(write, &[out, buf.as_ptr() as usize, buf.len()])?;
        Ok(())
    })?;
    u32::try_from(written).map_err(|_| "an entry of 4 GB or more".to_string())
}

/// Frames the concatenation of `s1` and `s2` into deflate stored blocks in
/// `STORED_BATCH`-sized output chunks and passes each chunk to `emit`.
fn write_stored_from_slices(s1: &[u8], s2: &[u8], mut emit: impl FnMut(&[u8]) -> Result<()>) -> Result<usize> {
    let total = s1.len() + s2.len();
    let mut output = Vec::with_capacity(STORED_BATCH + STORED_BATCH / STORED_BLOCK * 5 + 5);
    if total == 0 {
        stored_blocks(&[], true, &mut output);
        emit(&output)?;
        return Ok(output.len());
    }
    let mut pos = 0usize;
    let mut written = 0usize;
    while pos < total {
        output.clear();
        let batch_end = (pos + STORED_BATCH).min(total);
        while pos < batch_end {
            let block_len = (batch_end - pos).min(STORED_BLOCK);
            let last = pos + block_len == total;
            let len16 = block_len as u16;
            output.push(u8::from(last));
            output.extend_from_slice(&len16.to_le_bytes());
            output.extend_from_slice(&(!len16).to_le_bytes());
            if pos < s1.len() {
                let take1 = (s1.len() - pos).min(block_len);
                output.extend_from_slice(&s1[pos..pos + take1]);
                if take1 < block_len {
                    output.extend_from_slice(&s2[..block_len - take1]);
                }
            } else {
                let off2 = pos - s1.len();
                output.extend_from_slice(&s2[off2..off2 + block_len]);
            }
            pos += block_len;
        }
        emit(&output)?;
        written += output.len();
    }
    Ok(written)
}

/// The CRC of `data`, its parts taken by the pool's threads and this one
/// and combined.
fn crc_on_threads(data: &[u8]) -> u32 {
    const FEWEST: usize = 4 << 20;
    const PARTS: usize = 32;
    if data.len() < FEWEST {
        return crc32(data);
    }
    let (at, len) = (data.as_ptr() as usize, data.len());
    let part = move |i: usize| i * len / PARTS..(i + 1) * len / PARTS;
    // `data` stays as it is until `each` returns.
    let crcs = super::parallel::each(PARTS, move |i| crc32(unsafe { std::slice::from_raw_parts((at + part(i).start) as *const u8, part(i).len()) }));
    match crcs {
        Some(crcs) => crcs.iter().enumerate().fold(0, |all, (i, &c)| crc32_combine(all, c, part(i).len())),
        None => crc32(data),
    }
}

/// `data` as deflate's stored blocks, the last of them marked final when
/// `last`.
pub(super) fn stored_blocks(data: &[u8], last: bool, out: &mut Vec<u8>) {
    if data.is_empty() {
        if last {
            out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
        }
        return;
    }
    let mut blocks = data.chunks(STORED_BLOCK).peekable();
    while let Some(block) = blocks.next() {
        let len = block.len() as u16;
        out.push(u8::from(last && blocks.peek().is_none()));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_from_two_slices_matches_single_slice_across_boundaries() {
        let data: Vec<u8> = (0..(STORED_BLOCK * 2 + 1234)).map(|i| (i * 37 + 11) as u8).collect();
        let mut expected = Vec::new();
        stored_blocks(&data, true, &mut expected);
        assert_eq!(expected.len(), stored_framed_len(data.len()));

        for split in [0, 1, 500, STORED_BLOCK - 1, STORED_BLOCK, STORED_BLOCK + 1, data.len() - 1, data.len()] {
            let (s1, s2) = data.split_at(split);
            let mut actual = Vec::new();
            let written = write_stored_from_slices(s1, s2, |chunk| {
                actual.extend_from_slice(chunk);
                Ok(())
            })
            .unwrap();
            assert_eq!(written, expected.len(), "split={split}");
            assert_eq!(actual, expected, "split={split}");
        }

        let mut empty_actual = Vec::new();
        let empty_written = write_stored_from_slices(&[], &[], |chunk| {
            empty_actual.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        assert_eq!(empty_written, 5);
        assert_eq!(empty_actual, [1, 0, 0, 0xff, 0xff]);
    }
}
