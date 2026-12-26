//! Streaming PCM and waveform-verification kernels. All external arrays are
//! contiguous, aligned, and owned by the caller for the duration of the call.
use std::slice;

/// Forward and backward SOS filtering of an odd-extended mono signal.
/// # Safety
/// Samples is a writable buffer of len doubles. Coefficients are a disjoint
/// array of three normalized second-order sections (18 doubles).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_zero_phase_v1(
    samples: *mut f64,
    len: usize,
    coeff: *const f64,
) -> i32 {
    if samples.is_null() || coeff.is_null() || !(1..=16_000_000).contains(&len) {
        return -1;
    }
    let x = unsafe { slice::from_raw_parts_mut(samples, len) };
    let sos = unsafe { slice::from_raw_parts(coeff, 18) };
    for _ in 0..2 {
        let mut level = x[0];
        for b in sos.chunks_exact(6) {
            // Initialize this section at its steady response to the endpoint.
            let dc = level * (b[0] + b[1] + b[2]) / (1. + b[4] + b[5]);
            let mut z0 = dc - b[0] * level;
            let mut z1 = b[2] * level - b[5] * dc;
            level = dc;
            for sample in x.iter_mut() {
                let y = b[0] * *sample + z0;
                z0 = (b[1] * *sample - b[4] * y) + z1;
                z1 = b[2] * *sample - b[5] * y;
                *sample = y;
            }
        }
        x.reverse();
    }
    0
}

/// # Safety
/// x and out contain frames*channels and count*channels floats, respectively.
/// taps contains ntaps floats. Output must not alias either input.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_resample_v1(
    x: *const f32,
    frames: usize,
    channels: usize,
    up: usize,
    down: usize,
    taps: *const f32,
    ntaps: usize,
    out: *mut f32,
    count: usize,
) -> i32 {
    if x.is_null()
        || taps.is_null()
        || out.is_null()
        || !(1..=8).contains(&channels)
        || !(1..=65536).contains(&up)
        || !(1..=65536).contains(&down)
        || !(1..=16_000_000).contains(&frames)
        || count > 16_000_000
        || !(1..=2_000_001).contains(&ntaps)
        || ntaps % 2 == 0
        || count != (frames * up).div_ceil(down)
    {
        return -1;
    }
    let x = unsafe { slice::from_raw_parts(x, frames * channels) };
    let h = unsafe { slice::from_raw_parts(taps, ntaps) };
    let dst = unsafe { slice::from_raw_parts_mut(out, count * channels) };
    // Center the odd FIR on each output time. Walk inputs oldest first
    // to retain float32 accumulation order at both zero-padded boundaries.
    for (j, row) in dst.chunks_exact_mut(channels).enumerate() {
        let center = j * down + ntaps / 2;
        let first = center.saturating_sub(ntaps - 1).div_ceil(up);
        let stop = (center / up + 1).min(frames);
        for (c, v) in row.iter_mut().enumerate() {
            let mut sum = 0f32;
            for i in first..stop {
                sum += x[i * channels + c] * h[center - i * up];
            }
            *v = sum;
        }
    }
    0
}

/// # Safety
/// x and out are disjoint arrays of len doubles. coeff has four normalized
/// second-order sections, each with [b0,b1,b2,1,a1,a2].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_bandpass_v1(
    x: *const f64,
    len: usize,
    coeff: *const f64,
    out: *mut f64,
) -> i32 {
    if x.is_null() || out.is_null() || coeff.is_null() || len > 16_000_000 {
        return -1;
    }
    let input = unsafe { slice::from_raw_parts(x, len) };
    let dst = unsafe { slice::from_raw_parts_mut(out, len) };
    let sos = unsafe { slice::from_raw_parts(coeff, 24) };
    let mut state = [[0.; 2]; 4];
    let mut prev = 0.;
    for (&sample, result) in input.iter().zip(dst) {
        let mut v = sample;
        for (b, z) in sos.chunks_exact(6).zip(&mut state) {
            let y = b[0] * v + z[0];
            z[0] = (b[1] * v - b[4] * y) + z[1];
            z[1] = b[2] * v - b[5] * y;
            v = y;
        }
        *result = v - 0.9 * prev;
        prev = v;
    }
    0
}

/// # Safety
/// Input and output contain rows*cols doubles, weights contains 21 doubles
/// ordered from the center to the edge. Output does not overlap inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_smooth_v1(
    input: *const f64,
    rows: usize,
    cols: usize,
    weights: *const f64,
    out: *mut f64,
) -> i32 {
    if input.is_null()
        || out.is_null()
        || weights.is_null()
        || rows < 21
        || cols == 0
        || rows.saturating_mul(cols) > 16_000_000
    {
        return -1;
    }
    let src = unsafe { slice::from_raw_parts(input, rows * cols) };
    let dst = unsafe { slice::from_raw_parts_mut(out, rows * cols) };
    let w = unsafe { slice::from_raw_parts(weights, 21) };
    for (r, row) in dst.chunks_exact_mut(cols).enumerate() {
        for (v, &x) in row.iter_mut().zip(&src[r * cols..]) {
            *v = x * w[0];
        }
        // Half-sample symmetric reflection, matching ndimage's reflect mode.
        for d in (1..=20).rev() {
            let l = if d > r { d - r - 1 } else { r - d };
            let h = if r + d >= rows {
                2 * rows - 1 - r - d
            } else {
                r + d
            };
            let left = &src[l * cols..(l + 1) * cols];
            let right = &src[h * cols..(h + 1) * cols];
            for ((v, &a), &b) in row.iter_mut().zip(left).zip(right) {
                *v += (a + b) * w[d];
            }
        }
    }
    0
}

type Complex = (f64, f64);

fn transform(a: &mut [Complex]) {
    let n = a.len();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - n.ilog2());
        if j > i {
            a.swap(i, j);
        }
    }
    for stage in 1..=n.ilog2() {
        let width = 1usize << stage;
        let angle = -std::f64::consts::TAU / width as f64;
        let (si, co) = angle.sin_cos();
        for part in a.chunks_exact_mut(width) {
            let (lo, hi) = part.split_at_mut(width / 2);
            let (mut c, mut s) = (1., 0.);
            for (i, (p, q)) in lo.iter_mut().zip(hi).enumerate() {
                // Bound the error of the twiddle recurrence on long recordings.
                if i > 0 && i % 64 == 0 {
                    (s, c) = (angle * i as f64).sin_cos();
                }
                let re = q.0 * c - q.1 * s;
                let im = q.0 * s + q.1 * c;
                *q = (p.0 - re, p.1 - im);
                *p = (p.0 + re, p.1 + im);
                (c, s) = (c * co - s * si, s * co + c * si);
            }
        }
    }
}

/// # Safety
/// x, reference and out contain nx, nr and nx-nr+1 doubles respectively.
/// Output must not overlap inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_correlate_v1(
    x: *const f64,
    nx: usize,
    reference: *const f64,
    nr: usize,
    out: *mut f64,
) -> i32 {
    if x.is_null() || reference.is_null() || out.is_null() || nr == 0 || nr > nx || nx > 262144 {
        return -1;
    }
    let x = unsafe { slice::from_raw_parts(x, nx) };
    let y = unsafe { slice::from_raw_parts(reference, nr) };
    let dst = unsafe { slice::from_raw_parts_mut(out, nx - nr + 1) };
    if nr <= 32 || dst.len() <= 8 {
        for (v, part) in dst.iter_mut().zip(x.windows(nr)) {
            *v = part.iter().zip(y).map(|(a, b)| a * b).sum();
        }
        return 0;
    }
    // Only valid lags are consumed, so no circular wrap enters the result.
    // Pack both real signals in one transform, then use the conjugate
    // spectrum for an inverse via the same forward transform.
    let n = nx.next_power_of_two();
    // Balance the two packed channels so a weak signal is not lost to
    // round-off from its louder neighbor.
    let peak = |v: &[f64]| v.iter().fold(0.0_f64, |a, b| a.max(b.abs()));
    let (px, py) = (peak(x), peak(y));
    if px == 0. || py == 0. {
        dst.fill(0.);
        return 0;
    }
    let scale = px / py;
    if !scale.is_normal() {
        return -1;
    }
    let mut a = vec![(0., 0.); n];
    for (z, &v) in a.iter_mut().zip(x) {
        z.0 = v;
    }
    for (z, &v) in a.iter_mut().zip(y) {
        z.1 = v * scale;
    }
    transform(&mut a);
    for k in 0..=n / 2 {
        let j = (n - k) % n;
        let (p, q) = a[k];
        let (r, s) = a[j];
        let (xr, xi) = ((p + r) * 0.5, (q - s) * 0.5);
        let (yr, yi) = ((q + s) * 0.5, (r - p) * 0.5);
        let re = xr * yr + xi * yi;
        let im = xr * yi - xi * yr;
        a[k] = (re, im);
        a[j] = (re, -im);
    }
    transform(&mut a);
    for (v, z) in dst.iter_mut().zip(a) {
        *v = z.0 / n as f64 / scale;
    }
    0
}

/// # Safety
/// Coefficients and out are disjoint arrays of blocks*width doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_idct_v1(
    coeff: *const f64,
    blocks: usize,
    width: usize,
    out: *mut f64,
) -> i32 {
    use std::sync::OnceLock;
    static SHORT: OnceLock<Vec<f64>> = OnceLock::new();
    static LONG: OnceLock<Vec<f64>> = OnceLock::new();
    let plan = match width {
        176 => &SHORT,
        352 => &LONG,
        _ => return -1,
    };
    if coeff.is_null() || out.is_null() || blocks > 16384 {
        return -1;
    }
    let src = unsafe { slice::from_raw_parts(coeff, blocks * width) };
    let dst = unsafe { slice::from_raw_parts_mut(out, blocks * width) };
    // Orthonormal type-III cosine basis. Long police references keep
    // just two coefficients per block, so skip every zero row.
    let basis = plan.get_or_init(|| {
        let mut b = Vec::with_capacity(width * width);
        for k in 0..width {
            let norm = ((if k == 0 { 1. } else { 2. }) / width as f64).sqrt();
            for i in 0..width {
                let angle = std::f64::consts::PI * k as f64 * (i as f64 + 0.5) / width as f64;
                b.push(norm * angle.cos());
            }
        }
        b
    });
    for (block, row) in src.chunks_exact(width).zip(dst.chunks_exact_mut(width)) {
        row.fill(0.);
        for (&gain, cosines) in block.iter().zip(basis.chunks_exact(width)) {
            if gain != 0. {
                for (v, &c) in row.iter_mut().zip(cosines) {
                    *v += gain * c;
                }
            }
        }
    }
    0
}

fn reflect(i: isize, n: usize) -> usize {
    let j = i.rem_euclid((2 * n) as isize) as usize;
    j.min(2 * n - 1 - j)
}

/// # Safety
/// src contains frames * 256 doubles. out points to frames * 256 disjoint bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_overlap_v1(src: *const f64, frames: usize, out: *mut u8) -> i32 {
    if src.is_null() || out.is_null() || frames == 0 || frames > 16384 {
        return -1;
    }
    let src = unsafe { slice::from_raw_parts(src, frames * 256) };
    let out = unsafe { slice::from_raw_parts_mut(out, frames * 256) };
    out.fill(0);
    let mut contrast = vec![0.; src.len()];
    for (row, dst) in src.chunks_exact(256).zip(contrast.chunks_exact_mut(256)) {
        let mut sum: f64 = (-6..=6).map(|i| row[reflect(i, 256)]).sum();
        for j in 0..256 {
            if j > 0 {
                sum += row[reflect(j as isize + 6, 256)] - row[reflect(j as isize - 7, 256)];
            }
            dst[j] = row[j] - sum / 13.;
        }
    }
    for j in 0..256 {
        let at = |t| contrast[reflect(t, frames) * 256 + j];
        let mut sum: f64 = (-10..=10).map(at).sum();
        for t in 0..frames {
            if t > 0 {
                sum += at(t as isize + 10) - at(t as isize - 11);
            }
            let k = t * 256 + j;
            if contrast[k] - 0.75 * (sum / 21.) > 0.40
                && (j.saturating_sub(2)..=(j + 2).min(255)).all(|f| src[t * 256 + f] <= src[k])
            {
                for r in t.saturating_sub(1)..=(t + 1).min(frames - 1) {
                    out[r * 256 + j] = 1;
                }
            }
        }
    }
    0
}
