# macOS worker 兼容性审计（gamesub / veyra-worker）

> 本文保留早期兼容性审计记录。当前版本已移除 Numba、llvmlite 和 JIT 缓存配置，依赖及构建步骤以 [macOS 构建说明](BUILD_MACOS.md) 为准。

范围：`runtime/app/gamesub/**`（随包副本，macOS 补丁基准）与
`vendor/Veyra-LocalizationPlus/scripts/gamesub/python/gamesub/**`（仅同步两份都存在的文件）。
未改动 Rust、Cargo、`scripts/setup_runtime*.py`；未向 `runtime/app` 加入任何识别资源/模型/数据。

## 结论

worker 在 macOS（arm64，python-build-standalone CPython 3.12）上可以启动：
`python -m gamesub --resources <filtered manifest> --language zh-Hans veyra-worker`
在 `PYTHONPATH=<runtime>/app`（或 site-packages 的 `_veyrasub_gamesub.pth`）下可 import `gamesub`；
默认路径不依赖 `pyaudiowpatch`，`msvcrt` / `audio` / 原生库查找均已有平台守卫。唯一需要补的
是 police 隔离发现子进程的依赖搜索路径（本文件“改动”一节）。

## 已就绪的 Windows-only 点（两份副本均有，无需再改）

| 位置 | 现状 |
| --- | --- |
| `runtime/app/gamesub/veyra_worker.py:87` | `_clock_us()`：win32 用 `time.perf_counter_ns`，其余（含 darwin）用 `time.monotonic_ns`。协议 PTS 只用这个函数；其余 `perf_counter` 仅做耗时统计。 |
| `runtime/app/gamesub/veyra_worker.py:829-831` | `msvcrt.setmode` 仅在 `sys.platform == 'win32'` 下导入/调用；POSIX stdin/stdout 本来就是二进制。`_read_exact`/`_read_frame`（51-81）走 `os.read(fd, …)`；`_write`（91-92）是 `print(json.dumps(...allow_nan=False), flush=True)`，默认 `ensure_ascii` → 纯 ASCII NDJSON + `\n`。`run()` 捕获 `BrokenPipeError`/`Exception`（856-860）。 |
| `runtime/app/gamesub/_police_discovery_child.py:19-22` | `msvcrt` 只在 win32 导入；子进程 stdout 走 `sys.stdout.buffer`，日志改到 stderr。 |
| `runtime/app/gamesub/audio.py:25-32` | `_loopback_driver()` 先判平台：非 win32 直接 `RuntimeError('扬声器回环采集需要 Windows；其他平台请选择虚拟声卡的录音端点')`，之后才 `import pyaudiowpatch`。`devices()`/`AudioInput`（36、76）才懒导入 `sounddevice`，loopback 枚举仅 win32（42）。worker 模式完全不调用 `audio.py` 的采集函数（只 `from .audio import AudioInput, devices` 这一行模块级导入，模块顶层只依赖 numpy）。 |
| `runtime/app/gamesub/native_compat.py:52-66` | `_load_library()` 按 `sys.platform` 取 `gamesub_compat.dll` / `libgamesub_compat.dylib` / `.so`；文件不存在返回 `None` → `analyzer_loops()` 回退到 `police_landmark_fast`（numba）。文件存在但 `CDLL`/ABI 失败会抛 `NativeCompatError`（不回退）。 |
| `runtime/app/gamesub/npc_native.py:57`、`:233-244` | 仅 win32 查 `sqlite3.dll`；非 win 用 `_sqlite3.__file__`（只在有原生后端时使用）。原生后端为 `None` 时回退 `CompactLibrary`/`Library`。 |
| `runtime/app/gamesub/stream_native.py:32`、`stream_provider.py:29-34` | darwin 库名 `libgs_stream_native.dylib`；`GAMESUB_GROUPED_COMPAT` 未设置时非 win32 默认 `'0'` → `configured_provider()` 返回 `None` → `MultiEngine` 走原版 Python 发现（`multi.py:765-793`），完全不启动 `police_discovery_process`。 |
| `runtime/app/gamesub/police_discovery_process.py:161-162` | `CREATE_NO_WINDOW`/`BELOW_NORMAL_PRIORITY_CLASS` 仅 win32；子进程 `Popen(..., bufsize=0)` 其余平台通用。 |
| `runtime/app/gamesub/police_fingerprint.py:51-58` | OpusDecoder：win32 查同目录 `opus.dll`，否则 `ctypes.util.find_library('opus')`，mac 另回退 `/opt/homebrew/lib/libopus.dylib`。只在 `references` 型 police 资源（`target_fingerprint.py:125-127`）用；当前四包用 `templates`/`spectral_templates`，不走这里。 |
| `runtime/app/gamesub/resource_updates.py:467-473` | `tasklist.exe` 仅在 `os.name == 'nt'` 下调用（更新 CLI，worker 不调用）。 |
| `runtime/app/gamesub/update_manager.py:128-132` | `libcrypto-3.dll` 只在 `verify()`；`update_manager` 仅被更新/排队 CLI 在函数内懒导入，**不在 worker 启动 import 链**。 |

导入链（worker 启动必经）：`__main__` → `config`、`audio`（numpy）、`subtitle_updates`、`resource_updates`
→ `prepare_resources`/`update_workflow`/`update_assets`/`recognition_offers`/`resource_files`（均标准库，
`numba` 在 `prepare_resources` 函数内懒导入）→ `veyra_worker` → `fingerprint`（numpy/scipy）、`live`、
`web`；`resources` 与 `multi` 在 `_serve_resources` 内懒导入。全包无 `winreg`/`windll`/`winsound`/`win32*`/`torch`；
`srt`/`webvtt` 只在 `subtitles.py`、`soundfile` 只在 CLI/live、`psutil` 只在 `benchmark.py`。
无 `multiprocessing`、无 `signal`、无 `os.chdir`/`os.startfile`/`where`/注册表。

## 改动（两份副本相同）

`runtime/app/gamesub/police_discovery_process.py` 与
`vendor/Veyra-LocalizationPlus/scripts/gamesub/python/gamesub/police_discovery_process.py`，函数 `_dependency_roots()`，
新增 123-128 行：

```python
    if sys.platform != 'win32':
        # Bundled macOS/Linux interpreters (python-build-standalone) keep their
        # wheels in their own site-packages instead of a libs/ next to the app.
        import sysconfig
        paths = sysconfig.get_paths()
        candidates += [Path(paths[name]) for name in ('purelib', 'platlib') if paths.get(name)]
```

原因：`_DiscoveryProcess.__init__`（`police_discovery_process.py:132` 起，子进程命令在 157-158 行）用 `sys.executable -I -S -u -B` 启动子进程；
`-I -S` 不读 `PYTHONPATH`/site-packages，子进程只拿到 `--app` 和 `_dependency_roots(app)` 给的目录。Windows 布局是
`runtime/libs`；macOS（python-build-standalone）依赖装在 `runtime/lib/python3.12/site-packages`，原先只剩
`app.parent/'libs'` 与 `sys.executable.parent.parent/'libs'` 两个候选，若 runtime 根没有 `libs` 符号链接，子进程会
`import numpy` 失败。现在非 win32 追加 `sysconfig.get_paths()` 的 `purelib`/`platlib`（存在才加入、resolve 去重）；
win32 完全不进入该分支，候选与返回值不变。该路径仅在 `GAMESUB_GROUPED_COMPAT=process` 时触发；mac 默认 `'0'`。

## 给 lead 的 Rust 侧环境变量（`src/worker.rs`）

现状（已具备，确认可用）：`PYTHONUTF8=1`、`PYTHONIOENCODING=utf-8`、`PYTHONUNBUFFERED=1`（全平台）；
macOS：`PYTHONDONTWRITEBYTECODE=1`、`PYTHONPATH=<runtime>/app`（目录存在时）。
- `.env("PYTHONPATH", format!("{}/app", runtime))` 没有问题：`python -m gamesub` 走普通 `sys.path`，`gamesub/__main__.py` 可被找到；
  `_police_discovery_child.py` 用 `-I -S` 忽略 `PYTHONPATH`，但自己把 `--app <runtime>/app` 插入 `sys.path`，不冲突。
- 只读 `.app` 内的 `__pycache__`：CPython 导入时写字节码失败是静默忽略（`importlib` 捕获 `OSError`），`PYTHONDONTWRITEBYTECODE=1` 是双保险。
- 建议新增（仅 macOS）：`.env("NUMBA_CACHE_DIR", app_dir.join("cache").join("numba"))`（`app_dir` 即可写数据目录，numba 会自行
  `makedirs`）。它不是 `PYTHON*` 变量，`-I -S` 子进程也继承。
  worker 默认路径会经 `police_fingerprint.fast_analyzer` → `native_compat.analyzer_loops`（无 dylib）→ `police_landmark_fast` 的 4 个
  `@njit(cache=True)`（6/35/56/77 行）。numba 0.68.1 的缓存定位顺序：`NUMBA_CACHE_DIR` → 源文件旁 `__pycache__` → 用户级
  `~/Library/Caches/numba`。只读 `.app` 时 in-tree 失败会自动落到用户级缓存，通常不崩；但若 `HOME` 不可写/被沙箱限制且未设
  `NUMBA_CACHE_DIR`，装饰器在 import 期会抛 `RuntimeError: cannot cache function ... no locator available`。显式设置最可控。
  （首次 JIT 编译会占几秒；缓存写入数据目录后后续启动免编译。）
- 可选：`GAMESUB_OBS_PORT=0` 可关闭 worker 内 127.0.0.1:8765 的 OBS 字幕 HTTP 服务（`veyra_worker.py:199-213`，默认开启，
  端口被占/非法时只打印 `GameSub OBS disabled` 并继续，不影响识别）。

**时钟契约（给 audio-mac / lead）**：mac 的 `qpc_now_us()` 必须是绝对 `clock_gettime(CLOCK_MONOTONIC)` 微秒（与 CPython
`time.monotonic_ns()//1000` 同一时基），不能是 `Instant::now()`/进程启动起的相对值；当前 `src/mac/audio.rs:34-36` 是占位 `0`。

## 依赖（PyPI）

`vendor/.../scripts/gamesub/requirements.txt`：`numpy>=1.26,<3`、`scipy>=1.12,<2`、`soundfile>=0.13,<1`、
`sounddevice>=0.5,<1`、`PyAudioWPatch>=0.2.12.9,<0.3; sys_platform == "win32"`、`srt>=3.5,<4`、`webvtt-py>=0.5,<1`、`psutil>=6,<8`。
Windows 运行时实际 pin（`scripts/setup_runtime.py:77-91`）与 mac 应一致的对齐清单（不含 pyaudiowpatch）：

| 包 | 版本 | worker 启动/识别是否必需 |
| --- | --- | --- |
| numpy | 2.5.5 | 必需 |
| scipy | 1.18.1 | 必需 |
| numba | 0.68.1 | 必需（mac 无 `libgamesub_compat.dylib` 时的 peak/pair 循环） |
| llvmlite | 0.50.0 | 必需（numba 依赖） |
| typing_extensions | 4.16.0 | numba/llvmlite 依赖 |
| sounddevice | 0.5.6 | 仅 `listen`/`devices`/`AudioInput`（worker 不 import） |
| soundfile | 0.14.0 | 仅 CLI/live/target references 缓存写；worker 默认不 import |
| psutil | 7.2.2 | 仅 `benchmark.py` |
| srt | 3.5.3 | 仅 `subtitles.py`（cues 等 CLI） |
| webvtt-py | 0.8.0 | 仅 `subtitles.py` |
| cffi | 2.1.1 | sounddevice 依赖 |
| pycparser | 3.12 | cffi 依赖 |
| ~~pyaudiowpatch~~ | — | **仅 Windows**，导入已被平台守卫，无 pip 包硬依赖它 |

## 定向验证（Windows 上实跑 `runtime/python.exe` 3.12.10）

- `py_compile`：改动后的两份 `police_discovery_process.py` 均通过（cfile 写到 `.cache/qa/worker_mac_audit/`，未在包目录产生 pyc）。
- 哈希：runtime 与 vendor 两份改后文件 SHA-256 相同（`20B989B5…78DF0A`）。
- 定向脚本 `.cache/qa/worker_mac_audit/verify_worker_mac.py`：14/14 通过 —
  import `gamesub`（来自 runtime/app）；win32 `_clock_us` 是 `perf_counter_ns` 基准；把 `sys.platform` 改成 `'darwin'` 后
  `_clock_us` 等于 `time.monotonic_ns()//1000`（实测 delta 0µs）；darwin 下 `audio._loopback_driver()` 抛可读
  `RuntimeError` 且全程未 import `pyaudiowpatch`；`os.pipe()` 上 `_read_frame` 正确解析 AUDIO 帧、EOF 返回 `None`；
  `_write` 输出单行 ASCII 转义 JSON（含中文也安全）；win32 `_dependency_roots` 结果仍只有 `runtime/libs`；伪 darwin +
  `sysconfig.get_paths()` 返回临时 site-packages 时被追加，win32 分支不调用 sysconfig。
- import 链 smoke：`gamesub`、`veyra_worker`、`multi`、`resources`、`web`、`audio`、`police_discovery_process`、
  `compat_group`、`npc_native`、`stream_provider`、`resource_updates`、`subtitle_updates`、`police_landmark_fast`、
  `native_compat` 共 14 模块全部 import 成功；numba 0.68.1 / llvmlite 0.50.0 / numpy 2.5.5 / scipy 1.18.1；
  `pyaudiowpatch` 不在 `sys.modules`；`import veyra_worker` 不会急切导入 numba。
- `runtime/python.exe -m gamesub --help` exit 0；`runtime/python.exe -I -S -u -B runtime/app/gamesub/_police_discovery_child.py
  --app runtime/app --dependency-root runtime/libs` 空 stdin 下 exit 0、无输出。
- 未跑任何真实识别/模型推理（无 Mac、无音频），未跑仓库 e2e/gui/protocol 套件。

## 仍需真实 Mac 验证的残余风险

1. 真实 darwin `sys.platform`/POSIX `os.read`/`time.monotonic_ns` 行为（本次是 Windows 上模拟分支逻辑 + 通用 pipe 测试）。
2. Rust 侧 `qpc_now_us` 与 Python `_clock_us` 同源（`CLOCK_MONOTONIC` 绝对 µs）；若错位，`_Stream.window` 的年龄/未来窗口
   判定（`MAX_AUDIO_AGE_US`/`MAX_FUTURE_US`）会丢帧或延迟。
3. 真实资源加载：`runtime/manifests/veyrasub-resources.json` 为绝对路径（`src/manifest.rs` 重写）；当前四包均为
   compact / police_unified(templates+spectral)，不依赖 Opus/libopus。`references` 型旧资源包在 mac 需要 libopus
   （Homebrew `/opt/homebrew/lib/libopus.dylib` 已在 `police_fingerprint.py:55` 回退列表中，否则 `RuntimeError('Preparation requires libopus')`）。
4. numba 首次 JIT 在 arm64 + 只读 `.app` 下实际编译时长与缓存位置；建议按上文设 `NUMBA_CACHE_DIR`。
5. 若打包把依赖装进 `runtime/lib/python3.12/site-packages` 而未在 runtime 根放 `libs` 符号链接：默认路径仍可 import，
   只有 `GAMESUB_GROUPED_COMPAT=process` 子进程依赖本次 `sysconfig` 回退命中（packaging-mac 计划加 `libs` 符号链接，双保险）。
6. 原生加速库不在本次 bundle 中（`libgamesub_compat.dylib`/`libgs_stream_native.dylib` 均无：走纯 Python+numba 回退，mac 默认
   `GAMESUB_GROUPED_COMPAT` 未启用 process，`GAMESUB_STREAM_INDEX` 未设）。若未来放入存在但 ABI 不匹配的 dylib，
   `native_compat` 会抛 `NativeCompatError` 而不回退。
7. `update_manager.verify()` 的 `libcrypto-3.dll` 仅影响手动更新 CLI，不在 worker 路径；如需在 mac 用更新命令需另行适配。

## 副本漂移（本次之前已存在，未做同步）

以 `runtime/app/gamesub`(65 个 .py) vs `vendor/.../gamesub`(64 个 .py) 全量哈希比较：
runtime 独有 `continuity.py`；仅 6 个同名文件内容不同（runtime 含 VeyraSub 本地补丁，vendor 较旧）：
`live.py`(20899 vs 19850B)、`multi.py`(54314 vs 47630B)、`music.py`(14582 vs 5258B)、`resources.py`(20531 vs 20459B)、
`tracker.py`(6726 vs 5699B)、`veyra_worker.py`(42496 vs 40845B)；其余 58 个文件哈希一致。本次仅同步改动
`police_discovery_process.py` 到两份。macOS 打包以 `runtime/app/gamesub` 为源（lead/packaging-mac 决定）。
