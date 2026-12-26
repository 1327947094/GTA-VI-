# macOS（Apple Silicon）构建、发布与验证

适用版本：**VeyraSub 0.6.1** · 目标平台：**macOS 14.4+，Apple Silicon（arm64）** · 签名方式：**ad-hoc（未公证）**

本文写给两类读者：

- **开发者 / 发布者**：在一台 Apple Silicon Mac 上准备内置运行时、编译 Rust、组装 `.app`、ad-hoc 签名并生成发布 zip。对应脚本 `scripts/setup_runtime_macos.py`、`scripts/build_macos.sh`、`scripts/package_macos.py`、`scripts/verify_macos_release.py`。
- **最终用户**：拿到 `VeyraSub-0.6.1-macos-arm64.zip` 后如何安装、首次打开被 Gatekeeper 拦下时怎么办、数据与识别资源放在哪里。见「七、用户安装与首次运行」。

> 所有 macOS 脚本自带完整说明：`python3 scripts/setup_runtime_macos.py --help`、`bash scripts/build_macos.sh --help`、`python3 scripts/package_macos.py --help`、`python3 scripts/verify_macos_release.py --help`。
> Windows 的构建与打包脚本（`scripts/build.ps1`、`scripts/package_release.py`、`scripts/setup_runtime.py`、`scripts/check_runtime.py`）保持不变，两套产物互不依赖。

---

## 一、发布物

在仓库同级的 `dist/` 目录（与 Windows 发布物同一个 `dist/`，可用 `--dist DIR` 改）：

| 文件 | 说明 |
| --- | --- |
| `dist/VeyraSub-0.6.1-macos-arm64.zip` | 发布压缩包。zip 顶层只有 `VeyraSub.app/`，由 `ditto -c -k --keepParent` 生成，保留符号链接与权限。 |
| `dist/SHA256SUMS-macos-arm64.txt` | `shasum -a 256 -c` 可直接校验；包含 zip 本身，以及 zip 内 `VeyraSub.app/Contents/MacOS/veyrasub`、`Contents/MacOS/veyrasub-core`、`Contents/Resources/runtime/runtime-ready.json` 三个关键文件的哈希。 |
| `dist/VeyraSub.app` | 已签名的 app 包本体（中间产物，可用于本地调试；分发以 zip 为准）。 |

`VeyraSub.app` 内部布局（`Contents/Resources` 即 Rust 侧 `install_root()` 识别的安装根）：

```text
VeyraSub.app/
  Contents/
    Info.plist                     版本 0.6.1 / CFBundleIdentifier com.veyrasub.app / LSMinimumSystemVersion 14.4
    MacOS/
      veyrasub                     桌面 App 入口（CFBundleExecutable）
      veyrasub-core                识别核心
    _CodeSignature/CodeResources   ad-hoc 签名封条（签名后出现）
    Resources/
      AppIcon.icns                 由 assets/icons 的 PNG 用 sips + iconutil 生成（见「已知限制」）
      README.md  LICENSE
      assets/                      字体（NotoSansSC-VF.ttf）、图标、settings.html
      docs/                        用户文档（快速开始、USER_GUIDE、TROUBLESHOOTING 等；不含内部开发文档 BUILD_MACOS.md / MACOS_WORKER_NOTES.md）
      licenses/
      runtime/                     仅 macOS 运行时（见下）
```

`Contents/Resources/runtime/` 只接受 macOS arm64 布局（Windows 的 `runtime/` 里有 `python.exe`、`DLLs/`、`Lib/` 等，**不能**直接拷进 mac 包）：

```text
runtime/
  bin/python3 -> python3.12           CPython 3.12.16（python-build-standalone 20261215，aarch64-apple-darwin）
  bin/python3.12
  bin/pip3 ...                        运行时自带 pip（用户不需要用它）
  lib/python3.12/site-packages/       12 个依赖 + _veyrasub_gamesub.pth（内容 ../../../app）
  lib/...                             python-build-standalone 自带标准库与 Tcl/Tk、dylib 等
  include/  share/
  libs -> lib/python3.12/site-packages   兼容符号链接（见「worker 隔离发现」）
  app/gamesub/                        随仓库的 gamesub worker 代码（已含 macOS 补丁）及 vendor/ 子目录
  runtime-ready.json                  运行时清单：平台、Python 版本、依赖版本、文件哈希
```

**绝不进入发布包的内容**

- 工作区的 `data/`（`data/GameSub` 及其资源数据、清单等识别资源）。脚本不读取、不复制、也不要求它存在；资源由用户在界面选择/导入，运行时位于 `~/Library/Application Support/VeyraSub/data`。
- 任何 `.distribution/`、生成的 `veyrasub-resources.json`、`Resources/resources/`、`Resources/manifests/`，或名为 `GameSub*` 的文件/目录（唯一允许的是 worker 代码包 `runtime/app/gamesub/`，且其中不得出现 `data/`）。
- 生成物与垃圾文件：`__pycache__/`、`*.pyc`、`*.log`、`*.tmp`、`*.part`、`.DS_Store`、`Thumbs.db`、`__MACOSX/`、`*.pyo`、`.pytest_cache/` 等。
- Windows 运行时残留：`runtime/python.exe`、`DLLs/`、`Lib/`、`tcl/`、`manifests/`、`*.pyd` 等。例外：`lib/python3.12/site-packages/` 内部不按后缀一刀切（`sounddevice` 的 universal2 wheel 自带 Windows 用的 PortAudio DLL；`*.exe`/`*.pyd`/`*.bat` 等仍会被拒绝）。

---

## 二、环境要求（Apple Silicon Mac）

| 依赖 | 说明 |
| --- | --- |
| 硬件 / 系统 | Apple Silicon（arm64），macOS 14.4 或更新。脚本在非 macOS 或非 arm64 主机会直接报错退出。 |
| Xcode Command Line Tools | 提供 `clang`、`codesign`、`sips`、`iconutil`、`xcode-select`：`xcode-select --install`。命令行工具自带的 `python3` 只用于运行辅助脚本（需要 Python ≥ 3.9），**不是**软件包内置的识别运行时。 |
| Rust stable（≥ 1.85） | 工程用 edition 2024。`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`（或已有 rustup 时 `rustup update stable`），然后 `rustup target add aarch64-apple-darwin`。`build_macos.sh` 会检查 `rustc --version` ≥ 1.85，并提示缺少 target 时如何安装。 |
| 网络 | 首次准备运行时要访问 GitHub Releases（python-build-standalone 归档，约 23 MB）与 PyPI（轮子合计约 110–130 MB），若缓存目录 / `--python-archive` 已有对应文件则不需要重新下载。 |
| 磁盘 | 运行时约 250 MB（未压缩），`release` 目标构建产物若干百 MB；打包时 `dist/` 需要约 2 倍 zip 大小的临时空间。 |

构建脚本只需在 Mac 上运行：`zip` 走 `ditto`，签名走 `codesign`。在 Windows/Linux 上只能做 `--list`、`--help` 与 `package_macos.py --check-only` / `verify_macos_release.py --zip` 这类离线校验。

---

## 三、准备 macOS 运行时：`scripts/setup_runtime_macos.py`

```bash
cd /path/to/VeyraSub

# 查看固定的版本与校验和（任何平台都可以运行，不访问网络）
python3 scripts/setup_runtime_macos.py --list

# 准备运行时（在 Mac 上）。默认目录规则：
#   - runtime/ 不存在、为空或已经是 mac 运行时  → 写入 runtime/
#   - runtime/ 已有内容但不是 mac 运行时（例如仓库里的 Windows 版） → 写入 runtime-macos/
# 推荐显式指定，避免误判：
python3 scripts/setup_runtime_macos.py --dest runtime-macos
```

| 参数 | 作用 |
| --- | --- |
| `--dest DIR` | 目标目录。缺省按上面的自动规则选择。已存在的目标只有在「空目录」或「带 macOS `runtime-ready.json` 的旧产物」时才会被替换；其他非空目录直接拒绝（不会清空用户目录）。替换采用暂存目录 + 原子切换，旧目录保留为 `.<name>.previous`，成功后删除。 |
| `--force` | 允许重建**已存在**的目标；与自动规则一样，不会触碰不是 macOS 运行时的非空目录。 |
| `--cache-dir DIR` | 归档 / 轮子缓存目录，默认 `.cache/macos-runtime`（项目根下）。重跑时已存在且 SHA-256 匹配的文件直接复用；下载中断会断点续传（HTTP Range），完成后逐个校验 SHA-256 再使用。 |
| `--python-archive FILE` | 使用本地下载好的 `cpython-3.12.16+20261215-aarch64-apple-darwin-install_only.tar.gz`（仍会核对 SHA-256），适合网络受限时预先用其他工具下载。 |
| `--gamesub-src DIR` | 复制哪一份 worker 代码，默认 `runtime/app/gamesub`（仓库内已含 macOS 补丁、最完整的一份）；缺失时必须显式指定。`vendor/.../gamesub` 是上游副本，仅作 `--gamesub-src` 可选来源。 |
| `--skip-verify` | 跳过安装后的导入自检（不推荐）。 |
| `--list` | 打印固定版本表并退出（不检查主机、不写文件）。 |

### 固定的运行时与依赖

| 组件 | 固定值 |
| --- | --- |
| CPython | python-build-standalone **20261215** · `cpython-3.12.16+20261215-aarch64-apple-darwin-install_only.tar.gz`（22,885,200 bytes，SHA-256 `8f49cf65aeaf5f9e412ba809c8fd298bdd062e51995dcbe68fc566d70495ead4`） |
| 下载 URL | `https://github.com/astral-sh/python-build-standalone/releases/download/20261215/cpython-3.12.16%2B20261215-aarch64-apple-darwin-install_only.tar.gz` |

wheel 下载地址由 PyPI JSON 接口按固定文件名与 SHA-256 匹配确认（不装任何未固定版本）；`srt` 只有 sdist，与 Windows 脚本一样直接安装其中的纯 Python `srt.py` 与 `srt-3.5.3.dist-info/`。

| 依赖（PyPI 名） | 版本 | macOS arm64 / CPython 3.12 轮子 |
| --- | --- | --- |
| numpy | 2.5.5 | `numpy-2.5.5-cp312-cp312-macosx_14_0_arm64.whl` |
| scipy | 1.18.1 | `scipy-1.18.1-cp312-cp312-macosx_14_0_arm64.whl` |
| sounddevice | 0.5.6 | `sounddevice-0.5.6-py3-none-macosx_10_6_x86_64.macosx_10_6_universal2.whl`（内含 arm64 `libportaudio.dylib`） |
| soundfile | 0.14.0 | `soundfile-0.14.0-py2.py3-none-macosx_11_0_arm64.whl`（内含 arm64 `libsndfile_arm64.dylib`） |
| srt | 3.5.3 | 无 wheel：`srt-3.5.3.tar.gz`（仅拷贝 `srt.py` + 元数据/许可证） |
| webvtt-py | 0.8.0 | `webvtt_py-0.8.0-py3-none-any.whl` |
| psutil | 7.2.2 | `psutil-7.2.2-cp36-abi3-macosx_11_0_arm64.whl` |
| cffi | 2.1.1 | `cffi-2.1.1-cp312-cp312-macosx_11_0_arm64.whl` |
| pycparser | 3.12 | `pycparser-3.12-py3-none-any.whl` |
| typing-extensions | 4.16.0 | `typing_extensions-4.16.0-py3-none-any.whl` |
| numba | 0.68.1 | `numba-0.68.1-cp312-cp312-macosx_12_0_arm64.whl` |
| llvmlite | 0.50.0 | `llvmlite-0.50.0-cp312-cp312-macosx_12_0_arm64.whl` |

- **不含 `pyaudiowpatch`**（仅 Windows 的 WASAPI 回环）；macOS 的 gamesub worker 默认路径不导入它。
- 版本与 Windows 运行时（`scripts/setup_runtime.py` 的 `WHEELS`）保持一致；numba 0.68.1 的元数据要求 `llvmlite>=0.50.0dev0,<0.51`、`numpy<2.6,>=1.22`，与上表相容。numpy / scipy 使用 `macosx_14_0_arm64` 轮子，对应最低系统 macOS 14（发布目标 14.4+）。
- 完整文件名、大小、SHA-256 以 `scripts/macos/common.py` 的 `WHEEL_PINS` / `SRT_SDIST` 为准，`--list` 会全部打印。

### 安装步骤（脚本做了什么）

1. 检查主机是 `Darwin` + `arm64`（否则报错，不改任何文件）。
2. 下载（或使用缓存的）python-build-standalone 归档，核对大小与 SHA-256，安全解包（拒绝绝对路径、`..`、设备文件与指向解包目录外的链接），去掉归档统一的顶层 `python/` 前缀（内容为 `bin`、`lib`、`include`、`share` 等）。
3. 以 `bin/python3 -m pip install --no-index --find-links <wheelhouse> --only-binary=:all: --no-deps --no-cache-dir --no-compile --target lib/python3.12/site-packages` 安装所有已下载到本地的固定轮子（完全离线、互不覆盖），再手装 `srt`。
4. 删除 `site-packages/bin/` 里的 pip 启动脚本；删除 `site-packages/` 内 pip 自带的 distlib Windows 启动器（`pip/_vendor/distlib/*.exe`，以及任何 `.pyd/.msi/._pth/.bat/.ps1`——它们仅在 Windows 有用，且发布审计会拒绝；sounddevice 轮子自带的 PortAudio `.dll` 保留）；写入 `site-packages/_veyrasub_gamesub.pth`（内容 `../../../app`）；创建相对符号链接 `libs -> lib/python3.12/site-packages`。内置 pip 仍可用于开发排查。
5. 复制 `gamesub/` 到 `app/gamesub/`（排除 `__pycache__`、`*.pyc` 等）。
6. 自检（清掉 `PYTHON*` 环境变量、`-I -B` 隔离模式、在空临时目录运行）：
   `bin/python3 -I -B -c "..."` 导入 `cffi, numpy, scipy, numba, llvmlite, sounddevice, soundfile, srt, webvtt, psutil, pycparser, typing_extensions, gamesub, gamesub.veyra_worker`，校验 Python 为 3.12.16 / arm64、12 个发行版元数据版本与固定表一致、`gamesub.__file__` 位于 `<runtime>/app/` 下；并运行 `bin/python3 -I -B -m gamesub --help`，输出须包含 `veyra-worker`。
7. 写 `runtime-ready.json`（平台 `macos-arm64`、Python 归档版本与 SHA-256、12 个发行版版本与固定内容、worker 来源与目录哈希、运行时文件总数与总字节数）；此时才把 staging 目录原子替换到目标路径。

> 为什么需要 `.pth` 与 `libs` 符号链接：Rust 侧以 `<python> -m gamesub --resources <清单> --language zh-Hans veyra-worker` 启动 worker，没有设置 `PYTHONPATH`。`.pth` 让内置 Python 的 `site-packages` 自动把 `runtime/app` 加入 `sys.path`，于是未修改的启动命令即可找到 `gamesub`。另外 gamesub 的「police 隔离发现」子进程用 `-I -S` 启动、不读 `site-packages`，靠 `--app` 与 `_dependency_roots()` 的候选目录找依赖；`_dependency_roots()` 在非 Windows 上已追加 `sysconfig` 的 `purelib/platlib`（见 `docs/MACOS_WORKER_NOTES.md`），`runtime/libs` 符号链接是第二道保险。两处都是路径接线，不修改 worker 逻辑。

### 运行时自检命令（可单独重跑）

```bash
R="$PWD/runtime-macos"
"$R/bin/python3" -I -B -c "import sys, platform, numpy, scipy, numba, llvmlite, sounddevice, soundfile, srt, webvtt, psutil, cffi; print(sys.version); print(platform.machine(), numpy.__version__, scipy.__version__, numba.__version__, llvmlite.__version__)"
"$R/bin/python3" -I -B -c "import gamesub, gamesub.veyra_worker; print(gamesub.__file__)"
"$R/bin/python3" -I -B -m gamesub --help | head -n 20
ls -l "$R/libs" "$R/bin/python3"
```

预期输出：Python 3.12.16、`arm64`、numpy 2.5.5、scipy 1.18.1、numba 0.68.1、llvmlite 0.50.0；`gamesub` 位于 `.../runtime-macos/app/gamesub/__init__.py`；`gamesub.__main__` 可正常加载。如某个导入因遗留的 Windows 分支失败，请把完整报错交给维护者修 worker（不要在打包脚本里绕过）。

---

## 四、一键构建：`scripts/build_macos.sh`

```bash
# 完整流程：准备运行时（若缺）→ cargo build → 组装 .app → ad-hoc 签名 → 校验并打 zip
bash scripts/build_macos.sh

# 可复用上一步已准备好的运行时 / 跳过编译 / 只出 app 不打包
bash scripts/build_macos.sh --runtime-dir runtime-macos --version 0.6.1
bash scripts/build_macos.sh --skip-build --skip-runtime --no-package --skip-sign   # 仅供本机调试
```

脚本兼容 macOS 自带的 bash 3.2（只用 POSIX sh + bash 3.2 特性；不用关联数组等 4.x 语法），不需要 `chmod +x`（用 `bash scripts/build_macos.sh` 调用即可；若想直接 `./scripts/build_macos.sh` 运行，先执行一次 `chmod +x scripts/build_macos.sh`）。

| 参数 | 作用 |
| --- | --- |
| `--version X.Y.Z` | 发布版本；缺省从 `Cargo.toml` 读取（当前 0.6.1）。会用于 `Info.plist`、zip 文件名与校验。 |
| `--runtime-dir DIR` | 使用指定的 macOS 运行时目录（必须是 `setup_runtime_macos.py` 的产物：有 `runtime-ready.json` 且 `platform == "macos-arm64"`）。 |
| `--skip-runtime` | 不打包运行时，只出开发用 `.app`；此时**不会**生成发布 zip（打包脚本会拒绝不完整的包）。 |
| `--skip-build` | 复用 `target/aarch64-apple-darwin/release/` 下已有的 `veyrasub`、`veyrasub-core`（缺失时报错并提示构建命令）。 |
| `--no-package` | 组装并签名后停止，不生成 zip 与 SHA256SUMS。 |
| `--skip-sign` | 不执行 `codesign`（仅开发调试；`package_macos.py` 默认拒绝打包未签名的 bundle）。 |
| `--no-icon` | 不生成 `AppIcon.icns`，用系统默认图标。 |
| `--dist DIR` | 输出目录，缺省 `<仓库父目录>/dist`。 |
| `-h`, `--help` | 打印说明。 |

流程与每一步实际执行的命令：

1. **host**：`uname -s` 必须是 `Darwin`、`uname -m` 必须是 `arm64`；检查 `python3`、读取版本号。
2. **build**（未 `--skip-build`）：检查 `cargo` / `rustc` ≥ 1.85、Xcode Command Line Tools（`xcode-select -p`、`clang`）、已安装的 Rust target `aarch64-apple-darwin`（缺失时提示 `rustup target add aarch64-apple-darwin`），然后：

   ```bash
   cargo build --release --target aarch64-apple-darwin --lib --bin veyrasub --bin veyrasub-core
   ```

   产物在 `target/aarch64-apple-darwin/release/`，包括 `veyrasub`、`veyrasub-core` 和 `libveyra_dsp.dylib`。复用旧运行时时，请确认 `runtime-macos/app/gamesub/rust_dsp.py` 支持 macOS。可用 `python3 scripts/setup_runtime_macos.py --dest runtime-macos --force` 从当前源码重新生成运行时。

   组装脚本将动态库放入 `Contents/Frameworks/`。构建脚本完成签名后，用包内 Python 验证动态库加载、中值滤波和候选排序，再生成压缩包。
3. **runtime**（未 `--skip-runtime`）：依次尝试 `--runtime-dir` → 仓库 `runtime/`（仅当 `runtime-ready.json` 的 `platform == "macos-arm64"`）→ `runtime-macos/` → 都没有时运行 `python3 scripts/setup_runtime_macos.py --dest runtime-macos`。仓库现有的 Windows `runtime/` 会被保留、不会被改写。
4. **assemble**：`python3 scripts/macos/assemble.py --version 0.6.1 --release-dir <release> --runtime-dir <runtime> --dist-dir <dist>`。它按白名单复制：两个可执行文件到 `Contents/MacOS/`（0755），`assets/`、`docs/`、`licenses/`、`README.md`、`LICENSE` 到 `Contents/Resources/`，运行时副本（保留符号链接、过滤垃圾文件），用 `scripts/Info.plist.template` 生成 `Contents/Info.plist`，并在 macOS 上由 `sips` + `iconutil` 生成 `Contents/Resources/AppIcon.icns`。先在 `dist/.VeyraSub.app.staging-XXXX/` 组装，成功后原子替换 `dist/VeyraSub.app`；已存在的 `dist/VeyraSub.app` 只有在看起来是本脚本先前的产物（有 `Contents/Info.plist`）时才会被替换，否则拒绝并保留原目录。
5. **sign**（未 `--skip-sign`）：`python3 scripts/macos/codesign.py --app dist/VeyraSub.app`，详见下一节。
6. **package**（未 `--no-package` 且打包了运行时）：`python3 scripts/package_macos.py --app dist/VeyraSub.app --dist <dist> --version 0.6.1`：先做发布审计，再用 `ditto -c -k --keepParent` 生成临时 zip，对 zip 再做一次审计，通过后原子改名为 `VeyraSub-0.6.1-macos-arm64.zip`，最后写 `SHA256SUMS-macos-arm64.txt`。
7. 结束打印 `codesign -dv --verbose=2`、`codesign --verify --deep --strict`、`spctl -a -vv` 的提示与 Gatekeeper 首次启动说明。

### 手动分步（排错或定制时）

```bash
# 1) 运行时
python3 scripts/setup_runtime_macos.py --dest runtime-macos

# 2) 编译
cargo build --release --target aarch64-apple-darwin --lib --bin veyrasub --bin veyrasub-core

# 3) 组装 app（可单独运行；--runtime-dir 必须是 macOS 运行时，Windows runtime/ 会被拒绝）
python3 scripts/macos/assemble.py --version 0.6.1 --release-dir target/aarch64-apple-darwin/release \
    --runtime-dir runtime-macos --dist-dir dist

# 4) ad-hoc 签名
python3 scripts/macos/codesign.py --app dist/VeyraSub.app

# 5) 打包（先审计 .app，再 ditto 压缩、审计 zip、写 SHA256SUMS-macos-arm64.txt）
python3 scripts/package_macos.py --app dist/VeyraSub.app --dist dist --version 0.6.1
# 只审计不打包（任何系统都可以跑）：
python3 scripts/package_macos.py --app dist/VeyraSub.app --version 0.6.1 --check-only

# 6) 校验成品（可在任意系统上校验 zip；macOS 上 --app 会额外跑 codesign --verify）
python3 scripts/verify_macos_release.py --zip dist/VeyraSub-0.6.1-macos-arm64.zip \
    --sums dist/SHA256SUMS-macos-arm64.txt
```

---

## 五、ad-hoc 签名说明

`scripts/macos/codesign.py` 采用**由内向外逐个签**，而不是 `codesign --deep --sign -`：

```bash
# 1) 对包内每个真正（非符号链接）的 Mach-O 文件，最深的先签
codesign --force --sign - --timestamp=none <each Mach-O file>      # bin/python3.12、libpython3.12.dylib、*.so、*.dylib、PortAudio/libsndfile、两个可执行文件...
# 2) 最后封存整个 bundle（指定稳定的 identifier）
codesign --force --sign - --timestamp=none --identifier com.veyrasub.app VeyraSub.app
# 3) 验证
codesign --verify --deep --strict --verbose=2 VeyraSub.app
```

- Apple Silicon 上**每个**可执行的 Mach-O 都必须至少有 ad-hoc 签名；python-build-standalone 归档里的 `bin/python3.12`、`libpython3.12.dylib`、`lib-dynload/*.so`、轮子里的 `_multiarray_umath.cpython-312-darwin.so`、`libportaudio.dylib`、`libsndfile_arm64.dylib` 等在下载后通常未签名，因此这一步不可省略。`--deep` 只用于**验证**；Apple 文档明确 `--deep` 签名不适合打包，且不会替嵌套的 dylib / `.so` 正确签名。
- **ad-hoc**：`--sign -`，没有 Developer ID、没有时间戳、没有公证。
- **不加 `--options runtime`**：ad-hoc + hardened runtime 会在没有 team ID 的情况下启用 library validation，导致内置 Python 无法加载它的扩展模块。因此签名里没有 hardened runtime，也没有 entitlements 文件（系统音频采集使用 Core Audio Process Tap 的系统权限提示，不依赖额外 entitlement；若后续引入需要 entitlement 的能力，应在这里补 `--entitlements` 并更新本文）。
- `--timestamp=none` 避免 ad-hoc 签名访问时间戳服务器。
- 签名会写入 `Contents/_CodeSignature/CodeResources`；打包审计要求该文件存在（`--allow-unsigned` 只供开发调试）。

自检与预期：`codesign -dv --verbose=2 dist/VeyraSub.app` 应显示 `Identifier=com.veyrasub.app`、`Signature=adhoc`、`TeamIdentifier=not set`、`Format=app bundle with Mach-O thin (arm64)`（或 universal）。`codesign --verify --deep --strict --verbose=2 dist/VeyraSub.app` 应无输出并返回 0。`spctl -a -vv dist/VeyraSub.app` **预期被拒绝**（`rejected` / `no usable signature` / `not notarized`），这是 ad-hoc 未公证版本在关闭 Gatekeeper 评审时的正常状态；`xattr -cr dist/VeyraSub.app` 清除扩展属性后由 `ditto` 压缩。

> 重新签名提示：`ditto` 压缩会保留签名；但解压后若改了包内任何文件（包括 `Info.plist`），封条即失效，需要重新运行 `codesign.py`。若 `codesign` 报 `resource fork, Finder information, or similar detritus not allowed`，先 `xattr -cr dist/VeyraSub.app` 再签。

---

## 六、打包校验逻辑（`package_macos.py` + `scripts/macos/audit.py`）

`package_macos.py` 在生成 zip **之前**审计 `VeyraSub.app`，有任何问题就列出全部原因并以非零状态退出，不产生半成品；生成 zip 后用同一套规则重新审计 zip 内的条目。`verify_macos_release.py` 复用同一审计器校验成品。

**1) 必需文件存在且不是目录**

- `Contents/MacOS/veyrasub`、`Contents/MacOS/veyrasub-core`、`Contents/Info.plist`
- `Contents/Resources/README.md`、`LICENSE`、`assets/fonts/NotoSansSC-VF.ttf`、`docs/快速开始.txt`、`docs/USER_GUIDE.md`、`licenses/THIRD_PARTY_NOTICES.md`
- `Contents/Resources/runtime/bin/python3`、`bin/python3.12`、`runtime-ready.json`
- `runtime/app/gamesub/__init__.py`、`__main__.py`、`veyra_worker.py`
- `runtime/lib/python3.12/site-packages/_veyrasub_gamesub.pth`
- `runtime/lib/python3.12/site-packages/_sounddevice_data/portaudio-binaries/libportaudio.dylib`
- `runtime/lib/python3.12/site-packages/_soundfile_data/libsndfile_arm64.dylib`
- `Contents/_CodeSignature/CodeResources`（签名后；`--allow-unsigned` 可放宽）

**2) `Info.plist` 身份与版本**（用 `plistlib` 解析，不是字符串搜索）

- `CFBundleShortVersionString` 与 `CFBundleVersion` 都必须等于发布版本（0.6.1）；`CFBundleIdentifier=com.veyrasub.app`、`CFBundleExecutable=veyrasub`、`CFBundleName/CFBundleDisplayName=VeyraSub`、`CFBundlePackageType=APPL`、`CFBundleIconFile=AppIcon`
- `LSMinimumSystemVersion=14.4`、`LSApplicationCategoryType=public.app-category.utilities`、`NSPrincipalClass=NSApplication`、`NSHighResolutionCapable=true`
- `NSAudioCaptureUsageDescription` 与 `NSMicrophoneUsageDescription` 都必须是非空字符串。前者用于 macOS 14.4+ 的 Core Audio Process Tap 系统音频录制权限提示（「VeyraSub 需要录制系统播放的音频，用于本地实时识别字幕；音频只在本机处理。」）；后者只是随 `sounddevice` 可能触发的麦克风访问提示做信息性声明，App 不会主动申请麦克风权限。

**3) 包内没有识别资源 / GameSub 数据**

- 禁止 `Contents/Resources/data` 及任何以 `Contents/Resources/data/` 开头的条目（这正是工作区 `data/GameSub` 资源的位置）；
- 禁止任何名为 `.distribution` 的目录、名为 `veyrasub-resources.json` 的生成清单、`Contents/Resources/resources/`、`Contents/Resources/manifests/`；
- 任何名称含 `gamesub`（不区分大小写）的条目，只允许位于 `Contents/Resources/runtime/app/gamesub/` 之下；且该目录内不得出现名为 `data` 的目录，路径中 `data` 与 `gamesub` 两级同时出现即判违规；
- 注意区分：`runtime/app/gamesub/` 是 worker **代码**（包含 `veyra_worker.py` 等），允许存在；`data/GameSub` 是**资源数据**，禁止存在。打包脚本从不读取工作区 `data/`。

**4) 仅 macOS 运行时布局**

- `runtime/` 顶层只允许 `bin`、`lib`、`include`、`share`、`app`、`libs`、`runtime-ready.json`；`app/` 下只允许 `gamesub`；`libs` 只能是符号链接，不允许是目录树；
- 运行时内（`site-packages/` 之外）不得出现 `.exe/.dll/.pyd/.msi/.cat/._pth/.bat/.ps1`；`site-packages/` 内只额外禁止 `.pyd` 等（保留 sounddevice universal2 轮子自带的 Windows DLL 文本）；因此 Windows `runtime/` 的 `python.exe`、`DLLs/`、`Lib/`、`tcl/` 等一律被拒；
- 符号链接目标必须是相对路径、不得以 `/` 开头或含 `..`；`runtime/bin/python3` 若为链接必须指向 `python3.12`；`runtime/libs`（若存在）必须指向 `lib/python3.12/site-packages`；
- `runtime-ready.json`：`platform == "macos-arm64"`、`python.version == "3.12.16"`、`python.sha256` 等于固定归档哈希、`wheels` 与脚本中 12 个依赖版本表完全一致。

**5) 架构与 Mach-O**

- 解析 Mach-O 魔数（thin 32/64、fat/fat64）：包内**每一个** Mach-O 文件都必须包含 `arm64` slice；`veyrasub`、`veyrasub-core` 与 `runtime/bin/python3.12` 必须本身是 arm64 Mach-O（拒绝 x86_64-only、脚本占位或损坏文件）；zip 审计对 `.so/.dylib/.bundle` 后缀及 `Contents/MacOS/*`、`runtime/bin/*` 做同样检查（非 Mach-O 的脚本启动器允许）。

**6) 垃圾文件**

- 路径任一段为 `__pycache__`、`.pytest_cache`、`.mypy_cache`、`.ruff_cache`、`.cache`、`.Spotlight-V100`、`.Trashes`、`.fseventsd`、`.AppleDouble`、`__MACOSX`，或文件名 `.DS_Store`、`Thumbs.db`、`desktop.ini`，或后缀 `.pyc/.pyo/.log/.tmp/.part`，一律拒绝（zip 使用 `ditto`，不会带进 `__MACOSX` 等）。

**7) 压缩包与校验和**

- zip 内所有条目必须以 `VeyraSub.app/` 开头、无绝对路径、反斜杠、`..` 或盘符，无重复条目；CRC 自检（`testzip`）通过；符号链接以 zip 链接条目（Unix mode `S_IFLNK`）保存，不得指向包外；
- 先写临时文件 `.<name>.building`，审计通过才 `os.replace` 为最终文件名；随后写 `SHA256SUMS-macos-arm64.txt`（同样先写临时文件再改名）。格式为 `<64位小写十六进制>  <路径>`（两个空格），`shasum -a 256 -c` 与 `verify_macos_release.py --sums` 都可读。
- `verify_macos_release.py --zip ... --sums ...` 额外核对：zip 本身哈希、三个关键成员在 zip 内的哈希、清单中是否有不在包内的成员或未列出的归档名；`--app` 在 macOS 上还会运行 `codesign --verify --deep --strict`。

**8) 打包脚本的平台限制**

- 生成 zip 调用 `ditto`，因此 `package_macos.py` 只在 macOS 上真正打包（非 macOS 时给出明确错误）；`--check-only` 审计与 `verify_macos_release.py --zip` 可在任意系统运行，便于 Windows 侧在收到 Mac 产物后复核。
- 非 macOS 上组装不出 `.icns`（`sips/iconutil` 缺失时会打印跳过信息，不视为错误；macOS 上若图标生成失败同样只警告）。

---

## 七、用户安装与首次运行

**系统要求**：Apple Silicon（M 系列）Mac，macOS 14.4 或更新。不支持 Intel Mac。

**安装**

1. 下载 `VeyraSub-0.6.1-macos-arm64.zip`（可选同时下载 `SHA256SUMS-macos-arm64.txt` 校验：两者放在同一目录，执行 `shasum -a 256 -c SHA256SUMS-macos-arm64.txt`）。
2. 双击 zip 解压得到 `VeyraSub.app`，把它拖进「应用程序」（Applications）文件夹；或命令行 `ditto -x -k VeyraSub-0.6.1-macos-arm64.zip /Applications`（请使用 `ditto` 而不是会丢掉符号链接的普通解压工具）。不要直接在 zip 里运行。
3. 首次打开：在「应用程序」里**右键（或按住 Control 点击）`VeyraSub.app` → 打开**，在弹窗里再点「打开」。macOS 14 上这样即可记住该选择。
4. 若右键打开被拦（macOS 15 Sequoia 及更新版本默认不再提供右键「打开」）：打开「系统设置 → 隐私与安全性」，滚到「安全性」一节，在「已阻止打开 VeyraSub」旁点「仍要打开」，输入密码后再试一次。
5. 或者（家庭/个人机器上更直接）在终端执行：
   `xattr -dr com.apple.quarantine /Applications/VeyraSub.app`，然后正常打开。这只清除下载隔离标记，不修改系统安全设置；若 App 装在别处请替换路径。

**为什么会被拦**：本版本是 **ad-hoc 签名、未经过 Apple 公证（notarization）** 的本地构建，没有 Developer ID。Gatekeeper 对从网上下载的未公证 App 会拦一次；它**不是**坏包或病毒。请不要为此关闭 SIP / Gatekeeper 全局保护；用上面的单应用放行方式即可。`spctl -a -vv VeyraSub.app` 返回 rejected 对 ad-hoc 版本是正常的。

**首次运行时的系统授权**

- 启动识别系统音频时，macOS 14.4+ 会就「系统音频录制」（Core Audio Process Tap）弹出权限提示，文案来自 `Info.plist` 的 `NSAudioCaptureUsageDescription`：「VeyraSub 需要录制系统播放的音频，用于本地实时识别字幕；音频只在本机处理。」请允许，否则只有静音或无声。若误点拒绝：到「系统设置 → 隐私与安全性 → 录屏与系统音频录制」（或对应「音频录制」条目，以当前系统实际显示为准）重新勾选 VeyraSub；部分系统在此之后需要重启该 App。权限提示的具体出现时机与条目名称以真机实测为准。
- `NSMicrophoneUsageDescription` 仅用于当 `sounddevice` 因枚举/打开输入设备而触发系统询问时给出说明；只有用户主动选择音频输入设备时才会采集声音，主流程不申请麦克风权限。

**数据与配置目录**

`~/Library/Application Support/VeyraSub/`（应用首次运行后生成；调试时可用环境变量 `VEYRASUB_APP_DIR` 指定其他应用数据目录，或 `VEYRASUB_INSTALL_DIR` 覆盖安装根）：

```text
~/Library/Application Support/VeyraSub/
  config.json            用户配置（界面/设置页写入）
  logs/                  日志
  data/                  识别资源（用户自备/导入），例如 data/GameSub/... 与资源清单
  runtime/manifests/     按 enabled_kinds 生成的清单（veyrasub-resources.json）
  runtime/instance.json  CLI/设置服务的运行状态（如启用）
  cache/numba/           （若 Rust 侧设置了 NUMBA_CACHE_DIR）numba JIT 缓存
```

**识别资源需用户自备**：本发布包**不含**任何识别资源（`data/GameSub` 及其资源数据/清单），这与 Windows 版本规则一致。请把已有的识别资源目录放到 `~/Library/Application Support/VeyraSub/data/`，或在界面里选择/导入已有资源目录。`VeyraSub.app` 自身的 `Contents/Resources` 是只读安装根，不用于放资源。

---

## 八、开发机构建与首轮验证（在 Mac 上）

以下为主要命令，具体行为（输出格式、可用参数）以实际二进制 `--help` 与后续发布说明为准。

```bash
# 编译（脚本已做同样的事）
cargo build --release --target aarch64-apple-darwin --lib --bin veyrasub --bin veyrasub-core
R=target/aarch64-apple-darwin/release

# 版本与帮助
"$R/veyrasub-core" --version            # 预期 VeyraSub 0.6.1
"$R/veyrasub" --version
"$R/veyrasub-core" --help | head -n 40  # 以实际输出为准

# 运行时 / 设备（--list-devices 只枚举系统音频输出设备并打印 JSON，不启动窗口或服务）
"$R/veyrasub-core" --list-devices --python "$PWD/runtime-macos/bin/python3"
"$R/veyrasub" --list-devices --python "$PWD/runtime-macos/bin/python3"

# App 包内二进制的自检
codesign --verify --deep --strict --verbose=2 dist/VeyraSub.app
codesign -dv --verbose=2 dist/VeyraSub.app
dist/VeyraSub.app/Contents/MacOS/veyrasub-core --version

# 打包与成品校验
bash scripts/build_macos.sh --version 0.6.1
shasum -a 256 -c dist/SHA256SUMS-macos-arm64.txt
python3 scripts/verify_macos_release.py --zip dist/VeyraSub-0.6.1-macos-arm64.zip \
    --sums dist/SHA256SUMS-macos-arm64.txt
python3 scripts/verify_macos_release.py --app dist/VeyraSub.app
```

建议的首轮真机验证顺序：

1. `python3 scripts/setup_runtime_macos.py --dest runtime-macos`：确认下载哈希、12 个依赖安装、worker 导入自检通过，`runtime-ready.json` 生成。
2. `bash scripts/build_macos.sh --version 0.6.1`：确认 cargo 构建、`.app` 组装、逐个 Mach-O 签名与 `codesign --verify --deep --strict` 通过，zip 与校验和生成。
3. `verify_macos_release.py` 两条命令与 `shasum -a 256 -c` 通过。
4. `veyrasub-core --version`、`veyrasub --version`、`--list-devices` 输出正常。
5. 把 zip 拷到另一位置解压（例如 Downloads），右键打开 → 授权系统音频录制 → 确认界面出现、能开始识别；退出后再启动一次。
6. 检查 `~/Library/Application Support/VeyraSub/` 下生成了 `config.json`、`logs/`，以及自己的识别资源被读取。

### 仓库内的定向自动化检查（非全量测试）

`tests/macos_packaging_test.py` 只覆盖本次新增的 macOS 脚本逻辑，用标准库 `unittest`，不需要 Mac：

```bash
python3 tests/macos_packaging_test.py -v        # 或在 Windows: python tests\macos_packaging_test.py -v
```

覆盖内容：Info.plist 渲染与字段/版本校验；依赖与轮子固定表；Mach-O 架构解析（thin arm64 / x86_64 / fat / 非 Mach-O）；路径规则（允许的 worker 代码、被禁的 `data/`、`GameSub*`、`.distribution`、生成清单、Windows 运行时残留、垃圾文件）；用 zip fixture 构造的符号链接条目校验与各类违规变异（泄漏识别资源、x86_64-only Mach-O、版本不符、缺签名、缺必需文件、错误链接目标、顶层多余条目、不安全路径、清单不符、CRC 损坏）；校验和文件格式与 `verify_macos_release.py --zip/--app` 的成功/失败路径；`package_macos.py --check-only` 与平台门禁；`assemble.py` 的白名单复制（不拷 `data/`、排除内部文档与垃圾、拒绝 Windows 运行时、不覆盖陌生的非空 `dist/VeyraSub.app`）；`setup_runtime_macos.py --list/--help` 及非 macOS 主机拒绝；`prune_windows_launchers` 清除 pip 自带 distlib 的 Windows 启动器（`.exe/.pyd/.bat/.ps1` 等）同时保留 macOS 扩展与 sounddevice 的 `.dll`。宿主无法创建符号链接时（Windows 未开开发者模式），目录型用例改用无符号链接的等价 fixture，zip 用例仍覆盖真实链接条目逻辑。

---

## 九、已知限制与排错

**已知限制**

- **未公证**：ad-hoc 签名，无 Developer ID / notarization；首次打开需要右键「打开」/ 系统设置放行/清隔离属性。Gatekeeper 拦截是预期行为；`spctl` 拒绝是正常结果。
- **仅 Apple Silicon、macOS 14.4+**：所有二进制均为 arm64；不支持 Intel Mac、不提供 Universal 包。
- **系统音频权限以实测为准**：Core Audio Process Tap 需要在真机首次运行时授权（`NSAudioCaptureUsageDescription` 已提供）；被拒绝时需到系统设置重新授权；具体提示时机与设置项名称随 macOS 小版本略有差异。
- **没有 Windows WASAPI 回环**：macOS 不安装 `pyaudiowpatch`；gamesub 的非 Windows 平台无回环驱动（需虚拟声卡等录音端点），是否支持取决于系统音频实现与用户选择的输入设备。
- **没有随包原生加速库**：`gamesub` 在 macOS 无 `libgamesub_compat.dylib` 等预编译 arm64 库时自动回退到 numba/Python 实现（`native_compat.py`、`numba` 首次 JIT 需要几秒；建议 Rust 侧将 `NUMBA_CACHE_DIR` 指向可写数据目录的 `cache/numba`，缓存后启动更快）。`GAMESUB_GROUPED_COMPAT` 在非 Windows 上默认关闭 `stream_native` 加速。若需要基于引用指纹（`references` 型）的 police 资源并触发 Opus 解码，会尝试系统 `libopus`（Homebrew `/opt/homebrew/lib/libopus.dylib` 等）；不属于随包依赖，缺失时的行为以 worker 报错为准（当前常用资源包不走这条路径）。
- **图标**：`assets/icons/` 最高 512px PNG，1x/2x 的其余槽位原样使用，`icon_512x512@2x.png`（1024 槽）由 `sips` 从 `app-512.png` 放大生成，可能略软；没有 `sips/iconutil` 时跳过并使用系统默认图标。`AppIcon.icns` 是组装时生成的中间产物，不提交入库。
- **`--python` / 默认路径提示文字**：核心 CLI 帮助里仍写着 Windows 默认 `runtime/python.exe`；macOS 上实际默认是安装根的 `Contents/Resources/runtime/bin/python3`（见 `src/mac/sys.rs`、`src/main.rs`），必要时用 `--python` 显式指定。
- **打包只能在 macOS 上生成 zip**：`ditto`、`codesign`、`sips/iconutil` 均为 macOS 工具；Windows/Linux 上可做审计/校验但不能产出最终 zip。

**排错**

| 现象 | 处理 |
| --- | --- |
| `setup_runtime_macos.py` 报本机不是 macOS/arm64 | 脚本必须在 Apple Silicon Mac 上运行；Windows/Linux 只能 `--list`。 |
| 下载中断 / 读超时 | 重跑同一命令，脚本按 HTTP Range 续传并核对大小与 SHA-256；也可用 `--cache-dir` 指定缓存，或自行下载归档后 `--python-archive <文件>`。哈希不符会直接报错退出，不会继续安装。 |
| `--dest runtime/ 已存在但不是 macOS 运行时` | 这是保护 Windows `runtime/` 的提示；改用 `--dest runtime-macos`（`build_macos.sh` 默认也这样做）。 |
| pip 安装某个轮子失败 | 确认 `python3 scripts/setup_runtime_macos.py --list` 中的版本仍可从 PyPI 获取；若上游删档，需要同时更新 `scripts/macos/common.py` 的固定表（文件名/大小/哈希）与本文。仅支持 CPython 3.12、macOS 12+/14+ arm64（见上表）。 |
| worker 导入报错（如找不到 numpy / msvcrt / pyaudiowpatch） | 先在 Mac 上跑上面的「运行时自检命令」，把完整 traceback 交维护者；macOS 依赖集合按 `docs/MACOS_WORKER_NOTES.md`，不应包含 `pyaudiowpatch`。 |
| `codesign` 报 `code object is not signed at all` | 说明嵌套的 Mach-O（常见于 `lib-dynload/*.so`、site-packages 内 `.so/.dylib`）未签名；重新运行 `python3 scripts/macos/codesign.py --app dist/VeyraSub.app`，不要改用 `--deep` 签名。 |
| 打开时提示「已损坏，无法打开」或「无法验证开发者」 | 确认 zip 用 `ditto`/访达解压（保留符号链接）；然后右键 → 打开 / 系统设置 → 仍要打开，或 `xattr -dr com.apple.quarantine /Applications/VeyraSub.app`。若仍不行，在终端运行 `dist/VeyraSub.app/Contents/MacOS/veyrasub` 或看「控制台」崩溃报告定位。 |
| App 闪退且无界面 | 终端运行 `dist/VeyraSub.app/Contents/MacOS/veyrasub` 看 stderr；检查 `~/Library/Application Support/VeyraSub/logs/`。多为运行时路径或权限问题（`codesign --verify`、`runtime-ready.json` 是否存在）。 |
| `package_macos.py` 审计失败 | 按 stderr 的 `- ...` 列表逐项修复（缺少必需文件、版本/Info.plist 不符、发现 `data/` 或 GameSub 数据、Windows 残留、垃圾文件、Mach-O 无 arm64、符号链接错误等）；不会产生半成品。 |
| 想校验别人给的 zip | `python3 scripts/verify_macos_release.py --zip <zip> --sums <SHA256SUMS-macos-arm64.txt>`，可在 Windows/Linux 运行（只做包内容与哈希校验，不验证签名本身）。 |
