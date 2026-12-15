//! Minimal PE section-table reader shared by `crossings` (executable sections)
//! and `write_watch` (writable sections).
use eu4_harmony_core_native::memory::PAGE;

/// `IMAGE_SCN_MEM_EXECUTE` (`winnt.h`).
pub(crate) const SECTION_EXECUTE: u32 = 0x2000_0000;
/// `IMAGE_SCN_MEM_WRITE` (`winnt.h`).
pub(crate) const SECTION_WRITE: u32 = 0x8000_0000;

/// Returns page-aligned `[start, end)` address ranges in `image` (loaded at
/// `base`) for every PE section whose `Characteristics` has `flag` set.
///
/// Malformed or truncated headers yield an empty or partial list without
/// panicking.
pub(crate) fn sections_with_flag(image: &[u8], base: usize, flag: u32) -> Vec<(usize, usize)> {
    if image.len() < 0x40 {
        return Vec::new();
    }
    let pe = u32::from_le_bytes(image[0x3c..0x40].try_into().unwrap_or_default()) as usize;
    if pe.checked_add(24).is_none_or(|end| end > image.len()) {
        return Vec::new();
    }
    let sections = u16::from_le_bytes([image[pe + 6], image[pe + 7]]) as usize;
    let opt_size = u16::from_le_bytes([image[pe + 20], image[pe + 21]]) as usize;
    let Some(table) = pe.checked_add(24).and_then(|v| v.checked_add(opt_size)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..sections {
        let Some(s) = table.checked_add(40 * i) else { break };
        if s.checked_add(40).is_none_or(|end| end > image.len()) {
            break;
        }
        let characteristics = u32::from_le_bytes(image[s + 36..s + 40].try_into().unwrap_or_default());
        if characteristics & flag != 0 {
            let size = u32::from_le_bytes(image[s + 8..s + 12].try_into().unwrap_or_default()) as usize;
            let va = u32::from_le_bytes(image[s + 12..s + 16].try_into().unwrap_or_default()) as usize;
            let start = base + va;
            let end = (start + size).next_multiple_of(PAGE);
            out.push((start, end));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_pe(sections: &[(u32, u32, u32)]) -> Vec<u8> {
        let mut buf = vec![0u8; 0x200];
        let pe = 0x80usize;
        buf[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        buf[pe + 6..pe + 8].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        buf[pe + 20..pe + 22].copy_from_slice(&0u16.to_le_bytes());
        let table = pe + 24;
        for (i, &(va, size, flags)) in sections.iter().enumerate() {
            let s = table + 40 * i;
            buf[s + 8..s + 12].copy_from_slice(&size.to_le_bytes());
            buf[s + 12..s + 16].copy_from_slice(&va.to_le_bytes());
            buf[s + 36..s + 40].copy_from_slice(&flags.to_le_bytes());
        }
        buf
    }

    #[test]
    fn filters_sections_by_flag_and_aligns_ends_to_page() {
        let pe = synthetic_pe(&[(0x1000, 0x123, SECTION_EXECUTE), (0x4000, 0x2000, SECTION_WRITE), (0x8000, 0x100, SECTION_EXECUTE | SECTION_WRITE)]);
        let base = 0x1000_0000;
        assert_eq!(sections_with_flag(&pe, base, SECTION_EXECUTE), vec![(base + 0x1000, base + 0x2000), (base + 0x8000, base + 0x9000)]);
        assert_eq!(sections_with_flag(&pe, base, SECTION_WRITE), vec![(base + 0x4000, base + 0x6000), (base + 0x8000, base + 0x9000)]);
        assert!(sections_with_flag(&[0u8; 16], base, SECTION_EXECUTE).is_empty());
    }
}
