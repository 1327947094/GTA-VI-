"""Targeted checks for the macOS runtime/packaging scripts (stdlib unittest only).

Runs on any OS for the pure logic and zip rules (``audit_zip`` needs no OS
symlinks: a zip fixture carries the symlink entries).  Tree-mode checks
(``assemble_app`` / ``audit_app_tree`` / ``package --check-only``) use a
symlink-free fixture when the host cannot create symlinks (Windows without
Developer Mode); every rule they exercise is host independent.

    python tests/macos_packaging_test.py -v
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
for entry in (str(SCRIPTS), str(SCRIPTS / "macos")):
    if entry not in sys.path:
        sys.path.insert(0, entry)

import audit  # noqa: E402
import common  # noqa: E402
import package_macos  # noqa: E402
import verify_macos_release  # noqa: E402

ARM64 = 0x0100000C
X86_64 = 0x01000007
QUICKSTART = "docs/快速开始.txt"
PTH_REL = "Contents/Resources/runtime/lib/python3.12/site-packages/" + common.PTH_NAME


def macho(cputype=ARM64):
    return b"\xcf\xfa\xed\xfe" + struct.pack("<IIII", cputype, 0, 0, 0)


def marker_bytes(version="0.6.1", *, platform="macos-arm64", python_version="3.12.16", wheels=None):
    data = {
        "schema": 1,
        "platform": platform,
        "minimum_macos": common.MIN_MACOS,
        "python": {"version": python_version, "full_version": "3.12.16+20261215",
                   "sha256": common.PYTHON_SHA256},
        "wheels": common.dependency_versions() if wheels is None else wheels,
        "built_utc": "2026-12-25T00:00:00Z",
        "files": 3,
        "bytes": 3,
    }
    return json.dumps(data, ensure_ascii=False, indent=2).encode("utf-8")


def fixture(*, with_links=True, signed=True, version="0.6.1"):
    """(files, links) of a minimal VeyraSub.app tree; keys are bundle-relative."""
    arm = macho()
    sp = "Contents/Resources/runtime/lib/python3.12/site-packages/"
    files = {
        "Contents/Info.plist": common.info_plist_bytes(version),
        "Contents/MacOS/veyrasub": arm,
        "Contents/MacOS/veyrasub-core": arm,
        common.DSP_PATH: arm,
        "Contents/Resources/AppIcon.icns": b"icns-fake",
        "Contents/Resources/assets/fonts/NotoSansSC-VF.ttf": b"font-bytes",
        "Contents/Resources/assets/icons/app-512.png": b"png-bytes",
        "Contents/Resources/README.md": b"# VeyraSub\n",
        "Contents/Resources/LICENSE": b"GPL-3.0\n",
        "Contents/Resources/" + QUICKSTART: "quick start\n".encode("utf-8"),
        "Contents/Resources/docs/USER_GUIDE.md": b"# guide\n",
        "Contents/Resources/licenses/THIRD_PARTY_NOTICES.md": b"notices\n",
        "Contents/Resources/runtime/bin/python3.12": arm,
        "Contents/Resources/runtime/runtime-ready.json": marker_bytes(version),
        "Contents/Resources/runtime/app/gamesub/__init__.py": b"",
        "Contents/Resources/runtime/app/gamesub/__main__.py": b"",
        "Contents/Resources/runtime/app/gamesub/veyra_worker.py": b"",
        "Contents/Resources/runtime/app/gamesub/rust_dsp.py": b"",
        "Contents/Resources/runtime/app/gamesub/continuity.py": b"",
        PTH_REL: b"../../../app\n",
        sp + "numpy/__init__.py": b"",
        sp + "_sounddevice_data/portaudio-binaries/libportaudio.dylib": arm,
        # the universal2 sounddevice wheel ships PortAudio DLLs for Windows too
        sp + "_sounddevice_data/portaudio-binaries/libportaudio.dll": b"MZ not a Mach-O",
        sp + "_soundfile_data/libsndfile_arm64.dylib": arm,
        sp + "srt.py": b"",
    }
    links = {
        "Contents/Resources/runtime/bin/python3": "python3.12",
        "Contents/Resources/runtime/libs": common.LIBS_LINK_TARGET,
    }
    if signed:
        files["Contents/_CodeSignature/CodeResources"] = b"fake-signature\n"
    if not with_links:
        files["Contents/Resources/runtime/bin/python3"] = arm
        links = {}
    return files, links


def _mkdtemp(prefix):
    """Unique scratch dir via os.makedirs (tempfile.mkdtemp dirs can be read-only
    to restricted Windows tokens / some sandboxes)."""
    import uuid
    for _ in range(16):
        candidate = SCRATCH_BASE / (prefix + uuid.uuid4().hex[:12])
        try:
            os.makedirs(str(candidate))
            return candidate
        except FileExistsError:
            continue
    raise RuntimeError("cannot create a scratch directory under %s" % SCRATCH_BASE)


def _scratch_base():
    """First writable candidate for test scratch dirs (system temp, else target/)."""
    global SCRATCH_BASE
    for base in (Path(tempfile.gettempdir()), ROOT / "target", ROOT):
        probe = None
        try:
            base.mkdir(parents=True, exist_ok=True)
            SCRATCH_BASE = base
            probe = _mkdtemp("veyrasub-mac-probe-")
            with open(str(probe / "probe.txt"), "w", encoding="utf-8") as handle:
                handle.write("ok")
            return base
        except OSError:
            continue
        finally:
            if probe:
                shutil.rmtree(str(probe), ignore_errors=True)
    raise RuntimeError("no writable scratch directory for the macOS packaging tests")


SCRATCH_BASE = Path(tempfile.gettempdir())
SCRATCH_BASE = _scratch_base()


def symlinks_supported():
    tmp = str(_mkdtemp("veyrasub-symlink-probe-"))
    try:
        try:
            os.symlink("target", os.path.join(tmp, "link"))
        except (OSError, NotImplementedError):
            return False
        return True
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


LINKS_OK = symlinks_supported()


def write_tree(base_dir, files, links=None, *, root_name=None):
    base = Path(base_dir)
    if root_name:
        base = base / root_name
    base.mkdir(parents=True, exist_ok=True)
    for rel, data in files.items():
        target = base / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    for rel, link_target in (links or {}).items():
        target = base / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        os.symlink(link_target, str(target),
                   target_is_directory=rel.endswith("/runtime/libs"))
    return base


def _zip_member(zf, name, data, mode):
    info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
    info.create_system = 3
    info.external_attr = mode << 16
    info.compress_type = zipfile.ZIP_DEFLATED
    zf.writestr(info, data)


def write_zip(path, files, links=None, *, root_entry=True):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
        if root_entry:
            _zip_member(zf, "VeyraSub.app/", b"", stat.S_IFDIR | 0o755)
        for rel, data in files.items():
            _zip_member(zf, "VeyraSub.app/" + rel, data, stat.S_IFREG | (0o755 if rel.startswith("Contents/MacOS/") else 0o644))
        for rel, target in (links or {}).items():
            _zip_member(zf, "VeyraSub.app/" + rel, target.encode("utf-8"), stat.S_IFLNK | 0o777)


def rebuild_zip(destination, source, *, replace=None, remove=(), add=None):
    """Add/remove/replace members of *source* and write *destination*."""
    replace = replace or {}
    with zipfile.ZipFile(source) as old, zipfile.ZipFile(destination, "w", zipfile.ZIP_DEFLATED) as new:
        for info in old.infolist():
            if info.filename in remove or info.filename in replace:
                continue
            data = old.read(info.filename)
            clone = zipfile.ZipInfo(info.filename, date_time=info.date_time)
            clone.create_system = info.create_system
            clone.external_attr = info.external_attr
            clone.compress_type = zipfile.ZIP_DEFLATED
            new.writestr(clone, data)
        for name, value in replace.items():
            if isinstance(value, tuple):
                mode, data = value
            else:
                mode, data = stat.S_IFREG | 0o644, value
            _zip_member(new, name, data, mode)
        for name, (mode, data) in (add or {}).items():
            _zip_member(new, name, data, mode)


def bname(rel):
    return "VeyraSub.app/" + rel


class Tmp(unittest.TestCase):
    def setUp(self):
        self.tmp = _mkdtemp("veyrasub-mac-test-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)


# --------------------------------------------------------------------------- helpers
class InfoPlistTests(unittest.TestCase):
    def test_rendered_plist_matches_release_contract(self):
        import plistlib
        rendered = common.render_info_plist("0.6.1")
        self.assertNotIn("{{", rendered)
        info = plistlib.loads(rendered.encode("utf-8"))
        self.assertEqual(info["CFBundleIdentifier"], "com.veyrasub.app")
        self.assertEqual(info["CFBundleExecutable"], "veyrasub")
        self.assertEqual(info["CFBundleName"], "VeyraSub")
        self.assertEqual(info["CFBundleDisplayName"], "VeyraSub")
        self.assertEqual(info["CFBundlePackageType"], "APPL")
        self.assertEqual(info["CFBundleShortVersionString"], "0.6.1")
        self.assertEqual(info["CFBundleVersion"], "0.6.1")
        self.assertEqual(info["LSMinimumSystemVersion"], "14.4")
        self.assertEqual(info["LSApplicationCategoryType"], "public.app-category.utilities")
        self.assertEqual(info["NSPrincipalClass"], "NSApplication")
        self.assertIs(info["NSHighResolutionCapable"], True)
        self.assertEqual(info["CFBundleIconFile"], "AppIcon")
        self.assertIn("系统播放的音频", info["NSAudioCaptureUsageDescription"])
        self.assertTrue(info["NSMicrophoneUsageDescription"].strip())
        self.assertEqual(common.check_info_plist(rendered.encode("utf-8"), "0.6.1"), [])

    def test_plist_version_mismatch_and_bad_input(self):
        plist = common.info_plist_bytes("0.6.1")
        problems = common.check_info_plist(plist, "0.6.2")
        self.assertTrue(any("CFBundleShortVersionString" in p for p in problems))
        self.assertTrue(any("CFBundleVersion" in p for p in problems))
        with self.assertRaises(ValueError):
            common.render_info_plist("0.6.1; rm -rf /")
        with self.assertRaises(ValueError):
            common.render_info_plist("")
        template = _mkdtemp("veyrasub-template-test-") / "t.plist"
        try:
            template.write_text("<plist><string>{{VERSION}}/{{OTHER}}</string></plist>", encoding="utf-8")
            with self.assertRaises(RuntimeError):
                common.render_info_plist("0.6.1", template)
        finally:
            shutil.rmtree(template.parent, ignore_errors=True)

    def test_template_has_audio_capture_and_no_placeholder_leftovers(self):
        template = Path(common.TEMPLATE_PATH).read_text(encoding="utf-8")
        self.assertIn("NSAudioCaptureUsageDescription", template)
        self.assertIn("{{VERSION}}", template)
        self.assertNotIn("data/", template.lower())


class PinTests(unittest.TestCase):
    def test_dependency_set_matches_worker_contract(self):
        expected = {
            "numpy": "2.5.5", "scipy": "1.18.1", "numba": "0.68.1", "llvmlite": "0.50.0",
            "typing-extensions": "4.16.0", "sounddevice": "0.5.6", "soundfile": "0.14.0",
            "psutil": "7.2.2", "srt": "3.5.3", "webvtt-py": "0.8.0", "cffi": "2.1.1",
            "pycparser": "3.12",
        }
        self.assertEqual(common.dependency_versions(), expected)
        self.assertNotIn("pyaudiowpatch", common.dependency_versions())
        self.assertEqual(len(common.DEPENDENCIES), 12)

    def test_wheel_pins_are_complete_and_arm64_capable(self):
        pinned = set(common.dependency_versions()) - {"srt"}
        self.assertEqual(set(common.WHEEL_PINS), pinned)
        for name, (version, filename, size, digest) in common.WHEEL_PINS.items():
            self.assertEqual(version, dict(common.DEPENDENCIES)[name], name)
            self.assertTrue(filename.endswith(".whl"), filename)
            self.assertTrue(any(tag in filename for tag in ("cp312", "py3-none", "cp36-abi3")), filename)
            self.assertTrue(any(tag in filename for tag in ("arm64", "universal2", "py3-none-any")), filename)
            self.assertGreater(size, 0)
            self.assertEqual(len(digest), 64)
        name, version, filename, size, digest = common.SRT_SDIST
        self.assertEqual((name, version, filename), ("srt", "3.5.3", "srt-3.5.3.tar.gz"))
        self.assertEqual(len(digest), 64)
        self.assertEqual(common.PYTHON_VERSION, "3.12.16")
        self.assertIn("20261215", common.PYTHON_URL)
        self.assertIn("aarch64-apple-darwin-install_only.tar.gz", common.PYTHON_URL)
        self.assertIn("%2B", common.PYTHON_URL)
        self.assertEqual(len(common.PYTHON_SHA256), 64)

    def test_import_names_cover_every_dependency(self):
        self.assertEqual(set(common.IMPORT_NAMES), set(dependency[0] for dependency in common.DEPENDENCIES))


class PruneWindowsLauncherTests(Tmp):
    """setup_runtime_macos.prune_windows_launchers keeps pip usable on macOS without Windows exes."""

    def test_prunes_only_windows_only_files(self):
        import setup_runtime_macos
        site = self.tmp / "runtime" / "lib" / "python3.12" / "site-packages"
        keep = {
            "pip/__init__.py": b"# pip\n",
            "pip/_vendor/distlib/__init__.py": b"# distlib\n",
            "numpy/__init__.py": b"# numpy\n",
            "numpy/_core/_multiarray_umath.cpython-312-darwin.so": b"\xcf\xfa\xed\xfe",
            "numba/_dispatcher.cpython-312-darwin.so": b"\xcf\xfa\xed\xfe",
            "_sounddevice_data/portaudio-binaries/libportaudio64bit.dll": b"MZ",
            "sounddevice.py": b"# sd\n",
        }
        prune = {
            "pip/_vendor/distlib/t32.exe": b"MZ",
            "pip/_vendor/distlib/t64.exe": b"MZ",
            "pip/_vendor/distlib/t64-arm.exe": b"MZ",
            "pip/_vendor/distlib/w32.exe": b"MZ",
            "pip/_vendor/distlib/w64.exe": b"MZ",
            "pip/_vendor/distlib/w64-arm.exe": b"MZ",
            "somepkg/fast.pyd": b"MZ",
            "somepkg/setup.bat": b"@echo off",
            "somepkg/uninstall.ps1": b"",
        }
        for rel, data in list(keep.items()) + list(prune.items()):
            p = site / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(data)
        removed = setup_runtime_macos.prune_windows_launchers(site)
        self.assertEqual(removed, sorted(prune))
        for rel in prune:
            self.assertFalse((site / rel).exists(), rel)
        for rel in keep:
            self.assertTrue((site / rel).is_file(), rel)
        # what is left is accepted by the release audit's per-path rule
        for rel in keep:
            problems = audit.path_problems(bname("Contents/Resources/runtime/lib/python3.12/site-packages/" + rel))
            self.assertEqual(problems, [], rel)


class MachoTests(unittest.TestCase):
    def test_thin_and_fat_headers(self):
        self.assertEqual(common.macho_architectures(macho()), {"arm64"})
        self.assertEqual(common.macho_architectures(macho(X86_64)), {"x86_64"})
        fat = b"\xca\xfe\xba\xbe" + struct.pack(">I", 2)
        fat += struct.pack(">I", X86_64) + b"\x00" * 16
        fat += struct.pack(">I", ARM64) + b"\x00" * 16
        self.assertEqual(common.macho_architectures(fat), {"arm64", "x86_64"})
        self.assertIsNone(common.macho_architectures(b"MZ\x90\x00" + b"\x00" * 16))
        self.assertIsNone(common.macho_architectures(b"\xcf\xfa\xed\xfe"))
        self.assertEqual(common.macho_architectures(macho(0x0200000C)), {"arm64_32"})


class PathRuleTests(unittest.TestCase):
    def test_worker_code_and_pythonbsd_layout_allowed(self):
        for rel in (
            "Contents/Resources/runtime/app/gamesub/__init__.py",
            "Contents/Resources/runtime/app/gamesub/police_discovery_process.py",
            "Contents/Resources/runtime/app/gamesub/vendor/name.json",
            "Contents/Resources/runtime/lib/python3.12/site-packages/numpy/__init__.py",
            "Contents/Resources/runtime/lib/python3.12/site-packages/_sounddevice_data/portaudio-binaries/libportaudio.dll",
            "Contents/Resources/runtime/lib/python3.12/site-packages/_sounddevice_data/portaudio-binaries/libportaudio.dylib",
            "Contents/Resources/runtime/bin/python3.12",
            "Contents/Resources/runtime/libs",
            "Contents/Resources/runtime/include/python3.12/Python.h",
            "Contents/Resources/runtime/share/man/man1/python3.12.1",
            "Contents/Resources/runtime/runtime-ready.json",
            "Contents/Resources/docs/USER_GUIDE.md",
            "Contents/Resources/docs/" + QUICKSTART,
            "Contents/Resources/assets/fonts/NotoSansSC-VF.ttf",
        ):
            self.assertEqual(audit.path_problems(rel), [], rel)

    def test_recognition_resources_blocked(self):
        for rel, needle in (
            ("Contents/Resources/data", "recognition resource root"),
            ("Contents/Resources/data/GameSub/foo.json", "recognition resource root"),
            ("Contents/Resources/data/whatever.bin", "recognition resource root"),
            ("Contents/Resources/GameSubResources/manifest.json", "GameSub-named entry"),
            ("Contents/Resources/runtime/.distribution/resources.json", ".distribution"),
            ("Contents/Resources/runtime/veyrasub-resources.json", "generated resource manifest"),
            ("Contents/Resources/runtime/app/gamesub/data/x.json", "recognition data next to the gamesub name"),
            ("Contents/Resources/runtime/app/gamesub/data", "recognition data next to the gamesub name"),
            ("Contents/Resources/runtime/app/gamesub/GameSubResources/x", "GameSub-named entry"),
            ("Contents/Resources/GameSub/x", "GameSub-named entry"),
        ):
            problems = audit.path_problems(rel)
            self.assertTrue(any(needle in p for p in problems), (rel, problems))

    def test_windows_runtime_leftovers_blocked(self):
        for rel, needle in (
            ("Contents/Resources/runtime/python.exe", "Windows runtime artifact"),
            ("Contents/Resources/runtime/DLLs/python312.dll", "unexpected entry in bundled runtime"),
            ("Contents/Resources/runtime/Lib/site-packages/x.py", "unexpected entry in bundled runtime"),
            ("Contents/Resources/runtime/tcl/tcl8.6/init.tcl", "unexpected entry in bundled runtime"),
            ("Contents/Resources/runtime/manifests/a.json", "unexpected entry in bundled runtime"),
            ("Contents/Resources/runtime/libs/numpy/__init__.py", "runtime/libs must be the compatibility symlink"),
            ("Contents/Resources/runtime/app/other/x.py", "unexpected entry under runtime/app"),
            ("Contents/Resources/runtime/runtime-ready.json/x", "runtime-ready.json must be a file"),
            ("Contents/Resources/runtime/lib/python3.12/site-packages/foo.pyd", "Windows runtime artifact"),
            ("Contents/Resources/runtime/scripts/foo.bat", "unexpected entry in bundled runtime"),
            ("Contents/Resources/runtime/pyvenv.cfg", "unexpected entry in bundled runtime"),
        ):
            problems = audit.path_problems(rel)
            self.assertTrue(any(needle in p for p in problems), (rel, problems))

    def test_junk_and_stray_resource_dirs_blocked(self):
        for rel in (
            "Contents/Resources/runtime/app/gamesub/__pycache__/x.pyc",
            "Contents/Resources/runtime/lib/python3.12/site-packages/numpy/__init__.pyc",
            "Contents/Resources/runtime/app/gamesub/foo.log",
            "Contents/Resources/assets/.DS_Store",
            "Contents/Resources/work.tmp",
            "Contents/Resources/runtime/.DS_Store",
        ):
            self.assertTrue(any("generated/junk" in p for p in audit.path_problems(rel)), rel)
        for rel, needle in (
            ("Contents/Resources/manifests/a.json", "unexpected resource/manifest directory"),
            ("Contents/Resources/resources/a.json", "unexpected resource/manifest directory"),
        ):
            self.assertTrue(any(needle in p for p in audit.path_problems(rel)), rel)


# --------------------------------------------------------------------------- zip rules
class ZipAuditTests(Tmp):
    def zip_path(self, name="VeyraSub-0.6.1-macos-arm64.zip"):
        return self.tmp / name

    def build(self, *, with_links=True, signed=True, version="0.6.1",
              name="VeyraSub-0.6.1-macos-arm64.zip"):
        files, links = fixture(with_links=with_links, signed=signed, version=version)
        path = self.zip_path(name)
        write_zip(path, files, links)
        return path, files, links

    def mutated(self, *, replace=None, remove=(), add=None, name="mutated.zip"):
        path, _files, _links = self.build()
        out = self.zip_path(name)
        rebuild_zip(out, path, replace=replace, remove=remove, add=add)
        return audit.audit_zip(out, "0.6.1")

    def test_good_fixture_passes_and_summarises(self):
        path, _files, _links = self.build()
        self.assertEqual(audit.audit_zip(path, "0.6.1"), [])
        summary = audit.describe_zip(path)
        self.assertEqual(summary["platform"], "macos-arm64")
        self.assertEqual(summary["python_version"], "3.12.16")
        self.assertEqual(summary["dependencies"], common.dependency_versions())
        self.assertGreater(summary["files"], 20)
        # also passes without any signature when requested
        unsigned_path = self.tmp / "VeyraSub-0.6.1-macos-arm64.zip"
        files, links = fixture(signed=False)
        write_zip(unsigned_path, files, links)
        self.assertEqual(audit.audit_zip(unsigned_path, "0.6.1", require_signature=False), [])
        self.assertTrue(any("Contents/_CodeSignature/CodeResources" in p
                            for p in audit.audit_zip(unsigned_path, "0.6.1")))

    def test_symlink_entries_in_zip(self):
        path, files, links = self.build()
        with zipfile.ZipFile(path) as archive:
            for rel, target in links.items():
                info = archive.getinfo(bname(rel))
                self.assertEqual(audit._zip_kind(info), "symlink", rel)
                self.assertEqual(archive.read(info).decode(), target)
        self.assertEqual(audit.audit_zip(path, "0.6.1"), [])

    def test_recognition_data_entries_rejected(self):
        cases = (
            ("Contents/Resources/data/GameSub/foo.json", b"{}", "recognition resource root"),
            ("Contents/Resources/data/manifest.json", b"{}", "recognition resource root"),
            ("Contents/Resources/GameSub/foo.dat", b"x", "GameSub-named entry"),
            ("Contents/Resources/runtime/.distribution/resources.json", b"{}", ".distribution"),
            ("Contents/Resources/runtime/veyrasub-resources.json", b"{}", "generated resource manifest"),
            ("Contents/Resources/runtime/app/gamesub/data/foo.bin", b"x", "recognition data next to the gamesub name"),
        )
        for rel, data, needle in cases:
            problems = self.mutated(add={bname(rel): (stat.S_IFREG | 0o644, data)})
            self.assertTrue(any(needle in p for p in problems), (rel, problems))

    def test_windows_leftovers_and_junk_rejected(self):
        cases = (
            ("Contents/Resources/runtime/python.exe", b"MZ", stat.S_IFREG | 0o755, "Windows runtime artifact"),
            ("Contents/Resources/runtime/DLLs/python312.dll", b"MZ", stat.S_IFREG | 0o644, "unexpected entry in bundled runtime"),
            ("Contents/Resources/runtime/libs/numpy/__init__.py", b"", stat.S_IFREG | 0o644, "runtime/libs must be the compatibility symlink"),
            ("Contents/Resources/runtime/app/other/x.py", b"", stat.S_IFREG | 0o644, "unexpected entry under runtime/app"),
            ("Contents/Resources/runtime/app/gamesub/__pycache__/x.pyc", b"", stat.S_IFREG | 0o644, "generated/junk"),
            ("Contents/Resources/assets/.DS_Store", b"", stat.S_IFREG | 0o644, "generated/junk"),
            ("Contents/Resources/runtime/x.log", b"", stat.S_IFREG | 0o644, "generated/junk"),
        )
        for rel, data, mode, needle in cases:
            problems = self.mutated(add={bname(rel): (mode, data)})
            self.assertTrue(any(needle in p for p in problems), (rel, problems))

    def test_plist_and_signature_rules(self):
        problems = self.mutated(replace={bname("Contents/Info.plist"): common.info_plist_bytes("0.6.2")})
        self.assertTrue(any("CFBundleShortVersionString" in p for p in problems), problems)
        problems = self.mutated(remove={bname("Contents/Info.plist")})
        self.assertTrue(any("missing required file: Contents/Info.plist" in p for p in problems), problems)
        problems = self.mutated(remove={bname("Contents/_CodeSignature/CodeResources")})
        self.assertTrue(any("_CodeSignature/CodeResources" in p for p in problems), problems)
        # other required files
        for rel in ("Contents/Resources/" + QUICKSTART, "Contents/Resources/assets/fonts/NotoSansSC-VF.ttf",
                    "Contents/Resources/runtime/app/gamesub/veyra_worker.py", PTH_REL,
                    "Contents/Resources/runtime/bin/python3.12"):
            problems = self.mutated(remove={bname(rel)})
            self.assertTrue(any(("missing required file: " + rel) in p for p in problems), (rel, problems))

    def test_dsp_and_worker_are_audited(self):
        for rel in (common.DSP_PATH, "Contents/Resources/runtime/app/gamesub/rust_dsp.py"):
            problems = self.mutated(remove={bname(rel)})
            self.assertTrue(any("missing required file: " + rel in p for p in problems), problems)
        problems = self.mutated(replace={bname(common.DSP_PATH): macho(X86_64)})
        self.assertTrue(any("no arm64 slice" in p and common.DSP_PATH in p for p in problems), problems)

    def test_macho_architecture_rules(self):
        problems = self.mutated(replace={bname("Contents/MacOS/veyrasub-core"): macho(X86_64)})
        self.assertTrue(any("no arm64 slice" in p and "veyrasub-core" in p for p in problems), problems)
        problems = self.mutated(replace={bname("Contents/MacOS/veyrasub"): b"not a mach-o binary at all"})
        self.assertTrue(any("not a Mach-O binary" in p for p in problems), problems)
        problems = self.mutated(replace={bname("Contents/Resources/runtime/bin/python3.12"): b"#!/bin/sh\n"})
        self.assertTrue(any("not a Mach-O binary" in p for p in problems), problems)
        for rel in (
            "Contents/Resources/runtime/lib/python3.12/site-packages/numpy/_core/_multiarray_umath.so",
            "Contents/Resources/runtime/lib/python3.12/site-packages/_sounddevice_data/portaudio-binaries/libportaudio.dylib",
            "Contents/Resources/runtime/lib/python3.12/site-packages/_soundfile_data/libsndfile_arm64.dylib",
        ):
            problems = self.mutated(replace={bname(rel): macho(X86_64)})
            self.assertTrue(any("no arm64 slice" in p and rel in p for p in problems), (rel, problems))
        # a fat file with an arm64 slice is fine
        fat = b"\xca\xfe\xba\xbe" + struct.pack(">I", 2)
        fat += struct.pack(">I", X86_64) + b"\x00" * 16 + struct.pack(">I", ARM64) + b"\x00" * 16
        self.assertEqual(self.mutated(replace={bname("Contents/MacOS/veyrasub-core"): fat}), [])
        # a non-macho file with a Mach-O extension is rejected
        problems = self.mutated(add={bname("Contents/Resources/runtime/lib/python3.12/site-packages/fake.so"): (stat.S_IFREG | 0o644, b"hello")})
        self.assertTrue(any("not a Mach-O binary" in p and "fake.so" in p for p in problems), problems)

    def test_symlink_target_rules(self):
        problems = self.mutated(replace={bname("Contents/Resources/runtime/bin/python3"): (stat.S_IFLNK | 0o777, b"python3.13")})
        self.assertTrue(any("runtime/bin/python3 is a symlink to" in p for p in problems), problems)
        problems = self.mutated(remove={bname("Contents/Resources/runtime/libs")})
        self.assertEqual(problems, [])  # libs is an optional compatibility link
        problems = self.mutated(remove={bname("Contents/Resources/runtime/libs")},
                                add={bname("Contents/Resources/runtime/libs"): (stat.S_IFLNK | 0o777, b"lib/python3.11/site-packages")})
        self.assertTrue(any("runtime/libs points to" in p for p in problems), problems)
        problems = self.mutated(remove={bname("Contents/Resources/runtime/libs")},
                                add={bname("Contents/Resources/runtime/libs"): (stat.S_IFREG | 0o644, b"not a link")})
        self.assertTrue(any("runtime/libs must be a symlink" in p for p in problems), problems)

    def test_top_level_and_unsafe_entries(self):
        problems = self.mutated(add={"Other/plain.txt": (stat.S_IFREG | 0o644, b"x")})
        self.assertTrue(any("archive top level must be VeyraSub.app only" in p for p in problems), problems)
        problems = self.mutated(add={bname("../escape.txt"): (stat.S_IFREG | 0o644, b"x")})
        self.assertTrue(any("unsafe archive path" in p for p in problems), problems)
        problems = self.mutated(add={bname("Contents/Resources/runtime/../x"): (stat.S_IFREG | 0o644, b"x")})
        self.assertTrue(any("unsafe archive path" in p for p in problems), problems)

    def test_marker_rules(self):
        cases = (
            marker_bytes(platform="windows-x64"),
            marker_bytes(wheels={k: v for k, v in common.dependency_versions().items() if k != "numba"}),
            marker_bytes(python_version="3.13.0"),
            marker_bytes().replace(common.PYTHON_SHA256.encode(), b"0" * 64),
            b"not json",
        )
        for data in cases:
            problems = self.mutated(replace={bname("Contents/Resources/runtime/runtime-ready.json"): data})
            self.assertTrue(any("runtime-ready.json" in p for p in problems), problems)

    def test_missing_archive_and_corrupt_archive(self):
        self.assertEqual(audit.audit_zip(self.tmp / "nope.zip", "0.6.1"), ["archive not found: %s" % (self.tmp / "nope.zip")])
        bad = self.tmp / "bad.zip"
        bad.write_bytes(b"not a zip")
        problems = audit.audit_zip(bad, "0.6.1")
        self.assertEqual(len(problems), 1)
        self.assertIn("not a readable zip archive", problems[0])
        # corrupt the CRC of a stored/deflated member
        path, _files, _links = self.build(name="VeyraSub-0.6.1-macos-arm64.zip")
        raw = bytearray(path.read_bytes())
        with zipfile.ZipFile(path) as archive:
            info = archive.getinfo(bname("Contents/Resources/assets/fonts/NotoSansSC-VF.ttf"))
            offset = info.header_offset
            name_len = struct.unpack("<H", raw[offset + 26:offset + 28])[0]
            extra_len = struct.unpack("<H", raw[offset + 28:offset + 30])[0]
            data_start = offset + 30 + name_len + extra_len
            raw[data_start] ^= 0xFF
        path.write_bytes(bytes(raw))
        problems = audit.audit_zip(path, "0.6.1")
        self.assertTrue(any("corrupt archive member" in p or "archive CRC test failed" in p for p in problems),
                        problems)


# --------------------------------------------------------------------------- checksums + verify CLI
class ChecksumAndVerifyTests(Tmp):
    def make_dist(self, *, with_links=LINKS_OK):
        files, links = fixture(with_links=with_links)
        dist = self.tmp / "dist"
        app = write_tree(dist, files, links, root_name="VeyraSub.app")
        archive = dist / "VeyraSub-0.6.1-macos-arm64.zip"
        write_zip(archive, files, links)
        return dist, app, archive

    def run_verify(self, argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = verify_macos_release.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_checksum_lines_and_verify_zip_ok(self):
        dist, app, archive = self.make_dist()
        sums = dist / common.SUMS_NAME
        sums.write_text(package_macos.checksum_lines(archive, app), encoding="utf-8")
        rows = verify_macos_release.read_sums(sums)
        self.assertEqual(len(rows), 1 + len(package_macos.CHECKSUM_MEMBERS))
        self.assertEqual(rows[0], (common.sha256_file(archive), archive.name))
        code, out, err = self.run_verify(["--zip", str(archive), "--version", "0.6.1", "--sums", str(sums)])
        self.assertEqual(code, 0, err)
        self.assertIn("OK: archive", out)
        self.assertIn("platform: macos-arm64 | CPython 3.12.16 | 12 dependencies", out)
        self.assertIn(common.sha256_file(archive), out)
        self.assertEqual(err, "")

    def test_verify_zip_without_sums_warns_but_passes(self):
        _dist, _app, archive = self.make_dist()
        code, out, err = self.run_verify(["--zip", str(archive)])
        self.assertEqual(code, 0, err)
        self.assertIn("no --sums file given", out)

    def test_verify_zip_detects_tampered_sums(self):
        dist, app, archive = self.make_dist()
        sums = dist / common.SUMS_NAME
        lines = package_macos.checksum_lines(archive, app).splitlines()
        archive_line = lines[0]
        digest, name = archive_line.split("  ", 1)
        # wrong archive digest
        sums.write_text(("0" * 64) + "  " + name + "\n" + "\n".join(lines[1:]) + "\n", encoding="utf-8")
        code, _out, err = self.run_verify(["--zip", str(archive), "--sums", str(sums)])
        self.assertEqual(code, 1)
        self.assertIn("checksum mismatch for " + archive.name, err)
        # wrong member digest
        bad_member = lines[1].split("  ", 1)[1]
        lines_bad = list(lines)
        lines_bad[1] = ("f" * 64) + "  " + bad_member
        sums.write_text("\n".join(lines_bad) + "\n", encoding="utf-8")
        code, _out, err = self.run_verify(["--zip", str(archive), "--sums", str(sums)])
        self.assertEqual(code, 1)
        self.assertIn("checksum mismatch for " + bad_member, err)
        # member that is not in the archive
        sums.write_text("\n".join(lines) + "\n" + ("a" * 64) + "  VeyraSub.app/Contents/Resources/ghost\n", encoding="utf-8")
        code, _out, err = self.run_verify(["--zip", str(archive), "--sums", str(sums)])
        self.assertEqual(code, 1)
        self.assertIn("not in the archive", err)
        # unexpected entry name
        sums.write_text("\n".join(lines) + "\n" + ("a" * 64) + "  ../evil\n", encoding="utf-8")
        code, _out, err = self.run_verify(["--zip", str(archive), "--sums", str(sums)])
        self.assertEqual(code, 1)
        self.assertIn("unexpected entry in checksum file", err)
        # archive renamed: sums no longer lists it
        renamed = dist / "renamed.zip"
        shutil.copyfile(archive, renamed)
        sums.write_text("\n".join(lines) + "\n", encoding="utf-8")
        code, _out, err = self.run_verify(["--zip", str(renamed), "--sums", str(sums)])
        self.assertEqual(code, 1)
        self.assertIn("does not list the archive", err)
        # missing sums file
        code, _out, err = self.run_verify(["--zip", str(archive), "--sums", str(dist / "nope.txt")])
        self.assertEqual(code, 1)
        self.assertIn("cannot read checksum file", err)
        # malformed line
        sums.write_text("garbage line\n", encoding="utf-8")
        code, _out, err = self.run_verify(["--zip", str(archive), "--sums", str(sums)])
        self.assertEqual(code, 1)
        self.assertIn("unrecognised checksum line", err)

    def test_verify_zip_rejects_bad_release(self):
        dist, _app, archive = self.make_dist()
        code, _out, err = self.run_verify(["--zip", str(archive), "--version", "0.6.2"])
        self.assertEqual(code, 1)
        self.assertIn("CFBundleShortVersionString", err)
        bad = dist / "bad.zip"
        rebuild_zip(bad, archive, add={bname("Contents/Resources/data/GameSub/x.json"): (stat.S_IFREG | 0o644, b"{}")})
        code, _out, err = self.run_verify(["--zip", str(bad), "--version", "0.6.1"])
        self.assertEqual(code, 1)
        self.assertIn("recognition resource root must not be packaged", err)
        code, _out, err = self.run_verify(["--zip", str(dist / "missing.zip")])
        self.assertEqual(code, 1)
        self.assertIn("archive not found", err)

    def test_verify_app_mode(self):
        dist, app, _archive = self.make_dist()
        code, out, err = self.run_verify(["--app", str(app), "--version", "0.6.1"])
        if sys.platform != "darwin":
            self.assertEqual(code, 0, err)
            self.assertIn("OK: app bundle", out)
            self.assertIn("codesign verification is skipped", out)
        # unsigned bundle is rejected unless --allow-unsigned is given
        (app / "Contents/_CodeSignature/CodeResources").unlink()
        code, _out, err = self.run_verify(["--app", str(app), "--version", "0.6.1"])
        self.assertEqual(code, 1)
        self.assertIn("_CodeSignature/CodeResources", err)
        code, out, err = self.run_verify(["--app", str(app), "--version", "0.6.1", "--allow-unsigned"])
        if sys.platform != "darwin":
            self.assertEqual(code, 0, err)
        code, _out, err = self.run_verify(["--app", str(self.tmp / "Nope.app")])
        self.assertEqual(code, 1)
        self.assertIn("app bundle not found", err)


# --------------------------------------------------------------------------- package_macos
class PackageTests(Tmp):
    def test_check_only_and_platform_gate(self):
        files, links = fixture(with_links=LINKS_OK)
        dist = self.tmp / "dist"
        app = write_tree(dist, files, links, root_name="VeyraSub.app")
        archive = dist / "VeyraSub-0.6.1-macos-arm64.zip"
        logs = []
        self.assertIsNone(package_macos.package(app, "0.6.1", dist, check_only=True, log=logs.append))
        self.assertFalse(archive.exists())
        self.assertFalse((dist / common.SUMS_NAME).exists())
        self.assertTrue(any("passed the macOS release audit" in line for line in logs), logs)
        if sys.platform != "darwin":
            with self.assertRaises(package_macos.PackagingError) as ctx:
                package_macos.package(app, "0.6.1", dist, log=lambda *_: None)
            self.assertIn("needs macOS", str(ctx.exception))
            self.assertFalse(archive.exists())

    def test_unsigned_bundle_rejected_unless_allowed(self):
        files, links = fixture(with_links=LINKS_OK, signed=False)
        dist = self.tmp / "dist"
        app = write_tree(dist, files, links, root_name="VeyraSub.app")
        with self.assertRaises(package_macos.PackagingError) as ctx:
            package_macos.package(app, "0.6.1", dist, check_only=True, log=lambda *_: None)
        self.assertIn("_CodeSignature/CodeResources", str(ctx.exception))
        self.assertIsNone(package_macos.package(app, "0.6.1", dist, check_only=True, allow_unsigned=True,
                                               log=lambda *_: None))

    def test_wrong_version_fails_before_any_output(self):
        files, links = fixture(with_links=LINKS_OK)
        dist = self.tmp / "dist"
        app = write_tree(dist, files, links, root_name="VeyraSub.app")
        with self.assertRaises(package_macos.PackagingError) as ctx:
            package_macos.package(app, "0.6.2", dist, check_only=True, log=lambda *_: None)
        self.assertIn("CFBundleShortVersionString", str(ctx.exception))
        self.assertFalse((dist / "VeyraSub-0.6.2-macos-arm64.zip").exists())
        with self.assertRaises(RuntimeError) as ctx:
            package_macos.package(app, "0.6.1/../../evil", dist, check_only=True, log=lambda *_: None)
        self.assertIn("invalid version", str(ctx.exception))

    def test_resource_leak_blocks_packaging(self):
        files, links = fixture(with_links=LINKS_OK)
        files["Contents/Resources/data/GameSub/rules.json"] = b"{}"
        dist = self.tmp / "dist"
        app = write_tree(dist, files, links, root_name="VeyraSub.app")
        with self.assertRaises(package_macos.PackagingError) as ctx:
            package_macos.package(app, "0.6.1", dist, check_only=True, log=lambda *_: None)
        message = str(ctx.exception)
        self.assertIn("failed the release audit", message)
        self.assertIn("recognition resource root must not be packaged", message)

    def test_checksum_lines(self):
        files, links = fixture(with_links=LINKS_OK)
        dist, archive = self.tmp / "dist", self.tmp / "dist" / "VeyraSub-0.6.1-macos-arm64.zip"
        app = write_tree(dist, files, links, root_name="VeyraSub.app")
        write_zip(archive, files, links)
        lines = package_macos.checksum_lines(archive, app).splitlines()
        self.assertEqual(len(lines), 4)
        self.assertEqual(lines[0], "%s  %s" % (common.sha256_file(archive), archive.name))
        parsed = dict((name, digest) for digest, name in verify_macos_release.read_sums_from_text("\n".join(lines)))
        self.assertEqual(parsed["VeyraSub.app/Contents/MacOS/veyrasub"], common.sha256_file(app / "Contents/MacOS/veyrasub"))
        self.assertEqual(parsed["VeyraSub.app/Contents/Resources/runtime/runtime-ready.json"], common.sha256_file(app / "Contents/Resources/runtime/runtime-ready.json"))
        for digest, name in verify_macos_release.read_sums_from_text("\n".join(lines)):
            self.assertTrue(name == archive.name or name.startswith("VeyraSub.app/"))
            self.assertRegex(digest, r"^[0-9a-f]{64}$")
        (app / "Contents/MacOS/veyrasub-core").unlink()
        with self.assertRaises(package_macos.PackagingError):
            package_macos.checksum_lines(archive, app)


# --------------------------------------------------------------------------- assemble_app
class AssembleTests(Tmp):
    def runtime_fixture(self, *, with_links, platform="macos-arm64"):
        files, links = fixture(with_links=with_links)
        prefix = "Contents/Resources/runtime/"
        runtime_files = {rel[len(prefix):]: data for rel, data in files.items() if rel.startswith(prefix)}
        runtime_links = {rel[len(prefix):]: target for rel, target in links.items() if rel.startswith(prefix)}
        if platform != "macos-arm64":
            runtime_files["runtime-ready.json"] = marker_bytes(platform=platform)
            runtime_files["python.exe"] = b"MZ fake"
        return runtime_files, runtime_links

    def assemble(self, dist, release, runtime_dir, version="0.6.1"):
        import assemble as assemble_module
        logs = []
        app = assemble_module.assemble_app(version, release, runtime_dir, dist, icon=False, log=logs.append)
        return app, logs

    def test_assemble_allowlist_and_replace_safety(self):
        import assemble as assemble_module
        release = self.tmp / "release"
        release.mkdir()
        (release / "veyrasub").write_bytes(macho())
        (release / "veyrasub-core").write_bytes(macho())
        (release / common.DSP_LIBRARY).write_bytes(macho())
        runtime_files, runtime_links = self.runtime_fixture(with_links=LINKS_OK)
        # junk inside the runtime source must never reach the bundle
        runtime_files["app/gamesub/__pycache__/stale.pyc"] = b"junk"
        runtime_files["app/gamesub/.DS_Store"] = b"junk"
        runtime = write_tree(self.tmp, runtime_files, runtime_links, root_name="runtime-macos")
        dist = self.tmp / "dist"
        app, logs = self.assemble(dist, release, runtime)

        resources = app / "Contents/Resources"
        self.assertEqual((app / common.DSP_PATH).read_bytes(), macho())
        import codesign
        self.assertIn(app / common.DSP_PATH, codesign.collect_macho_files(app))
        self.assertTrue((app / "Contents/MacOS/veyrasub").is_file())
        self.assertEqual((app / "Contents/MacOS/veyrasub").read_bytes(), macho())
        if os.name == "posix":
            self.assertEqual(stat.S_IMODE((app / "Contents/MacOS/veyrasub").stat().st_mode), 0o755)
        self.assertEqual((resources / "assets/fonts/NotoSansSC-VF.ttf").read_bytes(),
                         (common.ROOT / "assets/fonts/NotoSansSC-VF.ttf").read_bytes())
        self.assertTrue((resources / "assets/icons/app-512.png").is_file())
        self.assertTrue((resources / "README.md").is_file())
        self.assertTrue((resources / "LICENSE").is_file())
        self.assertTrue((resources / "licenses/THIRD_PARTY_NOTICES.md").is_file())
        self.assertTrue((resources / "docs/USER_GUIDE.md").is_file())
        self.assertTrue((resources / QUICKSTART).is_file())
        # internal developer docs stay out of the user bundle (when present in the repo)
        for excluded in assemble_module.EXCLUDED_DOCS:
            if (common.ROOT / "docs" / excluded).exists():
                self.assertFalse((resources / "docs" / excluded).exists(), excluded)
        # recognition resources are never copied, although the workspace may have them
        self.assertFalse((resources / "data").exists())
        self.assertEqual(list(resources.glob("data*")), [])
        self.assertFalse(any("gamesub" in p.name.lower() and p != resources / "runtime"
                             for p in resources.iterdir()))
        self.assertTrue((resources / "runtime/runtime-ready.json").is_file())
        self.assertTrue((resources / "runtime/app/gamesub/continuity.py").is_file())
        self.assertTrue((resources / "runtime/app/gamesub/veyra_worker.py").is_file())
        self.assertTrue((resources / ("runtime/lib/python3.12/site-packages/" + common.PTH_NAME)).is_file())
        # junk is filtered on copy
        self.assertEqual(list(app.rglob("__pycache__")), [])
        self.assertEqual(list(app.rglob("*.pyc")), [])
        self.assertEqual(list(app.rglob(".DS_Store")), [])
        self.assertEqual(list(app.rglob("*.log")), [])
        if LINKS_OK:
            self.assertTrue((resources / "runtime/libs").is_symlink())
            self.assertEqual(os.readlink(str(resources / "runtime/libs")), common.LIBS_LINK_TARGET)
            self.assertEqual(os.readlink(str(resources / "runtime/bin/python3")), "python3.12")
        # Info.plist identity/version
        self.assertEqual(common.check_info_plist((app / "Contents/Info.plist").read_bytes(), "0.6.1"), [])
        # without a signature only the signature is missing
        problems = audit.audit_app_tree(app, "0.6.1", require_signature=True)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("_CodeSignature/CodeResources", problems[0])
        self.assertEqual(audit.audit_app_tree(app, "0.6.1", require_signature=False), [])
        (app / "Contents/_CodeSignature").mkdir()
        (app / "Contents/_CodeSignature/CodeResources").write_bytes(b"fake")
        self.assertEqual(audit.audit_app_tree(app, "0.6.1"), [])

        # replacing our own previous bundle is fine and leaves no staging/backup dirs behind
        (app / "Contents/Resources/README.md").write_text("old", encoding="utf-8")
        app2, _logs = self.assemble(dist, release, runtime)
        self.assertTrue((app2 / "Contents/Resources/README.md").read_bytes() != b"old")
        leftovers = [p.name for p in dist.iterdir() if p.name.startswith(".VeyraSub")]
        self.assertEqual(leftovers, [], leftovers)

        # a foreign non-empty dist/VeyraSub.app is never overwritten
        foreign_dist = self.tmp / "foreign-dist"
        foreign = foreign_dist / "VeyraSub.app"
        foreign.mkdir(parents=True)
        (foreign / "keep.txt").write_text("user data", encoding="utf-8")
        with self.assertRaises(RuntimeError) as ctx:
            self.assemble(foreign_dist, release, runtime)
        self.assertIn("refusing to replace", str(ctx.exception))
        self.assertEqual((foreign / "keep.txt").read_text(encoding="utf-8"), "user data")
        self.assertEqual([p.name for p in foreign_dist.iterdir()], ["VeyraSub.app"])

    def test_assemble_rejects_windows_runtime_and_missing_inputs(self):
        import assemble as assemble_module
        release = self.tmp / "release"
        release.mkdir()
        (release / "veyrasub").write_bytes(macho())
        (release / "veyrasub-core").write_bytes(macho())
        (release / common.DSP_LIBRARY).write_bytes(macho())
        runtime_files, runtime_links = self.runtime_fixture(with_links=False, platform="win32-x64")
        runtime = write_tree(self.tmp, runtime_files, {}, root_name="win-runtime")
        problems = assemble_module.runtime_problems(runtime)
        self.assertTrue(any("win32-x64" in p and "macos-arm64" in p for p in problems), problems)
        dist = self.tmp / "dist"
        with self.assertRaises(RuntimeError) as ctx:
            self.assemble(dist, release, runtime)
        self.assertIn("unusable runtime directory", str(ctx.exception))
        self.assertFalse((dist / "VeyraSub.app").exists())
        # missing binaries / partial release dir
        good_files, good_links = self.runtime_fixture(with_links=False)
        good_runtime = write_tree(self.tmp, good_files, {}, root_name="good-runtime")
        (release / "veyrasub-core").unlink()
        with self.assertRaises(RuntimeError) as ctx:
            self.assemble(dist, release, good_runtime)
        self.assertIn("missing build input", str(ctx.exception))
        self.assertFalse((dist / "VeyraSub.app").exists())
        # no runtime -> explicit development bundle (audited with require_runtime False)
        (release / "veyrasub-core").write_bytes(macho())
        app, logs = self.assemble(dist, release, None)
        self.assertTrue((app / "Contents/MacOS/veyrasub").is_file())
        self.assertFalse((app / "Contents/Resources/runtime").exists())
        self.assertTrue(any("runtime: skipped" in line for line in logs), logs)

    def test_stale_runtime_missing_dsp_bridge(self):
        import assemble as assemble_module
        files, _ = self.runtime_fixture(with_links=False)
        del files["app/gamesub/rust_dsp.py"]
        runtime = write_tree(self.tmp, files, {}, root_name="stale-runtime")
        problems = assemble_module.runtime_problems(runtime)
        self.assertTrue(any("rust_dsp.py" in problem for problem in problems), problems)

    def test_runtime_problems_on_workspace_runtime(self):
        import assemble as assemble_module
        workspace_runtime = common.ROOT / "runtime"
        if not workspace_runtime.is_dir():
            self.skipTest("no workspace runtime/ directory")
        problems = assemble_module.runtime_problems(workspace_runtime)
        if common.marker_platform(workspace_runtime) == common.RUNTIME_PLATFORM:
            # a finished macOS runtime (after setup_runtime_macos.py ran into runtime/) must be accepted
            if LINKS_OK:
                self.assertEqual(problems, [])
            else:
                self.assertTrue(all("not a symlink" in p for p in problems), problems)
        else:
            # the checked-in workspace runtime/ is the Windows layout: never accepted for a Mac bundle
            self.assertTrue(any("expected 'macos-arm64'" in p for p in problems), problems)


# --------------------------------------------------------------------------- scripts CLI smoke
class ScriptCliTests(Tmp):
    PYTHON = sys.executable

    def run_script(self, *args):
        return subprocess.run([self.PYTHON] + [str(a) for a in args], capture_output=True, text=True,
                              encoding="utf-8", errors="replace", timeout=120)

    def test_setup_list_and_help(self):
        result = self.run_script(SCRIPTS / "setup_runtime_macos.py", "--list")
        self.assertEqual(result.returncode, 0, result.stderr)
        for name, version in common.DEPENDENCIES:
            self.assertIn(name, result.stdout)
            self.assertIn(version, result.stdout)
        self.assertIn("pyaudiowpatch is NOT installed on macOS", result.stdout)
        self.assertEqual(result.stdout.count("sha256 "), 13)  # 12 deps + python archive
        for script in ("setup_runtime_macos.py", "package_macos.py", "verify_macos_release.py"):
            result = self.run_script(SCRIPTS / script, "--help")
            self.assertEqual(result.returncode, 0, (script, result.stderr))
            self.assertIn("usage", result.stdout.lower(), script)

    def test_package_cli_check_only_and_errors(self):
        files, links = fixture(with_links=LINKS_OK)
        dist = self.tmp / "dist"
        write_tree(dist, files, links, root_name="VeyraSub.app")
        result = self.run_script(SCRIPTS / "package_macos.py", "--app", dist / "VeyraSub.app", "--dist", dist,
                                 "--version", "0.6.1", "--check-only")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("OK:", result.stdout)
        self.assertFalse(list(dist.glob("*.zip")))
        # wrong version -> non-zero + explicit reasons
        result = self.run_script(SCRIPTS / "package_macos.py", "--app", dist / "VeyraSub.app", "--dist", dist,
                                 "--version", "0.6.2", "--check-only")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("CFBundleShortVersionString", result.stderr)
        # missing app -> non-zero
        result = self.run_script(SCRIPTS / "package_macos.py", "--app", self.tmp / "Nope.app", "--check-only")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("app bundle not found", result.stderr)

    def test_verify_cli(self):
        files, links = fixture(with_links=LINKS_OK)
        dist = self.tmp / "dist"
        archive = dist / "VeyraSub-0.6.1-macos-arm64.zip"
        dist.mkdir()
        write_zip(archive, files, links)
        result = self.run_script(SCRIPTS / "verify_macos_release.py", "--zip", archive, "--version", "0.6.1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("OK: archive", result.stdout)
        result = self.run_script(SCRIPTS / "verify_macos_release.py", "--zip", archive, "--version", "0.6.2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("FAILED", result.stderr)

    def test_setup_refuses_non_macos_hosts(self):
        if sys.platform == "darwin":
            self.skipTest("on macOS setup_runtime_macos.py would really download the runtime")
        result = self.run_script(SCRIPTS / "setup_runtime_macos.py", "--dest", self.tmp / "rt",
                                 "--cache-dir", self.tmp / "cache")
        self.assertNotEqual(result.returncode, 0)
        combined = (result.stdout + result.stderr).lower()
        self.assertIn("macos", combined)
        self.assertFalse((self.tmp / "rt").exists())
        self.assertFalse((self.tmp / "cache").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
