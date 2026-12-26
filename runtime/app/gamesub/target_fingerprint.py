"""Target-aware querying of the existing police landmark index.

This is an opt-in research backend. Reference PCM is required for every new
discovery, including apparently strong landmark matches. Missing reference
audio never turns into an unverified discovery. The index is read-only and
keeps its original fingerprint signature.
"""
from collections import OrderedDict, defaultdict
from dataclasses import dataclass, replace
from functools import lru_cache
import json
import hashlib
from math import log1p
from pathlib import Path
import time

import numpy as np

from .fingerprint import Evidence, HOP, Library, Match, mono
from .police_fingerprint import fast_analyzer, preparation_mono
from . import rust_dsp
from .vendor.landmark import landmarks2hashes
from .spectral_templates import SHORT_SECONDS, verify as verify_spectral
from .waveform_templates import FilteredReference

STREAM_POSTINGS_BYTES = 256 * 1024**2


@dataclass(frozen=True)
class TargetOptions:
    # All changes are query-side; None selects the unmodified raw extractor.
    extraction: str = 'combined'
    extra_phases: bool = True
    rare_weights: bool = True
    candidate_votes: int = 6
    candidate_limit: int = 3
    offset_limit: int = 256
    correlation: float = .16
    decoy_ratio: float = 2.5
    minimum_overlap: float = 1.25
    tolerance: float = .075
    cache_keys: int = 16384
    cache_rows: int = 2000000
    pending_seconds: float = .75

    def __post_init__(self):
        if self.extraction not in ('raw', 'weighted', 'stratified', 'whitened', 'adaptive', 'combined'):
            raise ValueError('Unknown query extractor')
        if not (self.candidate_votes >= 3 and self.candidate_limit >= 1 and self.offset_limit >= 1
                and 0 < self.correlation < 1 and self.decoy_ratio > 1
                and self.minimum_overlap > 0 and self.tolerance > 0
                and self.cache_keys > 0 and self.cache_rows > 0
                and 0 <= self.pending_seconds <= 1.5):
            raise ValueError('Invalid target query options')


class TargetExtractor:
    """Keep the reference hash coordinates while changing query peak selection."""
    def __init__(self, rate, density, mode):
        self.rate, self.mode = rate, mode
        self.an = fast_analyzer(140 if mode == 'adaptive' else density)
        self.window = np.hanning(514)[1:-1]

    def __call__(self, y, *, spectra=None, shift=0):
        if len(y) < 512 or not np.any(y):
            return []
        s = spectra.get(shift) if spectra is not None else None
        if s is None:
            s = rust_dsp.magnitude(y, self.window, HOP)
            if spectra is not None:
                spectra[shift] = s
        if self.mode in ('raw', 'adaptive'):
            peaks = self.an.find_peaks(y, self.rate, spectrum=s, spectra=spectra, shift=shift)
        else:
            s = np.log(np.maximum(s, max(1e-15, s.max())/1e6))
            s -= s.mean()
            if self.mode in ('whitened', 'combined'):
                # Suppress a local stationary floor and broad spectral humps.
                # This changes only the additional query lane.
                from .native_compat import time_median21
                s -= .65*time_median21(s)
                s -= .35*rust_dsp.smooth(s)
            s = rust_dsp.onset(s)
            if self.mode in ('weighted', 'combined'):
                hz = np.arange(len(s))*self.rate/512
                prior = np.clip(np.minimum((hz-180)/220, (3800-hz)/500), 0, 1)
                s += .65*prior[:, None]
            decay = 1-.01*(self.an.density*np.sqrt(HOP/352.8)/35)
            if self.mode in ('stratified', 'combined'):
                points = []
                # Each band gets its own masking envelope and peak quota.
                for low, high in ((250, 750), (750, 1500), (1500, 2250), (2250, 3500)):
                    first, last = round(low*512/self.rate), round(high*512/self.rate)
                    part = s[first:last]
                    cols, freqs = self.an.peak_points(part, decay).T
                    points.extend(zip(cols.tolist(), (freqs+first).tolist()))
                peaks = sorted(points)
            else:
                peaks = self.an.peak_points(s, decay)
        return landmarks2hashes(self.an.peaks2landmarks(peaks))


def center_component(stereo, rate):
    """Optional preprocessing BEFORE a mono capture interface, without a reference."""
    stereo = np.asarray(stereo, dtype=np.float32)
    if stereo.ndim != 2 or stereo.shape[1] != 2:
        raise ValueError('Two-channel audio required')
    from .portable_dsp import stft, istft, box_mean
    z = stft(stereo.T, 128)
    mid, side = z.mean(0), (z[0]-z[1])/2
    pm = box_mean(abs(mid)**2)
    ps = box_mean(abs(side)**2)
    gain = np.clip(1-.8*ps/(pm+1e-15), .15, 1)
    y = istft(mid*gain, 128)
    return y[:len(stereo)].astype(np.float32)


class AssetReferences:
    """Decode any retrieved track, not an allow-list of expected test IDs.

    ``db`` is the full library connection. The optional WAV cache is populated
    after a candidate is retrieved and can be shipped separately in future.
    Current Veyra distributions do not contain these source assets.
    """
    def __init__(self, db, asset_root, rate, cache=None):
        from .police_fingerprint import OpusDecoder, load_asset_reader
        self.db, self.root, self.rate = db, Path(asset_root), rate
        self.reader, self.decoder = load_asset_reader(self.root), OpusDecoder()
        self.cache = Path(cache) if cache else None
        if self.cache:
            self.cache.mkdir(parents=True, exist_ok=True)
        self.bank = None
        self.entries = None
        self.pcm = OrderedDict()
        self.decoded = self.cache_hits = 0

    def __call__(self, audio_id):
        import soundfile as sf
        if audio_id in self.pcm:
            self.pcm.move_to_end(audio_id)
            return self.pcm[audio_id]
        row = self.db.execute('SELECT info FROM tracks WHERE id=?', (audio_id,)).fetchone()
        if row is None:
            return None
        meta = json.loads(row[0])
        path = self.cache/(audio_id+'.wav') if self.cache else None
        if path and path.exists():
            x, sr = sf.read(path, dtype='float32')
            if sr != self.rate or x.ndim != 1:
                raise ValueError('Reference cache format differs from matcher')
            self.cache_hits += 1
        else:
            bank = meta['voice_group'], meta['bank_offset_hex']
            if self.bank != bank:
                self.entries = self.reader.streams(
                    (self.root/'原始音频包'/bank[0]/(bank[1]+'.awc')).read_bytes())
                self.bank = bank
            entry = self.entries[meta['stream_index']]
            x = preparation_mono(self.decoder.decode(entry), entry[2], self.rate)
            self.decoded += 1
            if path:
                sf.write(path, x, self.rate, subtype='FLOAT')
        self.pcm[audio_id] = x
        while len(self.pcm) > 32:
            self.pcm.popitem(last=False)
        return x


def _window_energy(test, width):
    """Positive sums for all valid lags, sharing the interior of the template.

    A direct subtraction of long prefix sums loses weak energy after a loud
    transient. With the normal small lag radius the windows have a common
    middle; add its energy and the two positive edge sums, with no subtraction.
    """
    shifts=len(test)-width
    if shifts>=width:  # unusually wide search; same original convolution
        return rust_dsp.correlate(test*test, np.ones(width))
    energy=np.empty(shifts+1,dtype=np.float64)
    edge=test[:shifts]
    energy[:-1]=np.cumsum((edge*edge)[::-1],dtype=np.float64)[::-1]
    energy[-1]=0.
    right=test[width:]
    energy[1:]+=np.cumsum(right*right,dtype=np.float64)
    core=test[shifts:width]
    energy+=np.dot(core,core)
    return energy


class WaveformVerifier:
    """Independent PCM evidence in a small neighborhood of a retrieved position."""
    def __init__(self, rate, options):
        self.rate, self.options = rate, options
        self.sos = rust_dsp.police_filter(rate)

    def _filter(self, x):
        if isinstance(x, FilteredReference):
            return np.asarray(x, dtype=float)
        # Gain and polarity invariant; emphasize transients over engine hum.
        return rust_dsp.bandpass(x, self.sos)

    def __call__(self, query, reference, position, *, strong_onset=False, prepared=None):
        opt, sr = self.options, self.rate
        radius = round(opt.tolerance*sr)
        origin = round(position*sr)-len(query)
        first = max(0, -origin)+radius
        last = min(len(query), len(reference)-origin)-radius
        seconds = len(reference)/sr
        short = len(reference) < round((opt.minimum_overlap+2*opt.tolerance)*sr)
        # Short references cannot satisfy a fixed 1.25 s overlap. A partial
        # view may nominate them, but confirmation needs >=75% PCM coverage,
        # stronger correlation, stronger temporal decoys and ordinary votes.
        minimum = min(opt.minimum_overlap, max(.3, .55*seconds)) if short else opt.minimum_overlap
        # Long dispatches can be nominated from their opening phrase only
        # with strong independent fingerprint and waveform evidence.
        early = (strong_onset and not short and last-first < round(minimum*sr)
                 and position <= minimum+2*opt.tolerance)
        if early:
            minimum = .75
        if last-first < round(minimum*sr):
            return None
        # Defer filtering until a candidate passes the overlap gate. The
        # caller owns this cache for one PCM view and one verifier batch.
        if prepared is None:
            q = self._filter(query)
        else:
            if 'query' not in prepared:
                prepared['query'] = self._filter(query)
            q = prepared['query']
        x = self._filter(reference)
        ref = x[origin+first:origin+last]
        test = q[first-radius:last+radius]
        numerator = rust_dsp.correlate(test, ref)
        energy = _window_energy(test,len(ref))
        scores = numerator/np.sqrt(np.maximum(1e-20, energy*np.dot(ref, ref)))
        k = int(np.argmax(abs(scores)))
        corr = float(abs(scores[k]))
        lag = k-radius
        aligned = q[first+lag:last+lag]
        norm = np.sqrt(max(1e-20, np.dot(aligned, aligned)*np.dot(ref, ref)))
        # Same source, wrong time. Circular shifts here are deliberately decoys.
        decoys = [abs(float(np.dot(aligned, np.roll(ref, round(s*sr)))))/norm
                  for s in (.23, .41, .67, .89)]
        floor = max(.015, float(np.median(decoys)))
        correlation = max(opt.correlation, .55) if short or early else opt.correlation
        ratio = max(opt.decoy_ratio, 4.) if short or early else opt.decoy_ratio
        if corr < correlation or corr < ratio*floor:
            return None
        coverage = (last-first)/len(reference)
        return dict(correlation=corr, decoy_floor=floor, overlap=(last-first)/sr,
                    position=position-lag/sr, correction=lag/sr,
                    short_reference=short, reference_coverage=coverage,
                    can_confirm=not short or coverage >= .75)


def short_pair(verifier, pcm, reference, position, full_position, *, new_seconds=None, opening=False):
    """Fit a prefix and score later, unused samples at that exact lag."""
    sr, opt = verifier.rate, verifier.options
    if opening:
        # Size the prefix from fingerprints alone, never the fitted PCM lag.
        reference = reference[:round(position*sr)]
    q, ref = verifier._filter(pcm), verifier._filter(reference)
    n = len(ref)
    radius = round(opt.tolerance*sr)
    nominal = len(q)-round(position*sr)
    lo, split = max(0, radius-nominal), n//2
    need = max(round(.15*sr), (n+3)//4)
    if opening:
        # Fit only the first 300 ms, leaving a longer holdout even when
        # the most recent syllable is masked by music.
        split = need = round(.30*sr)
    search_end = nominal+split+radius
    if split-lo < need or search_end > len(q):
        return None
    train = ref[lo:split]
    search = q[nominal+lo-radius:search_end]
    dots = rust_dsp.correlate(search, train)
    energy = _window_energy(search, len(train))
    best = int(np.argmax(abs(dots)/np.sqrt(np.maximum(1e-20, energy*np.dot(train,train)))))
    origin = nominal+best-radius
    pos = (len(q)-origin)/sr
    if abs(pos-full_position) > HOP/sr:
        return None
    # Even samples examined at *rejected* lags cannot enter the holdout.
    hold = max(split, search_end-origin)
    if new_seconds is not None:
        hold=max(hold,len(q)-round(new_seconds*sr)-origin)
    stop = min(n, len(q)-origin)
    seen = split-lo+stop-hold
    if stop-hold < need or seen < .75*n:
        return None
    total = float(np.dot(ref,ref))
    correlations = []
    for start,end in ((lo,split),(hold,stop)):
        a,b = q[origin+start:origin+end],ref[start:end]
        power = float(np.dot(b,b))
        if power < max(1e-12, .02*total):
            return None
        norm = np.sqrt(max(1e-20,np.dot(a,a)*power))
        corr = abs(float(np.dot(a,b)))/norm
        decoys = [abs(float(np.dot(a,np.roll(b,round(t*sr)))))/norm for t in (.23,.41,.67,.89)]
        # Fitting a lag is a search (.55). The unused suffix is a fixed-lag
        # continuation of at least 150 ms; use the existing fresh-PCM floor
        # for >=80 ms (.35), with the short-reference decoy margin as well.
        minimum = max(.55,opt.correlation) if start == lo else max(.35,opt.correlation)
        if opening:
            minimum = max(minimum, .65 if start == lo else .45)
        if corr < minimum or corr < max(4.,opt.decoy_ratio)*max(.015,float(np.median(decoys))):
            return None
        correlations.append(float(corr))
    active=np.flatnonzero(abs(ref[hold:stop]) >= .02*max(1e-12,float(abs(ref).max())))
    if not len(active):
        return None
    evidence_age=max(0.,(len(q)-origin-hold-int(active[-1])-1)/sr)
    return dict(first_corr=correlations[0],held_corr=correlations[1],coverage=seen/n,evidence_age=evidence_age,
                fit_last=search_end,held_first=origin+hold,position=pos)


class TargetLibrary(Library):
    """Same evidence interface as Library, with PCM-verified target discoveries.

    A cheap raw query runs first. Additional target peaks and frame starts run
    only if it cannot verify a candidate. Posting and reference caches are
    bounded. Query clutter never appears in the score's denominator.
    """
    def __init__(self, path, cfg, references=None, options=None, posting_index=None):
        super().__init__(path, cfg, readonly=True)
        # Equivalent peak loops are already checked against the stock analyzer.
        self.an = fast_analyzer(cfg.density)
        self._dense = TargetExtractor(cfg.rate, cfg.overlap_density, 'raw') if self.overlap_an else None
        self.overlap_an = self._dense.an if self._dense else None
        self.options = options or TargetOptions()
        self.references = references
        self.spectral_references = None
        self.posting_index = posting_index
        self._posting_file = None
        self._police_reader = None
        self._read_run = None
        self.track_postings = getattr(posting_index, 'track_postings', None)
        self.raw = TargetExtractor(cfg.rate, cfg.density, 'raw')
        self.target = TargetExtractor(cfg.rate, cfg.density, self.options.extraction)
        self.verifier = WaveformVerifier(cfg.rate, self.options)
        self.candidate_verifier = WaveformVerifier(cfg.rate, replace(self.options,
            correlation=max(.55, self.options.correlation), decoy_ratio=max(4., self.options.decoy_ratio)))
        self.postings = OrderedDict()
        self.posting_rows = 0
        self.last_diagnostics = {}
        self.track_slots = max(self.tracks, default=0)+1
        self.view_hint = None

    accepts_multichannel = True
    source_kind = 'police'

    def close(self):
        try:
            if getattr(self, '_police_reader', None):
                self._police_reader.close()
            if self._posting_file is not None:
                self._read_run.cache_clear()
                self._posting_file.close()
            try:
                if self.spectral_references is not None:
                    self.spectral_references.close()
            finally:
                close = getattr(self.references, 'close', None)
                if close is not None:
                    close()
        finally:
            super().close()

    @property
    def candidate_ttl(self):
        return self.options.pending_seconds

    def verify_candidate(self, y, end, candidate, view='mid'):
        """Reverify a retrieved ID on current PCM, including its newly arrived tail."""
        from .fingerprint import audio_views
        started = time.perf_counter()
        age = end-candidate.capture_timestamp
        if not 0 < age <= self.candidate_ttl or self.references is None:
            return Evidence()
        reference = self.references(candidate.audio_id)
        if reference is None:
            return Evidence()
        sr = self.cfg.rate
        position = candidate.offset_seconds+age
        track = self.by_id[candidate.audio_id]
        length = self.track_duration(track)
        if not 0 <= position <= length+min(.35, self.cfg.fresh):
            return Evidence()
        self.last_diagnostics = dict(stage='candidate_pcm', sqlite_reads=0, cache_hits=0,
            candidates=[], ambiguous=False, seed_id=candidate.audio_id,
            seed_hash_count=candidate.matched_hash_count, views=[])
        views = audio_views(y, getattr(self, 'audio_channel_mask', 0))
        views.sort(key=lambda pair: pair[0] != view)
        filtered_ref = None
        for name, samples in views:
            v = self.candidate_verifier(samples, reference, position)
            if v is None or not 0 <= v['position'] <= length+min(.35, self.cfg.fresh):
                continue
            if filtered_ref is None:filtered_ref = self.candidate_verifier._filter(reference)
            filtered = self.candidate_verifier._filter(samples)
            origin = round(v['position']*sr)-len(samples)
            first = max(0, -origin, len(samples)-round(min(age, .35)*sr))
            last = min(len(samples), len(reference)-origin)
            if last-first < round(.03*sr):
                continue
            a, b = filtered[first:last], filtered_ref[origin+first:origin+last]
            norm = np.sqrt(max(1e-20, np.dot(a,a)*np.dot(b,b)))
            fresh_correlation = abs(float(np.dot(a,b)))/norm
            # Very short new tails need stronger agreement. Old overlapping
            # PCM alone must never supply the second confirmation.
            minimum_correlation = .55 if last-first < round(.08*sr) else .35
            if fresh_correlation < minimum_correlation:
                continue
            active = np.flatnonzero(abs(b) >= .02*max(1e-12, float(abs(filtered_ref).max())))
            if not len(active):
                continue
            evidence_age = max(0., (len(samples)-first-int(active[-1])-1)/sr)
            if evidence_age > self.cfg.fresh:
                continue
            v = dict(v, directed=True, fresh_correlation=fresh_correlation,
                     fresh_overlap=(last-first)/sr)
            self.last_diagnostics.update(verification=v, selected_view=name,
                work_ms=(time.perf_counter()-started)*1000)
            # This pass did not extract hashes; do not recycle the seed count.
            match = Match(candidate.audio_id, v['position'], end,
                round(min(1., 2*v['correlation']), 4), 0, 0, evidence_age)
            self.view_hint = (name, match)
            return Evidence(match, can_lock=v['can_confirm'], query_view=name, candidate_verified=True)
        # Only Engine's existing DCT-nominated pending candidate reaches this
        # fallback, after every waveform view has failed. Spectral evidence is
        # never used by the first pass or to displace a valid DCT confirmation.
        if self.spectral_references is not None and 0 < length < SHORT_SECONDS:
            spectral = self.spectral_references(track)
            if spectral is not None:
                for name, samples in views:
                    v = verify_spectral(samples, spectral, position, age, self.options)
                    if v is None or not 0 <= v['position'] <= length+min(.35, self.cfg.fresh):
                        continue
                    if v['evidence_age'] > self.cfg.fresh:
                        continue
                    self.last_diagnostics.update(stage='candidate_spectrum', verification=v, selected_view=name,
                        work_ms=(time.perf_counter()-started)*1000)
                    match = Match(candidate.audio_id, v['position'], end,
                        round(min(1., 2*v['correlation']), 4), 0, 0, v['evidence_age'])
                    self.view_hint = (name, match)
                    return Evidence(match, query_view=name, candidate_verified=True)
        return Evidence()

    def _rows(self, h):
        if h in self.postings:
            self.postings.move_to_end(h)
            self.last_diagnostics['cache_hits'] += 1
            return self.postings[h]
        if self.posting_index is not None:
            rows = self.posting_index.lookup(h).astype(np.int32, copy=False)
        else:
            self.last_diagnostics['sqlite_reads'] += 1
            rows = self.db.execute('SELECT n,t FROM fp WHERE h=? LIMIT ?',
                                   (h, self.cfg.max_postings+1)).fetchall()
            if len(rows) > self.cfg.max_postings:
                rows = []
            rows = np.asarray(rows, dtype=np.int32).reshape(-1, 2)
        self.postings[h] = rows
        self.posting_rows += len(rows)
        while (len(self.postings) > self.options.cache_keys
               or self.posting_rows > self.options.cache_rows):
            _, old = self.postings.popitem(last=False)
            self.posting_rows -= len(old)
        return rows

    def _postings(self, h):
        if self.posting_index is not None:
            return self.posting_index.lookup(h).tolist()
        return super()._postings(h)

    def _votes(self, query):
        if self.posting_index is not None:
            from .compact_postings import grouped_votes
            return grouped_votes(query, self.posting_index)
        return super()._votes(query)

    def _add(self, query, y, extractor, shifts, *, spectra=None):
        for shift in shifts:
            samples = y[shift:]
            cache = getattr(self, 'query_cache', None)
            if cache is not None and isinstance(extractor, TargetExtractor):
                digest = spectra.get(('digest', shift)) if spectra is not None else None
                if digest is None:
                    digest = hashlib.blake2b(samples.tobytes(), digest_size=16).digest()
                    if spectra is not None:
                        spectra['digest', shift] = digest
                key = ('target-extraction', type(extractor).__qualname__, extractor.rate,
                       extractor.an.density, extractor.mode, digest)
                rows = cache.once(key, lambda: extractor(samples, spectra=spectra, shift=shift))
            elif isinstance(extractor, TargetExtractor):
                rows = extractor(samples, spectra=spectra, shift=shift)
            else:
                rows = extractor(samples)
            if isinstance(rows, np.ndarray):
                rows = rows.tolist()
            for t, h in rows:
                query[int(h)].add(int(t))

    def _packed_rows(self, starts, sizes, ends, owners):
        packed = self.posting_index.packed
        if not isinstance(packed, np.memmap) or packed.nbytes < STREAM_POSTINGS_BYTES:
            return packed[np.arange(ends[-1]) + (starts + sizes - ends)[owners]]
        # Random vector indexing eventually faults most of the police index
        # into the worker's working set. Read just the capped runs instead.
        # This library and file cursor belong to one recognition thread.
        if self._read_run is None:
            stream = self._posting_file = open(packed.filename, 'rb', buffering=0)
            base, width, length = packed.offset, packed.itemsize, len(packed)

            @lru_cache(maxsize=min(8192, (16 * 1024**2) // (width * max(1, self.posting_index.cap))))
            def read_run(start, size):
                if start < 0 or start + size > length:
                    raise ValueError('Invalid police posting range')
                stream.seek(base + start * width)
                data = stream.read(size * width)
                if len(data) != size * width:
                    raise ValueError('Truncated police posting index')
                return data

            self._read_run = read_run
        runs = (self._read_run(start, size) for start, size in zip(starts.tolist(), sizes.tolist()) if size)
        return np.frombuffer(b''.join(runs), dtype=packed.dtype)

    def _packed_candidates(self, query, minimum_votes):
        """Batch the capped posting lookups while retaining query and tie order."""
        index = self.posting_index
        pairs = [(h, t) for h, times in query.items() if 0 <= h < len(index.counts)
                 for t in times]
        if not pairs:
            return [], {}, {}
        if isinstance(index.packed, np.memmap) and index.packed.nbytes >= STREAM_POSTINGS_BYTES:
            if getattr(self, '_police_reader', None) is None:
                self._police_reader = rust_dsp.PoliceReader.open(index) or False
            if self._police_reader and self._police_reader.index is index:
                native = self._police_reader.probe(pairs, minimum_votes, self.options.offset_limit)
                if native is not None:
                    return native
        hashes, times = np.asarray(pairs, dtype=np.int64).T
        starts = index.offsets[hashes].astype(np.int64)
        sizes = index.offsets[hashes+1].astype(np.int64) - starts
        sizes[index.counts[hashes] > index.cap] = 0
        if np.any(sizes < 0) or np.any(sizes > index.cap):
            raise ValueError('Invalid capped police posting range')
        ends = sizes.cumsum()
        if not ends[-1]:
            return [], {}, {}
        # Each query time owns a contiguous run, including repeated hashes.
        owners = None
        if not isinstance(index.packed, np.memmap) or index.packed.nbytes < STREAM_POSTINGS_BYTES:
            owners = np.repeat(np.arange(len(pairs)), sizes)
        rows = self._packed_rows(starts, sizes, ends, owners)
        ranked = rust_dsp.rank(rows, ends, times, index.frame_bits, minimum_votes,
                               self.options.offset_limit, pairs)
        if ranked is not None:
            chosen, hits = ranked
            return chosen, hits, dict(zip(hashes.tolist(), sizes.tolist())) if chosen else {}
        from .police_landmark_fast import eligible_offsets
        if owners is None:
            owners = np.repeat(np.arange(len(pairs)), sizes)
        tracks = rows >> index.frame_bits
        keys = ((tracks.astype(np.int64) << 32) + (1 << 31)
                + (rows & index.frame_mask) - times[owners])
        centers, upper = eligible_offsets(np.sort(keys), minimum_votes)
        order = np.argsort(-upper, kind='stable')[:self.options.offset_limit]
        chosen = centers[order].tolist()
        if not chosen:
            return [], {}, {}
        hits = {center: set() for center in chosen}
        allowed = np.zeros(self.track_slots, dtype=bool)
        allowed[centers[order] >> 32] = True
        for i in np.flatnonzero(allowed[tracks]):
            key = int(keys[i])
            for center in (key-1, key, key+1):
                if center in hits:
                    hits[center].add(pairs[owners[i]])
        return chosen, hits, dict(zip(hashes.tolist(), sizes.tolist()))

    def _candidates(self, query, duration, *, short_rescue=False, early=False):
        from .native_compat import target_candidates
        from .compact_postings import CompactPostings
        minimum_votes = 4 if short_rescue else self.options.candidate_votes
        retrieved = (target_candidates(query, self.posting_index,
                     minimum_votes, self.options.offset_limit)
                     if self.posting_index is not None else None)
        if retrieved is None and type(self.posting_index) is CompactPostings:
            retrieved = self._packed_candidates(query, minimum_votes)
        if retrieved is not None:
            chosen, hits_by_center, row_counts = retrieved
            weights = {h: (1+log1p(self.cfg.max_postings/(1+count))
                       /log1p(self.cfg.max_postings)) if self.options.rare_weights else 1.
                       for h, count in row_counts.items()}
        else:
            parts, postings = [], []
            weights = {}
            for h, ts in query.items():
                rows = self._rows(h)
                weights[h] = (1+log1p(self.cfg.max_postings/(1+len(rows)))
                               /log1p(self.cfg.max_postings)) if self.options.rare_weights else 1.
                if len(rows):
                    postings.append((h, ts, rows))
                    base = (rows[:, 0].astype(np.int64) << 32)+rows[:, 1]+(1 << 31)
                    parts.extend(base-int(qt) for qt in ts)
            if not parts:
                return []
            # Rank all offsets exactly as before, but sort one packed integer per
            # hit instead of allocating/copying four columns and an indirect sort.
            keys = np.sort(np.concatenate(parts))
            from .police_landmark_fast import eligible_offsets
            centers, upper = eligible_offsets(keys, minimum_votes)
            eligible = np.argsort(-upper, kind='stable')[:self.options.offset_limit]
            if not len(eligible):
                return []
            chosen = [int(centers[k]) for k in eligible]
            offsets = {}
            hits_by_center = {packed: set() for packed in chosen}
            allowed = np.zeros(self.track_slots, dtype=bool)
            for packed in chosen:
                n = packed >> 32
                allowed[n] = True
                offsets.setdefault(n, []).append((packed & ((1 << 32)-1))-(1 << 31))
            # Recover hash/time evidence only for the bounded, already-ranked set.
            # The offset_limit still applies before freshness/position filtering.
            for h, ts, rows in postings:
                for n, rt in rows[allowed[rows[:, 0]]]:
                    n, rt = int(n), int(rt)
                    for qt in ts:
                        qt = int(qt)
                        for d in offsets[n]:
                            if abs(rt-qt-d) <= 1:
                                hits_by_center[(n << 32)+d+(1 << 31)].add((int(h), qt))
        frame = HOP/self.cfg.rate
        ranked = []
        for packed in chosen:
            n, d = packed >> 32, (packed & ((1 << 32)-1))-(1 << 31)
            if any(k['n'] == n and abs(d-k['d']) <= 4 for k in ranked):
                continue
            hits = hits_by_center[packed]
            unique = {h for h, _ in hits}
            if len(unique) < self.options.candidate_votes:
                continue
            ends = {t+(h & 63) for h, t in hits if (t+(h & 63))*frame >= duration-self.cfg.fresh}
            ts = [t for _, t in hits]
            pos = d*frame+duration
            if (len(ends) < 2 or (max(ts)-min(ts))*frame < (.16 if early else .5)
                    or not 0 <= pos <= self.track_duration(n)+.12):
                continue
            ranked.append(dict(n=n, d=d, hits=hits, count=len(unique),
                score=sum(weights[h] for h in unique), position=pos,
                age=max(0., duration-max(ends)*frame)))
        if short_rescue:
            from .police_candidates import recover_short_candidates
            recovered = recover_short_candidates(self, query, duration, chosen, hits_by_center, early=early)
            ranked += [row for row in recovered if not any(
                old['n'] == row['n'] and abs(old['d']-row['d']) <= 4 for old in ranked)]
        ranked.sort(key=lambda r: (r['score'], r['count']), reverse=True)
        return self._limit_candidates(ranked)

    def _limit_candidates(self, ranked):
        return ranked[:self.options.candidate_limit]

    def _verify(self, candidates, y, end):
        verified = []
        for row in candidates:
            aid = self.tracks[row['n']][0]
            self.last_diagnostics['candidates'].append(dict(audio_id=aid,
                count=row['count'], score=row['score'], position=row['position']))
            reference = self.references(aid) if self.references else None
            if reference is None:
                continue
            v = self.verifier(y, reference, row['position'])
            if v and (not v['short_reference'] or row['count'] >= self.cfg.min_votes):
                verified.append((row, v))
        if not verified:
            return None
        best, v = verified[0]
        runner = verified[1][0] if len(verified) > 1 else None
        if runner and best['score'] < self.cfg.margin*runner['score']:
            self.last_diagnostics['ambiguous'] = True
            return None
        aid, _, length = self.tracks[best['n']]
        self.last_diagnostics['verification'] = v
        self.last_diagnostics['accepted_hits'] = best['hits']
        return Match(aid, min(v['position'], length), end, round(min(1., 2*v['correlation']), 4),
                     best['count'], runner['count'] if runner else 0, best['age'])

    def evidence(self, y, end, expected=None, elapsed=None):
        y = np.asarray(y, dtype=np.float32)
        if y.ndim == 1:
            return self._mono_evidence(y, end, expected, elapsed)
        if y.ndim != 2 or not 1 <= y.shape[1] <= 8:
            raise ValueError('Expected frames or frames by audio channels')
        started = time.perf_counter()
        views = [('mid', mono(y, self.cfg.rate, self.cfg.rate, getattr(self, 'audio_channel_mask', 0)))]
        views.extend((f'ch{c}', y[:, c]) for c in range(y.shape[1]))
        checked, seen = [], []
        def finish(name, result, diag, ambiguous=False):
            self.last_diagnostics = dict(diag, selected_view=None if ambiguous else name,
                views=[dict(view=n, **d) for n, _, d in checked],
                work_ms=(time.perf_counter()-started)*1000,
                ambiguous=ambiguous or result.ambiguous)
            if result.discovery is not None:
                self.view_hint = (name, result.discovery)
            return replace(result, query_view=None if ambiguous else name)
        hint = self.view_hint
        self.view_hint = None
        if hint and hint[0] != 'mid' and 0 < end-hint[1].capture_timestamp <= 1.6*self.cfg.interval:
            previous = hint[1]
            samples = next((samples for name, samples in views if name == hint[0]), None)
            if samples is not None:
                result = self._mono_evidence(samples, end, expected, elapsed)
                checked.append((hint[0], result, self.last_diagnostics))
                seen.append(samples)
                current = result.discovery
                if (current is not None and current.audio_id == previous.audio_id
                        and current.matched_hash_count >= self.cfg.min_votes
                        and abs(current.offset_seconds-previous.offset_seconds
                                -(end-previous.capture_timestamp)) <= self.cfg.track_error):
                    # Reverify the actual new PCM; the hint is only a query
                    # preference, never carried evidence or an extra vote.
                    return finish(hint[0], result, self.last_diagnostics)
        for name, samples in views:
            if any(np.array_equal(samples, previous) for previous in seen):
                continue
            seen.append(samples)
            # Every queried channel uses its own raw AND enhanced extraction.
            evidence = self._mono_evidence(samples, end, expected, elapsed)
            checked.append((name, evidence, self.last_diagnostics))
            # A verified mid discovery retains the existing fast path. Channel
            # rescue runs when that view cannot identify the current source.
            if name == 'mid' and evidence.discovery is not None:
                break
        found = [(name, ev, diag) for name, ev, diag in checked if ev.discovery is not None]
        ambiguous = False
        if found:
            first = found[0][1].discovery
            ambiguous = any(ev.discovery.audio_id != first.audio_id
                            or abs(ev.discovery.offset_seconds-first.offset_seconds) > self.cfg.track_error
                            for _, ev, _ in found[1:])
        if ambiguous:
            # Conflicting independently verified views cannot elect a new ID.
            name, ev, diag = next((row for row in checked if row[0] == 'mid'), checked[0])
            result = Evidence(continuation=ev.continuation, ambiguous=True)
        else:
            supported = found or [(name, ev, diag) for name, ev, diag in checked if ev.continuation]
            if supported:
                name, result, diag = max(supported, key=lambda row: (
                    (row[1].discovery or row[1].continuation).confidence,
                    (row[1].discovery or row[1].continuation).matched_hash_count))
            else:
                name, result, diag = next((row for row in checked if row[0] == 'mid'), checked[0])
        # One Evidence leaves this method per timestamp. Hash counts are never
        # summed across views, nor are views passed to Tracker individually.
        return finish(name, result, diag, ambiguous)

    def _mono_evidence(self, y, end, expected=None, elapsed=None):
        started = time.perf_counter()
        self.last_diagnostics = dict(stage='raw', sqlite_reads=0, cache_hits=0,
                                     candidates=[], ambiguous=False)
        y = np.asarray(y, dtype=np.float32)
        if len(y) < 512 or not np.any(y):
            return Evidence()
        query = defaultdict(set)
        # Only these two phases recur in the rescue lanes. Never reuse PCM
        # across channels, capture windows or different sample offsets.
        spectra = {}
        self._add(query, y, self.raw, (0, HOP//2), spectra=spectra)
        duration = len(y)/self.cfg.rate
        found = self._verify(self._candidates(query, duration), y, end)
        if found is None and (self.options.extra_phases or self.options.extraction != 'raw'):
            self.last_diagnostics['stage'] = 'rescue'
            if self.options.extra_phases:
                self._add(query, y, self.raw, (HOP//4, 3*HOP//4))
            if self.options.extraction != 'raw':
                self._add(query, y, self.target, (0, HOP//2), spectra=spectra)
            # Retain the existing raw high-density rescue as well. Target-band
            # pruning can miss peaks that the original 140-density pass finds.
            if self.overlap_an is not None and self.options.extraction != 'adaptive':
                self._add(query, y, self._dense, (0, HOP//2), spectra=spectra)
            found = self._verify(self._candidates(query, duration), y, end)
        self.last_diagnostics['query_hashes'] = len(query)
        self.last_diagnostics['work_ms'] = (time.perf_counter()-started)*1000
        can_lock = self.last_diagnostics.get('verification', {}).get('can_confirm', True)
        if expected is None:
            diag = self.last_diagnostics
            pair = None
            if (found and can_lock and not diag['ambiguous'] and not found.runner_up
                    and found.reference_id and found.matched_hash_count >= 2*self.cfg.min_votes
                    and diag.get('verified_source_positions') == 1):
                v = diag['verification']
                if (not v['short_reference'] and .75 <= v['overlap'] < self.options.minimum_overlap
                        and v['correlation'] >= .60 and found.evidence_age <= .25):
                    pair = short_pair(self.verifier, y, self.references(found.reference_id),
                                      diag['fingerprint_position'], v['position'], opening=True)
                    if pair:
                        diag['opening_split'] = pair
            return Evidence(found, ambiguous=diag['ambiguous'], can_lock=can_lock,
                            split_pcm_confirmed=pair is not None)
        aid, position = expected
        # An independently verified continuation needs no switch election.
        if found and found.audio_id == aid and abs(found.offset_seconds-position) < self.cfg.jump:
            return Evidence(found, found, can_lock=can_lock)
        # Preserve the original switch safeguards: extra target hashes may
        # discover a track, but cannot bypass fresh/distinct switch evidence.
        original = super().evidence(y, end, expected, elapsed)
        if found:
            consistent = (original.discovery is not None
                and original.discovery.audio_id == found.audio_id
                and abs(original.discovery.offset_seconds-found.offset_seconds) < self.cfg.track_error)
            return Evidence(found, original.continuation,
                            consistent and original.can_switch and can_lock,
                            consistent and original.can_confirm_switch and can_lock,
                            can_lock=can_lock)
        return replace(original, discovery=None, can_switch=False, can_confirm_switch=False)
