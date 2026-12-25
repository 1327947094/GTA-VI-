"""Entry point for ``python -m gamesub --resources M --language zh-Hans veyra-worker``.

Locates tests/mock_worker.py and runs its main().  The harness may set
VEYRASUB_MOCK_LIB to the absolute path of mock_worker.py (done by
tests/e2e_test.py, which copies this tree to .cache/qa/mock_app_run).
"""

import importlib.util
import os
import sys
from pathlib import Path


def _find_library() -> Path:
    here = Path(__file__).resolve()
    candidates = []
    env = os.environ.get("VEYRASUB_MOCK_LIB")
    if env:
        candidates.append(Path(env))
    candidates += [
        here.parents[2] / "mock_worker.py",  # tests/mock_app/gamesub/__main__.py -> tests/
        here.parents[1] / "mock_worker.py",  # copied next to gamesub/
        Path.cwd() / "mock_worker.py",
        Path.cwd().parent / "mock_worker.py",
    ]
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise FileNotFoundError(
        "mock_worker.py not found; tried: " + ", ".join(str(c) for c in candidates)
    )


def _load():
    path = _find_library()
    spec = importlib.util.spec_from_file_location("veyrasub_mock_worker", path)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


if __name__ == "__main__":
    sys.exit(_load().main(sys.argv[1:]))
