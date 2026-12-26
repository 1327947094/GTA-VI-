#!/usr/bin/env bash
# VeyraSub for macOS (Apple Silicon, macOS 14.4+) - build, bundle, ad-hoc sign, package.
#
# Runs on macOS only (bash 3.2 compatible).  Typical use:
#
#   scripts/build_macos.sh                          # full: runtime -> cargo build -> .app -> sign -> zip
#   scripts/build_macos.sh --skip-runtime           # dev bundle without runtime (not packageable)
#   scripts/build_macos.sh --runtime-dir ~/rt       # reuse an already prepared macOS runtime
#   scripts/build_macos.sh --version 0.6.1 --no-package
#   scripts/build_macos.sh --skip-build --skip-runtime --no-package --skip-sign
#
# Environment: PYTHON (default python3; needs Python >= 3.9 for the helper scripts).
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd -P)
ROOT=$(cd "$SCRIPT_DIR/.." && pwd -P)
PYTHON=${PYTHON:-python3}
TARGET_TRIPLE="aarch64-apple-darwin"
RELEASE_DIR="$ROOT/target/$TARGET_TRIPLE/release"

VERSION=""
RUNTIME_DIR=""
DIST_DIR=""
SKIP_RUNTIME=0
SKIP_BUILD=0
NO_PACKAGE=0
SKIP_SIGN=0
NO_ICON=0

usage() {
    cat <<'EOF'
Usage: scripts/build_macos.sh [options]

Build VeyraSub for Apple Silicon and create dist/VeyraSub.app, sign it ad-hoc
and package dist/VeyraSub-<version>-macos-arm64.zip + SHA256SUMS-macos-arm64.txt.

Steps (each printed as "==> ..."):
  1 build     cargo build --release --target aarch64-apple-darwin --lib --bin veyrasub --bin veyrasub-core
  2 runtime   use an existing macOS runtime (runtime/ or runtime-macos/), or run
              scripts/setup_runtime_macos.py --dest runtime-macos when none exists
  3 assemble  build dist/VeyraSub.app (Contents/MacOS, Resources/{assets,docs,licenses}, runtime, Info.plist, icon)
  4 sign      ad-hoc codesign, inside-out (every Mach-O file first, then the bundle); no hardened runtime
  5 package   scripts/package_macos.py: audit -> ditto zip -> zip audit -> SHA256SUMS-macos-arm64.txt

Options:
  --version X.Y.Z        release version (default: version in Cargo.toml, currently 0.6.1)
  --runtime-dir DIR      macOS runtime prepared by setup_runtime_macos.py
  --skip-runtime         do not bundle a runtime (development only; the release zip is skipped)
  --skip-build           reuse existing target/aarch64-apple-darwin/release binaries
  --no-package           stop after signing; do not create zip/checksums
  --skip-sign            do not run codesign (development only; package_macos.py then refuses to zip)
  --no-icon              do not generate AppIcon.icns from assets/icons PNGs
  --dist DIR             output directory (default: <project>/../dist)
  -h, --help             this text

Prerequisites on the Mac: Xcode Command Line Tools (xcode-select --install),
Rust stable >= 1.85 via rustup with target aarch64-apple-darwin (edition 2024):
  rustup target add aarch64-apple-darwin
The runtime is downloaded/built by scripts/setup_runtime_macos.py (CPython 3.12
from python-build-standalone + 12 macOS arm64 wheels + vendored gamesub worker).
Recognition resources (data/, GameSub data) are never copied or required.
EOF
}

die() { echo "ERROR: $*" >&2; exit 1; }
step() { echo; echo "==> $*"; }
note() { echo "    $*"; }

# True when DIR/runtime-ready.json describes a macOS arm64 runtime (setup_runtime_macos.py output).
is_mac_runtime() {
    "$PYTHON" - "$1/runtime-ready.json" 2>/dev/null <<'PY'
import json, sys
try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        data = json.load(handle)
except Exception:
    sys.exit(1)
sys.exit(0 if isinstance(data, dict) and data.get("platform") == "macos-arm64" else 1)
PY
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version) [ $# -ge 2 ] || die "--version needs a value"; VERSION=$2; shift 2 ;;
        --version=*) VERSION=${1#--version=}; shift ;;
        --runtime-dir) [ $# -ge 2 ] || die "--runtime-dir needs a value"; RUNTIME_DIR=$2; shift 2 ;;
        --runtime-dir=*) RUNTIME_DIR=${1#--runtime-dir=}; shift ;;
        --dist) [ $# -ge 2 ] || die "--dist needs a value"; DIST_DIR=$2; shift 2 ;;
        --dist=*) DIST_DIR=${1#--dist=}; shift ;;
        --skip-runtime) SKIP_RUNTIME=1; shift ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        --no-package) NO_PACKAGE=1; shift ;;
        --skip-sign) SKIP_SIGN=1; shift ;;
        --no-icon) NO_ICON=1; shift ;;
        -h|--help) usage; exit 0 ;;
        --) shift; break ;;
        *) usage >&2; die "unknown option: $1" ;;
    esac
done
[ $# -eq 0 ] || die "unexpected argument: $1"

# ---------------------------------------------------------------- host checks
step "host"
[ "$(uname -s)" = "Darwin" ] || die "build_macos.sh must run on macOS (this is $(uname -s)). It builds an arm64 macOS app bundle."
[ "$(uname -m)" = "arm64" ] || die "Apple Silicon (arm64) is required; this machine is $(uname -m)."
command -v "$PYTHON" >/dev/null 2>&1 || die "python3 not found. Install Xcode Command Line Tools (xcode-select --install); python3 is only used for the helper scripts."
note "macOS $(sw_vers -productVersion 2>/dev/null || echo '?') on arm64; helper python: $PYTHON $("$PYTHON" --version 2>&1)"

if [ -z "$VERSION" ]; then
    VERSION=$("$PYTHON" - "$ROOT/Cargo.toml" <<'PY'
import re, sys
text = open(sys.argv[1], encoding="utf-8").read()
match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.M)
print(match.group(1) if match else "")
PY
)
fi
[ -n "$VERSION" ] || die "cannot determine the version from Cargo.toml; pass --version X.Y.Z"
case "$VERSION" in
    [0-9A-Za-z]* ) ;;
    *) die "invalid version: $VERSION" ;;
esac
case "$VERSION" in
    *[!0-9A-Za-z._+-]* ) die "invalid version (allowed: letters, digits, . _ + -): $VERSION" ;;
esac

if [ -z "$DIST_DIR" ]; then
    DIST_DIR=$(cd "$ROOT/.." && pwd -P)/dist
fi
case "$DIST_DIR" in
    /*) ;;
    *) DIST_DIR=$(pwd -P)/$DIST_DIR ;;
esac
APP="$DIST_DIR/VeyraSub.app"
note "version $VERSION; project $ROOT; output $DIST_DIR"

# ---------------------------------------------------------------- 2 build
if [ "$SKIP_BUILD" = "1" ]; then
    step "build: skipped (--skip-build); using $RELEASE_DIR"
else
    step "build: cargo build --release --target $TARGET_TRIPLE --lib --bin veyrasub --bin veyrasub-core"
    command -v cargo >/dev/null 2>&1 || die "cargo not found. Install Rust via rustup: https://rustup.rs (stable, >= 1.85 for edition 2024)."
    command -v rustc >/dev/null 2>&1 || die "rustc not found. Install Rust via rustup: https://rustup.rs"
    if ! xcode-select -p >/dev/null 2>&1; then
        die "Xcode Command Line Tools are not installed. Run: xcode-select --install"
    fi
    command -v clang >/dev/null 2>&1 || die "clang not found; install Xcode Command Line Tools: xcode-select --install"
    RUSTC_VERSION=$(rustc --version)
    "$PYTHON" - "$RUSTC_VERSION" <<'PY' || die "Rust >= 1.85 stable is required (edition 2024). Run: rustup update stable"
import re, sys
match = re.search(r'rustc (\d+)\.(\d+)', sys.argv[1])
if not match:
    sys.exit(1)
if (int(match.group(1)), int(match.group(2))) < (1, 85):
    sys.exit(1)
PY
    note "$RUSTC_VERSION"
    if command -v rustup >/dev/null 2>&1; then
        case "
$(rustup target list --installed 2>/dev/null)
" in
            *"
$TARGET_TRIPLE
"*) ;;
            *) die "Rust target $TARGET_TRIPLE is not installed. Run: rustup target add $TARGET_TRIPLE" ;;
        esac
    fi
    if [ "$SKIP_RUNTIME" = "0" ] && [ -z "$RUNTIME_DIR" ] && [ ! -f "$ROOT/runtime/runtime-ready.json" ] && [ ! -f "$ROOT/runtime-macos/runtime-ready.json" ]; then
        note "no runtime yet: it is prepared after the cargo build (step 1 below)"
    fi
    ( cd "$ROOT" && cargo build --release --target "$TARGET_TRIPLE" --lib --bin veyrasub --bin veyrasub-core )
    note "built: veyrasub, veyrasub-core and libveyra_dsp.dylib in $RELEASE_DIR"
fi
for binary in veyrasub veyrasub-core libveyra_dsp.dylib; do
    if [ ! -f "$RELEASE_DIR/$binary" ]; then
        die "missing built binary $RELEASE_DIR/$binary. Run without --skip-build, or run: cargo build --release --target $TARGET_TRIPLE --lib --bin veyrasub --bin veyrasub-core"
    fi
done

# ---------------------------------------------------------------- 1 runtime
if [ "$SKIP_RUNTIME" = "1" ]; then
    step "runtime: skipped (--skip-runtime) - development bundle only, no release zip will be written"
    note "veyrasub-core will not find a Python runtime in this bundle; do not distribute it"
else
    step "runtime"
    if [ -n "$RUNTIME_DIR" ]; then
        [ -d "$RUNTIME_DIR" ] || die "--runtime-dir does not exist: $RUNTIME_DIR"
        RUNTIME_DIR=$(cd "$RUNTIME_DIR" && pwd -P)
        note "using --runtime-dir $RUNTIME_DIR"
    elif [ -f "$ROOT/runtime/runtime-ready.json" ] && is_mac_runtime "$ROOT/runtime"; then
        RUNTIME_DIR="$ROOT/runtime"
        note "using existing macOS runtime: $RUNTIME_DIR"
    elif [ -f "$ROOT/runtime-macos/runtime-ready.json" ] && is_mac_runtime "$ROOT/runtime-macos"; then
        RUNTIME_DIR="$ROOT/runtime-macos"
        note "using existing macOS runtime: $RUNTIME_DIR"
    else
        RUNTIME_DIR="$ROOT/runtime-macos"
        if [ -f "$ROOT/runtime/python.exe" ] || [ -d "$ROOT/runtime/DLLs" ]; then
            note "runtime/ holds the Windows runtime and is left untouched; creating runtime-macos/ instead"
        fi
        note "no macOS runtime found; running: $PYTHON scripts/setup_runtime_macos.py --dest $RUNTIME_DIR"
        "$PYTHON" "$SCRIPT_DIR/setup_runtime_macos.py" --dest "$RUNTIME_DIR"
    fi
fi

# ---------------------------------------------------------------- 3 assemble
step "assemble app bundle: $APP"
run_assemble() {
    # extra arguments are passed straight through (--runtime-dir DIR or --no-runtime)
    if [ "$NO_ICON" = "1" ]; then
        "$PYTHON" "$SCRIPT_DIR/macos/assemble.py" --version "$VERSION" --release-dir "$RELEASE_DIR" \
            --dist-dir "$DIST_DIR" "$@" --no-icon
    else
        "$PYTHON" "$SCRIPT_DIR/macos/assemble.py" --version "$VERSION" --release-dir "$RELEASE_DIR" \
            --dist-dir "$DIST_DIR" "$@"
    fi
}
if [ "$SKIP_RUNTIME" = "1" ]; then
    run_assemble --no-runtime
else
    run_assemble --runtime-dir "$RUNTIME_DIR"
fi

# ---------------------------------------------------------------- 4 sign
if [ "$SKIP_SIGN" = "1" ]; then
    step "sign: skipped (--skip-sign) - development only; package_macos.py refuses to zip an unsigned bundle"
else
    step "ad-hoc sign (inside-out; no Developer ID, no hardened runtime, no notarization)"
    "$PYTHON" "$SCRIPT_DIR/macos/codesign.py" --app "$APP"
    if [ "$SKIP_RUNTIME" = "0" ]; then
        step "probe bundled arm64 DSP from the signed worker runtime"
        VEYRASUB_RUST_DSP=1 "$APP/Contents/Resources/runtime/bin/python3" -I -B - <<'PY'
import numpy as np
from gamesub import rust_dsp
if rust_dsp.library() is None:
    raise SystemExit("Bundled DSP library failed to load")
x = np.arange(32, dtype=np.float64).reshape(1, -1)
if not np.array_equal(rust_dsp.median21(x), x):
    raise SystemExit("Bundled DSP median check failed")
rows = np.array([1024, 1025, 1026], dtype=np.uint32)
times = np.arange(3, dtype=np.int64)
pairs = [(0, 0), (1, 1), (2, 2)]
result = rust_dsp.rank(rows, times + 1, times, 10, 3, 3, pairs)
center = (1 << 32) + (1 << 31)
expected = [center - 1, center, center + 1]
if result != (expected, {k: set(pairs) for k in expected}):
    raise SystemExit("Bundled DSP ranking check failed")
PY
    fi
fi

# ---------------------------------------------------------------- 5 package
if [ "$NO_PACKAGE" = "1" ]; then
    step "package: skipped (--no-package); app bundle is at $APP"
elif [ "$SKIP_RUNTIME" = "1" ]; then
    step "package: skipped because no runtime is bundled (--skip-runtime); this bundle is not distributable"
else
    step "package: audit, zip, checksums"
    "$PYTHON" "$SCRIPT_DIR/package_macos.py" --app "$APP" --dist "$DIST_DIR" --version "$VERSION"
    note "zip: $DIST_DIR/VeyraSub-$VERSION-macos-arm64.zip"
    note "sums: $DIST_DIR/SHA256SUMS-macos-arm64.txt"
fi

cat <<EOF

==> done
    app     : $APP
    version : $VERSION
    inspect the signature:
      codesign -dv --verbose=2 "$APP"
      codesign --verify --deep --strict --verbose=2 "$APP"
      spctl -a -vv "$APP"          # EXPECTED to be rejected: ad-hoc signature, not notarized
    first launch on another Mac (quarantine): right-click the app -> Open (macOS 14),
    or System Settings -> Privacy & Security -> Open Anyway (macOS 15+), or:
      xattr -dr com.apple.quarantine /Applications/VeyraSub.app
EOF
