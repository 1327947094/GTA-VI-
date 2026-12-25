# VeyraSub 应用图标

深墨蓝圆角底 + 暖金渐变「V」+ 两条短字幕线。用于 exe 文件图标、窗口/任务栏图标与托盘图标。

## 设计

- **底**：深墨蓝竖向渐变 `#1C2C47 → #101B2E → #080D17`（由 `src/gui/theme.rs` 的
  `BG_TOP #080B12` / `BG_BOTTOM #0D121C` 提亮为墨蓝），外加一圈 2.6 单位的细描边高光
  和极淡的琥珀内辉光，避免在深色任务栏上糊成黑块。
- **V**：粗壮的几何 V（顶部宽 288、高 248，笔画向下略收），暖金竖向渐变
  `#FFE0A6 → #FFC15A → #F0B04A`（`AMBER_TEXT` / `AMBER #FFC15A` / `AMBER_PRESSED` 邻近色）。
- **字幕线**：主字幕线 `#FFE0A6 → #FFC15A → #F1AE45` 横向渐变，宽 192、厚 32；
  次字幕线黄铜色 `#D4A862`，宽 128、厚 32。两条线在 512 画布上按 32 单位对齐
  （`y = 352..384`、`y = 416..448`），所以 16 px 时正好落在第 11 行（亮）与第 13 行（暗铜），
  中间留 1 px 暗缝，小尺寸仍能分辨两条线，而不是糊成一块。

## 文件

| 文件 | 说明 |
| --- | --- |
| `app.svg` | 矢量源文件，512 × 512 viewBox，透明背景 |
| `app-16.png` … `app-256.png` | 各尺寸透明 RGBA 位图；`app-256.png` 可直接作预览 |
| `app-512.png` | 2× 预览图 |
| `app.ico` | 多尺寸图标：16/24/32/48/64/128 为 32 位 DIB（含 AND mask），256 为 PNG 压缩帧 |
| `generate.py` | 纯标准库生成器（同几何/渐变写入 SVG → SDF 抗锯齿栅格化 → PNG + ICO），不依赖 Pillow |
| `README.md` | 本说明 |

配色/几何/渐变的唯一数据源是 `generate.py` 顶部的常量；重新生成：

```powershell
cd VeyraSub
.\runtime\python.exe assets\icons\generate.py
```

脚本用内置 `runtime\python.exe` 即可运行（6 秒左右），会同时重写 `app.svg`、8 张 PNG 与 `app.ico`。
`app.ico` 是 `build.rs` 的嵌入输入，重新生成后下次 `cargo build` 会自动重跑构建脚本并重新链接 `veyrasub.exe`。

## exe 嵌入（`build.rs`）

1. 读取 `assets/icons/app.ico`，解析 ICONDIR / ICONDIRENTRY。
2. 在 `OUT_DIR` 写出标准 Win32 `.res`：`veyrasub_icon.res`
   - 7 个 `RT_ICON`（类型 3）条目，资源 id `1..=7`，负载原样取自 ICO 帧（前 6 个 DIB，最后 1 个 PNG）；
   - 1 个 `RT_GROUP_ICON`（类型 14）条目，资源 id `1`，`GRPICONDIR` / `GRPICONDIRENTRY`（每个 14 字节）指向上面的图标 id；
   - `.res` 头部语言 `0x0409`，以 32 字节空 `RESOURCEHEADER` 结尾；每个条目 4 字节对齐。
3. 用 MSVC 自带的 `cvtres.exe` 把 `.res` 转成 COFF 目标文件 `OUT_DIR/veyrasub_icon.obj`。
   > 实测本机 `link.exe` 不接受裸 `.res` 直接作为输入（报 `LNK1136: invalid or corrupt file`，
   > 即使文件本身能被 `cvtres.exe` 正常转换）。`cvtres.exe` 与 `link.exe` 同目录随 MSVC 工具链安装，
   > 因此由构建脚本显式完成这一步。
4. `println!("cargo:rustc-link-arg-bin=veyrasub={obj}")` —— 只作用于 GUI 二进制 `veyrasub`；
   `veyrasub-core` 不接收该目标文件，PE 中没有资源目录。
5. `cargo:rerun-if-changed=build.rs` 与 `cargo:rerun-if-changed=assets/icons/app.ico`。

`cvtres.exe` 的查找顺序：环境变量 `CVTRES` → `PATH` → `vswhere.exe`
（`Microsoft.VisualStudio.Component.VC.Tools.x86.x64`）→ `%ProgramFiles(x86)%` / `%ProgramFiles%` 下的常规 VS 安装目录
（2022/2019/2017，Community/Professional/Enterprise/BuildTools，取最新 MSVC 版本）。可用 `CVTRES` 显式覆盖。

构建：`cargo build --release --offline`（或 `--bin veyrasub`）。构建脚本会打印一条
`cargo:warning=... embedded app icon ... (7 image(s), 120868 bytes .res, 122040 bytes .obj)` 作为提示。

## 运行时 API（`src/gui/icon.rs`）

```rust
pub const APP_ICON_RESOURCE_ID: u32 = 1;

/// 从当前模块的嵌入资源组图标（id 1）加载 size × size 像素的 HICON。
/// 失败或 size <= 0 时返回 HICON::default()（空句柄）。
pub fn load_app_icon(size: i32) -> windows::Win32::UI::WindowsAndMessaging::HICON
```

实现：`GetModuleHandleW(None)` 取当前模块 `HINSTANCE`，`LoadImageW(Some(module),
MAKEINTRESOURCEW(1), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)`。返回的 `HICON` 归调用方所有，
不再使用时用 `DestroyIcon` 释放。`src/gui/mod.rs` 中只新增了 `pub mod icon;`。
（`load_app_icon_default()` 未提供：窗口/托盘各自已有 DPI 感知的尺寸计算，直接调用
`load_app_icon(size)` 即可。）

## 已做验证（2026-12-25）

- `cargo check --offline --bin veyrasub` → `Finished`，退出码 0；`build.rs` / `icon.rs` 无编译警告。
- `cargo build --release --offline` → `Finished`，退出码 0；`veyrasub.exe` 重新链接。
- `cvtres.exe /nologo /machine:x64 /out:... veyrasub_icon.res` 单独运行退出码 0。
- 自写 PE 资源遍历（读取 DOS/PE 头 → `.rsrc` 节 → 3 层资源目录）：
  - `veyrasub.exe`：`.rsrc` 121032 字节；8 个资源 = `RT_ICON` id 1..7（1128 / 2440 / 4264 / 9640 /
    16936 / 67624 / 18443 字节，最后一个是 PNG 帧）+ `RT_GROUP_ICON` id 1（104 字节，count=7，
    16/24/32/48/64/128/256，全部 32 bpp，指向 id 1..7）。`cvtres` 把语言规范为中性 `0x0000`，按 id 加载正常。
  - `veyrasub-core.exe`：`resource_dir_rva = 0x0, size = 0`，无资源目录。
- Windows API 提取（PowerShell + `System.Drawing`）：
  - `ExtractIconExW(exe, -1, …)` → 1 个图标；`ExtractIconExW(exe, 0, …)` 返回 2 个句柄：
    large 32×32、small 16×16；`[System.Drawing.Icon]::ExtractAssociatedIcon(exe)` → 32×32。
    保存出的 32×32 / 16×16 位图与 `app-32.png` / `app-16.png` 逐像素差为 0。
  - `PrivateExtractIconsW(exe, 0, s, s, …)` 对 s = 16/24/32/48/64/128/256 全部返回 1 个图标，
    尺寸与请求一致，resourceId 分别为 1..7，提取位图与对应 `app-s.png` 逐像素差为 0
    （证明 256 的 PNG 帧也可被 Windows 正常解码）。
- Pillow 12.3 校验：`app.ico` 帧 = 16/24/32/48/64/128/256，逐帧与 `app-s.png` 逐像素一致；
  所有 PNG 为 RGBA、尺寸正确、角点 alpha=0；`app.svg` 可被 XML 解析。
- 增量化：只改 `app.ico` 时间戳后 `cargo build --release --offline` 会重跑构建脚本并重链
  `veyrasub.exe`；连续无改动构建为 0.06 s 的 fresh 构建。
