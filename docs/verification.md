# VeyraSub 0.6.1 验证记录（最终冻结）

日期：2026-12-25。**状态：最终冻结（0.6.1，可打包）。** 最终交付二进制见 §1；本轮只对相关改动做定向验证与 QA 真实渲染/root smoke，以及候选 zip 解压件的最小真实启动核对（`qa061_pkg_smoke.py` 11/0，仅启动/停止/退出与自带 runtime，不含真实音频识别），不是全量验收。0.6.1 在开发过程中经历过两轮 QA 缺陷修复（17:00:26 初始候选核心 → 17:08:11 第一轮修复 → 17:27:53 最终自适应字号修复）；**发布与交付只使用 §1 的最终二进制**，旧候选哈希与中间数字仅作历史记录。发布包由 Lead 在本文档定稿后生成，zip 自身的大小/SHA-256 与打包记录登记在 `dist\` 旁车文件中，不在包内文档写 zip 自身的 SHA（避免自引用）；下方“VeyraSub 0.6.0 验证记录（历史归档）”及更早内容只作旧版本历史。

## 1. 最终冻结二进制

| 产物（相对 `VeyraSub`） | 字节 | 修改时间（本地） | SHA-256 |
| --- | ---: | --- | --- |
| `VeyraSub.exe`（应用根目录，桌面入口） | 1,060,352 | 2026-12-25 17:00:26 | `E6FCE0BDAEF0B1CE82E897E0E0546276283D4A033E9404DC69DCB505CBAA3915` |
| `bin\veyrasub-core.exe`（识别核心，最终修复重建） | 905,216 | 2026-12-25 17:27:53 | `CE429F49D39DE250920B8FAE22DAEADF5048B1A60352E727DE5C2DFF5AB0A504` |

- **最终核心的源码改动（仅 `src\overlay.rs` / `src\music.rs`，Lead 2026-12-25 17:33 回报）：**
  1. `build_lyric_blocks` 逐槽保留 `None` 占位，最后一个槽位的隐藏规则不再挤掉或错位聚焦句；
  2. `finish_roll` 在旋转并追加后，按当前活跃快照补齐尚未预载的空槽，截断窗口滚完不缺下一句；
  3. `draw_music` 自适应字号：按 buffer 各槽位角色在静止/滚动目标布局下的名义单行高度（焦点有译文时加 pair gap；邻句按主行 ×0.72；`None` 不占高；滚动时也为滚动后的目标槽位预留）统一缩小字号、pair gap 与角色 gap，下限为基准的 **0.34（34%）**，缩小时保留 0.5% 亚像素余量。字号只依角色与几何决定，**不依折行高度**；超宽仍折行，默认 N=3 不因折行而缩字号。
- **默认布局下的实测/报告值：** 默认 `1270×300`、字号 36 时，N=1 与 N=3 的字号保持 1.0，N=5 约 0.925，N=7 约 0.693；区域高 520 时 N=5、N=7 字号均为 1.0。这些是 QA 真实渲染与 Lead 回报的具体场景值，不代表任意高度/字号/DPI 组合下的固定比例。
- 根 `VeyraSub.exe` 未重新构建（仍为 17:00:26 的 1,060,352 字节版本）；核心由最终修复后源码重建为 17:27:53 的 905,216 字节版本。`Cargo.toml` 版本 `0.6.1`；`launcher.py`、`启动字幕.bat`、`build.ps1` 本轮未改；旧 `bin\veyrasub.exe` 是遗留文件，不属于 0.6.1 发布物。
- **历史候选（已作废，不是发布物）：** 17:00:26 初始候选核心 `bin\veyrasub-core.exe` 为 902,656 字节 / mtime 16:36:14 / SHA-256 `E1B4C776AD6000828DE89439523268FD053C81EBF722E88ECA3CC667ADD56F16`（QA 真实渲染发现歌词槽位含 `None` 时错位/丢当前句、滚动结束未补入下一句）；17:08:11 第一轮修复核心为 903,168 字节 / SHA-256 `368F31DC23A7AA4E72DEF7BFB8A06F4ACE34DC2A549CCC84C133B1524B3888D9`（随后 QA 真实渲染又暴露默认高度下 N=5/N=7 字号/容量问题，由最终自适应字号修复取代）。两者均不得用于发布。
- **随包 worker 与 runtime 的交付边界：** 发布包只含已验证的 runtime——以 0.6.0 官方 zip 为基线，加上 worker050 的 `song_snapshot` 歌词窗口 3→8（staging `music.py` 10,938 字节，Lead 回报 SHA-256 前缀 `28f1e141…`）；**不包含**工作区并行未验收的 `continuity.py` / fast 搜索 / `AudioContinuity` / `search_cadence` 实验改动。worker 定向测试使用干净 staging runtime（`music_gap_test.py` 13 OK）；QA 的 root smoke 使用的是并行改动后的 runtime 副本，仅作为 root GUI 行为证据，不用于宣称这些并行功能已交付。
- **打包记录：** 本文档记录的是 2026-12-25 最终冻结的二进制与验证结果；0.6.1 发布 zip 由 Lead 在冻结后生成。QA 已对“最终代码 + 干净 runtime”的候选 zip 解压件完成最小真实启动核对（`qa061_pkg_smoke.py` 11/0，仅启动/停止/退出与自带 runtime 检查，不含真实音频识别）。最终 zip 的文件名、大小、SHA-256、内容清单、排除的识别资源与打包/解压核验记录由 Lead 在重建后写入 `dist\` 旁车文件并在交付说明中给出；**不要把 0.6.0 的 zip 或其他候选包当作 0.6.1 发布包**。

## 2. 0.6.1 改动范围（实现已落盘并冻结）

1. **可见歌词条数与自适应字号。** 配置 `regions.music.lyric_lines`（JSON 非负整数，结构体 `u32`，默认 3、范围 1–7；`validate_wire` 拒绝负数/小数/非数字/超 `u32`，清洗时 0→默认 3、越界夹到 1–7；四区都序列化、只有 `music` 的值被消费）。**这里的 N 是配置的可见歌词条数上限（按 cue/歌词条目计）**，一条歌词折成多行仍算 1 条；**静止且区域高度足够时，配置的 N 条非空条目会经统一自适应字号完整显示在歌词视口内**：区域不够高时，按槽位角色的名义单行高度统一缩小字号与间距（下限为基准的 34%，保留 0.5% 亚像素余量），默认 N=1/3 不缩、N=5 约 0.925、N=7 约 0.693；高 520 时 N=5/N=7 均不缩。**边界：** 字号只依角色与几何，不随折行高度变化；非常长的歌词折行增多时，N=5/N=7 的额外折行仍可能超出可视区（超出部分被裁切），不承诺任意内容都完整可见。原生编辑器仅在选中音乐区时在工具条提供“显示歌词条数” `−` / `+` 步进器（1–7；1 时 `−` 禁用、7 时 `+` 禁用），预览也按该设置绘制；legacy 设置页（`assets\settings.html`，不进发布包）在选中音乐区时提供 `#lyricLinesField` / `#regionLyricLines` 数字输入（1–7；越界/非整数提示，失焦取整并夹到范围）。运行中保存后核心按新条数围绕当前句直接重建（不播滚动、不重启识别）。
2. **音乐歌词固定 `N+1` 槽队列、520 ms 上滚与折行。** `src\music.rs` 为 `N+1` 槽（N 条可见 + 1 条隐藏预载，焦点槽 `N / 2` 向下取整）；换到相邻下一句时整列用 **520 ms smoothstep** 上滚一格，只有动画完成才删顶/补底；快速连续换句排队，跳句/回跳/换歌/首次快照直接重建，不缓存整首。`src\overlay.rs` 逐槽保留 `None` 占位、视口裁剪内 DirectWrite 折行 + 省略号（相邻句 0.72 倍字号/0.42 透明度，焦点句 0.98/次行 0.80），滚动时按滚动后目标槽位预留字号并连续过渡；水平 marquee 已删除。随包 `runtime\app\gamesub\music.py::song_snapshot` 最多给出 **8 条带文字歌词**（当前句之前最多 3 条 + 当前句 + 之后最多 4 条，无文字条目跳过）。
3. **拖动播放进度跨句修正。** 播放器拖动进度跨句后，worker 的 `music` 快照按新位置给出 `position_seconds` 与中心句 `current_index`；Rust 以新目标为中心重建 `N+1` 槽队列（落点恰为相邻下一句仍按上滚），显示拖动后位置对应的歌词而不是旧句。不同播放器上报进度的时机不同，逐帧表现未做真实播放器全量验收。

更完整的机制见 [ARCHITECTURE.md](ARCHITECTURE.md) §1.5、§8.2、§10 与 [USER_GUIDE.md](USER_GUIDE.md) §6.5。

## 3. 最终冻结的定向验证结果

下表为 Lead 与 QA 在 2026-12-25 最终冻结阶段回报的结果；**docs-dev 没有独立复跑**，只负责如实记录。除特别注明外，均针对 §1 的最终二进制与最终源码。

| 范围 | 命令 / 报告 | 结果 |
| --- | --- | --- |
| Rust 折行/槽位/几何/绘制 | `cargo test --offline overlay::tests`（core） | **24 passed / 0 failed**（含修复新增单测；Lead 独立复跑） |
| Rust 音乐队列/上滚/拖动跨句 | `cargo test --offline --bin veyrasub-core music::tests` | **18 passed / 0 failed**（Lead 独立复跑） |
| 原生编辑器 | `cargo test --offline --bin veyrasub gui::editor::` | **29 passed / 0 failed** |
| legacy 设置页 | `node tests\ui_settings_test.js` | **564 passed / 0 failed** |
| worker 歌词窗口与音乐保持 | `runtime\python.exe tests\music_gap_test.py`（干净 staging runtime） | **13 tests OK**；覆盖最多 8 条带文字歌词窗口、跳过无文字与既有 30 秒保持/切歌清理 |
| release 构建 | `cargo build --offline --release` | 成功（GUI 有既有 warning、无 error）；最终核心输出为 §1 的 905,216 字节文件 |
| **QA 真实核心渲染/滚动/交互** | `tests\qa061_roll_test.py`；报告 `.cache\qa\0.6.1\reports\qa061_roll_report.json`；日志 `.cache\qa\0.6.1\qa061_final_fit.log` | **33 passed / 0 failed**；覆盖容量 N=1/3/5/7、默认 300 与高度 520、滚动中间帧/终帧、折行、seek、demo 五阶段与 cfg |
| mock-only protocol smoke | `tests\protocol_smoke.py --mock-only`；报告 `.cache\qa\0.6.1\reports\protocol_smoke_mock_only_after_mock_changes.json` | **48 passed / 0 failed**（仅 mock，不证明真实识别；未运行 `--real-only`） |
| root GUI smoke | `tests\qa061_root_smoke.py`；报告 `.cache\qa\0.6.1\reports\qa061_root_smoke.json`；日志 `.cache\qa\0.6.1\qa061_root_smoke_final.log`；图 `.cache\qa\0.6.1\root_smoke\shots\`（`root_editor_music_7.png`、`root_editor_initial.png`、`root_main_idle.png`） | **16 passed / 0 failed**（root `VeyraSub.exe` 17:00 构建；使用隔离 app + QA 互斥量副本 core 验证 root GUI 行为——**不是最终 zip 解压启动**，root GUI 行为不受 core 自适应字号影响）。覆盖主窗/编辑器、**仅音乐区**出现歌词条数步进器、初值 `3 条`、`+` 到 7 时禁用、`−` 到 1 时禁用、保存后 `config.json` 的 `regions.music.lyric_lines==3`、重开仍为 3、退出 rc=0 无残留 |
| 打包候选 zip 解压后的最小真实启动 | `tests\qa061_pkg_smoke.py`；报告 `.cache\qa\0.6.1\reports\qa061_pkg_smoke.json`；日志 `.cache\qa\0.6.1\qa061_pkg_smoke_run2.log`；图 `.cache\qa\0.6.1\pkg_smoke\shots\pkg_main_running.png` | **11 passed / 0 failed**：QA 用最终代码与干净 runtime 打出的候选 zip 解压快照（只读复制到隔离 app，仅对测试副本 core 等长改互斥量以避开旧实例；自带 runtime、`PATH=System32`、`--app-dir` 隔离）。root 主窗可见、`/api/gui-state` 可达（运行中 / 识别进行中 / 4/4 资源 / worker 已连接 / 0.6.1）；点 start → Running、GUI worker 运行中、已加载 4 个本地资源；`/api/state` 的 `version=0.6.1`、采集进行中、`last_error=null`；PEB 证据确认 core 子进程用副本 `bin\veyrasub-core.exe --python <copy>\runtime\python.exe`，worker 用副本 `runtime\python.exe -m gamesub`（自带干净 runtime，非源码 runtime）；退出 rc=0 无残留。**边界：只做最小启动核对，没有真实音频/字幕识别；最终 zip 重建后的哈希由 Lead 再核，不在文档写 zip hash** |
| 最终自适应字号真实渲染（QA） | 截图 `.cache\qa\0.6.1\qa061\shots\cap_n5_default300.png`、`cap_n7_default300.png`、`n7_wide_h520.png`；root 截图 `.cache\qa\0.6.1\root_smoke\shots\root_editor_music_7.png` | 默认 1270×300 / 字号 36 / hold3 / 宽窗 8 条带文字歌词：**N=5 时 6 条带文字歌词全部可见，N=7 时 8 条带文字歌词全部可见**（上方 3 条暗色相邻句 + 焦点句主/译 + 下方 3 条暗色相邻句）；高度 520 时 N=5/N=7 字号均为 1.0；N=7 滚动终帧与静止图一致，N=5 同理 |

**最终 QA 真实渲染的边界（2026-12-25 最终冻结）：**
- 默认高度/字号下 N=1/3 字号为 1.0，N=5 约 0.925，N=7 约 0.693；高度 520 时 N=5/N=7 为 1.0。
- 极长歌词折行增多时，N=5/N=7 的额外折行仍可能让内容超出可视区（字号只依角色与几何，不因折行高度改变取舍；超出部分裁切），不能表述为任何内容下都全部可见。
- 这些结果来自合成/真实渲染夹具与截图，不是真实游戏音频识别验收。

## 4. 未运行 / 未验证（必须如实说明）

- **没有**运行全量 `cargo test`；**没有**重跑旧完整 `tests\gui_test.py`、`tests\e2e_test.py`、`tests\regions_test.py`；`tests\protocol_smoke.py` 只运行了 `--mock-only`（48/0），**没有**运行 `--real-only`。这些旧套件的 0.5.0/0.6.0 历史数字不能当作 0.6.1 的验收；`tests\qa061_roll_test.py` 等只覆盖 0.6.1 改动相关路径。
- **没有**用真实音频设备、真实游戏、真实播放器或真实用户数据验证：真实识别命中率、真实听感、各播放器拖动进度/暂停/切歌/间奏的逐帧表现（拖动进度修正只有定向逻辑/渲染测试证据）、真实长时间运行中 1–7 条切换、不同 DPI/字体/区域尺寸下全部 N 值与所有折行长度的自适应结果、多显示器、独占全屏、物理热键、真实游戏全量回归。`--demo`、mock worker、单元测试与渲染夹具都不能证明真实音频识别。
- **legacy 设置页未在真实浏览器验收**：`tests\ui_settings_test.js` 通过 jsdom 与本地 HTTP 桩验证页面脚本（564/0），不等于真实浏览器中的完整交互/外观验收。
- **分层窗口屏幕合成只验证了 PrintWindow 抓图**：GDI 屏幕块对分层窗口不可靠，不能把截图结果当作真实屏幕合成/透明点击穿透/多显示器 DWM 的全面验收；DPI 只验证了当前测试机的 125% 场景，其他缩放/非 125% DPI 未验证。
- QA 的 root smoke 使用隔离 app 与 QA 互斥量副本 core，并非最终发布 zip 解压后的完整首次启动流程；`qa061_pkg_smoke.py` 11/0 已对“最终代码 + 干净 runtime 的候选 zip 解压件”做最小真实启动核对（自带 runtime、隔离 `--app-dir`、启动/停止/退出无残留），但**只是最小启动**：没有真实音频、字幕识别或完整交互遍历，且最终 zip 重建后的哈希需由 Lead 再核并登记在 `dist\` 旁车文件与交付说明。
- 并行实验（`continuity.py` / fast 搜索 / `AudioContinuity` / `search_cadence`）不在 0.6.1 交付范围，也未写入本文档通过项。

## 5. 定向复跑命令（在 `VeyraSub` 目录）

```powershell
# Rust：折行/槽位/几何/绘制（最终冻结复跑 24 passed）
cargo test --offline overlay::tests

# Rust：音乐歌词队列/上滚/拖动跨句（最终冻结复跑 18 passed）
cargo test --offline --bin veyrasub-core music::tests

# 原生编辑器与 legacy 设置页（最终冻结复跑 29 / 564）
cargo test --offline --bin veyrasub gui::editor::
node tests\ui_settings_test.js

# worker 歌词窗口（干净 staging runtime，13 OK）
runtime\python.exe tests\music_gap_test.py

# QA 真实渲染、root smoke 与候选 zip 最小启动核对（报告与截图写入 .cache\qa\0.6.1）
python tests\qa061_roll_test.py
python tests\qa061_root_smoke.py
python tests\qa061_pkg_smoke.py
```

最终发布包及其校验值由 Lead 在文档定稿后打包并登记于 `dist\` 旁车文件；包内文档不写 zip 自身的 SHA-256。
---

# VeyraSub 0.6.0 验证记录（历史归档）

日期：2026-12-25。对象是 VeyraSub 0.6.0 的最终源码、应用根目录 `VeyraSub.exe` 与 `bin\veyrasub-core.exe`。**本轮只做改动相关的定向验证，不是全量验收**；AGENTS.md 默认不跑全量测试。下方从“VeyraSub 0.5.0 验证记录（历史）”开始的内容是旧版本证据，不能当作 0.6.0 的结果。

## 0.6.0 最终二进制

| 产物（相对 `D:\迅雷下载\mod 开发\VeyraSub`） | 字节 | SHA-256 |
| --- | ---: | --- |
| `VeyraSub.exe` | 1,046,528 | `2D970F55DCDEF42E4184DEE597DF92C810E9B528D43BD260CFA2202E61AEC56C` |
| `bin\veyrasub-core.exe` | 895,488 | `F7B62E20EC65BC551686C3B6ECE1258CC21043D36AAB2AF9494DC10DC13C0CAF` |

- `VeyraSub.exe --version` 输出 `veyrasub 0.6.0`；`Cargo.toml` 版本为 `0.6.0`。`bin\veyrasub.exe` 是旧 0.5.0 legacy 文件，不在 0.6.0 构建/发布包中。
- 打包由 `.cache\release\build_release_060.ps1`（白名单）完成，结果与校验值在 `dist\` 的 zip、`SHA256SUMS-0.6.0.txt` 和 `.cache\release\release-060.json`。zip 自身哈希不写进随包文档，避免自引用。

## 0.6.0 实际运行并通过的定向检查

| 范围 | 命令 / 报告 | 结果 |
| --- | --- | --- |
| GUI 单实例互斥量 | `cargo test --offline --bin veyrasub gui::tests:: -- --nocapture` | **4 passed / 0 failed**；含新增 `second_instance_is_reported_as_already_running` |
| 资源解析与导入 | `cargo test --offline resources::` | **17 passed / 0 failed**：默认 `data`、旧布局兼容、坏清单/缺失数据拒绝、导入与切换、禁止导入到源目录内 |
| 资源目录驱动清单 | `cargo test --offline resource_dir_drives_manifest_and_refreshes_idle_summary` | **1 passed** |
| 配置解析 | `cargo test --offline --bin veyrasub config::` | **20 passed / 0 failed** |
| 音乐聚焦动画 | `cargo test --offline music::` | **12 passed / 0 failed**：520 ms、smoothstep 早期/中段/末段、同索引不重启、重定向 |
| 超长歌词 marquee | `cargo test --offline overlay::` | **16 passed / 0 failed**：smoothstep 去程/回程、起止停、周期 |
| 电台首句锚点 | `runtime\python.exe tests\radio_first_sentence_test.py` | **10 tests OK**：18 s 前奏、180 s 歌末、60 s 静默首击锁定；越界、跳位/新集仍两击；Engine 集成 |
| 音乐保持回归 | `runtime\python.exe tests\music_gap_test.py` | **10 tests OK**：歌内间奏/4 s 证据空白/6 s 静音保持，自然结束，新歌替换 |
| 电台新句发布回归 | `runtime\python.exe tests\radio_cue_test.py` | **5 tests OK** |
| 0.6.0 GUI 定向冒烟 | `runtime\python.exe tests\qa060_focus_test.py`；报告 `.cache\qa\0.6.0\reports\qa060_gui_focus.json` | **15 passed / 0 failed** |
| release 构建 | `pwsh -NoProfile -ExecutionPolicy Bypass -File .\build.ps1` | **成功**（有未使用常量等 dead_code 警告）；产出上表两文件 |

GUI 15 项逐项覆盖：根目录 `VeyraSub.exe` 存在且核心在 `bin\`；GUI PE 含 `RT_GROUP_ICON` id 1；根 exe 能启动并提供测试 API；主窗可见；Idle 状态；`<app>\data` 默认根发现资源计数 `resources_loaded=4`、`resources_total=4`；控件 `main.tray`、`main.resources.choose`、`main.resources.import` 存在；点击 `main.tray` 成功；隐藏后主窗不可见；进程仍存活；隐藏期间 API 仍响应 Idle；再次启动 `VeyraSub.exe` 恢复隐藏主窗；第二实例退出 `rc=0` 而第一实例仍活；恢复后主窗可见；发送 `WM_CLOSE` 后程序优雅退出 `rc=0`。该测试的“真实资源”只在 `.cache\qa\0.6.0\app\data` 用测试专用 junction 指向工作区已有 `data\GameSub`，**不进发布包，也不复制资源**。

单实例修复记录：初版用通用名 `Local\VeyraSubApp`，在本机被已有内核对象占名，`CreateMutexW` 返回 `ERROR_ACCESS_DENIED`（5），两个实例各自启动。0.6.0 改用私有带版本/GUID 的名字（见 `src\gui\mod.rs` 的 `INSTANCE_MUTEX_NAME`），并直接 import kernel32 的 `CreateMutexW`/`GetLastError`/`CloseHandle`；互斥量单元测试与真实 GUI 双实例测试均通过。

## 0.6.0 未运行 / 未验证（必须如实说明）

- **没有**运行全量 `cargo test`；**没有**重跑旧完整 `gui_test.py`、`e2e_test.py`、`regions_test.py`、`protocol_smoke.py`。
- 没有用真实音频设备/真实游戏/真实长时间播放验证：电台长前奏首句实际听感、真实切台后 30 s 内旧歌词、滚动流畅度的手感；这些由定向单元/worker 夹具证明逻辑，不等同真实播放验收。Python worker 的测试早于最终 GUI 单实例修复，但最终构建未改 worker 文件。
- 资源卡“选择目录”的文件夹对话框、坏目录的 GUI 提示、“导入资源”的覆盖确认与后台复制没有做鼠标级 GUI 自动化；`resources::` 的 17 项与后端清单测试只证明校验/解析/导入核心逻辑。托盘图标左键/右键菜单的人工点击与真实托盘显示未做鼠标自动化；实际测的是“隐藏到托盘”按钮、隐藏状态、API 存活、第二实例恢复与 `WM_CLOSE` 退出。
- `--demo`、mock worker 与测试夹具都不代表真实游戏内识别命中；没有打包任何识别资源。

### 0.6.0 复跑命令（在 `VeyraSub` 目录，定向执行）

```powershell
cargo test --offline --bin veyrasub gui::tests::
cargo test --offline resources::
cargo test --offline resource_dir_drives_manifest_and_refreshes_idle_summary
cargo test --offline --bin veyrasub config::
cargo test --offline music::
cargo test --offline overlay::
runtime\python.exe tests\radio_first_sentence_test.py
runtime\python.exe tests\music_gap_test.py
runtime\python.exe tests\radio_cue_test.py
runtime\python.exe tests\qa060_focus_test.py
```

---

# VeyraSub 0.5.0 验证记录（历史）

日期：2026-12-25。对象是 VeyraSub 0.5.0 的最终源码与 `bin\veyrasub.exe`、`bin\veyrasub-core.exe`（2026-12-25 冻结）。**本记录是 0.5.0 的定向验证，不是全量验收**：没有重跑旧版完整的 `gui_test.py`、`e2e_test.py`、`regions_test.py`、`protocol_smoke.py`，也没有跑全量 `cargo test`。更早版本的完整验收数字只作为历史保留在 §10，不能当作 0.5.0 的结果。

## 1. 最终二进制

| 产物 | 字节 | 修改时间（本地） | SHA-256 |
| --- | ---: | --- | --- |
| `bin\veyrasub.exe` | 913,920 | 2026-12-25 13:47:42 | `9B2DED77305A11DCD6F48A1167B4293074B130474D252FFFB8697FC533E139F5` |
| `bin\veyrasub-core.exe` | 895,488 | 2026-12-25 13:42:15 | `1C0182BF96E2A6E00BA367E7BFA008D0A3B58E89D1C74D8747AE1C1F460DFE62` |

- 两份 QA 报告内记录的 `bin` / `core_exe` 大小与 SHA-256 与上表一致（SHA-256 在报告中为小写）。`Cargo.toml` 版本为 `0.5.0`；`--version` 输出 `veyrasub 0.5.0`。
- 本文件**不写发布 zip 的文件名、大小或 SHA-256**：发布包由 release-prep 在文档冻结后另行打包，最终值以交付说明与 `dist\SHA256SUMS.txt` 为准；把 zip 自身哈希写进随包文档会造成自引用。
- 文档初稿期间曾出现过 0.2.1、0.3.x、0.4.0 的中间构建；它们不是本记录对象。

## 2. 结果摘要

| 验证层 | 0.5.0 结果 | 证据 / 说明 |
| --- | --- | --- |
| QA 定向核心（mock worker → 真实 `veyrasub-core.exe`） | **116 passed / 0 failed / 116** | `.cache\qa\0.5.0\reports\qa050_core_report.json`；fixtures 13 + focused 103；13:58:33–13:58:59 |
| QA 定向原生桌面（真实 `veyrasub.exe`） | **79 passed / 0 failed / 79** | `.cache\qa\0.5.0\reports\qa050_gui_report.json`；inspect 1 + pills 13 + editor 40 + running 24 + setup 1；14:04:58–14:05:34 |
| worker 音乐呈现补丁回归 | `music_gap_test.py` **10 tests OK** | 随包 `gamesub\music.py`；见 §5 |
| worker 电台新句发布回归 | `radio_cue_test.py` **5 tests OK** | 随包 `veyra_worker.py` 发布时机；见 §5 |
| Rust 定向单元测试 | 89 项通过（config 20、manifest 13、protocol 21、caption 22、music 12、main status 1） | 只运行列出的定向测试，不是全量 `cargo test`；见 §5 |
| GUI Rust 定向单元测试 | editor 25、main_window 8（33 项通过） | 见 §5 |
| gui-main 真实 Start/Stop 冒烟 | **16 / 16** | 见 §5 |
| editor harness | **136 PASS** | 见 §5 |
| 旧完整 GUI / e2e / regions / protocol 套件 | **0.5.0 未运行** | 旧数字在 §10 仅作历史 |
| 真实 worker / 真实音频 / 真实游戏识别 | **未验证** | 见 §8、§9 |

## 3. QA 定向核心（`tests\qa050_core_test.py`）

- 最终命令：`python tests\qa050_core_test.py --phases fixtures,focused`；报告 `argv` 记录一致。报告 `result: "passed"`。
- 用时：fixtures 13 checks（0.0 s 记录）、focused 103 checks（25.84 s）；合计 **116 passed / 0 failed / 116**，开始 2026-12-25T13:58:33、结束 13:58:59。
- 被测二进制：`bin\veyrasub-core.exe`，895,488 B，SHA-256 `1c0182bf…c460dfe62`（完整值见 §1）。
- 覆盖内容（据报告与 QA/lead 摘要）：
  - **四区独立与通道拆分**：`radio`、`podcast`、`radio+police` 同帧拆分、`police`、全警察通道的 `mixed` 堆叠（`stack_police`）规范化为 `police`、四区同帧 `quad`、`enabled_kinds` 只启用部分类别时 manifest 过滤及 worker/overlay 不显示未启用类别。
  - **延迟消失（`linger_ms`）**：`linger_ms=0` 与 `linger_ms=1600` 的可见窗口对比，实际可见时间差约 **1.59 s / 1.63 s**；四区各自 `linger_ms` 独立生效；覆盖字幕到期、上游清空与音乐快照结束路径。
  - **每一检查项**的通过/失败与 detail 在报告的 `checks` 数组；分组摘要与基线写在 `notes`；报告 `screenshots` 列出的 14 张核心可见态截图见 §6。
- 局限：QA 使用 **mock worker / 测试夹具事件**驱动真实核心可执行文件与真实 overlay 窗口，不加载真实识别 worker、不播放真实音频，不能证明真实游戏识别。详见 §7、§8。

## 4. QA 定向原生桌面（`tests\qa050_gui_test.py`）

- 最终命令：`python tests\qa050_gui_test.py --phases all`；报告 `argv` 记录一致。报告 `result: "passed"`；报告 `bin` 记录的两个 exe 大小/哈希与 §1 一致。
- 用时与分布：inspect 1（11.92 s）+ pills 13（3.07 s）+ editor 40（14.13 s）+ running 24（7.02 s）+ setup 1 = **79 passed / 0 failed / 79**，开始 2026-12-25T14:04:58、结束 14:05:34。
- 覆盖内容（据报告 checks 与 QA/lead 摘要）：
  - **inspect**：主窗口资源卡四类胶囊命中项存在（`main.kind.radio` / `music` / `npc` / `police`）。
  - **pills**：点击类别胶囊选中/取消、最后一个已选类别不可取消、立即写入磁盘与重读一致、资源卡与编辑器同步；运行态禁用。
  - **editor**：打开编辑器；四区真实预览/默认几何；选中/拖动/8 手柄缩放/夹回工作区；`police` 区移动；每区工具条“延迟消失”步进器（0–60.0 s，步进 0.1 s，边界禁用）；背景/文字/阴影弹出面板与数值步进；底栏字幕模式、整体不透明度、字幕延迟、恢复默认；类别多选（至少一个）与锁定提示；取消/保存语义。
  - **running**：真实 Start/Stop 后运行中主窗口与编辑器状态：类别在运行中禁用并显示 `识别运行中，停止识别后可修改类别`，停止后解锁；运行中保存配置即时应用而不重启核心。
  - **setup**：检查 QA staging 目录没有复制或 junction `data\GameSub`（`data_exists=False`）；运行阶段通过显式 `--manifest` 指向工作区资源目录（mock worker 场景），不把资源复制进发布/staging。
- QA GUI 使用 mock 后端/状态驱动真实桌面窗与真实 `veyrasub.exe` 的界面交互；**未启动真实识别 worker / 真实音频采集**，未验证真实游戏识别结果。

## 5. Rust 与 worker 定向回归

以下为 0.5.0 最终源码上的定向执行摘要（由 QA / lead 报告记录；除 QA 报告外未统一生成同名 JSON 报告）：

| 范围 | 结果 | 说明 |
| --- | --- | --- |
| Rust：`config` | 20 passed | 四区配置默认值、`enabled_kinds` 校验/去重/排序、`linger_ms` 非负整数校验、旧配置填充、`resource_dir`、sanitize/round-trip |
| Rust：`manifest` | 13 passed | 已知四资源过滤、按 `enabled_kinds` 过滤、坏清单/缺失拒绝、输出清单写出 |
| Rust：`protocol` | 21 passed | VASR v2 帧、AudioFormat 校验、caption/music 解析、`mixed`/堆叠规范化、多通道路由基础 |
| Rust：`caption` | 22 passed | 四区独立、按通道拆分、延迟队列、每区 linger、过期判定、配置变化重算 |
| Rust：`music` | 12 passed | 焦点目标、420 ms 动画、保持/清理语义、同曲判定 |
| Rust：`main` status | 1 passed | 运行状态中 `source_kind` 的选择/音乐优先隐藏规则 |
| GUI Rust：`gui::editor::` | 25 passed | 编辑器几何/命中、工具条与类别锁定、恢复默认保留锁定类别等 |
| Rust：`gui::main_window::` | 8 passed | 主窗口类别胶囊/资源卡状态 |
| gui-main 真实 Start/Stop 冒烟 | 16 / 16 | 真实启动/运行状态（2/2）、四类别 chips 禁用、编辑器类别禁用 + hint、停止后解锁 |
| editor harness | 136 PASS | UI harness/命中/交互断言 |
| worker：`tests\music_gap_test.py`（内置 `runtime\python.exe`） | 10 tests OK | 30 秒保持、间奏高亮、自然结束、短暂静音、新歌替换等（不驱动音频） |
| worker：`tests\radio_cue_test.py`（内置 `runtime\python.exe`） | 5 tests OK | 电台新句立即发布、旧句截止仅用于新句暂时缺失的保持 |

- 没有运行 `cargo test` 全量、旧完整 `gui_test.py`、`e2e_test.py`、`regions_test.py`、`protocol_smoke.py`、`tests\launcher_test.py`、`tests\ui_settings_test.js`。旧的 `assets\settings.html`（legacy 网页设置页）没有在 0.5.0 验收；它不在发布流程中。
- 以上定向单测覆盖的代码路径见 `src\config.rs`、`src\manifest.rs`、`src\protocol.rs`、`src\caption.rs`、`src\music.rs`、`src\main.rs`、`src\gui\editor.rs`、`src\gui\main_window.rs` 中的对应 `#[test]`；测试断言不在本文复制，避免与源码脱节。

## 6. 证据位置与截图

所有 0.5.0 证据在 `VeyraSub\.cache\qa\0.5.0\`（0.4.0 在 `.cache\lead-0.4.0\`，0.3.1/0.3.0 在各自 `.cache\qa\` 目录，未被本轮改写）：

| 路径（相对 `VeyraSub\.cache\qa\0.5.0\`） | 内容 |
| --- | --- |
| `reports\qa050_core_report.json` | 核心 QA 报告：116 passed / 0 failed；含 `checks`、`notes`、`phase_results`、`screenshots`、`core_exe`/`core_sha256`/`core_size` |
| `reports\qa050_gui_report.json` | 原生桌面 QA 报告：79 passed / 0 failed；含 `checks`、`notes`、`screenshots`、`staging`、`manifest_for_mock_run`、`bin` |
| `run\qa050_core_run.log` | 核心 QA 运行日志 |
| `run\qa050_gui_all.log` | 桌面 QA 全阶段运行日志 |
| `screens\qa050_core_*.png` | 14 张核心可见态截图（见下表） |
| `screens\qa050_gui_*.png` | 7 张桌面截图（见下表） |
| `app\` | QA 隔离 staging；`staging.info.data_copied=false`、`data_dir_present=false`、`runtime_files=5407`、`asset_files=2`；未复制资源目录 |
| 工作区 `..\..\..\data\GameSub\.distribution\resources.json` | GUI QA mock 运行阶段通过显式 `--manifest` 读取的原始清单（只读使用，不在 staging 内） |

**核心 QA 截图（14 张，`screens\` 下）**：`qa050_core_radio_talk.png`、`qa050_core_radio_podcast_talk.png`、`qa050_core_radio_police_talk.png`、`qa050_core_radio_police_police.png`、`qa050_core_police_police.png`、`qa050_core_police_stack_police.png`、`qa050_core_kinds_radio_only_talk.png`、`qa050_core_kinds_music_only_music.png`、`qa050_core_kinds_radio_police_talk.png`、`qa050_core_kinds_radio_police_police.png`、`qa050_core_quad_talk.png`、`qa050_core_quad_music.png`、`qa050_core_quad_npc.png`、`qa050_core_quad_police.png`。

**桌面 QA 截图（7 张，`screens\` 下）**：`qa050_gui_00_main_idle.png`、`qa050_gui_00_editor.png`、`qa050_gui_01_pills_idle.png`、`qa050_gui_02_editor_four_regions.png`、`qa050_gui_03_editor_police_moved.png`、`qa050_gui_04_running.png`、`qa050_gui_05_idle_music_off.png`。

- QA 使用 `opacity=1.0`、`background_opacity=1.0`、关闭阴影（`shadow_enabled=false`）与亮度阈值 **luma ≥ 150** 的视觉用例，避免受桌面壁纸/其它窗口影响；**不保存隐藏态截图**（隐藏态由检查项与状态断言覆盖）。因此这些 QA 截图不是默认样式的视觉效果图，不能当作产品默认外观截图。
- `docs\images\` 里保留的 `app-main-unconfigured.png`、`app-main-configured.png`（0.4.0 主窗探针）以及 `app-main-default.png`、`app-editor.png`、`app-real-running.png`（0.3.1 历史截图）都不是 0.5.0 的证据；README 顶部已明确标注为 0.4.0 历史截图。0.5.0 截图只在上述 `.cache\qa\0.5.0\screens\`。

## 7. QA 方法与隔离

- QA 核心脚本使用 mock worker 替代真实识别子进程，用测试夹具事件驱动**真实最终 `bin\veyrasub-core.exe`**，检查真实四区分层窗的像素/状态与事件处理；QA 桌面脚本用 mock 后端状态与测试 API 驱动**真实最终 `bin\veyrasub.exe`** 的主窗/编辑器交互与截图。
- staging（`.cache\qa\0.5.0\app`）由 QA 标记维护，只复制 `bin`、`runtime`、`assets` 等运行文件，**不复制或 junction `data\GameSub`、资源清单或声纹库**；`qa050_gui_report.json` 的 setup 检查明确断言 staging `data_exists=False`。核心/GUI 测试运行需要清单时显式传 `--manifest` 指向工作区已有的 `data\GameSub`，只读；不把资源写进 staging 或发布包。
- 视觉用例使用不透明背景/无阴影/高对比文字与 luma≥150 阈值，结果只说明当时窗口内可观测的字幕像素/区域边界；不推断真实游戏音频、真实歌词或默认样式观感。
- 测试报告与截图全部写入隔离目录 `.cache\qa\0.5.0\`；不修改用户的 `config.json`、`ui-state.json` 或资源。复跑前应退出正在运行的 VeyraSub，并注意不要让旧脚本覆盖历史 `.cache\qa\0.3.1\` / `.cache\lead-0.4.0\` 存档。

## 8. 0.5.0 已知限制与测试边界

1. **真实识别未验证**：未使用真实 worker / 真实音频播放 / 真实游戏验证电台、播客、NPC、警察警频或音乐的实际识别命中率与字幕时延；未验证真实多通道 `channels` 拆分与 `stack_police` 事件在真实上游的输出（QA 用夹具/mock）。真实游戏识别需用户自行在目标游戏实测。
2. **音乐 30 秒保持/间奏高亮/新歌替换**：仅由 `music_gap_test.py` 的确定性测试与 QA mock 事件/核心渲染截图覆盖；**没有**真实播放器音频、真实切歌、暂停/恢复的真实观感验证。30 秒保持是显示层宽限；自然结束仍是硬边界；歌词窗口只来自上游 `music` 快照，不是整首歌。
3. **延迟消失（`linger_ms`）**：核心 QA 以 0 与 1600 ms 对比覆盖并记录约 1.59 s / 1.63 s 的可见差，验证的是 mock 事件/真实 overlay 时钟路径；真实长时间运行下每区的观感、不同 DPI 下的像素时序未逐项验证。
4. **默认样式与视觉**：QA 视觉用例特意使用不透明卡片/无阴影/高对比样式；默认背景 76% 透明、文字阴影等默认样式效果未通过该批截图验收。0.5.0 未生成新的默认外观主窗截图。
5. **多显示器、混合 DPI、不同分辨率**：未验证跨屏拖拽、按显示器独立缩放、混合 DPI；四个区域与编辑器只作用于主显示器工作区，缩放取系统 DPI（与旧版一致）。`police` 默认 430×145 比旧版共用 `talk` 窄，双语堆叠字幕的英文次行可能被裁且可能没有省略号（既有 overlay 自适应限制）；可增大 `police` 区域宽/高、减小字号或切“仅中文”。
6. **独占全屏、WASAPI 独占输出、真实设备切换与热插拔**：未验证；回环依赖共享模式输出；独占全屏画面不能保证字幕窗可见。
7. **物理按键全局热键**：`Ctrl+Alt+O/H/Q` 没有做真实物理键盘注入的自动验收；验证的是界面按钮与测试 API 路径。
8. **legacy 与旧套件**：`tests\gui_test.py`、`e2e_test.py`、`regions_test.py`、`protocol_smoke.py`、`tests\ui_settings_test.js`、`tests\launcher_test.py` 及全量 `cargo test` 在 0.5.0 **没有运行**；legacy `assets\settings.html` 未在 0.5.0 验收。`--demo` 时间线不含警察示例，且 `--demo`/mock 都不能证明真实识别。
9. **发布 zip**：未在文档中核对 zip 内容/大小/哈希；由 release-prep 打包后另行核对，`dist\SHA256SUMS.txt` 为准。

## 9. 未验证项清单

以下边界**没有在 0.5.0 的定向验证中验证**，不要从通过数推断：

- 真实游戏内逐款语音/字幕识别、译文质量与命中率；真实 `radio` + `police` 同帧事件与 `stack_police` 堆叠字幕在真实上游的呈现；真实警频字幕（演示与 QA 均为夹具/mock）。
- 真实歌曲 30 秒保持、间奏保持最后已播句高亮、真实切歌/自然结束与全局延迟不作用于音乐区的实际音乐播放观感。
- 真实长时间运行中四区各自 `linger_ms` 的视觉时序；真实播放器暂停/切歌时的歌词 marquee/纵向滚动时钟。
- 真实音频设备切换、热插拔、WASAPI 格式边界、独占/共享模式切换、16 KiB 采集包边界、独占全屏画面上的显示。
- 多显示器、混合 DPI、不同 DPI 下的像素级布局与字号；默认半透明卡片与阴影的视觉观感（QA 视觉用例使用不透明/无阴影）。
- 物理按键触发的 `Ctrl+Alt+O/H/Q` 全局热键；旧版 `启动字幕.bat` / `scripts\launch.py` / 旧网页设置页。
- 旧版完整 GUI/e2e/regions/protocol 套件与全量 Rust 测试在 0.5.0 的结果。
- 发布 zip 的内容检查、大小与 SHA-256（由 release-prep 在文档冻结后执行）。

## 10. 版本历史

### 0.4.0（历史摘要）

- 最终二进制：`bin\veyrasub.exe` 878,592 B（2026-12-25 11:50:11，SHA-256 `AFC3D7827F9AF2CA515BA0E691E30465D2B5BA1E139F3B721B8E588151993524`）；`bin\veyrasub-core.exe` 855,552 B（11:50:10，SHA-256 `97B9753E2A220522992A15FC2787DB5C27EDF16A7EB26F6D7A61768C6F9CFA1A`）。
- 定向验证：Rust 定向单测 **40 PASS / 0 FAIL**（`resources::tests` 13、`overlay::tests` 16、`manifest::tests` 9、`veyrasub resource_dir` 2）；两个 bin 的 `cargo check --offline` 通过；release 构建成功；带真实 `resource_dir` 的 `--demo-once` exit 0；两张主窗资源卡探针（空配置 0/0 未配置资源、已配置 4/4 全部就绪），探针只读状态并截图，不是带 PASS/FAIL 的 suite。
- 0.4.0 没有重跑全量 `gui_test.py`、`e2e_test.py`、`protocol_smoke.py`、`regions_test.py` 或全量 `cargo test`；没有用真实鼠标验证选择目录/导入资源的原生对话框、覆盖确认与后台导入进度。证据在 `.cache\lead-0.4.0\`；两张探针截图曾复制到 `docs\images\app-main-unconfigured.png`、`docs\images\app-main-configured.png`。0.4.0 的已知限制包含双语堆叠字幕英文次行可能被裁（0.2.0 起既有策略）。

### 更早版本（仅历史，不是 0.5.0 结果）

| 版本 | 最终二进制 | 自动化验收摘要 |
| --- | --- | --- |
| **0.3.1** | GUI `veyrasub.exe` 816,640 B，SHA-256 `8BDCDBDF…A81292`；core `veyrasub-core.exe` 839,168 B，SHA-256 `472C95C9…C75A7D` | GUI 346/1/16（1 条外部窗口前台断言，exit 1）；e2e 215/0/25 skip；protocol 62/0；regions 129/0；cargo 160/0（69+91）；`music_gap_test` 5/0。环境 1920×1080 / 96 DPI。证据 `.cache\qa\0.3.1\reports\` |
| **0.3.0** | GUI `veyrasub.exe` 816,640 B，SHA-256 `cf2e7566…d53cc8a`；core `veyrasub-core.exe` 839,168 B，SHA-256 `2763289a…7598e0f8` | GUI 347/0/16；e2e 216/0/23 skip；protocol 62/0；regions 129/0；cargo 158/0（69+89）。环境 2560×1600 / 125%。证据 `.cache\qa\0.3.0\reports\final_*` 与 `final_gui_report.json` |
| **0.2.1** | `veyrasub.exe` 820,224 B，SHA-256 `1f7fed1543bae5a6420e4b507a444112ef68ed2efa70adff037e6ef5382aecb6` | protocol 62/0（mock 48 + real 14）；e2e 216/0/23 skip；regions 129/0；legacy launcher 52/0/1；jsdom 322/0；cargo 72/0。历史证据 `.cache\qa\0.2.1\final_*_report.json` |
| **0.2.0** | `veyrasub.exe` 819,712 B，SHA-256 `9c34a09521db4876e4671e7e1f42087ff79f0d2542a35e5f34e57345a8136537` | protocol 55/0（mock 41 + real 14）；e2e 177/0/21 skip；regions 129/0；legacy launcher 52/0/1；jsdom 307/0。历史证据 `.cache\qa\0.2.0\` |

0.2.x 的 `launcher_test.py`、`ui_settings_test.js`、网页设置页和 Tk 启动器只属于历史验收；0.3.1 起不再运行或计入它们。旧版本报告、截图和二进制未被本轮改写，本表只引用归档。

## 11. 复跑命令（按改动范围定向运行）

在 `VeyraSub` 目录执行；先退出正在运行的 VeyraSub（全局互斥量），并使用隔离 app 目录/配置，避免覆盖历史证据。

```powershell
# 0.5.0 核心 QA（mock worker 驱动真实核心；报告写 .cache\qa\0.5.0\）
python tests\qa050_core_test.py --phases fixtures,focused

# 0.5.0 桌面 QA（全部阶段；真实 veyrasub.exe + mock 后端）
python tests\qa050_gui_test.py --phases all

# worker 音乐呈现与电台新句发布回归（用内置 runtime\python.exe；需要 numpy）
runtime\python.exe tests\music_gap_test.py
runtime\python.exe tests\radio_cue_test.py

# 运行时健康检查（只读）
python scripts\check_runtime.py
```

- 定向 Rust 测试可按模块过滤运行（如 `cargo test --offline config`、`music`、`caption`、`protocol`、`manifest`、`gui::editor`、`gui::main_window`），本轮没有执行全量 `cargo test`。历史 `gui_test.py` / `e2e_test.py` / `regions_test.py` / `protocol_smoke.py` 入口见 [README 的开发与测试](../README.md#开发与测试)；它们是更早版本的套件，0.5.0 未整体复跑。
- 复跑 QA 后的报告/截图会重写 `.cache\qa\0.5.0\` 对应文件；如需保留本次冻结证据，先整体备份该目录（尤其 `reports\`、`screens\`、`run\`）。
