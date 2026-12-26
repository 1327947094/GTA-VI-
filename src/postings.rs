//! Read-only compact audio index search. Python keeps the mapped index alive
//! and owns the bounded result buffers for each independent channel.
use std::slice;

#[derive(Clone, Copy)]
struct Hit {
    center: i64,
    order: u32,
    owner: u32,
}

const BIAS: i64 = 1 << 31;
const MAX_HITS: usize = 2_000_000;

fn collect(
    counts: &[u16],
    offsets: &[u32],
    packed: &[u32],
    bits: u32,
    cap: usize,
    query: &[[u32; 2]],
) -> Option<Vec<Hit>> {
    // Keep the exact source ordering: hash, posting row, then query time.
    let mut ranges = Vec::new();
    let mut total = 0usize;
    let mut start = 0;
    while start < query.len() {
        let hash = query[start][0] as usize;
        let mut stop = start + 1;
        while stop < query.len() && query[stop][0] as usize == hash {
            stop += 1;
        }
        if hash < counts.len() && counts[hash] as usize <= cap {
            let a = offsets[hash] as usize;
            let b = offsets[hash + 1] as usize;
            if b < a || b > packed.len() || b - a > cap {
                return None;
            }
            total = total.checked_add((b - a).checked_mul(stop - start)?)?;
            if total > MAX_HITS {
                return None;
            }
            if b > a {
                ranges.push((a, b, start, stop));
            }
        }
        start = stop;
    }
    let mask = (1u32 << bits) - 1;
    let mut hits = Vec::with_capacity(total);
    for (a, b, start, stop) in ranges {
        for &row in &packed[a..b] {
            let base = (i64::from(row >> bits) << 32) + BIAS + i64::from(row & mask);
            for (i, &[_, time]) in query[start..stop].iter().enumerate() {
                if time >= i32::MAX as u32 {
                    return None;
                }
                hits.push(Hit {
                    center: base - i64::from(time),
                    order: hits.len() as u32,
                    owner: (start + i) as u32,
                });
            }
        }
    }
    hits.sort_unstable_by_key(|h| (h.center, h.order));
    Some(hits)
}

// Return scores in ascending center order. The earliest contributing row and
// center define the original Counter insertion order for ties, even if that
// row belongs to a neighboring offset.
fn score(hits: &[Hit], minimum: usize, out: &mut [[i64; 3]]) -> Option<usize> {
    let mut last = i64::MIN;
    let mut right = 0;
    let mut written = 0;
    for (left, window) in hits.windows(minimum).enumerate() {
        let low = window[minimum - 1].center - 1;
        let high = window[0].center + 1;
        if low > high || high <= last {
            continue;
        }
        for center in low.max(last + 1)..=high {
            right = right.max(left + minimum);
            while right < hits.len() && hits[right].center <= center + 1 {
                right += 1;
            }
            let first = hits[left..right].iter().map(|h| h.order).min()?;
            *out.get_mut(written)? = [center, (right - left) as i64, i64::from(first)];
            written += 1;
            last = center;
        }
    }
    Some(written)
}

/// # Safety
/// Read-only counts/offsets have slots and slots+1 elements, packed has
/// rows elements, and query has pairs (hash,time) entries. Writable scores,
/// evidence and used are disjoint buffers of ns, ne and one element.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_probe_v1(
    counts: *const u16,
    offsets: *const u32,
    slots: usize,
    packed: *const u32,
    rows: usize,
    bits: u32,
    cap: usize,
    query: *const [u32; 2],
    pairs: usize,
    minimum: usize,
    expected: i64,
    scores: *mut [i64; 3],
    ns: usize,
    evidence: *mut [i64; 2],
    ne: usize,
    used: *mut usize,
) -> i32 {
    if counts.is_null()
        || offsets.is_null()
        || packed.is_null()
        || query.is_null()
        || scores.is_null()
        || evidence.is_null()
        || used.is_null()
        || slots > 1 << 20
        || rows > u32::MAX as usize
        || pairs > 1_000_000
        || !(2..=30).contains(&bits)
        || !(1..=MAX_HITS).contains(&minimum)
        || ns > MAX_HITS
        || ne > MAX_HITS
    {
        return -1;
    }
    let (query, scores, out) = unsafe {
        (
            slice::from_raw_parts(query, pairs),
            slice::from_raw_parts_mut(scores, ns),
            slice::from_raw_parts_mut(evidence, ne),
        )
    };
    let Some(hits) = collect(
        unsafe { slice::from_raw_parts(counts, slots) },
        unsafe { slice::from_raw_parts(offsets, slots + 1) },
        unsafe { slice::from_raw_parts(packed, rows) },
        bits,
        cap,
        query,
    ) else {
        return -1;
    };
    let Some(n) = score(&hits, minimum, scores) else {
        return -2;
    };
    let mut i = 0;
    let mut count = 0;
    for hit in hits {
        while i < n && scores[i][0] < hit.center - 1 {
            i += 1;
        }
        // A switch compares the challenger with all evidence for the old
        // recording, including offsets that individually missed the floor.
        if (hit.center >> 32) == expected || (i < n && scores[i][0] <= hit.center + 1) {
            let Some(dst) = out.get_mut(count) else {
                return -2;
            };
            *dst = [hit.center, i64::from(hit.owner)];
            count += 1;
        }
    }
    unsafe {
        used.write(count);
    }
    n as i32
}
