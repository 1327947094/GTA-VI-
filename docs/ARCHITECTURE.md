# VeyraSub 0.6.1 架构说明

> **0.6.1 更新摘要**：配置新增 `regions.music.lyric_lines`（配置的可见歌词条数上限，默认 3，范围 1–7，按歌词条目/cue 计；区域高度足够时配置的 N 条非空条目经统一自适应字号完整显示，区域较矮时按槽位角色名义单行高度统一缩小字号与间距（下限 34%，默认高度 N=1/3 不缩、N=5 约 0.925、N=7 约 0.693，高度 520 时 N=5/7 不缩），字号不随折行高度缩小，极长折行仍可能被裁切；四区结构体都序列化该字段，只有 `music` 的值被消费）。`src\music.rs` 的音乐呈现改为**固定 `N+1` 槽的歌词队列**（N 条可见 + 1 条隐藏预载）：当前焦点句固定在 `focus_slot = N / 2` 槽，换到相邻下一句时整列在 520 ms 内 smoothstep 上滚一格，**只有动画完成**才删除顶部旧句并补入底部预载/新句；快速连续换句在动画中排队，跳句、回跳、换歌直接重建；`set_visible_lines` 在运行中保存后围绕当前目标立即重建，不播滚动。`src\overlay.rs` 的 `draw_music` 改为按歌词视口做**折行**（DirectWrite wrap + ellipsis），相邻句按队列槽位围绕焦点句上下排列，滚动时对槽位布局与字号/透明度做连续过渡；0.4.0–0.6.0 的水平 marquee 已删除。**高度自适应（最终冻结）**：`draw_music` 按槽位角色（焦点主行、焦点次行、相邻句主行）的**名义单行高度**与几何统一缩小字号、行距、`pair_gap = 4·scale` 和角色间距，下限为基准的 34%（`MIN_LYRIC_FIT_SCALE = 0.34`，缩小时留 0.5% 亚像素余量）；默认高度 300 时 N=1/3 保持 1.0、N=5 约 0.925、N=7 约 0.693，高度 520 时 N=5/7 均不缩；字号只依角色与几何，不因折行数量缩小，极长折行仍可能超出可视区被裁切。随包 worker 的 `song_snapshot` 把带文字歌词窗口限定为最多 **8 条**（已播/当前句之前最多 3 条 + 当前句 1 条 + 之后最多 4 条，含底部 1 条隐藏预载）。原生编辑器（仅选中音乐区时）与 legacy 网页设置页（仅旧核心 CLI）都提供同一字段的编辑入口。**0.6.1 最终修复（2026-12-25 冻结）**：① `build_lyric_blocks` 逐槽保留 `None` 占位，末槽隐藏规则不再挤掉/错位聚焦句；② `finish_roll` 旋转追加后按当前活跃快照仅补齐空槽，截断窗口滚完也不缺下一句；③ `draw_music` 增加上述高度自适应字号，解决默认高度下 N=5/7 只显示 5/6 条的问题。下文 0.6.0 与更早的细节作为历史模块背景；冲突处以 0.6.1 摘要、§8.2.2 与当前源码为准。

> **0.6.0（保留为历史）**：发布布局为根目录 `VeyraSub.exe`（GUI）＋ `bin\veyrasub-core.exe`（核心）；桌面程序嵌入图标（`assets\icons\app.ico`，PE 资源 id 1）、增加系统托盘（`src\gui\tray.rs`）与单实例恢复（`src\gui\mod.rs`，私有互斥量 `Local\VeyraSub.Desktop.SingleInstance.{…}.v1`；避免通用名字被其他对象占用导致 `CreateMutexW` 拒绝访问）。桌面程序默认资源根为 `<应用根>\data`，新配置 `resource_dir=""`，`resources::resolve_resource_root` 优先 `data` 并兼容旧 `data\GameSub`；导入仍复制到 `data\GameSub`。核心主循环用 `winmm` `timeBeginPeriod(1)` 与 16.667 ms 等间隔帧节拍；`src\music.rs` 的焦点动画为 520 ms smoothstep（0.6.1 起由固定队列的整列上滚取代）；`src\overlay.rs::marquee_offset` 为 0.6.0 的水平滚动（0.6.1 已删除）。随包 worker 的 `BroadcastSpeechTracker.expected` 在整段已确认录音内保留锚点（到 `source_end`）；`MusicTracker` 对切台/静音恢复增加最迟 1.5 s 旧歌词清理，保留 30 s 歌内保持。

本文说明 VeyraSub 0.6.1 的进程划分、模块职责、控制通道与配置数据流，供维护者定位问题、评估改动影响时参考。面向使用者的步骤见 [用户手册](USER_GUIDE.md)，验证范围与证据见 [验证记录](verification.md)。

> 0.6.1 的权威依据是当前源码与本次定向验证证据（**2026-12-25 最终冻结**：核心 `bin\veyrasub-core.exe` 905,216 字节 / 17:27:53 / SHA-256 `CE429F49D39DE250920B8FAE22DAEADF5048B1A60352E727DE5C2DFF5AB0A504`；根 GUI `VeyraSub.exe` 1,060,352 字节 / 17:00:26 / SHA-256 `E6FCE0BDAEF0B1CE82E897E0E0546276283D4A033E9404DC69DCB505CBAA3915`；Lead 复验 `overlay::tests` 24/0、`music::tests` 18/0、编辑器 29、legacy UI 564；QA `qa061_roll_test.py` 33/0、mock-only `protocol_smoke.py` 48/0、root smoke `qa061_root_smoke.py` 16/0；详见 [验证记录](verification.md)）。本文中的函数名、常量、路径来自当前源码；具体行号可能随修复漂移，引用时请以符号名为准。旧版本的完整验收结果保留在验证记录的版本历史中。

## 1. 概览

### 原生频谱和声纹计算

识别进程通过 `runtime/app/gamesub/rust_dsp.py` 加载 Windows 的 `bin/veyra_dsp.dll` 或 macOS 应用内的 `Frameworks/libveyra_dsp.dylib`。Rust 计算 512 点短时傅里叶变换的幅度谱、高通滤波、前后向峰值筛选和声纹峰值配对，也负责时间方向的 21 点中值滤波、指纹偏移投票、候选排序和命中归集。实时识别保留原有窗函数、镜像边界、频率坐标和指纹编码。原有可选的 GameSub 原生后端仍优先处理它支持的操作。

电台、音乐和 NPC 的紧凑索引使用 `veyra_probe_v1`。Rust 直接读取内存映射的计数、偏移和声纹记录，合并相邻帧的投票，按原始命中顺序处理同分候选。返回结果包括达到票数下限的候选及其相邻帧证据，另保留当前录音的低票命中供切换判断使用。Python 继续检查时长、最新证据、立体声和切换条件。警频的大型索引继续分段读取，避免把整份索引加载到工作集。缺少接口、索引布局不匹配或结果缓冲区不足时，该次查询回退到原算法。

警频使用独立的只读文件句柄。Rust 按声纹读取索引片段，每个读取器最多缓存 4 MiB 的索引数据、4096 段，另有目录和临时计算空间。大量命中时先按录音统计可能的票数上限，只有总票数不足的录音才会提前排除。不同录音落在同一计数桶时只会多保留候选，后续仍按原始录音和时间偏移逐条核验。索引范围或读取错误会显式报错，旧版动态库和不兼容的存储布局仍走原有读取路径。

实时音频的单声道和多声道重采样使用 Rust 多相 FIR。分块输入保留原采样网格和两侧滤波上下文。警频验证使用原生带通滤波、波形相关性计算、频谱平滑、重叠语音峰值检测及 176 / 352 点逆余弦变换。仅在同一声道、同一窗口的相同采样偏移之间复用幅度谱。候选通过重叠长度检查后才对输入波形进行滤波，同批候选共享滤波结果。模板格式、采样率和置信度阈值保持不变。

`veyra_peak_points_v1` 在 Rust 内初始化双向掩蔽包络、筛选峰值并按时间和频率顺序返回坐标。警频的普通和高密度提取共享同一窗口、声道和采样偏移的起音谱与输入摘要。跨窗口重新计算，以保留重采样相位和边界处理。

统一警频库在没有预期跟踪目标时，可以提前确认长录音的开头。仅有一个通过验证的位置、票数达到最低票数的两倍、最新证据不超过 250 毫秒且波形相关性至少为 0.60 时，才尝试用开头 300 毫秒定位。复核段排除所有搜索过的样本，至少再覆盖 300 毫秒。两段相关性分别至少为 0.65 和 0.45，并通过错位对照检查。未通过时保留原有多帧确认。游戏模式下，警频或 NPC 查询耗时达到 250 毫秒或更短的通道周期时，音乐加速搜索暂时退回基础频率，已知歌曲恢复期间的长窗查询间隔从 1 秒延至 1.5 秒。

Python 继续管理索引、缓存和字幕状态，NumPy 提供数组与部分数值计算。正式运行时不再包含 SciPy、Numba 和 llvmlite。导入或更新资源时，Rust 按原始顺序重建倒排索引。旧版动态库使用分块 NumPy 实现。任务歌曲和警频重置音效使用 Rust 双向滤波。NPC 媒体抑制、频谱模板和旧版动态库的备用实现使用 NumPy。SciPy 仅用于开发环境的数值对照测试。动态库按接口组检测能力，旧版本仍能使用已有的原生功能。

运行 `build.ps1` 时会一并构建并复制 DLL。只更新此库时，在项目目录执行 `cargo build --release --lib`，将 `target/release/veyra_dsp.dll` 复制到 `bin`，然后重新启动识别进程。识别资源无需重建。

可在启动前将环境变量 `VEYRASUB_RUST_DSP` 设为 `0` 做对照回放。DLL 缺失或无法加载时自动使用原路径。单次检索结果超出输出缓冲区时，当前查询交给原路径重新计算，避免截断候选。

VeyraSub 是一个只在 Windows 本机运行的实时字幕工具：采集系统正在播放的声音，由本地 worker 识别语言与字幕，再把字幕画在自己的透明置顶窗口中。它不读游戏内存、不改游戏文件、不上传音频。0.3.0 把用户入口换成了**原生 Windows 桌面 App**；0.3.1 修正音乐歌词的焦点与短暂静音保留。0.4.0 沿用这套进程与界面结构，把识别资源从发布包中拆出（由用户在 GUI 选择目录或导入），并把当前音乐歌词的超宽处理从截断改为水平 marquee。0.5.0 在保持两进程、回环 HTTP 与原生自绘界面的前提下，把警察警频从 `talk` 独立为第四区 `police`，新增主窗/编辑器同步的四类“识别类别”开关与每个区域各自的“延迟消失”，并调整了音乐与电台字幕的保留/发布时机。0.6.0 改为托盘+单实例桌面外壳、核心 1 ms 计时精度与固定帧节拍、worker 侧电台/音乐保持细化；0.6.1 给音乐区加入可调可见歌词条数（`lyric_lines`，默认 3），把音乐呈现重写为固定 `N+1` 槽队列 + 520 ms 整列上滚 + 折行，并把 worker 歌词窗口限制为最多 8 条带文字歌词。

### 1.1 0.3.0 新增与调整（0.3.1 与 0.4.0 沿用）

| 主题 | 0.2.1 | 0.3.0 |
|---|---|---|
| 默认入口 | `bin\veyrasub.exe` 是核心 CLI，用户用 `启动字幕.bat` 启动 | `bin\veyrasub.exe` 是 GUI 子系统的桌面 App；`bin\veyrasub-core.exe` 保存原核心 |
| 主界面 | Tk 启动器（`scripts\launch.py`） | 原生 Win32 主窗：Direct2D + DirectWrite 自绘，1040×690 逻辑像素 |
| 设置 | 浏览器打开本地设置页（`assets\settings.html`） | 主窗内打开的全屏透明分层编辑器（`src\gui\editor.rs`），直接拖拽区域并调样式（0.5.0 起为四区，见 §1.4） |
| 每区样式 | 字号、文字色、字体 | 另加背景色、背景不透明度、字体阴影（开关、颜色、不透明度、模糊、X/Y 偏移）共 8 个字段 |
| 整体不透明度下限 | 0.25 | 0.20 |
| 热键 | 核心自己注册 | GUI 自己注册 Ctrl+Alt+O / H / Q；它启动的核心带 `--no-hotkeys`，不重复注册 |
| 生命周期 | 用户分别关 bat/启动器 | “退出”或关主窗 → 优雅停止核心；超时才兜底结束 |
| 发布包 | 含 bat、Tk 启动器、网页设置页 | 默认不用、不随包发布这三者（留在源码树作 legacy） |

### 1.2 0.3.1 的音乐呈现修正

0.3.1 不改 GUI、HTTP 契约与配置字段，改动集中在音乐歌词的呈现时钟：

- **间奏焦点。** `src\music.rs::focus_target` 在 `current_index >= 0` 时返回当前句；在 `current_index == -1` 时取歌词窗口里第一个满足 `start_seconds >= position_seconds && end_seconds > position_seconds` 的即将到来句，找不到才退回 `first_cue_index()`，再退回 `current_index`。`MusicController` 用这个索引作为滚动动画目标，因此歌词窗口是 `[上一句, 下一句, 再下一句]` 时居中的是下一句，不会把焦点拉回索引最小的上一句；下一句真正成为当前句时焦点位置不变，只是从“无高亮”变为高亮。对应单测为 `src\music.rs::interlude_focuses_the_upcoming_cue_not_the_previous_first_row`。
- **worker 的本地呈现补丁。** `vendor\Veyra-LocalizationPlus\scripts\gamesub\python\gamesub\music.py` 与安装后的 `runtime\app\gamesub\music.py` 是同一份（文件内以 `VeyraSub local patch` 标注；SHA-256 `32053c24d6316da3bf43096e8a1f2188252992dbaf75ec4ad61791f3e5407792`）。`MusicTracker` 设置 `SILENCE_GRACE = 6.0`，并用 `super().__init__(replace(cfg, coast=12., track_memory=5.))` 把展示时钟的 coast 放宽到 12 秒；`update()` 在 `silent=True` 且静默未满 6 秒、旧状态为 `LOCKED` 且尚未过期时保留旧歌曲行。`track_memory=5` 的搜索锚点不变，`song_snapshot` 仍按 `min(line.expires, line.stamp + duration - line.pos)` 在歌曲自然结束时隐藏。该补丁是 0.3.1 引入的本地呈现宽限，不是新增识别来源。
- **回归测试。** 新增 `tests\music_gap_test.py`（5 项，使用内置 runtime 的 numpy/上游模块），覆盖 4 秒证据空白仍保持歌曲并向前走、行间空白保留播放上下文、歌曲结束仍隐藏、6 秒短暂静音宽限后停止、新歌在长空白后替换。`tests\e2e_test.py` 在系统有持续外部回环音频时把两条严格字节相等记录为 note，并补充 in-flight 上限与 credit 持续流动检查。

### 1.3 0.4.0：资源目录与当前歌词 marquee

0.4.0 不改进程结构、主窗/编辑器布局或 HTTP 契约，改动集中在资源来源与音乐呈现：

- **资源不再随包。** 发布包只含程序、内置运行时、许可和文档，不复制 `data\GameSub` 或其清单。`src\resources.rs` 负责资源目录定位、检查与导入；`src\gui\folder_picker.rs` 只负责原生文件夹选择框。
- **一个显式路径 `config.resource_dir`。** 默认空字符串；GUI 的“选择目录”写入校验后的资源根，“导入资源”复制到 `<app_dir>\data\GameSub` 并写入该目录。核心在 `--manifest` 未给时用它定位清单；配置了但找不到清单就报错，不回退到别处；为空才走默认搜索。手改配置仍需重新启动应用。
- **导入是复制，不是移动。** `resources::import_dir` 先检查源，再整树复制到 `<app_dir>\data\GameSub`；源与目标相同则只应用；目标位于源内拒绝；目标已有清单时 GUI 先确认覆盖，复制不删除目标里的多余文件。检查和复制在后台线程进行，成功后 `resource_dir` 才落盘；没有取消入口。
- **资源卡只做状态展示与入口。** Idle/Error 显示 `loaded / total`、摘要（未配置资源 / 全部就绪 / 加载中 / 资源不完整 / 正在导入…）和目录行；Running/Starting/Stopping、编辑器打开或导入中时两个资源按钮禁用。资源摘要由 GUI 的 `manifest_path` 刷新，不会启动第二套识别。
- **当前句超宽改为 marquee。** `src\overlay.rs` 对当前音乐 cue 的主行和次行各自按自然宽单行排版；放不下时按 `marquee_offset` 的“起始停留—滚出—尾停—返回”循环，速度 34 × DPI 缩放逻辑像素/秒，起始停 0.7 秒、尾停 0.9 秒。相邻歌词、歌名/歌手和占位仍用省略号；主循环靠 `music_scroll_active` 保持重绘。时序、触发 key 与单测见 §8.2。
- **验证范围收窄。** 0.4.0 只做针对性单元测试、两 bin `cargo check`、release 构建、真实 `resource_dir` 的 `--demo-once`，以及空/已配置两种主窗探针；没有全量 GUI/e2e/regions/protocol。见 §9、§10 与[验证记录](verification.md)。

### 1.4 0.5.0：四区独立、识别类别与延迟消失

0.5.0 仍是 Windows 桌面 App + `veyrasub-core.exe` 两个进程，不引入 WebView 或新的网络服务；改动集中在区域模型、上游事件归属、资源配置过滤、每区延迟消失与音乐/电台字幕时序：

- **四个独立区域。** `RegionKey::{Talk, Music, Npc, Police}`，对应 `config.json` 的 `regions.talk` / `regions.music` / `regions.npc` / `regions.police` 与四个独立 overlay 窗口。`police` 默认 `x=888, y=340, width=430, height=145, font_size=30, color=#FFE4D6`；`talk` 默认只占左侧 `1270×200`，不再嵌入警察字幕。四区互不清除彼此的显示（音乐快照只驱动音乐区）；旧的“`music` 归档后回退 caption”路径已移除，`source_kind == "music"` 的 caption 被忽略。
- **警察/混合通道规范化。** `police_unified` 资源产生的 `source_kind=police` 直接进 `police` 区。上游 `source_kind=mixed` 且 `channels` 非空、每个 `channel.source_kind` 都是 `police`（忽略大小写）时，`protocol.rs` 把整条的 `source_kind` 规范化为 `police`，进 `police` 区并显示“警察”；只有含非警察通道的真正混合仍为 `mixed`，留在 `talk` 区显示“对话”。`radio + podcast` 仍归 `talk`。
- **识别类别 `enabled_kinds`。** 顶层配置字段，默认 `["radio","music","npc","police"]`，非空、每项为四类之一，至少保留一个；主窗口资源卡的四色胶囊和原生编辑器底栏的“识别类别”多选读写同一字段。运行中（Starting/Running/Stopping）两处禁用，停止/启动失败后可改，写入 `config.json` 后**下次启动**才生效。核心在 `manifest::prepare_selected` 按类别过滤清单并写运行时清单；未启用类别对应的资源、字幕和音乐事件被排除。GUI 未启动时资源摘要来自原始清单；核心启动后 `/api/state` 报告的是过滤后的加载数。
- **每区“延迟消失” `regions.<key>.linger_ms`。** 整数毫秒，默认 `1000`，范围 `0..=60000`，四个区都消费。对 `talk` / `npc` / `police` 的普通字幕：cue 的上游有效窗口结束或收到 clear 后，当前字幕最多再保留这么久；期间新 cue 到达会立即替换，旧句不排队；`0` 立即消失。对 `music` 区：上游快照过期或被清空后，当前歌词快照最多再保留这么久，之后才隐藏（`0` 立即隐藏）；它叠加在 worker 侧的 30 秒保持与歌曲自然结束截止之后。编辑器工具条的“延迟消失”按 100 ms 步进。
- **音乐保持 30 秒与间奏高亮。** worker 的 `MusicTracker`（`runtime\app\gamesub\music.py` 本地补丁）从最后一次确认锁定起最多保持 30 秒：已确认歌曲在短暂静音/间奏/未确证新歌候选时保持旧歌词并继续高亮与前进；新歌经两击确认后立即替换；歌曲到达自然结束（`stamp + duration - pos`）仍按原规则立即截止。间奏/最后一句之后，快照把最近一次已显示的歌词句作为 `current_index` 高亮并围绕它给出窗口；前奏阶段 `current_index = -1`，焦点取即将到来的第一句。
- **电台新句立即发布。** 上游电台/播客/警察的说话人识别不再等待旧句 TTL 到期才发新句：新 cue 在当前句仍处于活动期时就发布，避免连续说话时漏掉第一句；字幕状态机依然按显示模式与 `linger_ms` 呈现。
- **验证范围收窄。** 0.5.0 只做与上述改动直接相关的定向单测和 `tests\qa050_core_test.py` / `tests\qa050_gui_test.py`、`tests\radio_cue_test.py`、`tests\music_gap_test.py`，不重跑 0.3.1 的全量 GUI/e2e/protocol/regions 套件。见 §9、§10 与[验证记录](verification.md)。

### 1.5 0.6.1：歌词条数与整列上滚

0.6.1 不增加区域、不改识别链路或配置结构，只改音乐区的歌词呈现与一个配置字段：

- **可见条数 `regions.music.lyric_lines`。** 整数 1–7，默认 3。按歌词条目计——一条歌词即使折成多行仍只算 1 条；界面另有 1 条隐藏预载不计入可见条数。**它是配置的可见条数上限（按 cue 计），静止且区域高度足够时配置的 N 条非空条目经统一自适应字号完整显示在歌词视口内**：区域较矮时按槽位角色名义单行高度统一缩小字号与间距（下限 34%，默认 N=1/3 不缩、N=5 约 0.925、N=7 约 0.693，高度 520 时 N=5/7 不缩）；字号不随折行高度缩小，极长折行仍可能超出可视区被裁切，不承诺任意内容都完整可见。`config.rs` 在 `sanitize` 中对四个区都执行“0 回默认 3、其余夹到 1–7”，但 `validate_wire` 对任意区里出现的非负整数超过 `u32` 上限才报错；`main.rs` 只把 `regions.music.lyric_lines` 传给 `music.set_visible_lines`，其余三区的值被忽略（结构上仍保留并由界面写 3）。原生编辑器仅选中音乐区时在工具条提供“显示歌词条数” `−` / `+` 步进器；legacy 网页设置页仅选中 `music` 区时显示同一数字输入（1–7）；两处保存都走既有 `config.json` 与 `POST /api/config`，运行中保存后核心立即重建可见队列（不播滚动）。
- **固定 `N+1` 槽队列（`src\music.rs`）。** `MusicController` 保留一个长度 `visible_lines + 1` 的槽数组：`focus_slot = N / 2`，焦点句固定在焦点槽，上方是已播句、下方是待播句，最后一槽是隐藏预载（正常静止时位于视口下方）。`focus_target` 仍是目标句：`current_index >= 0` 取当前句；否则取第一个满足 `start_seconds >= position_seconds && end_seconds > position_seconds` 的即将到来句，再退回首句/`current_index`。新歌、首次快照、跳句、回跳、`set_visible_lines` 或没有相邻预载时直接 `build_buffer` 重建；目标恰为当前槽下一槽时启动一次 520 ms smoothstep 的 `roll`。整段不缓存整首：buffer 只含围绕目标的 `N+1` 个条目，且 `song_snapshot` 本身只提供有限窗口（见下）。
- **上滚只在完成时换槽。** `roll` 期间旧槽数组和 `appended` 快照保持不动，只按 `started` 计算 `progress = smoothstep((now - started) / 520ms)`；满 520 ms 的 `tick` 才执行 `finish_roll`：`rotate_left(1)` 删除顶部旧句，把动画前预载到 `appended` 的底部条目写入最后一槽。**最终冻结修复：** `finish_roll` 旋转追加后按当前活跃快照只补齐空槽，滚动期间因截断窗口/空槽没有预载的下一句在完成时补入（不再缺下一句）；`build_lyric_blocks` 逐槽保留 `None` 占位，末槽隐藏规则不再挤掉或错位聚焦句。若此时目标又前进到相邻槽则立刻开始下一次滚动，否则若末槽为空仅补入新的隐藏 lookahead（不重启动画）。动画进行中上游目标若变到相邻下一句，则排队等待当前滚动完成；跳句/回跳/换歌则取消动画并重建。worker 保持/过期与 `linger_ms` 规则不变：`on_event` 在快照过期后走 linger，不因 `set_visible_lines` 或滚动延长过期时刻。
- **布局与绘制（`src\overlay.rs`）。** `draw_music` 先按 `music_placeholder(music, mode)` 判断纯音乐/暂无歌词占位；否则对每个非空槽用 `compose_lyric(cue, mode)` 取主/次行，在固定文字宽 `text_w = w - 2⋅pad_x` 内用 DirectWrite `WRAP` + 省略号**折行**，主行粗体、次行常规（次行带小间隙），行高 `size×1.34`；垂直最大高度按焦点/相邻角色限制，**字号由高度自适应统一缩放**：`draw_music` 按槽位角色（焦点主行、焦点次行、相邻句主行）的名义单行高度、`pair_gap=4·scale`、`role_gap=8·scale` 计算所需高度并统一缩放字号与间距，下限 `MIN_LYRIC_FIT_SCALE = 0.34`（缩小时留 0.5% 亚像素余量），并为滚动目标槽预留；默认高度 N=1/3 保持 1.0、N=5 约 0.925、N=7 约 0.693，高度 520 时 N=5/7 均不缩；字号只依角色与几何，不随折行高度缩小，极长折行超出视口时仍会被裁切。`lyric_slot_layout` 把焦点槽以 `lyrics_center` 居中、上下相邻槽依次排开（`role_gap=8⋅scale`），最后一槽推到 `lyrics_bottom` 下方作为隐藏预载；滚动时为每个源槽算出目标槽（源槽 `s` 的目标是 `s-1`），旧焦点槽向目标位置插值、新槽从下方进入，顶部旧焦点槽作为额外退出行淡出；用 `PushAxisAlignedClip` 裁剪在歌词视口内。滚动期间相邻句按 `NEIGHBOR_SCALE=0.72` 与 `NEIGHBOR_ALPHA=0.42`、焦点句 `FOCUS_ALPHA=0.98`（次行 `FOCUS_SECONDARY_ALPHA=0.80`）经 `lyric_emphasis` 连续过渡到焦点样式；静止时相邻句以小号/暗色围绕焦点。超宽一律折行、没有横向跑马灯，也没有逐字高亮。
- **worker 歌词窗口。** `runtime\app\gamesub\music.py::song_snapshot` 只保留最多 8 条带文字（有标题/原文）的歌词：当前句（或间奏时最近已播句、前奏时下一句）之前最多 3 条有效文字歌词、当前句本身、之后最多 4 条（为界面 7 条可见 + 1 条隐藏预载留出范围）；无文字条目跳过，不收集整首。`MusicTracker` 的 30 秒保持、1.5 s 静音旧行清理和自然结束硬截止保持 0.6.0 语义。
- **验证范围。** 只做与 `lyric_lines`、歌词队列/上滚、折行绘制和 worker 歌词窗口直接相关的定向验证：Rust `music::` / `overlay::tests::` / `config::tests::` 单测，`tests\music_gap_test.py`，`tests\ui_settings_test.js` 以及 QA 的针对性桌面/真实渲染核对；不重跑旧版完整套件或全量 `cargo test`。实际数字和证据见 [验证记录](verification.md)，未验证边界见 §10。

### 1.6 设计约束

- **仅本机、仅本地处理。** 音频、识别、配置都在本机；回环 HTTP 只监听 `127.0.0.1` 的临时端口，不对外暴露。
- **不修改游戏文件。** 读取的是游戏字幕资源与系统回环音频；缓存与清单输出都在 VeyraSub 自己的目录。
- **两进程而不是单进程。** 桌面外壳与核心做进程隔离：核心沿用稳定的命令行/HTTP 契约与 `--no-hotkeys`，崩溃或卡死时外壳仍可给出错误条并强制收尾。
- **单实例。** GUI 用命名互斥量保证只有一个主窗；再次启动时把已有窗口带到前台后退出。
- **不引入 WebView。** 主窗和编辑器都用系统 Direct2D/DirectWrite 自绘，不依赖浏览器运行时，也不启动浏览器。
- **源码结构保持 Rust 主控。** 识别仍由 Rust 核心经本地 HTTP 驱动 Python worker；Python 只是 `runtime\` 内的本地 worker 运行时和测试脚本的解释器。
- **资源与软件包分离。** 发布包不带识别资源；不自动下载、不修改用户的源目录。只有用户明确点“导入资源”才复制到应用自己的 `data\GameSub`。
- **识别类别只在启动时过滤。** 四类识别是同一份资源清单中的不同资源包；类别开关改变下次启动加载哪些资源，不会在运行中热插拔 worker，也不改上游代码或识别模型。

## 2. 进程与文件布局

### 2.1 两个可执行文件

| 文件 | 子系统 | 源码入口 | 角色 |
|---|---|---|---|
| `bin\veyrasub.exe` | Windows GUI（`#![windows_subsystem = "windows"]`） | `src\bin\veyrasub.rs` → `src\gui\mod.rs` | 桌面 App。默认前端；决定本次调用是启动 GUI 还是把旧核心参数转发给 `veyrasub-core.exe` |
| `bin\veyrasub-core.exe` | 控制台 | `src\main.rs` | 原核心：采集、worker、协议、清单、字幕调度、overlay 窗口、回环 HTTP、核心 CLI/热键 |

`Cargo.toml` 显式声明两个 bin（`veyrasub-core` → `src/main.rs`，`veyrasub` → `src/bin/veyrasub.rs`），`autobins = false`，version 为 0.6.1。两者是两次编译产物，必须放在同一目录：桌面 App 默认在自身目录找 `veyrasub-core.exe`（可用 `--core` 指向别处）。

发布包还带 `runtime\`（本地 Python、识别依赖与 worker 脚本）、许可与文档；`bin\` 里只有这两个 exe 不够启动。**0.4.0 起发布包不再带 `data\GameSub\` 或任何识别资源/清单**，由用户在首次使用时选择已有目录或导入一份。目录表见 [README 的目录结构](../README.md#目录结构)。

### 2.2 源码模块

| 文件 | 主要职责 |
|---|---|
| `src\bin\veyrasub.rs` | 入口分类（`--core` / `--gui` / 硬核心 flag / 默认 GUI）与同目录核心转发；只做分派，不显示界面 |
| `src\gui\mod.rs` | GUI 参数解析 `Cli`、单实例互斥量、进程 DPI 感知、`run(cli)` 引导 |
| `src\gui\app.rs` | 解析路径（app-dir/config/python/core/manifest）、读取初始配置、创建 `BackendHandle`、进入 `main_window::run` |
| `src\gui\backend.rs` | 核心子进程的启动/接管/停止、回环 HTTP 客户端、设备枚举、`ui-state.json` 读写、资源摘要与 `resource_dir` 同步；对 UI 只暴露快照和命令 |
| `src\gui\main_window.rs` | 主窗类与消息循环、1040×690 自绘布局和命中区、设备下拉、错误条、三张卡片；资源卡状态、选择/导入及后台进度；0.5.0 的四类识别类别胶囊（`main.kind.*`）；GUI 热键注册；创建/关闭编辑器并处理 `EditorOutcome`；退出 |
| `src\gui\draw.rs` | Direct2D/DirectWrite 的通用绘制辅助（文字、圆角矩形、渐变、图标路径等） |
| `src\gui\theme.rs` | 深墨 + 琥珀色板、圆角、间距等设计常量与颜色工具函数 |
| `src\gui\editor.rs` | 全屏透明分层编辑窗：四区（含 `police`）真实预览、拖拽/八手柄缩放、每区工具条（含“延迟消失”步进；仅音乐区选中时含“显示歌词条数”1–7 步进）与 3 种 popover、底栏“识别类别”与全局控件；预览按 `lyric_lines` 绘制同一队列片段；只改工作副本并发布 `Saved`/`Cancelled` |
| `src\gui\folder_picker.rs` | 0.4.0：用 Win32 Shell 的 `SHBrowseForFolderW` 打开原生文件夹选择框，返回路径或取消；不读写资源 |
| `src\gui\test_api.rs` | 仅在 `VEYRASUB_GUI_TEST=1` 时开启的回环测试 API，把 GUI 快照、命中区与编辑器草稿序列化给 QA |
| `src\resources.rs` | 0.4.0：资源目录验证与导入；`find_manifest`、`inspect_dir`、`import_dir`、`default_resource_root`，以及全部字段文件检查 |
| `src\main.rs` | 核心入口与主循环：解析核心 CLI、按 `enabled_kinds` 准备清单、启动采集与 worker、接收 worker 消息、驱动四区字幕状态/延迟消失/音乐控制（歌词队列时钟、可见条数、滚动帧）与四个 overlay、注册/关闭核心热键、启动/关闭设置 HTTP 服务、写 `runtime\instance.json` |
| `src\config.rs` | `Config`/`RegionConfig` 数据模型（四区 + `enabled_kinds` + `linger_ms` + `lyric_lines`）、默认值、`sanitize`、严格反序列化、原子写盘 |
| `src\settings.rs` | 核心的回环 HTTP（`/api/state`、`/api/config`、`/api/action`）、旧设置页内容、`instance.json` |
| `src\overlay.rs` | 四个独立置顶透明字幕窗的创建、绘制、样式、显示/隐藏；音乐歌词视口（折行、槽位布局、`lyric_emphasis` 滚动过渡、纯音乐/暂无歌词占位）；预览复用同一套歌词布局 |
| `src\audio.rs`、`src\worker.rs`、`src\protocol.rs`、`src\manifest.rs`、`src\caption.rs`、`src\music.rs`、`src\events.rs`、`src\font.rs`、`src\error.rs` | 采集、worker 进程、协议消息（含 `mixed` 全警察规范化与 `music` 快照解析）、清单资源（`prepare_selected` 按类别过滤）、字幕状态机、音乐歌词队列/保持/520 ms 整列上滚、事件、自备字体、错误类型 |

### 2.3 运行期文件

| 路径 | 写入者 | 内容与说明 |
|---|---|---|
| `<app_dir>\config.json` | GUI（保存编辑器 / 资源卡）、核心（`POST /api/config`） | 字幕配置、`resource_dir` 与 `enabled_kinds`，见 §7。GUI 启动时读它；缺失时 `config::load` 会先写默认配置；内容非法时核心记录错误并使用内存默认值，不覆盖磁盘文件 |
| `<app_dir>\ui-state.json` | GUI `backend.rs` | 记住上次选择的输出设备：`{"device_id", "device_name", "device_label"}`（后两项目前同值，为兼容保留）；没有显式选择时 `device_id` 为 `null`。与 `config.json` 分开，避免把设备状态混进字幕配置 |
| `<app_dir>\runtime\instance.json` | 核心 `settings.rs` | `{"pid", "settings_url", "font"}`：核心的 PID 与回环设置服务地址，供第二次启动/停止时定位，不写则核心没起设置服务（`--no-settings-server`） |
| `<app_dir>\runtime\gui-test-port.txt` | GUI `test_api.rs` | **仅** `VEYRASUB_GUI_TEST=1` 时写，内容是测试 API 的端口；正式运行不产生 |
| `<app_dir>\runtime\gui-core.log` | GUI 重定向核心 stdout/stderr | 每次 GUI 启动核心时截断重写（`truncate`），排查启动/运行失败先看它 |
| `<app_dir>\logs\veyrasub.log` | 核心 | 运行日志：清单、设备、worker、协议、overlay、热键等 |
| `<app_dir>\runtime\python.exe` | 发布包/runtime 安装脚本 | 默认 Python 解释器，可用 `--python` 覆盖 |
| `<app_dir>\runtime\manifests\veyrasub-resources.json` | 核心 `manifest.rs` | 从 `--manifest` / `resource_dir` / 默认搜索得到的原始清单按 `enabled_kinds` 过滤出的运行时清单 |
| `<app_dir>\runtime\worker\...` 等 | worker | 本地识别进程的临时文件与状态 |
| `<app_dir>\data\GameSub\` | GUI（仅用户点“导入资源”时） | 0.4.0 可选的应用内资源副本；整树复制、覆盖同名文件但不删除多余文件。发布包不含它 |

`<app_dir>` 的确定规则（`config::default_app_dir()`）：若当前 exe 的父目录名是 `bin`（忽略大小写）且上一级目录存在 `runtime` 或 `data`，则取上一级；否则取 exe 所在目录。因此 `VeyraSub\bin\veyrasub.exe` 默认以 `VeyraSub\` 为 app_dir。`--app-dir` 可覆盖。

## 3. 入口与命令行分派

`src\bin\veyrasub.rs` 是当前唯一默认入口。它没有自己的帮助页：凡是核心语义的参数都被**原样转发**给同目录的 `veyrasub-core.exe`，由核心打印帮助或报错。

### 3.1 判定顺序

1. **`--core`**：强制走核心。`--core` 后可接一个以非 `-` 开头的路径当作核心 exe，也可不接（用同目录默认）；`--core=<exe>` 亦可。标记本身从转发的参数中移除。这是最高优先级，`--gui` 不能盖过它。
2. **`--gui`**：强制进入桌面 App（即使同时带着下面 3、5 中的核心参数也不转发）。
3. **硬核心 flag**：转发。列表 `CORE_ONLY_FLAGS`：`--demo`、`--demo-once`、`--no-settings-server`、`--no-capture`、`--no-hotkeys`、`--open-settings`、`--list-devices`、`--version`、`-V`、`--help`、`-h`。带 `--flag=value` 形式也按 flag 名识别。
4. **`--app-dir` 或 `--config`**（没有 3 的 flag 时）：启动桌面 App。此时 `--python`、`--manifest`、`--device-id`、`--device-label` 作为 GUI 选项交给 `gui::Cli::parse`，GUI 再在启动内部核心时转发 `--python`、`--manifest`、设备与 `--config`。
5. **共享取值 flag**：`SHARED_CORE_FLAGS` = `--python`、`--manifest`、`--device-id`、`--device-label`。它们单独出现（且没有 `--gui`）时仍意味着旧核心 CLI → 转发；只有与 `--gui` / `--app-dir` / `--config` 同用才被 GUI 接收。这是当前实现中的一个易错点，QA 的 CLI 测试覆盖了“单独给出共享选项仍转发、与 GUI 选项同用则进 GUI”。
6. **其余情况**（无参数、只有 `--verbose` / `-v`、只有未知 token）→ 桌面 App。

转发时：与 `veyrasub.exe` 同目录的 `veyrasub-core.exe`（或 `--core` 覆盖的路径）接收参数；`veyrasub.exe` 继承标准输入输出并返回核心的退出码。若解析出的核心路径与自身是同一个文件（例如被误重命名成核心），会向 stderr 说明并返回 1。

### 3.2 转发和 GUI 的差别

- 转发在 `src\bin\veyrasub.rs` 完成，参数**原样**交给核心解析；核心参数写错由核心在 stderr 报错并退出 2。由于 `veyrasub.exe` 是 GUI 子系统，stderr 在资源管理器/终端里的可见性随启动方式不同；需要可靠输出时直接调用 `bin\veyrasub-core.exe`，或把输出重定向到文件。
- GUI 自己的 `Cli::parse`（`src\gui\mod.rs`）只识别 `app_dir`、`config`、`python`、`manifest`、`core`、`device_id`、`device_label`、`verbose`、`gui`；支持 `--name=value` 与 `--name value`；**未知 token 静默忽略**，不因一个不认识的启动器参数挡住窗口。这与核心“未知参数报错”不同。
- 因此：`veyrasub.exe --help`、`--version`、`--list-devices`、`--demo` 看到的是**核心**的行为与提示；只带 `--app-dir`、`--config` 则进 GUI，并把该目录/配置传给 GUI 与它启动的核心。

### 3.3 GUI 启动序列

`src\bin\veyrasub.rs` 判定 GUI → `gui::run(cli)`：

1. `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)`，必须在任何窗口创建前。
2. `acquire_instance()`：`CreateMutexW(Local\VeyraSubApp)`。
   - 首次：返回 `First(guard)`，继续。
   - 已有实例：关闭自己的句柄，最多 12 次、每次 80 ms 用 `FindWindowW("VeyraSubAppClass")` 找主窗，找到就 `ShowWindow(SW_RESTORE)` + `SetForegroundWindow`，然后本进程返回 0。
   - 互斥量创建因非“已存在”的原因失败时，不锁死用户：按正常实例继续启动。
3. `app::resolve_paths(cli)` 解析 app_dir/config/python/core/manifest。默认值见 §2.3；核心默认 `<exe 目录>\veyrasub-core.exe`；python 默认 `<app_dir>\runtime\python.exe`；仅当传了 `--manifest` 才把它交给内部核心。没有传时由核心自己读配置文件里的 `resource_dir`，再按默认位置搜索（§8.1）。
4. `config::load(&config_path)`：成功取配置；失败（读不了或不合法）时用 `Config::default()` 并把错误显示到主窗错误条，**不覆盖磁盘上的旧文件**，等待用户在编辑器保存。
5. 创建 `BackendHandle`（启动管理线程与定时轮询），进入 `main_window::run`。

## 4. 后端管理器（`src\gui\backend.rs`）

UI 线程不直接碰子进程或 socket。`BackendHandle` 内部有一条管理线程，用 `mpsc` 收命令 `Cmd`（`Start`、`Stop`、`ToggleVisible`、`ApplyConfig`、`RefreshDevices`、`SelectDevice`、`SetResourceDir`、`Shutdown`、`DevicesListed`），用每 50 ms 一次（`RECV_TICK`）的 `recv_timeout` 作为节拍驱动状态机；UI 只读一份克隆的 `BackendSnapshot`。

### 4.1 对外快照

`BackendSnapshot` 是 UI 的唯一数据源：

- `status`: `BackendStatus::{Idle, Starting, Running, Stopping, Error(String)}`
- `backend_url`、`backend_pid`、`shutdown_done`
- `devices: Vec<Device{id,name,is_default}>`、`devices_loading`、`selected_device`、`selected_device_name`
- `last_error`、`worker`、`worker_detail`、`device`、`capture`、`packets_sent`
- `resources_loaded`、`resources_total`、`resources_issues`
- `generation`（快照代次，UI 据此决定何时重画）

`DEFAULT_DEVICE_LABEL = "系统默认输出（跟随 Windows 切换）"`，表示不指定设备 id，由核心跟随 Windows 默认输出。

### 4.2 启动：接管或新建

`cmd_start()` 只接受 `Idle` 或 `Error` 状态：

1. **先尝试接管已运行的核心。** 读 `runtime\instance.json`，用短超时（连接 250 ms、读 300 ms）请求其 `settings_url` 的 `/api/state`。成功则 `adopted = true`，记录该核心的 pid 与 URL，直接进入 `Running`，不再启动第二个核心。这使 GUI 可以接管此前从核心 CLI 启动的实例。
2. **没有存活实例**：`spawn_core()` 启动自己的 `Child`，状态进入 `Starting`，`deadline = now + 12 s`。每 80 ms 轮询实例文件/状态，直到 `/api/state` 回答、进程提前退出或超时；超时/失败进入 `Error`，把原因写进 `last_error`。

`spawn_core` 的完整启动参数：

```
veyrasub-core.exe --app-dir <app_dir> --config <config_path> --python <python_exe>
                  [--manifest <manifest>] [--device-id <id> --device-label <label>]
                  --no-hotkeys
```

- 只有设备被显式选择（`selected_device` 非空且去空格后非空）才传 `--device-id`/`--device-label`；label 为空时用 id。默认“跟随 Windows”不传，核心自己用系统默认设备。
- 只有显式传了 `--manifest` 才出现在命令行；`resource_dir` 不经这里传，核心从 `--config` 指向的配置读取（§8.1）。因此运行中或下次启动更换资源时，关键是已写盘的 `resource_dir`。
- 环境变量 `VEYRASUB_NO_BROWSER=1`；即使核心的旧路径想去开浏览器也会被拦住。
- `--no-hotkeys`：全局热键由 GUI 独占，核心不再注册。
- 标准输入接空设备；stdout/stderr 写入并截断 `runtime\gui-core.log`（打不开时退回 null），不弹控制台。
- Windows 创建标志 `CREATE_NO_WINDOW`（0x0800_0000），所以 `veyrasub-core.exe` 是控制台子系统也不会闪黑窗。

常量：`START_TIMEOUT = 12 s`、`START_POLL_INTERVAL = 80 ms`、`STATE_POLL_INTERVAL = 120 ms`、`STOP_WAIT = 5 s`。

### 4.3 运行与轮询

`tick_running` 每 120 ms 请求一次 `/api/state`（连接超时 400 ms、读超时 500 ms），把 `config` 之外的运行字段（`status`、`worker`、`device`、`capture`、`packets_sent`、资源计数/问题、`generation` 等）写入快照，驱动主窗状态 pill、资源卡与“已发送”数字。连续失败时：

- `FAIL_SOFT = 6`：累计到 6 次连续失败先核对子进程是否还活着；
- `FAIL_HARD = 12`：再失败则判定核心已死，进入 `Error` 并写 `last_error`。

`ToggleVisible` 只是向核心 `POST /api/action {"action":"toggle_visible"}`（连接 250 ms/读 600 ms），由核心切换四块字幕的显示；核心不在 `Running` 时不会发。

`ApplyConfig` 仅在 `Running` 时 POST 同一路径的 `/api/config`（连接 400 ms/读 1500 ms，超时比普通 action 长）。HTTP 2xx 视为成功，并只清除以“应用配置失败”开头的旧错误；非 2xx 或网络错误把 `last_error` 设为“应用配置失败：…”。**它是异步命令**：调用方（主窗保存处理）不等它的结果；成败都通过后续快照的 `last_error` 体现。见 §6.5。

### 4.4 设备枚举

`begin_device_refresh()` 把序号 `seq` 加一，在独立线程里运行 `veyrasub-core.exe --list-devices`（`CREATE_NO_WINDOW`，stdin 空，stdout/stderr 捕获）。核心以 JSON 数组打印设备；`parse_devices` 先直接解析，失败时容忍 JSON 前面混入日志行，从每个 `[` 起再试。结果通过 `Cmd::DevicesListed` 回管理线程：

- 序号不等于当前 `seq` 的旧响应被丢弃（避免快速点“刷新”时旧结果盖新结果）。
- 成功则更新 `devices`，清 `devices_loading`；若此前有设备错误且它正是当前 `last_error`，一并清掉。
- 失败则设 `device_error`；只有列表为空时才写进 `last_error`（不让一次刷新失败盖掉更重要的启动错误），旧列表保留。

启动时 `load_ui_selection(app_dir)` 读设备记忆：先读 `ui-state.json`；只有它**读不出/不是合法 JSON** 时才退回读旧 `launcher.json`（0.2.x 的设备选择尽力迁移）。`ui-state.json` 只要合法就优先，哪怕它明确记的是 `device_id: null`（跟随系统默认）。两种文件都接受 `device_id` / `selected_device` / `device` 以及 `device_name` / `device_label` / 内联的 `{id,name}` 形态。

选中设备时 `cmd_select_device(id, name)` 把选项规范化为 `(Option<String>, 显示名)`：`None` → 默认标签；`Some(id)` → 名字优先用调用方给的/列表里找到的，否则用 id。随后同步写 `ui-state.json`（临时文件 + 重命名）；写入失败被忽略（设备选择只是偏好，不影响运行）。设备切换只在 `Idle`/`Error` 状态下允许；运行中切换会被 UI 禁用（核心在启动时读取设备）。

### 4.5 停止与退出

- **“停止字幕”**（`cmd_stop`）：仅 `Running`/`Starting` 可进入 `Stopping`。先向已知的 `backend_url` 发 `POST /api/action {"action":"quit"}`（每 120 ms 重试直到 `quit_sent` 或超时）；若是 `Starting` 还没得到 URL，则从 `instance.json` 读，并核对 pid 属于自己的 `Child`（或接管时记录的 pid）后才用。
  - 自己启动的 `Child` 用 `try_wait()` 检测退出；
  - 接管的实例要靠 `/api/state` 不再可达来判断（每 100 ms 一探）；
  - 距上次 `quit_sent` 满 `STOP_WAIT = 5 s` 仍未退出 → `force_terminate_child()`：自己的 `Child` 先 `kill()` 再 `wait()`，接管的 pid 用 `TerminateProcess`。之后 `complete_stop()` 清掉实例文件（**仅当其中的 pid 等于自己这轮的核心 pid**）、回收子进程句柄、回到 `Idle`。
- **“退出”/关主窗**（`Cmd::Shutdown`，`cmd_shutdown`）：置 `shutdown_requested`，然后与停止同样的流程；`complete_stop` 看到该标志时置 `shutdown_done = true` 并让管理线程退出，主窗收到后 `PostQuitMessage`，GUI 进程结束。
- 退出期间主窗把热键注销、禁用大部分控件；`exiting` 状态下再次点退出或热键 Q 都不会重复触发。

需要注意的边界：如果核心不是由这个 GUI 启动、只是被接管，而它又不响应 quit，`TerminateProcess` 会按记录的 pid 结束它；若它在此之前已经退出且 PID 被别的无关进程复用，这是纯粹按 PID 兜底的固有风险，正常情况下（5 s 内响应）不会走到。

### 4.6 资源目录、摘要与导入（0.4.0；0.5.0 增加识别类别）

`BackendConfig` 新增 `resource_dir: Option<PathBuf>`；`app.rs` 把 `config.resource_dir.trim()` 后的非空字符串转为 `Some`，空字符串为 `None`。`BackendHandle::set_resource_dir(dir)` 发送 `Cmd::SetResourceDir`：

- 管理线程的 `cmd_set_resource_dir` 更新 `self.cfg.resource_dir`。
- `manifest_path(cfg)` 的优先级是：显式 `manifest` → `resources::find_manifest(resource_dir)` → `<app_dir>\data\GameSub\.distribution\resources.json`。`read_manifest_total` 只计 `"enabled": true` 的资源项，**不按 `enabled_kinds` 过滤**；它是未启动/启动失败时的 GUI 摘要。
- 只有当前是 `Idle` / `Error` 时才把快照的 `resources_loaded`、`resources_total` 设为这个总数并清空 `resources_issues`；运行中设置资源不会即时切换，下一次 `Start` 才会由核心重新解析配置。

GUI 资源摘要只在 Idle/Error 时由这份清单重算，因此未启动时的 `4 / 4` 是“清单启用的四类资源齐全”，不是 worker 正在运行。若已配置的 `resource_dir` 在 GUI 这里找不到清单，`manifest_path` 会退回 `<app_dir>` 内默认位置读摘要；核心真正启动时则对无效的已配置目录明确报错（§8.1）。正常通过“选择目录”/导入写入的目录已经过 `inspect_dir` 校验，不会进入这个分叉。

**0.5.0 的识别类别。** 未启动时，资源卡四个类别胶囊与 `ctx.config.enabled_kinds` 一一对应，切换后立即 `config::save`；此时数字仍来自原始清单的 `read_manifest_total`，所以可能看到 `4 / 4` 加“已启用 N 类”。点“启动字幕”后，核心的 `/api/state` 覆盖 GUI 摘要：`loaded/total` 按 `enabled_kinds` 选出的清单计算（如只启用电台、NPC 时是 `2 / 2`），同时反映到运行状态卡。核心运行时不要在 GUI 或 `config.json` 改动类别来企图热切换。

`main_window.rs` 的资源卡与操作：

- **状态派生。** `importing` 显示“正在导入…”；`all_ready = total > 0 && loaded >= total` 且启用类别数 1–3 时显示“已启用 N 类”；`all_ready` 且四类全选显示“全部就绪”；Starting/Running/Stopping 且未就绪显示“加载中”；`total == 0` 显示“未配置资源”；其余为“资源不完整”。数字是 `loaded / total`，后跟“类资源可用”。目录行在配置为空时显示“目录：自动查找 data\GameSub”，否则显示已保存路径。
- **识别类别胶囊（0.5.0）。** 四个胶囊常驻资源卡（`main.kind.radio`、`main.kind.music`、`main.kind.npc`、`main.kind.police`），标签“电台 / 音乐 / NPC / 警察”，选中时填充对应区域强调色、未选变暗；旧版按 `total>0 && index<loaded` 点亮的独立圆点由可点击胶囊取代。点击走 `toggle_kind`：仅在 `buttons_enabled` 时接受；最后一个已选类别再点无效；否则更新 `ctx.config.enabled_kinds`（保持 `radio,music,npc,police` 顺序）并保存，失败则回滚并写 `local_error`。运行中不热切换，只在下次 Start 被核心读取。
- **按钮与胶囊可用性。** `buttons_enabled = (Idle | Error) && !exiting && !editor_open && !importing`；因此 Running、Starting、Stopping、编辑器打开、退出中、导入进行中时类别胶囊和目录按钮都禁用。按钮命中区 id 是 `main.resources.choose`、`main.resources.import`（导入中标签变为“导入中…”）。
- **选择目录。** `folder_picker::pick_folder` 用 Win32 Shell 的 `SHBrowseForFolderW`（`BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX`，以主窗为 owner）选文件夹。取消是 no-op；选中后 `resources::inspect_dir` 校验；失败写 `local_error = "识别资源目录不可用：{err}"`。成功调用 `apply_resource_dir(root)`：把路径写入内存配置并 `config::save`（失败 `"保存资源目录失败：{err}"`），清旧错误，然后 `backend.set_resource_dir(Some(root))` 刷新摘要。选择只读，不复制。
- **导入资源。** 先 `inspect_dir` 源目录（失败同上），目标固定是 `resources::default_resource_root(app_dir)`（`<app_dir>\data\GameSub`）。源根等于目标时只 `apply`，不再复制；若目标已有清单，用 `MessageBoxW(MB_YESNO | MB_ICONQUESTION)` 询问“继续导入会用…同名文件覆盖它们”，选否/关闭则取消；目标已有散落旧文件但没有清单时直接导入。复制由命名 `resource-import` 的后台 `std::thread` 调 `resources::import_dir`，UI 每帧 poll 一个 `mpsc` 结果：`Ok(info)` → `apply_resource_dir(info.root)` 自动应用；`Err` → `local_error = "导入识别资源失败：{err}"`；线程创建失败显示“无法启动资源导入：{err}”。没有取消按钮。

`src\resources.rs` 的目录约定与安全边界：

- `find_manifest(selection)` 接受文件（文件名忽略大小写为 `resources.json`）或目录。目录依次查找 `.distribution\resources.json`、`resources.json`、`GameSub\.distribution\resources.json`、`data\GameSub\.distribution\resources.json`、`GameSub\resources.json`、`data\GameSub\resources.json`。因此可选 `GameSub`、`.distribution`、直接清单、`data` 或应用根。
- `inspect_dir` 读取清单 → `manifest::filter_document` → 校验。清单必须过滤出至少一个启用的已知资源；每个启用资源的 `database` 必须是非空字符串且指向实际文件；`PATH_FIELDS`（`index`、`conversations`、`track_index`、`templates`、`spectral_templates`、`police_metadata`、`references`、`police_reset_audio`、`mission_lyrics`、`config`、`subtitles`）的非空路径（字符串或数组/对象内的路径）也必须存在，字符串形式的 `config` 同样检查，内联对象跳过。错误信息带资源 id 与字段/路径。它返回规范化后的资源根，不修改目录。
- `import_dir(source, dest_root)` 先校验源，再把**源根**的整棵树复制到目标。`copy_tree` 递归建目录、用 `fs::copy` 覆盖同名文件，但不删除目标中已有的多余文件；目标位于源内会拒绝；源与目标同路径时直接返回已有检查。完成后再次 `inspect_dir(dest)`。

## 5. 主窗口（`src\gui\main_window.rs`、`draw.rs`、`theme.rs`）

- **窗口技术**：`VeyraSubAppClass`，`WS_POPUP` + `WS_MINIMIZEBOX` + `WS_SYSMENU` 风格的边框自绘窗（`WS_EX_APPWINDOW`），客户区固定为 1040×690 逻辑像素（`theme::LOGICAL_W` / `LOGICAL_H`），创建时按当前 DPI 换算为物理像素并居中于主工作区；窗口没有可拖拽调整的边框。标题栏是自绘的，拖动用 `WM_NCLBUTTONDOWN` + `HTCAPTION`；最小化/关闭按钮在自绘标题栏里，各有命中区 id。用 Direct2D `ID2D1HwndRenderTarget` + DirectWrite 绘制；所有布局常量是 96-DPI 逻辑像素，绘制前乘当前 DPI 缩放。
- **视觉**：深墨背景 + 琥珀强调色（`theme.rs`），三张信息卡（识别资源 / 运行状态 / 快捷键）、设备下拉与刷新、启动/停止与设置与退出按钮、状态 pill 和错误条。设计依据 `.cache\app-0.3.0\UX_SPEC.md`；0.4.0 的真实主窗截图见 [README](../README.md)，0.3.1 的编辑器与运行中截图保留为历史。
- **命中区**：每个可交互区域通过 `Hit`（id、矩形、label、kind、color、disabled、on 等）登记在 `SharedGuiState.hits` 里；正常运行时它是内部绘制/点击测试的同一份数据，`VEYRASUB_GUI_TEST=1` 时也由测试 API 暴露给 QA。主要 id：`main.win.minimize`、`main.win.close`、`main.device`、`main.device.refresh`、`main.start_stop`（深色的同区别名 `main.stop`）、`main.settings`、`main.exit`；0.4.0 增加 `main.resources.choose`、`main.resources.import`；编辑器内工具条与底栏的 id 由 `editor.rs` 生成。
- **设备下拉**：点击 `main.device` 在窗口内弹出列表（不是系统菜单），列出 `devices` 加上“系统默认输出”项；当前选中打勾；`devices_loading` 时显示“正在查找播放设备…”；空列表显示“未检测到其他播放设备”；运行中/启动中/停止中禁用并提示不可切换。
- **状态 pill**：`Idle` “未启动”、`Starting` “启动中…”、`Running` “运行中”、`Stopping` “停止中…”、`Error` “出错”。主按钮文案随状态：未启动/出错为“启动字幕”，启动中“启动中…”，停止中“停止中…”，运行中“停止字幕”。启动/停止/退出进行中或退出中禁用相关按钮。
- **错误条**：显示 `snapshot.last_error` 或 `AppInit.local_error`（初始配置读失败、资源目录校验/保存/导入失败等）；有错误时主窗展示摘要并给出上下文，而不是静默失败。错误清除条件按来源分别处理（见 §4.3、§4.6）。
- **计时器与消息**：窗口定时器触发重绘、从 backend 拉最新快照、看 editor 是否产出了 `EditorOutcome`；`WM_HOTKEY` 见 §5.1；`WM_CLOSE` → `request_exit`；`WM_DESTROY` → 注销热键并 `PostQuitMessage`。
- **资源与状态卡**：识别资源卡显示 `loaded / total`、四个可点击的类别胶囊、状态摘要（“全部就绪”“已启用 N 类”“加载中”“资源不完整”“未配置资源”“正在导入…”）、目录行和“选择目录”“导入资源”按钮（§4.6）；运行状态卡显示“识别进行中”“worker 已连接 · 本地识别”、设备与已发送包数；快捷键卡列出三个 GUI 热键。页脚版本号为 `0.5.0`，并有“本地处理 · 不上传音频”的提示。

### 5.1 GUI 热键

`main_window.rs` 在窗口创建后 `RegisterHotKey(hwnd, id, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, vk)` 注册三个全局热键：

| 热键 | 处理 |
|---|---|
| `Ctrl+Alt+O` | 打开编辑器（已开则聚焦）；`exiting`/`Starting`/`Stopping` 时忽略 |
| `Ctrl+Alt+H` | 仅当未退出且 `Running` 时向核心 `toggle_visible`，显示/隐藏字幕 |
| `Ctrl+Alt+Q` | 与“退出”相同的优雅退出 |

注册失败（被其他程序占用）不致命，不弹错；用按钮仍可完成同样操作。`WM_DESTROY` 时 `UnregisterHotKey` 三个 id。核心被 GUI 以 `--no-hotkeys` 启动，因此旧核心的 Ctrl+Alt+O/H/Q 不会重复触发；但**直接用核心 CLI 运行时核心保留自己的热键**（`--no-hotkeys` 可关）。所以单独跑 `veyrasub-core.exe` 时 Ctrl+Alt+O 打开的是旧网页设置，而不是 GUI 编辑器——0.3.0 的常规入口是 GUI。

### 5.2 打开编辑器与处理结果

`open_settings(hwnd)` 在 `!exiting` 且非 `Starting`/`Stopping` 时：若已有编辑器则 `editor::focus()`；否则用 `ctx.config.clone()`、主窗所在显示器的工作区（物理像素，不含任务栏）与 `system_scale()` 调 `editor::open()`。0.5.0 额外传入 `categories_locked = matches!(status, Starting | Running | Stopping)`：运行中可打开编辑器改样式/延迟并保存生效，但“识别类别”控件只读并显示锁定提示。失败写 `local_error` “无法打开设置：…”。

主窗收到 `editor::take_outcome()`：

- `Cancelled` → `editor::close()`，不动配置。
- `Saved(cfg)` → 主窗**先** `config::save(&config_path, &cfg)`：
  - **成功**：更新 `ctx.config = cfg`，清 `local_error`；若 backend 为 `Running` 则 `backend.apply_config(cfg.clone())`（异步 POST `/api/config`），然后 `editor::close()`。
  - **失败**：`ctx.local_error = Some("保存配置失败：…")`，随后 `editor::close()` 并立刻用**同一份 `cfg`** 再 `editor::open()`，使工作副本保留、用户可重试。

这就是 0.3.0 实际的保存语义：**先落盘，运行中随后异步通知核心；没有“保存中”状态，也不以 POST 成功作为关闭条件**。核心侧收到 `/api/config` 后还会再做一次 `sanitize`、写盘与在内存中生效（见 §8.3）；若核心写盘失败，它返回 500，GUI 此时已关闭编辑器，会在主窗 `last_error` 显示“应用配置失败：…”。测试断言应依据这一流程，而不是设计稿里未实现的“等待 POST 成功才关”。

## 6. 编辑器（`src\gui\editor.rs`）

### 6.1 窗口形态

编辑器是一个**全屏工作区大小、逐像素半透明、置顶、不进任务栏**的分层窗口：`WS_POPUP` + `WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW`，类名/标题“VeyraSub · 布局与样式”。窗口覆盖 `work_area`（主窗所在显示器的工作区，物理像素），用 Direct2D 在离屏位图上画好整幅画面后 `UpdateLayeredWindow(ULW_ALPHA)` 一次性提交，背景是半透明压暗（scrim）加被选中的区域外框，**不是**另一个截图窗口。

- `open(app_hwnd, cfg, work_area, dpi_scale, categories_locked)`：校验工作区尺寸、把 dpi_scale 限制在 0.25..=4；若已有未提交的编辑器则 no-op；把 `cfg` 作为 `draft`（工作副本），并记录 `categories_locked`（Starting/Running/Stopping 时为 true）。`selected` 默认 `talk`（或首项），`popover` 为空，无拖拽状态。
- `is_open()`、`focus()`、`close()`、`snapshot_json()`、`take_outcome()` 是跨模块 API。窗口的关闭按钮、`Esc`、底栏“取消”都发布 `EditorOutcome::Cancelled`（不写盘、不调核心）；“保存并关闭”发布 `Saved(cfg)` 后隐藏自己，由主窗决定保存结果并调用 `close()`。
- `EditorOutcome` 存在 `STATE` 的槽里，`take_outcome()` 取走即清空；主窗每次计时器轮询它。

### 6.2 坐标与 DPI

`Config` 的 `regions.*.x/y/width/height` 是 96-DPI 逻辑像素，原点在工作区左上角。编辑器把每个值乘 `dpi_scale` 换算成物理像素来画、来做命中测试；拖拽/缩放/吸附都在物理像素里算，写回工作副本时再除回逻辑值并夹到合法范围（`clamp_all_geometry` 在保存前还会做一遍）。`snapshot_json()` 的 `hits` 是**物理客户区像素**（测试和真实鼠标坐标都用它）。

打开时会把工作副本里越出当前工作区的区域夹回可视范围（避免从别处拷来的配置让区域在屏幕外）；这只是工作副本的修正，不保存就不影响磁盘。拖动和缩放时会约束最小尺寸（200×100 逻辑像素；工作区更小时以工作区为限）并在靠边时吸附到工作区边界；手柄是 8 个（四角、四边），光标按手柄方向切换（`IDC_SIZEWE/NS/NWSE/NESW/SIZEALL`）。区域之间不自动避让，重叠时按 z-order 后者盖前者。

### 6.3 区域预览与选中

四块区域（`talk`、`music`、`npc`、`police`，`RegionKey::ALL`）在编辑器里用与真实 overlay 相同的字号、文字色、背景色/不透明度、文字阴影绘制，内容是该区对应的**示例文案**（不是实时字幕）。`police` 区用暖红强调色和“警察”示例；预览与真实识别结果无关。区域上方各有一条工具条；点区域或工具条会把它设为 `selected`，其余区域变暗。工具条内控件：

- 区域名与字号步进器（− / +；范围 16–96，步进 2）；
- “延迟消失”步进器（− / +；范围 0–60000 ms，步进 100，显示一位小数的秒数；写 `regions.<key>.linger_ms`，对该区生效：普通字幕是有效期/clear 后的保留时长，音乐区是快照过期/清空后的额外宽限）；
- “背景”按钮：打开 `bgpop`，含 12 色调色板与不透明度步进（5%）；
- “文字”按钮：打开 `textpop`，含 12 色调色板；
- “阴影”开关 + “更多”按钮（打开 `shadowpop`，含开关、12 色、不透明度 ±0.05、模糊 ±1、X/Y 偏移 ±0.5，范围见 §7.2）；
- `popover` 同一时刻至多一个；点别处/再点按钮会收起或切换。

工具条与弹层的命中 id 由区域 key 生成，例如 `region.police.move`、`toolbar.police.linger.plus`、`toolbar.police.linger.minus`、`toolbar.police.font.plus`；底栏另有 `editor.restore_defaults`、`editor.cancel`、`editor.save`、`editor.opacity.*`、`editor.delay.*`。弹层和控件都登记 `Hit` 供内部命中与测试使用。颜色/数值改动立即反映到预览与工作副本；不修改 `ctx.config`。

### 6.4 底栏

编辑器底部是一条全局栏，第一行从左到右是：

| 控件 | 行为 |
|---|---|
| 识别类别（0.5.0） | 四个多选按钮“电台 / 音乐 / NPC / 警察”（`editor.category.radio/music/npc/police`），初值取 `draft.enabled_kinds`。未锁定时点击切换；最后一个已选类别不能再取消；`categories_locked` 时四个按钮禁用，并显示提示“识别运行中，停止识别后可修改类别”（`editor.categories.hint`）。只改工作副本的 `draft.enabled_kinds` |
| 字幕模式 | 四选一：双语 / 中文优先 / 仅中文 / 仅原文。点选即改 `draft.mode` |
| 整体不透明度 | 0.20–1.00，步进 0.05（界面显示 20%–100%），对应 `draft.opacity` |
| 延迟 | 0–2000 ms，步进 50，对应 `draft.delay_ms` |
| 恢复默认 | **只重置工作副本**：四区回到 0.5.0 内置默认几何/样式与 `linger_ms=1000`，模式/整体不透明度/延迟/显示开关回到默认；若类别处于锁定状态（运行中），保留当前 `enabled_kinds` 不重置，否则恢复四类全选。不落盘、不改当前字幕；用户仍需“保存并关闭” |
| 取消 | 丢弃工作副本并关闭（`Cancelled`） |
| 保存并关闭 | 见 §6.5 |

`delay_ms`（全局延迟）只作用于 `talk`、`npc` 与 0.5.0 的 `police` 普通字幕，不影响音乐区（音乐按上游时间轴）；每区 `linger_ms` 决定该区内容在有效期结束/收到 clear 后最多再停留多久（音乐区对应快照过期/清空后的最终宽限）。没有“保存中…”状态，也没有全局 Enter 保存、撤销/重做历史。

### 6.5 保存管线

编辑器自身**不写文件、不调 HTTP**。点“保存并关闭”时：对工作副本做 `clamp_all_geometry` 与 `config::sanitize()`，隐藏窗口，发布 `EditorOutcome::Saved(cfg)`。之后全部由主窗完成（§5.2）：

```
Esc / 取消 / 关编辑器 ──► EditorOutcome::Cancelled ──► close()（无写入、无 HTTP）
保存并关闭 ──► sanitize ──► EditorOutcome::Saved(cfg)
                               │
                     config::save(config.json, cfg)   ← 主窗，先写盘
                     ├─ 失败 → local_error="保存配置失败：…" → close() → 用同一 cfg 重开（保留工作副本）
                     └─ 成功 → ctx.config=cfg → Running? POST /api/config（异步） → close()
                                                                   ├─ 2xx：核心 sanitize + 写盘 + 立即生效
                                                                   └─ 失败：主窗 last_error="应用配置失败：…"
```

未运行时（`Idle`/`Error`）保存成功后只写盘并更新 `ctx.config`，下次启动核心阅读 `config.json` 生效；不向不存在的核心发 POST。运行中保存后核心立即按新配置重排字幕与 overlay，不重启核心。0.5.0 的类别控件在运行中锁定，因此运行中保存只会应用几何、样式、延迟、延迟消失、模式与不透明度；`enabled_kinds` 的变化（只能在未启动或启动失败时做出）等下次启动核心时由 `manifest::prepare_selected` 生效。

### 6.6 测试 API 与状态

`test_api.rs` 仅在环境变量 `VEYRASUB_GUI_TEST=1` 时启动：绑定 `127.0.0.1:0`，把端口写到 `<app_dir>\runtime\gui-test-port.txt`；HTTP `GET /api/gui-state`（以及 `/health`、`/api/health`）返回 JSON。`build_state` 合并：

- 主窗共享状态：`gui_pid`/`pid`、`dpi_scale`、`main_window_rect`、`main_window_client`、`main_window_hwnd`/`main_hwnd`、`window_rect`、`status`、`backend_url`、`backend_pid`、`devices`、`devices_loading`、`selected_device`、`selected_device_name`、`config`、`last_error`、`hits`、`resources_loaded`、`resources_total`、`packets_sent`、`worker`、`worker_detail`、`generation`、`updated_ms`；
- 编辑器（若有）的 `editor_open`、`editor_rect`、`editor_hwnd`、`draft`、以及带 `window:"editor"` 的 `hits`（`hits` 的每个元素含 `id`、`label`、`kind`、`rect`、可选 `color`、`on`、`disabled` 等）。

这个 API 只读、只监听回环、只在测试环境变量下开启——正式运行没有这个端口，也没有写操作；它不是用户功能，不要拿来当远程控制。QA 的 `tests\gui_test.py` 用它加上直接调用 Win32（`SendMessage`/光标）来做截图与断言，细节见 [验证记录](verification.md)。

## 7. 配置数据模型（`src\config.rs`）

### 7.1 JSON 形状

`<app_dir>\config.json` 示例（完整默认值见 [README 的配置一节](../README.md#配置)）：

```json
{
  "opacity": 0.94,
  "mode": "bilingual",
  "delay_ms": 0,
  "visible": true,
  "regions": {
    "talk": {
      "x": 48, "y": 500, "width": 1270, "height": 200, "font_size": 32,
      "color": "#FFFFFF", "linger_ms": 1000, "lyric_lines": 3,
      "background_color": "#0B0E17", "background_opacity": 0.76,
      "shadow_enabled": true, "shadow_color": "#000000", "shadow_opacity": 0.86,
      "shadow_blur": 2.0, "shadow_offset_x": 1.5, "shadow_offset_y": 2.0
    },
    "music": { "...": "x 48, y 24, 1270×300, 字号 36, 文字色 #FFE4A3，lyric_lines 默认 3（1–7，仅本区生效），其余同上" },
    "npc":   { "...": "x 48, y 340, 820×145, 字号 30, 文字色 #DDF4FF，其余同上" },
    "police":{ "...": "x 888, y 340, 430×145, 字号 30, 文字色 #FFE4D6，其余同上" }
  },
  "resource_dir": "",
  "enabled_kinds": ["radio", "music", "npc", "police"]
}
```

- 四个区域固定为 `talk`、`music`、`npc`、`police`。`talk` 收 `radio`、`podcast`、含非警察通道的真正 `mixed`（标签“对话”），以及未知 `source_kind`（`RegionKey::from_source_kind` 的回退，标签“字幕”）；`police` 收 `police` 与全警察通道的 `mixed`（标签“警察”）；音乐只由 `music` 快照驱动；`npc` 只收 NPC 对话。
- `mode` 序列化为 `bilingual`、`zh_only`、`zh_priority`、`source_only` 之一。
- 0.6.1 每区 16 个字段 = 0.2.x 的 6 个（`x`、`y`、`width`、`height`、`font_size`、`color`）加 0.3.0 的 8 个样式字段（`background_color`、`background_opacity`、`shadow_enabled`、`shadow_color`、`shadow_opacity`、`shadow_blur`、`shadow_offset_x`、`shadow_offset_y`）加 0.5.0 的 `linger_ms`（延迟消失，整数毫秒）加 0.6.1 的 `lyric_lines`（音乐可见歌词条数，默认 3，1–7，仅 `music` 的值生效；其他三区虽然也写这个字段但不影响显示）。
- 顶层 `resource_dir` 是资源根目录（字符串，默认空），不是字幕样式字段，没有编辑控件；0.5.0 新增 `enabled_kinds`（识别类别，默认四类全选），由主窗口资源卡胶囊和编辑器底栏多选共同写入。

### 7.2 默认值、清洗与容错

| 字段 | 默认 | 有效范围/规则 |
|---|---|---|
| `opacity` | 0.94 | 0.20–1.00（非有限回 0.94）；0.3.0 下限由 0.25 降为 0.20 |
| `mode` | `bilingual` | 其余三个枚举值见上 |
| `delay_ms` | 0 | 夹到 −2000..5000（编辑器只提供 0–2000） |
| `visible` | `true` | bool |
| `resource_dir` | `""` | 字符串；`sanitize` 时 `trim()`，空表示未指定；非字符串在 `validate_wire` 阶段拒绝 |
| `enabled_kinds` | `["radio","music","npc","police"]` | 非空字符串数组，元素只能是四类；`validate_wire` 拒绝非数组、空数组、非字符串与未知类别；重复项允许并在 `sanitize` 去重，按 `radio`、`music`、`npc`、`police` 顺序输出；`sanitize` 丢弃未知项，若一个都不剩则回退四类全选 |
| `regions.*.x` / `y` | 见下 | x∈0..7680，y∈0..4320（再在打开编辑器时夹回当前工作区） |
| `width` / `height` | 见 README | 200..3840 / 100..2160 |
| `font_size` | talk 32 / music 36 / npc 30 / police 30 | 16..96 |
| `color` | talk `#FFFFFF`、music `#FFE4A3`、npc `#DDF4FF`、police `#FFE4D6` | 必须是 `#RRGGBB` 形式；非法回退各自默认 |
| `linger_ms` | `1000` | 非负整数（`u32`）；`validate_wire` 拒绝负数、小数、字符串、null、布尔；`sanitize` 将超过 60000 的值夹到 60000；0 合法 |
| `lyric_lines` | `3`（四区结构体默认值相同，仅 `music` 被消费） | 音乐区配置的可见歌词条数上限，按歌词条目计（一条歌词折成多行仍算 1 条）；区域高度足够时，配置的 N 条非空条目会经统一自适应字号完整显示在歌词视口内（区域较矮时按槽位角色名义单行高度统一缩小字号与间距，下限 34%；默认 N=1/3 不缩、N=5 约 0.925、N=7 约 0.693；高度 520 时 N=5/7 不缩）；极长折行仍可能超出可视区而被裁切；另有 1 条隐藏预载不计入。`validate_wire`：字段若存在必须是无符号整数且 ≤ `u32::MAX`（负数、小数、字符串、布尔、null 报“必须是非负整数”并令配置读取失败）；`sanitize`：0 回默认 3，其余夹到 1–7；`config::MIN_LYRIC_LINES=1`、`MAX_LYRIC_LINES=7`、`DEFAULT_LYRIC_LINES=3`。运行中保存后立即调用 `music.set_visible_lines` 重建队列，不重启 worker |
| `background_color` | `#0B0E17` | `#RRGGBB`；非法回退 `#0B0E17` |
| `background_opacity` | 0.76 | 0..1；非有限回默认 |
| `shadow_enabled` | `true` | bool |
| `shadow_color` | `#000000` | 非法回退 `#000000` |
| `shadow_opacity` | 0.86 | 0..1 |
| `shadow_blur` | 2.0 | 0..16 |
| `shadow_offset_x` | 1.5 | −8..8 |
| `shadow_offset_y` | 2.0 | −8..8 |

- **各区域默认几何**：`talk` 48,500,1270×200；`music` 48,24,1270×300；`npc` 48,340,820×145；`police` 888,340,430×145。背景色、背景不透明度（0.76）、阴影（开启、`#000000`、0.86、模糊 2.0、偏移 1.5/2.0）与 `linger_ms=1000` 四区相同。
- **旧配置兼容**：`RegionConfig` 的自定义反序列化对缺字段用该区默认值补全；`Config` 的未知字段被忽略；0.5.0 及更早的配置缺少 `police`、`linger_ms`、`enabled_kinds` 时分别取 `police` 默认几何/样式、`linger_ms=1000`、四类全选；0.6.0 及更早缺少 `lyric_lines` 时四区均取默认 3。旧版 0.2.x–0.6.0 的 `config.json` 都可直接用。反向不保证：0.6.0 及更早版本不认识 `lyric_lines`，打开后保存会丢掉该字段（下次用 0.6.1 读取时回到默认 3）。
- **严格类型**：`Config::deserialize` 先用 `validate_wire` 做 JSON 类型校验（如根必须是对象、`regions` 必须是对象、数值必须是数字、`resource_dir` 如果存在必须是字符串、`enabled_kinds` / `linger_ms` / `lyric_lines` 按上表校验）；结构或类型错误使整个读取失败。核心在 `main.rs` 捕获后写日志“加载配置失败，本次使用默认配置：…”并以内存默认运行，**不自动覆盖磁盘上的坏文件**；GUI 的状态查询也能看到核心仍在运行。HTTP `POST /api/config` 对同一校验失败返回 400，不写盘。
- **清洗**：`Config::sanitize()` 对整体和每区执行上表的 clamp/回退（`lyric_lines==0` 回 3，其余夹到 1–7）；所有 `f32` 值经 `finite_clamp`（NaN/Inf 回默认），颜色经规范化（接受大小写 hex）。保存前和核心收到 `POST /api/config` 后都会 sanitize，因此磁盘上不会写出 0、负数或大于 7 的 `lyric_lines`（负数/小数/错误类型在 `validate_wire` 阶段即拒绝）。手改 `lyric_lines` 为 8 不会报错，读取后按 7 生效但不自动回写；手改为 `-1` 或 `3.5` 会让整个配置读取失败并使用默认配置（详见 §8.1）。
- **写盘**：`config::save` 先写同目录临时文件再重命名，避免半截 JSON；读失败时不写。

### 7.3 设备记忆

`ui-state.json` 由 GUI 管理，与 `config.json` 分开：它记设备选择（`device_id`/`device_name`/`device_label`；没有显式选择时 `device_id: null`），据此填 `BackendSnapshot.selected_device` / `selected_device_name`。0.3.0 会**尽力迁移**旧 `launcher.json` 里的设备选择，但仅在 `ui-state.json` 不存在或不是合法 JSON 时读取；`ui-state.json` 一旦存在且合法就以它为准。旧 Tk 启动器的其他偏好（主题等）不会迁移到 0.3.0 的样式；旧的 `config.json` 本身仍可读。设备列表每次刷新来自核心的 `--list-devices`，不持久化。

## 8. 核心进程（`src\main.rs` 及其模块）

核心在 0.3.0 增加了 GUI 调用方；0.5.0 增加按 `enabled_kinds` 过滤清单、四区字幕状态（含 `police` 与每区 `linger_ms`）、`mixed` 全警察规范化、`music` 控制器的过期宽限以及 worker 侧的音乐 30 秒保持与电台新句即时发布；0.6.0 改为 1 ms 计时精度与固定帧节拍并调整 worker 保持；0.6.1 把音乐呈现换成固定 `N+1` 槽歌词队列 + 520 ms 整列上滚 + 折行，并把 `regions.music.lyric_lines` 接入主循环与编辑器预览。本节给出维护者需要理解的骨架，细节以源码为准。

### 8.1 主循环、线程与清单解析

- `main()` 解析核心 CLI（`--app-dir`、`--config`、`--python`、`--manifest`、`--device-id`、`--device-label`、`--no-hotkeys`、`--no-settings-server`、`--no-capture`、`--open-settings`、`--demo`、`--demo-once`、`--list-devices`、`--version`、`--help` 等；旧选项保留）。`--version` 打印 `veyrasub 0.6.1`。
- 配置通过 `config::load` 读取；解析/校验失败时记录“加载配置失败，本次使用默认配置：…”并在内存使用 `Config::default()`（不改写磁盘上的坏文件），随后照常启动核心。`GET /api/state` 的 `status`、`caption_*` 等字段反映运行状态。
- 启动设置 HTTP 服务（默认 `127.0.0.1:0`，临时端口写进 `instance.json`），除非 `--no-settings-server`。GUI 路径下 `VEYRASUB_NO_BROWSER=1` 阻止任何自动开浏览器；`--open-settings` 的旧行为保留给直接 CLI。
- 启动音频采集线程（回环某输出设备）、Python worker 进程（本地 HTTP/stdio 协议，具体以 `worker.rs` / `protocol.rs` 为准）与清单加载（先找原始资源清单，再由 `manifest.rs` 过滤 `radio`/`music`/`npc`/`police_unified` 等运行时资源）。
- 创建四块 overlay 窗（`overlay.rs`），进入约 16 ms 的消息/状态循环：收 worker/采集/演示事件、驱动 `CaptionState` 与 `MusicController`、按 `config_rev` 应用新配置（`captions.on_config_change`、禁用音乐时清空、`overlay.sync_layout`）、按 `visible` 与各区 alpha 渐显渐隐并显示/隐藏对应窗口。核心热键默认注册 Ctrl+Alt+Q/H/O；`--no-hotkeys` 时全部不注册（GUI 启动的核心就是这样）。
- `--demo` / `--demo-once` 用内置假时间轴演示字幕，不依赖采集与 worker（核心 CLI 的调试路径，GUI 不用）。0.5.0 时间线共 11 步、一轮约 11.95 秒，覆盖 `radio`、无译文的 `npc`、`music`（含前奏 `current_index=-1` 与清空）和 `podcast`；**没有 `police` 演示步骤**，也不读取资源。`--list-devices` 打印 JSON 后直接退出，不建窗口。

0.4.0 的原始清单解析按以下顺序进行（`main.rs`、`manifest.rs`、`resources.rs`）：

1. **`--manifest <path>` 给了就用它**，不读 `resource_dir`，也不做下面两步搜索。
2. 否则 `config.resource_dir.trim()` 非空时：相对路径按 `app_dir` 拼接，绝对路径原样；调 `resources::find_manifest(dir)`。这一步只查所选目录内的约定位置（§4.6），不查无关目录。找不到时核心日志写 `已配置的识别资源目录无效（未找到 .distribution/resources.json）：{dir}`，随后 `prepare_manifest` 报错，**不回退**到默认搜索。
3. 只有两者都空时才用 `manifest::default_source(&app_dir)`：依次在 `app_dir`、`app_dir` 的上一级、当前可执行文件目录、其上一级和上两级查找 `data\GameSub\.distribution\resources.json`（这条默认搜索只查 `.distribution`，不查旧平铺布局）。

- 非 demo 且最终没有清单时，`prepare_manifest` 返回的错误大意是“未找到原始识别资源清单。{hint}。请在 VeyraSub 桌面应用中‘选择资源目录’或‘导入资源’，或用 --manifest 指定 resources.json”；`hint` 在空配置时给默认位置，在配置了 `resource_dir` 时给该目录及未找到 `.distribution/resources.json` 的说明。
- `--demo` / `--demo-once` 与缺清单同时出现时只记日志“DEMO 未找到原始资源清单，跳过过滤清单生成”，继续用内置演示时间线。
- **0.5.0 按类别过滤。** `main` 先取 `cfg.enabled_region_keys()` 作为 `selected_regions`，再调 `manifest::prepare_selected(source, output, &selected)`：保留 `enabled` 不为 false 且所属类别被选中的已知资源，丢弃未选类别与未知资源（记入 `excluded`），如果过滤后一个启用资源都不剩则返回错误。写出的 `<app_dir>\runtime\manifests\veyrasub-resources.json` 只含本次启用的类别，worker 的 `resources_loaded/total` 也据此计算（例如只启用电台和 NPC 时为 `2 / 2`）。`--manifest`、`resource_dir` 与默认搜索的优先级不变；`--demo` 时 `expected = 已启用类别数`、不要求真实清单。

### 8.2 字幕状态机与 overlay

- `caption.rs`：`CaptionState` 只拥有三个非音乐区 `Talk`、`Npc`、`Police`；每区有独立的当前字幕、延迟队列（每区最多保留 8 条，超出丢最旧）与 linger 起点。字幕事件先按 `protocol.rs` 的 `split_by_region` 路由：`radio`/`podcast`/真 `mixed` → `talk`，`npc` → `npc`，`police`（含规范化的全警察 `mixed`）→ `police`，未知 `source_kind` 回退 `talk`；`music` 类别与已禁用类别的事件被跳过。显示模式四选一（`bilingual`/`zh_priority`/`zh_only`/`source_only`），`compose_caption` 与 `overlay.rs` 共用；无译文时“中文优先”回退原文，“仅中文”不显示；`talk` 区多通道合并时以 `对话` 为标签（全警察已规范化为 `police`）。`delay_ms > 0` 时 cue 进入该区延迟队列，到期且仍在原有效期内才显示；`delay_ms < 0` 提前让 cue 过期（`effective_now_us = now_us + delay_ms*1000`）；`music` 区不经过 `CaptionState`。
- **每区 `linger_ms`。** 非音乐区的一条活动字幕在“上游有效窗口结束”或“收到该区 clear 事件”后仍保留最多 `linger_ms`（默认 1000 ms，0 立即清除）：有效窗口以 `effective_now_us <= valid_until_us` 为有效（含边界），之后可再留 `linger_ms`；clear 事件先取消该区待发队列，再从第一次 clear 的时刻起算 linger（重复 clear 不延长）。linger 期间的旧字幕仍显示原内容，不排队等新句；新 cue 到达会立即替换当前字幕。`on_config_change` 在延迟/linger 改变时按原起点重算截止时间，模式改变会重新组合文本。到期严格超过 `origin + linger_ms` 才清除。
- `overlay.rs`：四个独立窗口，标题分别是 `VeyraSub Overlay · talk` / `· music` / `· npc` / `· police`。置顶、透明、点击穿透、不抢焦点、不进任务栏；每块铺满自己的固定矩形，不随文字变长改变大小；无内容时隐藏。每区用 `RegionConfig` 的文字样式、背景/阴影与各自区域色：背景层颜色按 `background_opacity` 与全局 `opacity` 合成，文字按 `shadow_enabled` 等画字体阴影。坐标是 96-DPI 逻辑像素，相对主显示器工作区左上角；运行时按系统 DPI 换算并夹回工作区。`sync_layout` 在启动和每次配置更新时重设包括隐藏区在内的四个窗口矩形。
- 主循环的显示条件：`visible` 为真且非音乐区 `captions.active_for(key)` 有字幕（含 linger）时目标 alpha 为 `opacity`；音乐区在 `music.is_active()` 时同样淡入；否则目标为 0 并按步长淡出到 0 后隐藏窗口并清镜像。0.5.0 起音乐快照只驱动音乐区，不清除或压制 `talk`/`npc`/`police`；其他区域按各自的字幕有效窗口与 linger 独立显示。`visible` 与 Ctrl+Alt+H 的 toggle 都走同一配置。`sync_caption_status` 仅在音乐未激活（含其 linger）且某非音乐区已完全淡入时报告第一个可见区（顺序 `talk → npc → police`），`source_kind` 用该区的 `kind_key`（`radio`/`npc`/`police`）。
- **音乐歌词的折行与槽位（0.6.1）。** `draw_music` 先处理占位（`music_placeholder`：纯音乐/暂无歌词），或对 `LyricFrame.slots` 里每个非空槽调用 `compose_lyric(cue, mode)`；主行（粗体）与次行（常规、小号）在固定文字宽 `text_w = w − 2·pad_x` 内用 DirectWrite `WRAP` + 省略号折行，行高 `size×1.34`，不再按自然宽单行排版，也没有水平 marquee。文字视口为卡片内的 `[lyrics_top, lyrics_bottom]`；焦点槽垂直居中，相邻槽上下排列（`lyric_slot_layout`，`role_gap=8·scale`），顶部退出槽与底部隐藏预载槽位于视口之外，由 `PushAxisAlignedClip` 裁剪。超宽文字在文字栏内折行，空间不足时以省略号截断；**字号自适应**按槽位角色名义单行高度统一缩小字号与间距（下限 34%，默认 N=1/3 不缩、N=5 约 0.925、N=7 约 0.693；高度 520 时 N=5/7 不缩），字号只依角色与几何、不随折行高度缩小，极长折行仍可能被裁切；没有横向移动。
- **滚动过渡与相邻句样式（0.6.1）。** `lyric_emphasis(slot, focus, progress, rolling)` 给出每个槽的 emphasis：静止时焦点槽 1、其他槽 0；滚动时新焦点槽由 0 连续升到 1、旧焦点降为 0，其余槽按相对位置在 0–1 之间连续变化。`lyric_role_scale(e) = 0.72 + 0.28·e` 与 `lyric_main_alpha(e) = 0.42 + 0.56·e` 控制行高缩放和主行透明度（次行仅在 e>0 时以 `alpha=0.80·e` 出现）；相邻句因此以 `NEIGHBOR_SCALE=0.72`、`NEIGHBOR_ALPHA=0.42` 的小号暗色出现，焦点句为 `FOCUS_ALPHA=0.98`、次行 `FOCUS_SECONDARY_ALPHA=0.80`。滚动时每个源槽从当前几何/样式插值到目标槽（`s → s−1`），新进入的隐藏槽从视口下方升入，旧顶部槽淡出；`progress` 是 520 ms smoothstep。歌名/歌手行与“音乐”标签保持原布局。
- **重绘触发与拖动进度（0.6.1）。** 主循环每轮比较 `music.revision()` 与上次绘制版本，或 `music.is_animating(now)` 为真时把音乐区 `needs_draw` 置位并重绘；滚动满 520 ms 后 `finish_roll` 递增 revision 保证最终静止帧被绘制。0.4.0 的 `music_scroll_active` / `reset_music_scroll` 横向滚动开关已随 marquee 一并移除。播放器拖动进度造成的快照 `position_seconds` 跳变由 `focus_target` 按快照内的 `current_index` / 时间位置选择中心句：`build_buffer` 以该句为中心重建窗口（跨句后显示快照窗口中心句）；若新目标恰在相邻下一槽会走滚动，跳句/回跳则直接重建、不播滚动。代码没有单独的“播放器暂停”状态：滚动与保持按本机时钟推进，暂停后上游仍维持同一快照；真实播放器拖动/暂停的观感边界见 §10。

### 8.2.1 0.5.0 音乐保持与音乐控制器

- **worker 侧 30 秒保持（`runtime\app\gamesub\music.py`）。** `MusicTracker.HOLD_SECONDS = 30.0`（另有 `SILENCE_GRACE = 6.0` 与 `coast=12.0, track_memory=5.0`）。`_lock()` 把 `last_confirmed_at` 记为当前时刻，并把 `line.expires` 延到 `now + 30 s`；`update()` 在 `silent` 未满 6 秒且旧行 `LOCKED` 时直接返回旧行；即便超过 6 秒、没有证据、出现未确证的新歌候选，只要 `now < last_confirmed_at + 30 s`，仍返回旧时间线并保持 `expires` 覆盖该窗口；一旦 `super().update(...)` 确认了同一首或新歌的 `LOCKED` 行（不同 `audio_id`/revision），立即替换。`song_snapshot()` 仍以 `min(line.expires, line.stamp + duration - line.pos)` 为硬截止，播放位置超出 `[0, duration]` 或到达截止就返回 `None`，因此歌曲自然结束永远不会被 30 秒保持拖动；`valid_until_us` 就是这个截止时间。
- **快照内的焦点与间奏。** `song_snapshot` 发现当前没有正在显示的歌词句时（例如间奏或最后一句之后），若之前有已显示的歌词行，则把 `current_index` 设为最近一句（高亮它），歌词窗口围绕它排列；前奏阶段尚无任何句开始，则 `current_index` 保持 `-1`，窗口只有即将到来的句。`src\music.rs::focus_target` 对应地在 `current_index >= 0` 时聚焦该索引；`current_index < 0` 时聚焦 `start >= position && end > position` 的下一句，再退回首句/`current_index`。0.6.1 起不再有 420 ms 的焦点缩放动画，改用固定槽队列（§8.2.2）。
- **Rust 侧宽限（`MusicController`）。** `handle_event(AppEvent::Music)` 对已禁用音乐类别清空并忽略；`Some(snapshot)` 仅当 `now_us <= valid_until_us` 才被接受（过期快照与 `None` 都走 `begin_linger`）；`None` 清空或过期不会立即消失，而是保留当前快照直到其 `valid_until_us + regions.music.linger_ms`（显式 clear 从第一次收到 None 起算 + `linger_ms`，重复 clear 不延长），`linger_ms == 0` 时立即清除。因此四个区都消费 `linger_ms`，但音乐区的含义是“快照过期/清空后的最终宽限”，与 worker 的 30 秒保持及歌曲自然结束硬截止相加生效。`main` 每轮调用 `music.tick(now_qpc, now_instant, regions.music.linger_ms)`；音乐失活时立即把音乐区 alpha 归零、隐藏窗口（不淡出）；配置禁用音乐时也会清空。

### 8.2.2 0.6.1 歌词队列、上滚与 worker 窗口

- **队列形状。** `MusicController` 的 buffer 长度为 `visible_lines + 1`；`focus_slot = visible_lines / 2`（整数除法）；`build_buffer(music, target, n)` 以 target 所在歌词为中心向两侧取条目：上方最多 `focus_slot` 条，下方最多 `n − focus_slot` 条（含 1 条隐藏预载），空位为 `None`。`visible_count` 把当前值夹在 1–7；`set_visible_lines` 在新值不同时设值、取消滚动并按当前 target 重建（无 active 时仅重置空 buffer 长度），不播滚动动画。`focus_target(music)`：`current_index >= 0` 取当前索引；否则取第一个 `start_seconds >= position_seconds && end_seconds > position_seconds` 的下一句；再退回第一句/`current_index`。歌曲判断 `same_song`：任一 `audio_id` 非空时比 `audio_id`，否则比 `title+artist`。
- **事件处理。** 新快照若 `now_us > valid_until_us` 则只走 linger、不更新 buffer；换歌、跳句、回跳或目标不在相邻槽时取消滚动并重建；目标恰为相邻下一槽时启动一次滚动；滚动进行中目标若又变到下一个相邻槽，则先记录/排队，待当前 520 ms 结束的 `finish_roll` 再开始下一次。`MusicController` 对外提供 `revision()`（每次重建、条数变化、滚动完成递增）、`is_animating(now)`（存在未满 520 ms 的 roll）与 `lyric_frame(now)`（`LyricFrame{slots, progress, rolling}`：滚动中返回旧 buffer 与 smoothstep 进度，否则返回新 buffer、progress 0）。`main` 主循环每轮调用 `music.tick(now_qpc, now_instant, regions.music.linger_ms)`、`music.set_visible_lines(cfg.regions.music.lyric_lines, now)` 并按 revision/动画状态重绘音乐区。
- **520 ms 上滚。** `SCROLL_DURATION_MS = 520`；`progress = smoothstep((now − started) / 520 ms)`，`smoothstep(t)=t²(3−2t)`。动画期间不改 `buffer`，只有满 520 ms 的 `tick` 才 `finish_roll`：`buffer.rotate_left(1)` 删除顶部旧句，把动画开始时预载的底部 `appended` 条目写入最后一槽；随后若 target 已是新的相邻下一槽则马上开始下一次滚动（`started = now`），若 target 没变且末槽为空则只补 lookahead、不重启动画。上游 `valid_until_us` 的过期时刻不因滚动延后；`linger_ms` 规则仍按 §8.2.1。
- **渲染几何与 emphasis。** `draw_music` 用 `main_fs = font_size × dpi_scale`、次行 `0.66×main`、主行高 `main×1.34`、次行高 `sec×1.34`、`pair_gap=4×scale`。焦点槽的最大高度 `lyric_h×0.68`（至少一行），次行最大 `lyric_h×0.32 − 4×scale`（至少一行）；相邻槽每槽按一行主行高度显示、不显示次行。静止时焦点槽以 `lyrics_center=(lyrics_top+lyrics_bottom)/2` 居中；滚动时 `dest_heights` 中源槽 `s∈[1..]` 去往目标槽 `s−1`（焦点槽为新焦点高度，其余为相邻高度），顶部退出槽位于视口上方；矩形由 `lyric_slot_layout` 生成，绘制前用 `PushAxisAlignedClip`/`PopAxisAlignedClip` 裁剪到 `[0, lyrics_top, w, lyrics_bottom]`。主/次行在固定宽内居中折行，字号不随空间缩放。
- **worker 窗口与拖动进度。** `runtime\app\gamesub\music.py::song_snapshot` 按 `position = line.pos + now − line.stamp`、`at = position + offset` 找当前句；当前句之前最多收集 3 条带文字歌词、之后最多 4 条（共最多 8 条，含中心句与底部隐藏预载），跳过无文字条目，窗口以当前/中心句为中心；发送 `current_index`、`position_seconds`、`cues`（仅该窗口）、`valid_until_us`。播放器拖动进度跨句后，下一次快照的中心句与新位置一致，Rust `build_buffer` 以新目标为中心重建队列，所以显示的是拖动后位置对应的歌词而不是旧句；目标若不是相邻下一槽则直接重建、不滚动。`MusicTracker` 的 30 s 保持、切台/静音 1.5 s 旧歌词清理与自然结束硬截止保持 0.6.0 语义（`HOLD_SECONDS=30`、`AFTER_SILENCE_GRACE=1.5`、`SILENCE_GRACE=6`）。
- **测试边界。** Rust `music::` 覆盖固定 `N+1` 槽几何、相邻换句滚动、动画中切句排队、满 520 ms 才换槽、末槽 lookahead、`set_visible_lines` 重建、过期不延长等；`overlay::tests::` 覆盖折行、槽位几何与 emphasis 单调/连续，`config::tests::` 覆盖 `lyric_lines` 默认/夹取/类型校验；`tests\music_gap_test.py` 覆盖 worker 的保持、窗口最多 8 条与跳过无文字；`tests\ui_settings_test.js` 覆盖 legacy 设置页的数字输入；原生编辑器步进器与预览有 `gui::editor` 定向测试。拖动进度的真实播放器表现只按当前快照语义说明，不等同于已用真实播放器/真实游戏音频验证。

### 8.3 核心的 HTTP 契约

`src\settings.rs` 的服务默认绑定 `127.0.0.1:0`，实例 URL 与 PID 写入 `runtime\instance.json`。GUI 用的是三个 JSON API（旧设置页 `GET /`、`GET /settings` 仍由 `SETTINGS_HTML` 提供，属 legacy 兼容，0.3.0 默认不使用）：

| 方法与路径 | 用途 | 行为 |
|---|---|---|
| `GET /api/state` | GUI 轮询运行状态 | 返回 `{config, status, settings_url, font, work_area:{width,height}, version, hotkeys}` 等 |
| `POST /api/config` | GUI 运行中应用配置（亦为旧设置页的保存路径） | 严格校验并 `sanitize`；`config::save` 写盘成功 → 更新内存、`config_rev` 加一并等待最多 250 ms 让主循环应用到字幕/overlay → 返回 `{"ok":true,"config":…}`；写盘失败 → 500 + `{"ok":false,"error":…}`；JSON/类型非法 → 400“配置无效：…” |
| `POST /api/action` | 动作 | JSON `{"action":"quit"}` / `"toggle_visible"` / `"open_settings"`；置位后由主循环消费并返回 `{"ok":true}`；未知 action 400 |

注意 `POST /api/config` 会再做一次 `config::save`（与 GUI 先写的是同一路径）；因此一次运行中保存会有两次写盘：GUI 写一次确保意图落盘，核心写一次保证生效与持久化一致。若第二步失败，核心返回 500，主窗随后显示“应用配置失败：…”。`GET /api/state` 的 `status` 由核心报告（worker/采集状态），GUI 自己还有一层 `BackendStatus`（Idle/Starting/Running/Stopping/Error）描述进程生命周期——两者不是同一个枚举。

### 8.4 旧 CLI 与 legacy

- 直接运行 `bin\veyrasub-core.exe` 仍是完整核心 CLI：默认进字幕主循环并注册旧热键、可能打开旧设置页（除非 `VEYRASUB_NO_BROWSER=1` 或 `--no-settings-server`）。当前用户入口是应用根目录的 `VeyraSub.exe`；`bin\veyrasub.exe` 是 0.5.0 及更早的 legacy 核心文件，不属于 0.6.1 发布物，直接跑核心属于调试/兼容路径。
- `assets\settings.html`、`scripts\launch.py`、`启动字幕.bat` 在 0.3.0 是 **legacy**：不随发布包提供、默认不会被启动；保留源码供回退参考。旧设置页的 `POST /api/config` 语义（缺少 0.3.0 新字段时用默认补全）与 GUI 共用同一核心端，但它不会画 0.3.0 的新样式编辑控件；0.6.1 在该页的音乐区检查器中保留/增加了 `regionLyricLines`（“显示歌词条数”，1–7）以保持旧核心 CLI 可用。
- 旧 `launcher.json` 里的设备选择会在 `ui-state.json` 不存在/不合法时尽力迁移一次（§4.4、§7.3），其它旧偏好不迁移。旧版文档里的“运行 bat / 网页设置”不再适用于 0.3.0 用户。

## 9. 测试与验证架构

- **0.6.1 执行的是定向验证（不重跑旧全量）**。改动集中在 `lyric_lines`（配置/编辑器/legacy 设置页）、音乐歌词的队列/上滚/折行与高度自适应、worker 歌词窗口和拖动进度跨句，因此只运行这些路径的定向单测、worker 歌词窗口测试、legacy 设置页测试及 QA 的针对性真实核心渲染/root smoke；**没有**运行完整 `cargo test`、旧 `tests\gui_test.py`、`tests\e2e_test.py`、`tests\regions_test.py`，也没有跑 `tests\protocol_smoke.py --real-only`（只另跑 `--mock-only` 48/0）。**状态：2026-12-25 最终冻结。** 最终核心 `bin\veyrasub-core.exe` 905,216 字节 / 17:27:53 / SHA-256 `CE429F49D39DE250920B8FAE22DAEADF5048B1A60352E727DE5C2DFF5AB0A504`；根 GUI `VeyraSub.exe` 1,060,352 字节 / 17:00:26 / SHA-256 `E6FCE0BDAEF0B1CE82E897E0E0546276283D4A033E9404DC69DCB505CBAA3915`。最终核心修复：① `build_lyric_blocks` 逐槽保留 `None` 占位，避免错位/丢当前句；② `finish_roll` 滚动完成后只补空槽、不再漏下一句；③ `draw_music` 增加按槽位角色名义单行高度的统一自适应缩字（下限 34%），解决默认 300 高度下 N=5/7 容量不足。哈希、复验数字与未验证边界以 [验证记录](verification.md) 顶部为准。
- **最终冻结验证记录（2026-12-25 17:35 定稿）。** Lead 复验：`cargo test --offline overlay::tests` 24 passed / 0（含 `None` 占位、`finish_roll`、高度自适应新增单测）；`cargo test --offline --bin veyrasub-core music::tests` 18 passed / 0；编辑器 29 passed / 0；legacy 设置页 `node tests\ui_settings_test.js` 564 passed / 0；干净 runtime 的 worker `tests\music_gap_test.py` 13 OK；release 构建成功。QA 用真实最终核心 + mock worker 固定计划数据：`tests\qa061_roll_test.py` 33 passed / 0（默认 300 高 N=5 六带全显、N=7 八带全显、高度 520 时 N=5/7 不缩；demo 五阶段静止帧、roll 终帧、wrap、seek、配置 3/0→3/-1 与 99→7 等）；`tests\protocol_smoke.py --mock-only` 48/0；`tests\qa061_root_smoke.py` 16 passed / 0（root 17:00 根 GUI，用隔离 app 与 QA 互斥量副本 core，仅验证 root GUI 行为，不代表最终 zip 解压启动；覆盖音乐区步进器 `3 条`→7 时 + 禁用/→1 时 − 禁用、保存 `regions.music.lyric_lines=3`、重开仍为 3、退出 rc=0 无残留）。修复前候选（17:08:11 核心 903,168 字节 / `368F31…88D9`、16:36 核心等）的 30/0、17/16 等只作历史，不得当作最终冻结数字；config、CLI 等未在最终构建单独复跑的旧数字也不是本轮结果。
- **测试入口不泄漏到正式运行。** 单元测试用 `cargo test --offline <过滤>` 或内置 `runtime\python.exe tests\<script>`；legacy 设置页测试把与浏览器无关的页面脚本注入 jsdom 并走本地 HTTP 桩，不访问外部网络，不改用户的 `config.json`。GUI 测试 API 只在 `VEYRASUB_GUI_TEST=1` 时开启；正式桌面运行没有测试端口。
- **证据位置。** 0.6.1 的定向执行记录与 QA 截图写入 `.cache\qa\0.6.1\`（汇总 `QA_SUMMARY.md`；报告 `reports\qa061_roll_report.json`、`reports\qa061_root_smoke.json`、`reports\protocol_smoke_mock_only_after_mock_changes.json`；日志 `qa061_final_fit.log` 等；图 `qa061\shots\`、`root_smoke\shots\`）；[验证记录](verification.md) 顶部是 0.6.1 的“最终冻结”记录（最终核心/根 GUI 哈希、复验与 QA 数字、未验证边界）。0.6.0 及更早的记录保留在该文件历史部分，只作旧版本证据，不能当作 0.6.1 的验收。0.6.1 的发布 zip 由 Lead 在冻结后打包，zip 自身字节数/SHA-256、包名、内容清单、排除资源与校验记录以 `dist\` 旁车文件及交付说明为准，不写入包内文档。

## 10. 边界与未验证项

- **0.6.1 的验证范围。** 只执行 §9 列出的定向单测、worker 歌词窗口测试、legacy 设置页测试和针对性桌面/真实渲染 QA；**没有**重跑旧完整套件或全量 `cargo test`，也**没有**做真实音频/真实游戏全量回归或使用真实用户数据。真实游戏音频识别、真实播放器拖动进度/切歌/暂停的听感、真实歌曲听感不在本轮范围；`--demo`、mock 事件、测试音与合成证据只证明状态机、布局和绘制路径，不能证明真实识别效果。此外：**未在真实浏览器验收 legacy 设置页**（`ui_settings_test.js` 为 jsdom + 本地 HTTP 桩，564/0）；**未运行 `protocol_smoke.py --real-only`**（只另跑 `--mock-only` 48/0）；**分层窗口屏幕合成只验证了 PrintWindow 抓图**（GDI 屏幕块对分层窗口不可靠），非 125% DPI、多显示器、独占全屏与物理热键未验证；`qa061_root_smoke.py` 16/0 仅使用隔离 app 与 QA 互斥量副本核心验证 root GUI，不是最终 zip 解压启动核验。
- **四区与混合通道的证据边界。** 四区路由、全警察 `mixed → police`、`police_stack` 合并、四区同显与 `enabled_kinds` 过滤由核心 QA 的 mock worker 事件覆盖；没有用真实游戏的多路混音输入逐类验证。真实上游是否发送 `police` / `mixed` / `channels` 取决于所用 `GameSub` 资源与游戏版本，文档只描述收到这些事件后的处理。
- **类别与资源选择未做完整真实鼠标端到端验证。** `tests\qa050_gui_test.py` 的运行中类别锁定、停止后解锁、下次启动为 `2/2`（或相应过滤数）等由脚本驱动真实窗口验证；但选择/导入的完整原生文件夹选择框流程、覆盖确认与后台导入进度仍是 0.4.0 的既有实现，0.5.0 没有做完整 GUI 全流程回归。未启动时资源卡数字来自原始清单、不按类别过滤（见 §4.6），这类静态摘要不能当作核心加载结果。
- **歌词队列、整列上滚与折行的边界。** 520 ms 上滚、固定 `N+1` 槽、`set_visible_lines` 重建、相邻换句排队与跳句重建由 `music::` 定向单测覆盖；worker 窗口由 `music_gap_test.py` 覆盖。没有用真实播放器/真实游戏长时间验证 1–7 条各设置下的视觉观感、真实歌曲在极短句/超长句/混合语言下的折行与省略号效果，也没有验证不同 DPI/缩放与不同字体回退下的逐帧效果、520 ms 在极低帧率下的实际完成时刻。整列滚动只有动画完成后才删顶/加底；真实播放中的连续快速换句行为以合成事件测试为准。**高度自适应（0.6.1 最终冻结）**：按槽位角色名义单行高度统一缩字号与间距（下限 34%）由 `overlay::tests` 与 QA `qa061_roll_test.py` 33/0 覆盖；默认 1270×300、字号 36 时 N=5 六条带文字歌词全显、N=7 八条全显，高度 520 时 N=5/7 均不缩字。**边界**：字号不随折行高度缩小，极长歌词产生额外折行时 N=5/7 仍可能超出可视区被裁切；这些实测值不代表任意高度、字号、DPI 或字体回退组合。
- **拖动进度与暂停/间奏语义。** 拖动进度跨句后显示正确歌词依赖 worker 下一次快照把新位置的当前句作为窗口中心，Rust 按快照的 `position_seconds`/`current_index` 重建队列；这是当前源码与定向测试覆盖的语义，没有用每个真实播放器/真实游戏做逐一验证。代码没有单独的“播放器暂停”状态：上滚与 worker 保持按本机时钟推进；真实暂停时下方歌词行/滚动是否继续由最后一次快照与时钟决定，不列为已确认的逐播放器行为。
- **音乐 30 秒保持/间奏高亮与 30 秒窗口的真实表现。** `tests\music_gap_test.py` 用合成证据验证 `MusicTracker` 的 30 秒保持、未确证候选不替换与自然结束截止；没有用真实播放器/长时间游戏验证每首歌的听感，也没有验证真实暂停、切歌、静音在各类音乐资源下的具体时序。`MusicTracker` 在保持期内继续推进本地时钟。
- **`linger_ms` 的可见时长以核心 QA 的模拟为准。** 默认 1000 ms、0 与 1600 的窗口差（约 1.59 s / 1.63 s）在 `qa050_core` 中测量；真实显示设备/合成器与游戏帧率的细微偏差未逐一验证。编辑器的“延迟消失”步进与 clamp 有 GUI 测试覆盖，未在游戏前台实测按键/观感。
- **不验证真实资源来源。** 识别资源由用户选择或导入既有目录；不验证从网络下载/解压资源、其它版本资源清单的兼容性，也不验证原版游戏目录中的资源被游戏更新后清单字段变化的兼容性。`enabled_kinds` 至少需有一个资源被保留：若所选类别在清单中没有启用条目，核心报资源准备错误（见 §8.1）。
- **手改配置。** 手改 `config.json` 写入未知类别、空 `enabled_kinds`、负/小数 `linger_ms`、负数/小数/字符串 `lyric_lines` 等会让 `Config::deserialize` / `validate_wire` 失败；核心按 §8.1 使用默认配置并记录日志，GUI 则会报读取错误，不会自动修复磁盘文件。`lyric_lines` 为 0 或 8、99 等不会导致失败（分别按 3、7 生效但不自动回写磁盘）；只有 `music` 的值生效。使用界面修改（编辑器仅音乐区 1–7 步进、legacy 设置页数字输入）可避免无效值。
- **多显示器与混合 DPI**：主窗是 per-monitor v2；编辑器覆盖的是主窗所在显示器的工作区，而配置坐标/overlay 以主显示器工作区为基准，DPI 缩放使用 `GetDpiForSystem()`。不同 DPI 的多屏同时使用的拖拽/缩放未验证；单屏 100% 与 QA 实际覆盖的缩放以报告为准。
- **独占全屏**：overlay 置顶对无边框窗/边界模式有效；独占全屏（游戏直接接管显示）不保证可见，未验证。
- **真实物理按键热键**：测试通过 Win32 消息/PostMessage 模拟驱动；真实键盘在游戏前台时被系统全局热键截获的情况未在所有游戏/输入法下逐一验证。热键被其他程序占用时注册会失败（无声失败，用按钮）。
- **不同音频设备/热插拔**：枚举与选择曾在 0.3.1 QA 环境验证，0.4.0 未重跑；运行中插拔设备、蓝牙切换、设备被独占等情况未全面验证。运行中不能通过 UI 切换设备。
- **崩溃后残留**：GUI 正常退出/关窗会优雅停核心并在超时后强制结束自己启动的子进程；如果 GUI 被任务管理器直接结束，子核心可能继续运行（它的 `instance.json` 可被下一次启动接管）。这一点沿用核心 CLI 的进程模型。
- **多实例接管**：GUI 会接管 `instance.json` 指向的任何存活核心；如果不是本 GUI 启动的，停止/退出时会按记录的 pid 发 quit，超时 `TerminateProcess`。不要在同一 app_dir 同时手工运行一个核心和 GUI 的启动操作。
- **DPI 缩放上限**：编辑器 `dpi_scale` 限制在 0.25–4；主窗最小/最大尺寸的精确常量以源码为准。极高缩放、极小屏幕（工作区 < 64 px 或 > 32000 px）编辑器会报“工作区尺寸无效”。
- **性能数字**：文档不承诺具体 CPU/内存/延迟数值；以本次定向证据或后续实测为准，不把旧版本数字搬成当前结论。

## 11. 维护地图：改一处先看哪里

| 想改什么 | 首要文件 | 连带检查 |
|---|---|---|
| 主窗布局/文案/状态按钮/类别胶囊 | `gui\main_window.rs`、`gui\theme.rs`、`gui\draw.rs` | `gui\test_api.rs` 的命中区/字段、`main.kind.*` id、`qa050_gui_test.py` 的 pills/running 阶段 |
| 编辑器交互/工具条/弹层/延迟消失/识别类别/歌词条数 | `gui\editor.rs` | `config.rs` 的取值范围、`gui\test_api.rs` 的 `draft`/editor hits（步进器仅音乐区选中时存在，1–7 夹取，恢复默认回 3）、编辑器预览按 `lyric_lines` 绘制、legacy `assets\settings.html` 的 `regionLyricLines` |
| 保存流程/错误条 | `gui\main_window.rs::handle_editor_outcome` | `gui\backend.rs::cmd_apply_config`、`settings.rs` `/api/config`、核心 `config::save` |
| 资源选择/导入与资源卡 | `resources.rs`、`gui\main_window.rs`（资源卡）、`gui\folder_picker.rs` | `gui\backend.rs::set_resource_dir` / `manifest_path`、核心 `main.rs` 清单解析、README 资源卡与配置、`tests` |
| 识别类别过滤 | `config.rs`（`enabled_kinds`、`enabled_region_keys`）、`manifest.rs::prepare_selected`、核心 `main.rs::prepare_manifest` | 主窗资源卡胶囊、编辑器类别组、`qa050_core_test.py`、`qa050_gui_test.py`、README 配置表 |
| 区域路由/四区字幕 | `protocol.rs`（`split_by_region`、mixed 规范化）、`caption.rs`（含 `linger_ms`）、`overlay.rs`、核心 `main.rs` | 四区 overlay 标题/几何、`sync_caption_status`、`tests\qa050_core_test.py`、README 区域表 |
| 音乐保持/间奏高亮/歌词窗口 | `runtime\app\gamesub\music.py`（30 秒保持、焦点窗口、最多 8 条带文字歌词）、`src\music.rs`（`MusicController`/宽限/`focus_target`/`build_buffer`） | `tests\music_gap_test.py`、`tests\radio_cue_test.py`、QA 音乐与拖动进度用例、README 音乐小节 |
| 歌词条数/上滚/折行 | `src\music.rs`（`N+1` 槽队列、`set_visible_lines`、520 ms `roll`/`finish_roll`）、`src\overlay.rs`（`draw_music`、`build_lyric_blocks`、`lyric_slot_layout`、`lyric_emphasis`）、`src\main.rs` 的音乐重绘条件 | `tests\music_gap_test.py`、Rust `music::`/`overlay::tests::`/`config::tests::`、`tests\ui_settings_test.js`、`gui::editor` 步进与预览测试、README/用户手册歌词说明 |
| 配置字段 `lyric_lines` | `config.rs`（`RegionConfig.lyric_lines`、`DEFAULT/MIN/MAX_LYRIC_LINES`、`sanitize`/`validate_wire`）、`main.rs` 传给 `set_visible_lines` | 编辑器仅音乐区步进、legacy 设置页 `#regionLyricLines`、预览、`config::tests::`、README 字段表 |
| 旧版配置与 legacy | `config.rs` 缺字段默认值、`assets\settings.html` 的 `regionLyricLines`、`gui\backend.rs` 设备迁移 | 0.6.0 → 0.6.1 配置兼容、legacy 设置页保存后核心 `POST /api/config`、README 兼容说明、`verification.md` 历史节 |
| 子进程启动/停止/接管 | `gui\backend.rs` | `bin\veyrasub.rs` 转发、`main.rs` 实例文件、`settings.rs` 退出动作、退出/热键路径 |
| CLI 分派 | `bin\veyrasub.rs` | 核心 `main.rs` 的选项解析与 USAGE、README 命令行一节 |
| 热键 | `gui\main_window.rs`（RegisterHotKey/on_hotkey） | 核心 `--no-hotkeys`、README 热键表、QA 热键阶段 |
| 发布内容 | 发布打包脚本（不在本文档范围） | README 系统要求/快速开始、验证记录；确认 zip 不含 `data\GameSub`/识别资源/清单，哈希只写 `dist\SHA256SUMS.txt` |

相关文档：[用户手册](USER_GUIDE.md) · [故障排查](TROUBLESHOOTING.md) · [验证记录](verification.md) · [项目 README](../README.md)
