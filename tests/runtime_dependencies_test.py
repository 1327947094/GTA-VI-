"""Focused checks for resource imports and querying without a JIT runtime."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import numpy as np
from gamesub import prepare_resources as prep, rust_dsp
from gamesub.police_landmark_fast import eligible_offsets


class RuntimeDependenciesTest(unittest.TestCase):
    def test_sorted_offset_fallback(self):
        rng = np.random.default_rng(6)
        for n in (0, 2, 32, 10000):
            keys = np.sort(rng.integers(-100, 100, size=n, dtype=np.int64))
            centers, counts = np.unique(np.concatenate([keys-1, keys, keys+1]), return_counts=True)
            for minimum in (3, 4, 6):
                actual = eligible_offsets(keys, minimum)
                np.testing.assert_array_equal(actual, (centers[counts >= minimum], counts[counts >= minimum]))

    def test_candidate_files_and_empty_tracks(self):
        words = np.array([7, 3, 7, 2, 3, 7], np.uint32) | (np.arange(6, dtype=np.uint32) << 20)
        tracks = np.array([0, 2, 2, 6], np.uint32)
        for full, expected in ((False, [35, 1, 36]), (True, [35, 1, 36, 0, 34, 37])):
            meta = dict(full_postings=full, frame_bits=4, stored_rows=len(expected), cap=2)
            with tempfile.TemporaryDirectory() as tmp:
                with patch.object(rust_dsp, 'library', return_value=None):
                    prep.rebuild_candidate(words, tracks, meta, Path(tmp), 'fallback.')
                data = np.load(Path(tmp)/('fallback.'+prep.CANDIDATE[3]))
                np.testing.assert_array_equal(data, expected)
                if hasattr(rust_dsp.library(), 'veyra_invert_v1'):
                    with patch.object(np, 'argsort', side_effect=AssertionError):
                        prep.rebuild_candidate(words, tracks, meta, Path(tmp), 'native.')
                    for name in prep.CANDIDATE[1:]:
                        self.assertTrue((Path(tmp)/('fallback.'+name)).read_bytes() ==
                                        (Path(tmp)/('native.'+name)).read_bytes())

    def test_block_boundary_and_bad_frame(self):
        n = (1 << 18)+5
        words = (np.arange(n, dtype=np.uint32) % 16) << 20
        tracks = np.array([0, n-2, n], np.uint32)
        hot = np.zeros(prep.HASHES, bool)
        result = np.empty(n, np.uint32)
        count, invert = prep.candidate_kernels()
        for dll in (None, rust_dsp.library()):
            with patch.object(rust_dsp, 'library', return_value=dll):
                counts = np.zeros(prep.HASHES, np.uint32)
                count(words, counts)
                self.assertEqual(counts[0], n)
                pos = np.zeros(prep.HASHES, np.uint64)
                invert(words, tracks, hot, pos, result, 4, 16)
                expected = words >> 20
                expected[-2:] += 16
                np.testing.assert_array_equal(result, expected)
                pos.fill(0)
                with self.assertRaises(ValueError):
                    invert(words, tracks, hot, pos, result, 3, 8)

    def test_windows_release_excludes_old_wheels(self):
        with patch.object(sys, 'path', [str(Path(__file__).resolve().parents[1]/'scripts'), *sys.path]):
            import package_release as release
            import setup_runtime
        self.assertFalse({'numba','llvmlite','scipy'} & setup_runtime.WHEELS.keys())
        for name in ('scipy','scipy.libs','scipy-1.18.1.dist-info','numba', 'numba-0.68.1.data', 'numba-0.68.1.dist-info',
                     'llvmlite', 'llvmlite.libs', 'llvmlite-0.50.0.dist-info'):
            self.assertTrue(release.retired_dependency('VeyraSub/runtime/libs/'+name+'/file'))
        self.assertFalse(release.retired_dependency('VeyraSub/runtime/libs/numpy/file'))
        with tempfile.TemporaryDirectory() as tmp, patch.object(release, 'ROOT', Path(tmp)):
            root = Path(tmp)/'runtime'
            root.mkdir()
            (root/'runtime-ready.json').write_text('{"wheels":{"numba":"old","numpy":"ok"}}')
            marker = json.loads(release.runtime_marker([]))
            self.assertEqual(marker['wheels'], {'numpy':'ok'})
