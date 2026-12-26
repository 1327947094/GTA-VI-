//! Bounded streaming lookups for the large police posting file.
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::{ptr, slice};

const CACHE_WORDS: usize = 4 * 1024 * 1024 / 4;
const MAX_RUNS: usize = 4096;
const BUCKETS: usize = 1 << 19;
type Run = (u64, usize);

pub struct Reader {
    file: File,
    base: u64,
    length: u64,
    runs: HashMap<Run, Box<[u32]>>,
    fifo: VecDeque<Run>,
    words: usize,
    support: Vec<u8>,
    rows: Vec<u32>,
}

impl Reader {
    fn append(&mut self, start: u64, size: usize) -> Result<(), i32> {
        if size == 0 {
            return Ok(());
        }
        if start > self.length || size as u64 > self.length - start || size > CACHE_WORDS {
            return Err(-3);
        }
        if self.rows.len() + size > 2_000_000 {
            return Err(-1);
        }
        let key = (start, size);
        if let Some(run) = self.runs.get(&key) {
            self.rows.extend_from_slice(run);
            return Ok(());
        }
        let offset = self.base + start * 4;
        self.file.seek(SeekFrom::Start(offset)).map_err(|_| -3)?;
        let mut data = vec![0u32; size].into_boxed_slice();
        // A uint32 slice has no padding and all bit patterns are valid.
        let bytes = unsafe { slice::from_raw_parts_mut(data.as_mut_ptr().cast::<u8>(), size * 4) };
        self.file.read_exact(bytes).map_err(|_| -3)?;
        while self.words + size > CACHE_WORDS || self.fifo.len() >= MAX_RUNS {
            let old = self.fifo.pop_front().ok_or(-1)?;
            self.runs.remove(&old);
            self.words -= old.1;
        }
        self.rows.extend_from_slice(&data);
        self.words += size;
        self.fifo.push_back(key);
        self.runs.insert(key, data);
        Ok(())
    }

    fn gather(
        &mut self,
        counts: &[u32],
        offsets: &[u64],
        pairs: &[[u32; 2]],
        cap: usize,
        bits: u32,
        minimum: usize,
        sizes: &mut [u32],
    ) -> Result<(Vec<i64>, Vec<i64>), i32> {
        self.rows.clear();
        let mut ends = Vec::with_capacity(pairs.len());
        let mut times = Vec::with_capacity(pairs.len());
        for (&[hash, t], size) in pairs.iter().zip(sizes) {
            let h = hash as usize;
            if h >= counts.len() || t >= i32::MAX as u32 {
                return Err(-1);
            }
            let n = if counts[h] as usize > cap {
                0
            } else {
                offsets[h + 1].checked_sub(offsets[h]).ok_or(-3)?
            };
            if n > cap as u64 {
                return Err(-3);
            }
            self.append(offsets[h], n as usize)?;
            *size = n as u32;
            ends.push(self.rows.len() as i64);
            times.push(i64::from(t));
        }
        // Bucket collisions can only overestimate support. A track with fewer
        // total votes than the floor cannot qualify at any time offset.
        if self.rows.len() > 8192 {
            self.support.fill(0);
            let bucket = |v: u32| (v >> bits) as usize & (BUCKETS - 1);
            for &v in &self.rows {
                let count = &mut self.support[bucket(v)];
                *count = count.saturating_add(1);
            }
            let mut read = 0;
            let mut write = 0;
            for end in &mut ends {
                while read < *end as usize {
                    let row = self.rows[read];
                    if self.support[bucket(row)] as usize >= minimum {
                        self.rows[write] = row;
                        write += 1;
                    }
                    read += 1;
                }
                *end = write as i64;
            }
            self.rows.truncate(write);
        }
        Ok((ends, times))
    }
}

/// # Safety
/// path is a readable UTF-8 byte slice of length n. The returned reader is
/// owned by one library and must be freed with veyra_police_close_v1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_police_open_v1(
    path: *const u8,
    n: usize,
    base: u64,
    length: u64,
) -> *mut Reader {
    if path.is_null() || n == 0 || n > 131072 || length > (u64::MAX - base) / 4 {
        return ptr::null_mut();
    }
    let Ok(path) = std::str::from_utf8(unsafe { slice::from_raw_parts(path, n) }) else {
        return ptr::null_mut();
    };
    let Ok(file) = File::open(path) else {
        return ptr::null_mut();
    };
    if !file.metadata().is_ok_and(|m| m.len() >= base + 4 * length) {
        return ptr::null_mut();
    }
    Box::into_raw(Box::new(Reader {
        file,
        base,
        length,
        runs: HashMap::new(),
        fifo: VecDeque::new(),
        words: 0,
        support: vec![0; BUCKETS],
        rows: Vec::new(),
    }))
}

/// # Safety
/// reader is an unused, live handle from veyra_police_open_v1, consumed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_police_close_v1(reader: *mut Reader) {
    if !reader.is_null() {
        unsafe { drop(Box::from_raw(reader)) };
    }
}

/// # Safety
/// Exclusive live reader. counts/offsets have slots and slots+1 entries.
/// pairs and sizes have n entries. Outputs are disjoint, with the same
/// lengths and representation as veyra_rank_v1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_police_probe_v1(
    reader: *mut Reader,
    counts: *const u32,
    offsets: *const u64,
    slots: usize,
    pairs: *const [u32; 2],
    n: usize,
    bits: u32,
    cap: usize,
    minimum: usize,
    limit: usize,
    sizes: *mut u32,
    centers: *mut i64,
    hits: *mut u64,
    capacity: usize,
    used: *mut usize,
) -> i32 {
    if reader.is_null()
        || counts.is_null()
        || offsets.is_null()
        || pairs.is_null()
        || sizes.is_null()
        || slots > 1 << 20
        || n > 1_000_000
        || !(2..=30).contains(&bits)
        || !(3..=255).contains(&minimum)
        || !(1..=65536).contains(&cap)
    {
        return -1;
    }
    let r = unsafe { &mut *reader };
    let result = unsafe {
        r.gather(
            slice::from_raw_parts(counts, slots),
            slice::from_raw_parts(offsets, slots + 1),
            slice::from_raw_parts(pairs, n),
            cap,
            bits,
            minimum,
            slice::from_raw_parts_mut(sizes, n),
        )
    };
    let (ends, times) = match result {
        Ok(v) => v,
        Err(status) => return status,
    };
    unsafe {
        super::veyra_rank_v1(
            r.rows.as_ptr(),
            r.rows.len(),
            ends.as_ptr(),
            times.as_ptr(),
            n,
            bits,
            minimum,
            limit,
            centers,
            hits,
            capacity,
            used,
        )
    }
}
