"""Build the Windows x64 release archive from an explicit software allowlist.

Recognition data (data/GameSub, manifests, resource indexes), local configs,
logs and caches are deliberately never collected. Run from the repository root
or any directory:

    runtime\\python.exe scripts\\package_release.py
"""

from __future__ import annotations

import hashlib
import json
import re
import shutil
import sys
import zipfile
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT.parent / "dist"
EXCLUDED_PARTS = {"__pycache__"}
EXCLUDED_SUFFIXES = {".pyc", ".pyo", ".log", ".tmp"}


def version_from_manifest() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
    if not match:
        raise SystemExit("Cargo.toml has no package version")
    return match.group(1)


def collect_tree(
    directory: Path, arc_prefix: str | None = None
) -> list[tuple[Path, str]]:
    items: list[tuple[Path, str]] = []
    prefix = arc_prefix or ("VeyraSub/" + directory.relative_to(ROOT).as_posix())
    for path in sorted(directory.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(directory)
        if EXCLUDED_PARTS.intersection(relative.parts):
            continue
        if path.suffix.lower() in EXCLUDED_SUFFIXES:
            continue
        items.append((path, prefix + "/" + relative.as_posix()))
    return items


def retired_dependency(arc: str) -> bool:
    # Developers may still have wheels from an older local runtime.
    return bool(re.match(r"^VeyraSub/runtime/libs/(?:numba|llvmlite|scipy)(?:/|-[^/]+\.whl$|\.libs/|-[^/]+\.(?:data|dist-info)/)",
                         arc, re.IGNORECASE))


def runtime_marker(items: list[tuple[Path, str]]) -> str:
    marker = json.loads((ROOT / "runtime/runtime-ready.json").read_text(encoding="utf-8"))
    for name in ("numba", "llvmlite", "scipy"):
        marker["wheels"].pop(name, None)
    files = [path for path, arc in items if arc != "VeyraSub/runtime/runtime-ready.json"]
    marker.update(runtime_files=len(files), runtime_bytes=sum(path.stat().st_size for path in files))
    return json.dumps(marker, indent=2) + "\n"


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest().upper()


def main() -> int:
    version = version_from_manifest()
    args = sys.argv[1:]
    if args == ["--version"]:
        print(version)
        return 0
    clean_gamesub: Path | None = None
    if len(args) >= 2 and args[0] == "--clean-gamesub":
        clean_gamesub = Path(args[1]).resolve()
        if clean_gamesub.name != "gamesub" or not clean_gamesub.is_dir():
            raise SystemExit(f"invalid clean gamesub directory: {clean_gamesub}")
        args = args[2:]
    if len(args) > 1:
        raise SystemExit("usage: package_release.py [--clean-gamesub DIR] [VERSION]")
    if args:
        version = args[0]
    required_files = {
        "VeyraSub.exe",
        "LICENSE",
        "README.md",
        "bin/veyrasub-core.exe",
        "assets/settings.html",
        "runtime/python.exe",
        "runtime/runtime-ready.json",
        "docs/快速开始.txt",
    }
    for name in sorted(required_files):
        if not (ROOT / name).is_file():
            raise SystemExit(f"missing required release input: {name}")

    items: list[tuple[Path, str]] = []
    for name, arc_name in (
        ("VeyraSub.exe", "VeyraSub/VeyraSub.exe"),
        ("LICENSE", "VeyraSub/LICENSE"),
        ("README.md", "VeyraSub/README.md"),
        ("bin/veyrasub-core.exe", "VeyraSub/bin/veyrasub-core.exe"),
        ("docs/快速开始.txt", "快速开始.txt"),
    ):
        items.append((ROOT / name, arc_name))
    dsp = ROOT / "bin/veyra_dsp.dll"
    if dsp.is_file():
        items.append((dsp, "VeyraSub/bin/veyra_dsp.dll"))
    for directory in ("assets", "docs", "licenses", "tests"):
        items.extend(collect_tree(ROOT / directory))
    runtime_items = collect_tree(ROOT / "runtime")
    generated_runtime = {"manifests", "mock_record.json"}
    runtime_items = [
        (path, arc)
        for path, arc in runtime_items
        if Path(arc).relative_to("VeyraSub/runtime").parts[0] not in generated_runtime
        and not retired_dependency(arc)
    ]
    if clean_gamesub is not None:
        # Some parallel experiments may live in the working source tree. The
        # release uses an independently reconstructed, reviewed gamesub copy.
        runtime_items = [
            (path, arc)
            for path, arc in runtime_items
            if not arc.startswith("VeyraSub/runtime/app/gamesub/")
        ]
        runtime_items.extend(
            collect_tree(clean_gamesub, "VeyraSub/runtime/app/gamesub")
        )
        clean_root = clean_gamesub.parents[2]
        clean_music_tests = clean_root / "tests" / "music_gap_test.py"
        if clean_music_tests.is_file():
            items = [
                (path, arc)
                for path, arc in items
                if arc != "VeyraSub/tests/music_gap_test.py"
            ]
            items.append((clean_music_tests, "VeyraSub/tests/music_gap_test.py"))
        else:
            items = [
                (path, arc)
                for path, arc in items
                if arc != "VeyraSub/tests/music_gap_test.py"
            ]
    items.extend(runtime_items)
    # This test belongs to an unrelated, unmerged working-tree experiment.
    items = [
        (path, arc)
        for path, arc in items
        if arc != "VeyraSub/tests/search_cadence_test.py"
    ]

    names = [arc for _path, arc in items]
    if len(names) != len(set(names)):
        raise SystemExit("duplicate archive member names")
    for name in names:
        lowered = name.lower()
        if name.startswith("/") or ".." in Path(name).parts or "\\" in name:
            raise SystemExit(f"unsafe archive path: {name}")
        parts = [part.lower() for part in Path(name).parts]
        allowed_code = (
            "veyrasub/runtime/app/gamesub/" in lowered
            or "veyrasub/tests/mock_app/gamesub/" in lowered
        )
        recognition_data = lowered.startswith("veyrasub/data/") or (
            "data" in parts and "gamesub" in parts
        )
        if recognition_data or ("gamesub" in parts and not allowed_code):
            raise SystemExit(f"recognition data must not be packaged: {name}")
        if "__pycache__" in parts or name.endswith((".pyc", ".pyo", ".log")):
            raise SystemExit(f"generated file must not be packaged: {name}")

    DIST.mkdir(parents=True, exist_ok=True)
    archive = DIST / f"VeyraSub-{version}-win-x64.zip"
    temporary = archive.with_name(archive.name + ".building")
    try:
        with zipfile.ZipFile(
            temporary, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9
        ) as bundle:
            for path, arc_name in items:
                if arc_name == "VeyraSub/runtime/runtime-ready.json":
                    bundle.writestr(arc_name, runtime_marker(runtime_items))
                else:
                    bundle.write(path, arc_name)
        temporary.replace(archive)
    finally:
        if temporary.exists():
            temporary.unlink()

    checksums = [
        f"{sha256(archive)} *{archive.name}",
        f"{sha256(ROOT / 'VeyraSub.exe')} *VeyraSub/VeyraSub.exe",
        f"{sha256(ROOT / 'bin' / 'veyrasub-core.exe')} *VeyraSub/bin/veyrasub-core.exe",
    ]
    sums_text = "\n".join(checksums) + "\n"
    (DIST / f"SHA256SUMS-{version}.txt").write_text(sums_text, encoding="utf-8")
    shutil.copyfile(
        DIST / f"SHA256SUMS-{version}.txt", DIST / "SHA256SUMS.txt"
    )
    print(f"version: {version}")
    print(f"archive: {archive} ({archive.stat().st_size} bytes, {len(items)} files)")
    print(f"sha256: {checksums[0].split()[0]}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
