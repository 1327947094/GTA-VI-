//! Fixed 512-sample, centered landmark spectrogram and peak selection.
use std::{slice, sync::OnceLock};

const N: usize = 512;
const BINS: usize = N / 2 + 1;
type Complex = (f64, f64);

struct Plan {
    roots: [Complex; N / 2],
    reversed: [usize; N],
}

fn magnitude(x: &[f64], window: &[f64], hop: usize, out: &mut [f64]) {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    let plan = PLAN.get_or_init(|| Plan {
        roots: std::array::from_fn(|i| {
            let (s, c) = (-std::f64::consts::TAU * i as f64 / N as f64).sin_cos();
            (c, s)
        }),
        reversed: std::array::from_fn(|i: usize| i.reverse_bits() >> (usize::BITS - N.ilog2())),
    });
    let mut a = [(0., 0.); N];
    let frames = out.len() / BINS;
    for frame in 0..frames {
        // Reflect without duplicating endpoints, including the final centered frame.
        for i in 0..N {
            let j = (frame * hop + i).abs_diff(N / 2);
            let k = if j < x.len() {
                j
            } else {
                2 * (x.len() - 1) - j
            };
            a[plan.reversed[i]] = (x[k] * window[i], 0.);
        }
        for stage in 1..=N.ilog2() {
            let width = 1usize << stage;
            for block in a.chunks_exact_mut(width) {
                let (lo, hi) = block.split_at_mut(width / 2);
                for (i, (p, q)) in lo.iter_mut().zip(hi).enumerate() {
                    let (c, s) = plan.roots[i * (N / width)];
                    let r = q.0 * c - q.1 * s;
                    let im = q.0 * s + q.1 * c;
                    *q = (p.0 - r, p.1 - im);
                    *p = (p.0 + r, p.1 + im);
                }
            }
        }
        for (bin, &(re, im)) in a[..BINS].iter().enumerate() {
            out[bin * frames + frame] = (re * re + im * im).sqrt();
        }
    }
}

/// # Safety
/// Non-overlapping aligned buffers of len, 512 and capacity doubles respectively.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_spectrum_v1(
    x: *const f64,
    len: usize,
    window: *const f64,
    hop: usize,
    out: *mut f64,
    capacity: usize,
) -> i32 {
    if x.is_null()
        || window.is_null()
        || out.is_null()
        || !(N..=16_000_000).contains(&len)
        || hop == 0
        || capacity > 64_000_000
        || capacity != (len / hop + 1) * BINS
    {
        return -1;
    }
    unsafe {
        magnitude(
            slice::from_raw_parts(x, len),
            slice::from_raw_parts(window, N),
            hop,
            slice::from_raw_parts_mut(out, capacity),
        );
    }
    0
}

/// # Safety
/// data points to rows * cols writable doubles in row-major order.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_onset_v1(data: *mut f64, rows: usize, cols: usize) -> i32 {
    if data.is_null() || cols == 0 || rows.saturating_mul(cols) > 64_000_000 {
        return -1;
    }
    for row in unsafe { slice::from_raw_parts_mut(data, rows * cols) }.chunks_exact_mut(cols) {
        let mut state = 0.;
        for x in row {
            let y = *x + state;
            state = 0.98 * y - *x;
            *x = y;
        }
    }
    0
}

/// # Safety
/// Input and peaks contain rows*cols doubles. Initial threshold has rows
/// elements, Gaussian has 2*rows+1. Peaks is writable and disjoint from inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gs_peak_prune(
    rows: u32,
    cols: u32,
    input: *const f64,
    initial: *const f64,
    basis: *const f64,
    decay: f64,
    quota: u32,
    reverse: u32,
    peaks: *mut f64,
) -> i32 {
    let (rows, cols) = (rows as usize, cols as usize);
    let len = rows.saturating_mul(cols);
    if rows > 4096
        || len == 0
        || len > 64_000_000
        || input.is_null()
        || initial.is_null()
        || basis.is_null()
        || peaks.is_null()
    {
        return -1;
    }
    let s = unsafe { slice::from_raw_parts(input, len) };
    let mut threshold = unsafe { slice::from_raw_parts(initial, rows) }.to_vec();
    let g = unsafe { slice::from_raw_parts(basis, 2 * rows + 1) };
    let p = unsafe { slice::from_raw_parts_mut(peaks, len) };
    let mut candidates = Vec::with_capacity(rows);
    for step in 0..cols {
        let col = if reverse != 0 { cols - 1 - step } else { step };
        candidates.clear();
        for (f, &t) in threshold.iter().enumerate() {
            let i = f * cols + col;
            let available = if reverse != 0 {
                p[i] != 0.
            } else {
                s[i] > t && (f == 0 || s[i] >= s[i - cols]) && (f + 1 == rows || s[i] > s[i + cols])
            };
            if available {
                candidates.push(f);
            }
        }
        candidates.sort_unstable_by(|&a, &b| {
            let (left, right) = (s[b * cols + col], s[a * cols + col]);
            if left == right {
                b.cmp(&a)
            } else {
                left.total_cmp(&right)
            }
        });
        if reverse == 0 {
            candidates.truncate(quota as usize);
        }
        for &f in &candidates {
            let i = f * cols + col;
            let value = s[i];
            if reverse != 0 && value < threshold[f] {
                p[i] = 0.;
                continue;
            }
            for (v, &factor) in threshold.iter_mut().zip(&g[rows - f..]) {
                *v = v.max(value * factor);
            }
            if reverse == 0 {
                p[i] = 1.;
            } else if col + 1 < cols {
                p[i + 1] = 0.;
            }
        }
        for v in &mut threshold {
            *v *= decay;
        }
    }
    0
}

/// Compute both masking envelopes and emit time-major peak coordinates.
/// # Safety
/// Input and basis contain rows*cols and 2*rows+1 aligned doubles.
/// Output holds capacity aligned i64 pairs disjoint from both inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_peak_points_v1(
    rows: u32,
    cols: u32,
    input: *const f64,
    basis: *const f64,
    decay: f64,
    quota: u32,
    output: *mut i64,
    capacity: usize,
) -> i64 {
    let (r, c) = (rows as usize, cols as usize);
    let len = r.saturating_mul(c);
    if r > 256
        || len == 0
        || len > 64_000_000
        || input.is_null()
        || basis.is_null()
        || output.is_null()
        || capacity > len
    {
        return -1;
    }
    let s = unsafe { slice::from_raw_parts(input, len) };
    let g = unsafe { slice::from_raw_parts(basis, 2 * r + 1) };
    let mut peaks = vec![0.; len];
    let mut values = vec![0.; r];
    let mut initial = vec![0_f64; r];
    for reverse in 0..=1 {
        for (value, row) in values.iter_mut().zip(s.chunks_exact(c)) {
            *value = if reverse == 0 {
                row[..c.min(10)]
                    .iter()
                    .copied()
                    .fold(f64::NEG_INFINITY, f64::max)
            } else {
                row[c - 1]
            };
        }
        initial.fill(0.);
        for (f, &v) in values.iter().enumerate() {
            if v > 0. && (f == 0 || v >= values[f - 1]) && (f + 1 == r || v > values[f + 1]) {
                for (t, &a) in initial.iter_mut().zip(&g[r - f..]) {
                    *t = t.max(v * a);
                }
            }
        }
        if unsafe {
            gs_peak_prune(
                rows,
                cols,
                input,
                initial.as_ptr(),
                basis,
                decay,
                quota,
                reverse,
                peaks.as_mut_ptr(),
            )
        } != 0
        {
            return -1;
        }
    }
    let out = unsafe { slice::from_raw_parts_mut(output, capacity * 2) };
    let mut n = 0;
    for t in 0..c {
        for f in 0..r {
            if peaks[f * c + t] != 0. {
                if n == capacity {
                    return -1;
                }
                out[2 * n] = t as i64;
                out[2 * n + 1] = f as i64;
                n += 1;
            }
        }
    }
    n as i64
}

/// # Safety
/// Input contains n pairs, output has room for capacity quadruples.
/// Both buffers contain aligned i64 values and do not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gs_peak_pair(
    points: *const [i64; 2],
    n: u64,
    min_dt: u32,
    max_dt: u32,
    max_df: u32,
    fanout: u32,
    out: *mut [i64; 4],
    capacity: u64,
) -> i64 {
    if n == 0 || fanout == 0 {
        return 0;
    }
    if points.is_null()
        || out.is_null()
        || n > 4_000_000
        || capacity > 32_000_000
        || n * u64::from(fanout) > capacity
    {
        return -1;
    }
    let points = unsafe { slice::from_raw_parts(points, n as usize) };
    let mut used = 0;
    for (i, &[t, f]) in points.iter().enumerate() {
        let limit = used + fanout as usize;
        for &[u, h] in &points[i + 1..] {
            let dt = u.saturating_sub(t);
            if dt >= i64::from(max_dt) || used == limit {
                break;
            }
            if dt >= i64::from(min_dt) && h.abs_diff(f) < u64::from(max_df) {
                unsafe {
                    out.add(used).write([t, f, h, dt]);
                }
                used += 1;
            }
        }
    }
    used as i64
}
