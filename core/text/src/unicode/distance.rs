//! Exact Euclidean distances on a pixel grid, from each pixel's center to
//! the nearest of some pixels' (Felzenszwalb and Huttenlocher's distance
//! transform): squared distances across each row, then down each column.
//! The outline around a map font's glyphs is drawn by them (`outline`), and
//! the map's distance fields are made from them (`map_field`).

/// Far from everything.
pub const FAR: f32 = 1e20;

/// Reusable scratch buffers for [`nearest_squared_with`], avoiding per-row and
/// per-glyph heap allocations when rasterizing hundreds of SDF map glyphs.
#[derive(Default)]
pub struct Scratch {
    row_sq: Vec<f32>,
    row_col: Vec<usize>,
    col_in: Vec<f32>,
    roots: Vec<usize>,
    starts: Vec<f32>,
    out_sq: Vec<f32>,
    out_idx: Vec<usize>,
}

impl Scratch {
    pub const fn new() -> Self {
        Self { row_sq: Vec::new(), row_col: Vec::new(), col_in: Vec::new(), roots: Vec::new(), starts: Vec::new(), out_sq: Vec::new(), out_idx: Vec::new() }
    }

    /// Releases scratch buffers back to the allocator (used on teardown or
    /// after an unusually large glyph).
    pub fn release(&mut self) {
        *self = Self::new();
    }
}

/// The distance from each pixel's center to the nearest pixel of `seeds`
/// (`width` to a row); 0 on a seed, [`FAR`] or more with no seed at all.
pub fn distances(seeds: &[bool], width: u32, height: u32) -> Vec<f32> {
    let mut scratch = Scratch::default();
    let (sq, _) = nearest_squared_with(seeds, width, height, &mut scratch);
    sq.iter().map(|&d| if d >= FAR { FAR } else { d.sqrt() }).collect()
}

/// For each pixel, the distance to the nearest pixel of `seeds` and that
/// pixel's index (`width` to a row); [`FAR`] or more, and any index, with no
/// seed at all.
#[cfg(test)]
pub fn nearest(seeds: &[bool], width: u32, height: u32) -> Vec<(f32, usize)> {
    let mut scratch = Scratch::default();
    let (sq, idx) = nearest_squared_with(seeds, width, height, &mut scratch);
    sq.iter().zip(idx.iter()).map(|(&d, &i)| (if d >= FAR { FAR } else { d.sqrt() }, i)).collect()
}

/// Computes squared Euclidean distances and nearest-seed indices for every
/// pixel into `scratch`, returning `(squared_distances, nearest_indices)`.
///
/// Pass 1 (rows) uses a 2-pass integer scan over the binary `seeds` mask (no
/// floats or divisions); Pass 2 (columns) runs Felzenszwalb-Huttenlocher's
/// lower parabola envelope while skipping `FAR` entries and reusing scratch
/// storage across all columns.
pub fn nearest_squared_with<'a>(seeds: &[bool], width: u32, height: u32, scratch: &'a mut Scratch) -> (&'a [f32], &'a [usize]) {
    let (w, h) = (width as usize, height as usize);
    let len = w * h;
    scratch.row_sq.resize(len, FAR);
    scratch.row_col.resize(len, 0);
    scratch.out_sq.resize(len, FAR);
    scratch.out_idx.resize(len, 0);
    if len == 0 {
        return (&scratch.out_sq[..0], &scratch.out_idx[..0]);
    }

    // Pass 1: exact 1D squared distance across each binary row via left-to-right
    // then right-to-left integer scans (zero floats, zero divisions).
    for y in 0..h {
        let base = y * w;
        let row_seeds = &seeds[base..base + w];
        let row_sq = &mut scratch.row_sq[base..base + w];
        let row_col = &mut scratch.row_col[base..base + w];
        let mut last: Option<usize> = None;
        for x in 0..w {
            if row_seeds[x] {
                last = Some(x);
                row_sq[x] = 0.0;
                row_col[x] = x;
            } else if let Some(s) = last {
                let dx = (x - s) as f32;
                row_sq[x] = dx * dx;
                row_col[x] = s;
            } else {
                row_sq[x] = FAR;
                row_col[x] = 0;
            }
        }
        let mut next: Option<usize> = None;
        for x in (0..w).rev() {
            if row_seeds[x] {
                next = Some(x);
            } else if let Some(s) = next {
                let dx = (s - x) as f32;
                let sq = dx * dx;
                if sq < row_sq[x] {
                    row_sq[x] = sq;
                    row_col[x] = s;
                }
            }
        }
    }

    // Pass 2: exact 1D lower parabola envelope down each column, skipping `FAR`
    // entries and reusing `col_in`, `roots`, and `starts` across all columns.
    scratch.col_in.resize(h, FAR);
    scratch.roots.resize(h, 0);
    scratch.starts.resize(h + 1, FAR);

    for x in 0..w {
        let mut k: usize = 0;
        let mut has_any = false;
        for y in 0..h {
            let fq = scratch.row_sq[y * w + x];
            scratch.col_in[y] = fq;
            if fq >= FAR {
                continue;
            }
            if !has_any {
                scratch.roots[0] = y;
                scratch.starts[0] = -FAR;
                scratch.starts[1] = FAR;
                k = 0;
                has_any = true;
                continue;
            }
            let q = y as f32;
            let fq_qq = fq + q * q;
            loop {
                let r_idx = scratch.roots[k];
                let r = r_idx as f32;
                let s = (fq_qq - (scratch.col_in[r_idx] + r * r)) / (2.0 * (q - r));
                if s <= scratch.starts[k] && k > 0 {
                    k -= 1;
                } else {
                    k += 1;
                    scratch.roots[k] = y;
                    scratch.starts[k] = s;
                    scratch.starts[k + 1] = FAR;
                    break;
                }
            }
        }
        if !has_any {
            for y in 0..h {
                let idx = y * w + x;
                scratch.out_sq[idx] = FAR;
                scratch.out_idx[idx] = 0;
            }
            continue;
        }
        let mut env = 0usize;
        for y in 0..h {
            let p = y as f32;
            while scratch.starts[env + 1] < p {
                env += 1;
            }
            let row = scratch.roots[env];
            let dy = p - row as f32;
            let idx = y * w + x;
            scratch.out_sq[idx] = dy * dy + scratch.col_in[row];
            scratch.out_idx[idx] = row * w + scratch.row_col[row * w + x];
        }
    }

    (&scratch.out_sq[..len], &scratch.out_idx[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_are_euclidean() {
        // One seed in the middle of a 7×5 grid.
        let mut seeds = vec![false; 35];
        seeds[2 * 7 + 3] = true;
        let d = distances(&seeds, 7, 5);
        assert_eq!(d[2 * 7 + 3], 0.0);
        assert_eq!(d[2 * 7 + 6], 3.0);
        assert!((d[0] - 13f32.sqrt()).abs() < 1e-5, "{}", d[0]);
        assert!((d[4 * 7 + 5] - 8f32.sqrt()).abs() < 1e-5);
        // No seed at all: everything far.
        assert!(distances(&[false; 6], 3, 2).iter().all(|&d| d >= 1e9));
    }

    #[test]
    fn finds_which_seed_is_nearest() {
        // Seeds at (1, 1) and (5, 3) of a 7×5 grid.
        let mut seeds = vec![false; 35];
        seeds[7 + 1] = true;
        seeds[3 * 7 + 5] = true;
        let found = nearest(&seeds, 7, 5);
        assert_eq!(found[0], (2f32.sqrt(), 7 + 1));
        assert_eq!(found[4 * 7 + 6], (2f32.sqrt(), 3 * 7 + 5));
        assert_eq!(found[3 * 7 + 5], (0.0, 3 * 7 + 5));
        assert_eq!(found[2 * 7 + 1].1, 7 + 1);
        assert_eq!(found[3 * 7 + 4].1, 3 * 7 + 5);
    }

    #[test]
    fn matches_bruteforce_euclidean_transform_across_varied_grids() {
        let mut scratch = Scratch::default();
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next_u64 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for &(w, h, density) in &[(1u32, 1u32, 0u64), (1, 7, 3), (9, 1, 2), (17, 13, 1), (23, 19, 8), (31, 29, 32)] {
            let mut seeds = vec![false; (w * h) as usize];
            for s in &mut seeds {
                *s = density > 0 && next_u64().is_multiple_of(density);
            }
            let (sq, idx) = nearest_squared_with(&seeds, w, h, &mut scratch);
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let mut best = FAR;
                    for sy in 0..h as usize {
                        for sx in 0..w as usize {
                            if seeds[sy * w as usize + sx] {
                                let d = ((x as f32 - sx as f32).powi(2)) + ((y as f32 - sy as f32).powi(2));
                                if d < best {
                                    best = d;
                                }
                            }
                        }
                    }
                    let i = y * w as usize + x;
                    assert!((sq[i] - best).abs() < 1e-4, "({x},{y}) on {w}x{h}: got {}, want {best}", sq[i]);
                    if best < FAR {
                        let chosen = idx[i];
                        assert!(seeds[chosen], "chosen index {chosen} must be a seed");
                        let (cx, cy) = (chosen % w as usize, chosen / w as usize);
                        let chosen_sq = (x as f32 - cx as f32).powi(2) + (y as f32 - cy as f32).powi(2);
                        assert!((chosen_sq - best).abs() < 1e-4, "chosen seed dist {chosen_sq} != {best}");
                    }
                }
            }
        }
    }
}
