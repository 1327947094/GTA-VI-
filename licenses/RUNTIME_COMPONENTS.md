# VeyraSub 运行时组件与许可

`runtime/` 由 `scripts/setup_runtime.py` 按下面固定的版本从 PyPI / python.org
安装（SHA-256 全部校验）。许可文件随 wheel 原样保留在 `runtime/libs` 的
`*.dist-info` 或包目录中，本文件只是索引；各包的完整许可正文以对应文件为准。

- Python：**3.12.10 embeddable (win64)** — PSF-2.0；`runtime/LICENSE.txt`（36,874 字节，嵌入包自带，含 Python 及捆绑组件）
  - 来源：<https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip>
  - SHA-256：`4acbed6dd1c744b0376e3b1cf57ce906f9dc9e95e68824584c8099a63025a3c3`
- 随附 Tcl/Tk：**8.6.15**（Windows tkinter 后端，来自 python.org 的官方组件 `tcltk-3.12.10-amd64.msi`，3,584,000 字节）
  - 来源：<https://www.python.org/ftp/python/3.12.10/amd64/tcltk.msi>
  - SHA-256：`55c96ffad69b1c834aa52e11b9ce41637a178ba6ad6607e83956044834276e2a`
  - `setup_runtime.py` 用 ctypes 调用 `msi.dll` 读取 MSI 的 `_Streams` → `cab1.cab`，再由 Windows 自带 `expand.exe` 展开，按 MSI 的 File/Component/Directory 表筛选出 tkinter 运行时文件（`DLLs/_tkinter.pyd`、`tcl86t.dll`、`tk86t.dll`、`zlib1.dll`，`Lib/tkinter`，`tcl/tcl8.6`、`tcl/tk8.6`、`tcl/tcl8`、`tcl/dde1.4`、`tcl/reg1.3`，共 949 个文件 / 8,390,594 字节，其中包括 `runtime/tcl/tcl8.6/license.terms`）。不含 Tk 的 demos、tix8.4.3、nmake 等开发文件；`runtime-ready.json` 的 `tcltk` 字段记录版本、来源 MSI 哈希、文件数与字节数。
  - Tcl 许可：`licenses/TCL-LICENSE.txt`（2,255 字节，SHA-256 `c0a69a2bfd757361ec7e6143973b103c90409316b49e9c88db26ad6388e79f16`）来自 Tcl core-8-6-15 标签的 `license.terms`（<https://github.com/tcltk/tcl/blob/core-8-6-15/license.terms>；MSI 本身不带 Tcl 的许可文件）。`setup_runtime.py` 把它放到 `runtime/tcl/tcl8.6/license.terms`。
  - Tk 许可：`licenses/TK-LICENSE.txt`（2,307 字节，SHA-256 `0d1e4405f6273f091732764ed89b57066be63ce64869be6c71ea337dc4f2f9b5`）来自 MSI 内 `tk8.6/license.terms`；运行时保留在 `runtime/tcl/tk8.6/license.terms`。

## 固定 PyPI 组件（版本与 `setup_runtime.py` 的 `WHEELS` 一致）

| 组件 | 版本 | 许可（METADATA 声明） | 运行时内保留的许可文件（相对 `runtime/libs/`） |
|---|---|---|---|
| cffi | 2.1.1 | MIT-0 | `cffi-2.1.1.dist-info/licenses/LICENSE` |
| numpy | 2.5.5 | BSD-3-Clause AND 0BSD AND MIT AND Zlib AND CC0-1.0 | `numpy-2.5.5.dist-info/licenses/LICENSE.txt` 及同目录 16 个随附第三方许可文件 |
| psutil | 7.2.2 | BSD-3-Clause | `psutil-7.2.2.dist-info/LICENSE` |
| pycparser | 3.12 | BSD-3-Clause | `pycparser-3.12.dist-info/licenses/LICENSE` |
| scipy | 1.18.1 | BSD-3-Clause（License 字段为 BSD 正文） | `scipy-1.18.1.dist-info/LICENSE.txt`；另保留 `scipy/fft/_duccfft/LICENSE.md`、`scipy/integrate/LICENSE_DOP`、`scipy/spatial/qhull_src/COPYING_QHULL.txt`、`scipy/_lib/_uarray/LICENSE` |
| sounddevice | 0.5.6 | MIT | `sounddevice-0.5.6.dist-info/licenses/LICENSE`；`_sounddevice_data/portaudio-binaries/README.md`（随包 PortAudio 二进制说明） |
| soundfile | 0.14.0 | BSD-3-Clause（"BSD 3-Clause License"） | `soundfile-0.14.0.dist-info/LICENSE`；`licensing/license_notes.md`；`_soundfile_data/COPYING`（LGPL-2.1 正文） |
| srt | 3.5.3 | MIT | `srt-3.5.3.dist-info/LICENSE`（由 sdist 的 `LICENSE` 解出）；`srt-3.5.3.dist-info/METADATA` 来自 sdist 的 `PKG-INFO` |
| typing-extensions | 4.16.0 | PSF-2.0 | `typing_extensions-4.16.0.dist-info/licenses/LICENSE` |
| webvtt-py | 0.8.0 | MIT | `webvtt_py-0.8.0.dist-info/licenses/LICENSE` |
| pyaudiowpatch | 0.2.12.9 | Apache-2.0 | `pyaudiowpatch-0.2.12.9.dist-info/licenses/LICENSE.txt` |
| numba | 0.68.1 | BSD-2-Clause（License: BSD） | `numba-0.68.1.dist-info/licenses/LICENSE`、`numba-0.68.1.dist-info/licenses/LICENSES.third-party` |
| llvmlite | 0.50.0 | BSD-2-Clause AND Apache-2.0 WITH LLVM-exception | `llvmlite-0.50.0.dist-info/licenses/LICENSE`、`llvmlite-0.50.0.dist-info/licenses/LICENSE.thirdparty` |

### 说明

- `srt==3.5.3` 只发布 sdist（无 wheel）。`setup_runtime.py` 从带 SHA-256 校验的
  `srt-3.5.3.tar.gz` 中解出纯 Python 的 `srt.py` 与 `LICENSE`，并用 sdist 的
  `PKG-INFO` 建立 `srt-3.5.3.dist-info`，因此 `importlib.metadata.version("srt")`
  也可用。安装时未包含 `srt_tools` 与测试（它们不是 worker 的依赖）。
- `sounddevice` 与 `soundfile` 必须使用 `win_amd64` wheel：它们分别自带
  PortAudio 与 libsndfile 的 DLL。`-any` wheel 只有纯 Python 文件，无法加载。
  soundfile 自带的 `licensing/license_notes.md` 列出了 libsndfile 中各编解码库
  的许可（libFLAC/libogg/libopus/libvorbis 为 BSD-3-Clause，libmp3lame 为
  LGPL-2+，libmpg123 为 LGPL-2.1），`_soundfile_data/COPYING` 为 LGPL-2.1 正文。
- `numba`、`llvmlite` 的随附第三方许可文件已按 wheel 原样保留。
- 上游 `Veyra-LocalizationPlus`（GPL-3.0）的许可证在
  `licenses/Veyra-LocalizationPlus-GPL-3.0.txt`，第三方声明在
  `licenses/THIRD_PARTY_NOTICES.md`。`runtime/app/gamesub` 是
  `vendor/Veyra-LocalizationPlus/scripts/gamesub/python/gamesub` 的未修改副本，
  其中 `vendor/LICENSE-audfprint` 也随副本保留。
- 字体 Noto Sans SC 为 SIL OFL 1.1，详见 `licenses/NotoSansSC-OFL.txt` 与
  `licenses/FONT_SOURCE.md`。

来源：PyPI 项目页 `https://pypi.org/project/<name>/<version>/`（wheel METADATA
与随附许可文件）；版本 pin 来自上游 `scripts/gamesub/stage_runtime.py`。
