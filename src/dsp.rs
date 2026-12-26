//! Native audio kernels. Python owns all input and output buffers.
mod police_index;
mod postings;
mod spectrum;
mod waveform;
use std::{cmp::Reverse, collections::HashMap, slice};

const HASHES: usize = 1 << 20;

/// # Safety
/// Input has n aligned u32 entries. Counts is a disjoint writable array of HASHES u32s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_count_v1(data: *const u32, n: usize, counts: *mut u32) -> i32 {
    if data.is_null() || counts.is_null() || n > u32::MAX as usize {
        return -1;
    }
    let data = unsafe { slice::from_raw_parts(data, n) };
    let counts = unsafe { slice::from_raw_parts_mut(counts, HASHES) };
    counts.fill(0);
    for &word in data {
        counts[word as usize & (HASHES - 1)] += 1;
    }
    0
}

/// # Safety
/// Disjoint aligned arrays: n input words, m track boundaries, HASHES flags,
/// HASHES writable positions and capacity writable output words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_invert_v1(
    data: *const u32,
    n: usize,
    tracks: *const u32,
    m: usize,
    hot: *const u8,
    positions: *mut u64,
    result: *mut u32,
    capacity: usize,
    bits: u32,
) -> i32 {
    if data.is_null()
        || tracks.is_null()
        || hot.is_null()
        || positions.is_null()
        || result.is_null()
        || !(1..=12).contains(&bits)
        || m < 2
        || m - 2 > (u32::MAX >> bits) as usize
        || n > u32::MAX as usize
        || capacity > n
    {
        return -1;
    }
    let data = unsafe { slice::from_raw_parts(data, n) };
    let tracks = unsafe { slice::from_raw_parts(tracks, m) };
    let hot = unsafe { slice::from_raw_parts(hot, HASHES) };
    let positions = unsafe { slice::from_raw_parts_mut(positions, HASHES) };
    let result = unsafe { slice::from_raw_parts_mut(result, capacity) };
    if tracks[0] != 0 || tracks[m - 1] as usize != n {
        return -1;
    }
    for (track, ends) in tracks.windows(2).enumerate() {
        let Some(words) = data.get(ends[0] as usize..ends[1] as usize) else {
            return -1;
        };
        for &word in words {
            let hash = word as usize & (HASHES - 1);
            if hot[hash] != 0 {
                continue;
            }
            let frame = word >> 20;
            let pos = positions[hash];
            if frame >= 1 << bits || pos >= capacity as u64 {
                return -1;
            }
            result[pos as usize] = ((track as u32) << bits) | frame;
            positions[hash] += 1;
        }
    }
    0
}

fn rank(keys: &mut [i64], minimum: usize, limit: usize) -> Vec<i64> {
    keys.sort_unstable();
    // Every eligible center covers at least one consecutive group of
    // 'minimum' hits spanning at most two frames. Skip isolated noise.
    let mut previous = i64::MIN;
    let mut candidates = Vec::new();
    let mut right = 0;
    for (left, group) in keys.windows(minimum).enumerate() {
        let first = group[minimum - 1] - 1;
        let last = group[0] + 1;
        if first > last || last <= previous {
            continue;
        }
        // On first encounter, left is the first hit within this center.
        for center in first.max(previous + 1)..=last {
            right = right.max(left + minimum);
            while right < keys.len() && keys[right] <= center + 1 {
                right += 1;
            }
            candidates.push((Reverse(right - left), center));
            previous = center;
        }
    }
    // Equal scores retain the ascending center order of the reference matcher.
    if candidates.len() > limit {
        candidates.select_nth_unstable(limit);
        candidates.truncate(limit);
    }
    candidates.sort_unstable();
    candidates.into_iter().map(|(_, key)| key).collect()
}

/// # Safety
/// Input arrays contain n packed u32 rows and m i64 cumulative ends/times.
/// Disjoint writable buffers hold limit centers, capacity hits and one hit count.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_rank_v1(
    rows: *const u32,
    n: usize,
    ends: *const i64,
    times: *const i64,
    m: usize,
    bits: u32,
    minimum: usize,
    limit: usize,
    centers: *mut i64,
    hits: *mut u64,
    capacity: usize,
    used: *mut usize,
) -> i32 {
    if !(1..=31).contains(&bits)
        || minimum < 3
        || n > 16_000_000
        || m > 1_000_000
        || limit > 65536
        || rows.is_null()
        || ends.is_null()
        || times.is_null()
        || centers.is_null()
        || hits.is_null()
        || used.is_null()
    {
        return -1;
    }
    let (rows, ends, times) = unsafe {
        (
            slice::from_raw_parts(rows, n),
            slice::from_raw_parts(ends, m),
            slice::from_raw_parts(times, m),
        )
    };
    let mask = (1u32 << bits) - 1;
    let key =
        |row: u32, t: i64| (((row >> bits) as i64) << 32) + (1i64 << 31) - t + (row & mask) as i64;
    let mut keys = Vec::with_capacity(n);
    let mut start = 0;
    for (&end, &time) in ends.iter().zip(times) {
        if end < start as i64 || end > n as i64 || !(0..=i32::MAX as i64).contains(&time) {
            return -1;
        }
        for &row in &rows[start..end as usize] {
            let k = key(row, time);
            if k >= i64::MAX - 1 {
                return -1;
            }
            keys.push(k);
        }
        start = end as usize;
    }
    if start != n {
        return -1;
    }
    let chosen = rank(&mut keys, minimum, limit);
    let mut index = HashMap::with_capacity(chosen.len());
    let mut tracks = [0u64; 1024];
    for (i, &k) in chosen.iter().enumerate() {
        index.insert(k, i);
        let track = (k >> 32) as usize & 65535;
        tracks[track / 64] |= 1 << (track % 64);
    }
    let mut count = 0;
    start = 0;
    // Emit in posting order. Python deduplicates (hash, time) exactly as before.
    if !chosen.is_empty() {
        for (owner, &end) in ends.iter().enumerate() {
            for &row in &rows[start..end as usize] {
                let track = (row >> bits) as usize & 65535;
                if tracks[track / 64] & (1 << (track % 64)) == 0 {
                    continue;
                }
                let k = key(row, times[owner]);
                for center in [k - 1, k, k + 1] {
                    if let Some(&i) = index.get(&center) {
                        if count >= capacity {
                            return -2;
                        }
                        unsafe {
                            hits.add(count).write(((i as u64) << 32) | owner as u64);
                        }
                        count += 1;
                    }
                }
            }
            start = end as usize;
        }
    }
    unsafe {
        centers.copy_from_nonoverlapping(chosen.as_ptr(), chosen.len());
        used.write(count);
    }
    chosen.len() as i32
}

/// # Safety
/// src and dst are disjoint aligned arrays of rows * cols doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_median_v1(
    src: *const f64,
    dst: *mut f64,
    rows: usize,
    cols: usize,
) -> i32 {
    let Some(len) = rows.checked_mul(cols) else {
        return -1;
    };
    if len == 0 || len > 64_000_000 || src.is_null() || dst.is_null() {
        return -1;
    }
    let src = unsafe { slice::from_raw_parts(src, len) };
    for (r, x) in src.chunks_exact(cols).enumerate() {
        let mut w = [0.; 21];
        for (j, v) in w.iter_mut().enumerate() {
            *v = x[j.saturating_sub(10).min(cols - 1)];
        }
        w.sort_unstable_by(f64::total_cmp);
        for col in 0..cols {
            if col > 0 {
                let old = x[col.saturating_sub(11)];
                let new = x[(col + 10).min(cols - 1)];
                if old != new {
                    let Some(mut i) = w.iter().position(|&v| v == old) else {
                        return -1;
                    };
                    while i < 20 && w[i + 1] < new {
                        w[i] = w[i + 1];
                        i += 1;
                    }
                    while i > 0 && w[i - 1] > new {
                        w[i] = w[i - 1];
                        i -= 1;
                    }
                    w[i] = new;
                }
            }
            unsafe {
                dst.add(r * cols + col).write(w[10]);
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_ranking_matches_exhaustive_counts() {
        for seed in 0..80 {
            let mut keys: Vec<i64> = (0..100).map(|i| (i * i * 17 + i * seed) % 97).collect();
            for minimum in [3, 4, 6, 9] {
                let mut expected: Vec<_> = (-1..=97)
                    .map(|c| {
                        (
                            Reverse(keys.iter().filter(|&&k| (k - c).abs() <= 1).count()),
                            c,
                        )
                    })
                    .filter(|(Reverse(n), _)| *n >= minimum)
                    .collect();
                expected.sort_unstable();
                let centers: Vec<_> = expected.into_iter().take(32).map(|(_, c)| c).collect();
                assert_eq!(rank(&mut keys, minimum, 32), centers);
            }
        }
    }
    #[test]
    fn ties_and_neighbors() {
        assert_eq!(rank(&mut [9, 9, 10, 1, 2, 2], 3, 3), [1, 2, 9]);
        assert!(rank(&mut [], 3, 3).is_empty());
    }
}
