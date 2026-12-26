//! Design tokens for the VeyraSub main window（macOS 版）。
//!
//! 与 Windows `src/gui/theme.rs` 一一对应，仅把 `D2D1_COLOR_F` 换成自有的
//! [`Color`]（字段名仍是 r/g/b/a，sRGB 直通 alpha，取值 0.0-1.0）。
//! 所有数值都是 96-DPI 逻辑像素；`crate::gui::draw` 接收的是物理像素
//! （逻辑值 × 窗口 backing scale），与 Windows 版约定一致。

/// A straight-alpha sRGB colour (0.0-1.0 channels). 取代 Direct2D 的 `D2D1_COLOR_F`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    /// 以 0-255 的通道值构造（alpha 0.0-1.0）。
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
    }

    /// 替换 alpha。
    pub const fn alpha(self, a: f32) -> Color {
        Color { r: self.r, g: self.g, b: self.b, a }
    }

    /// 线性混合：`t = 0` 得到 `a`，`t = 1` 得到 `b`。
    pub const fn mix(a: Color, b: Color, t: f32) -> Color {
        Color {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: a.a + (b.a - a.a) * t,
        }
    }

    /// 预乘后的 RGBA（供需要直接写像素时使用）。
    pub const fn premultiplied(self) -> [f32; 4] {
        [self.r * self.a, self.g * self.a, self.b * self.a, self.a]
    }
}

/// Build an sRGB colour from 0-255 channels and a 0.0-1.0 alpha.
pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

/// Replace the alpha of a colour.
pub const fn with_a(c: Color, a: f32) -> Color {
    Color { r: c.r, g: c.g, b: c.b, a }
}

/// Linear mix of two colours (`t` = 0 gives `a`, `t` = 1 gives `b`).
pub const fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

pub const WHITE: Color = rgba(255, 255, 255, 1.0);
pub const BLACK: Color = rgba(0, 0, 0, 1.0);

/// `#FFFFFF / alpha%` helper.
pub const fn white(a: f32) -> Color {
    rgba(255, 255, 255, a)
}
pub const fn black(a: f32) -> Color {
    rgba(0, 0, 0, a)
}

// --- surfaces -------------------------------------------------------------
pub const BG_TOP: Color = rgba(0x08, 0x0B, 0x12, 1.0);
pub const BG_BOTTOM: Color = rgba(0x0D, 0x12, 0x1C, 1.0);
pub const CARD: Color = rgba(0x11, 0x17, 0x22, 1.0);
pub const POPOVER: Color = rgba(0x14, 0x1B, 0x27, 1.0);
pub const FIELD: Color = rgba(0x0B, 0x10, 0x19, 1.0);
pub const BTN: Color = rgba(0x12, 0x19, 0x25, 1.0);
pub const KEYCAP: Color = rgba(0x0D, 0x14, 0x1F, 1.0);

pub const GLOW_WARM: Color = rgba(0xFF, 0xA6, 0x48, 0.115);
pub const GLOW_COOL: Color = rgba(0x50, 0x74, 0xFF, 0.055);
pub const GLOW_EDGE_WARM: Color = rgba(0xFF, 0xA6, 0x48, 0.0);
pub const GLOW_EDGE_COOL: Color = rgba(0x50, 0x74, 0xFF, 0.0);

// --- text -----------------------------------------------------------------
pub const TEXT1: Color = rgba(0xF4, 0xF7, 0xFC, 1.0);
pub const TEXT2: Color = rgba(0xA8, 0xB3, 0xC7, 1.0);
pub const TEXT3: Color = rgba(0x7F, 0x8C, 0xA2, 1.0);
pub const TEXT4: Color = rgba(0x5F, 0x6C, 0x80, 1.0);
pub const TEXT_INVERSE: Color = rgba(0x21, 0x15, 0x06, 1.0);
pub const CARD_HEAD: Color = rgba(0x98, 0xA6, 0xBA, 1.0);
pub const CARD_MICRO: Color = rgba(0x65, 0x71, 0x87, 1.0);
pub const EYEBROW: Color = rgba(0xC7, 0xB2, 0x8E, 1.0);
pub const SUBTITLE: Color = rgba(0x9A, 0xA7, 0xBC, 1.0);
pub const FOOTER: Color = rgba(0x7E, 0x8B, 0xA0, 1.0);
pub const H1_AMBER: Color = rgba(0xFF, 0xD5, 0x90, 1.0);

// --- brand / state --------------------------------------------------------
pub const AMBER: Color = rgba(0xFF, 0xC1, 0x5A, 1.0);
pub const AMBER_HOVER: Color = rgba(0xFF, 0xD2, 0x7D, 1.0);
pub const AMBER_PRESSED: Color = rgba(0xF0, 0xB3, 0x4B, 1.0);
pub const AMBER_GRAD_TOP: Color = rgba(0xFF, 0xD2, 0x7D, 1.0);
pub const AMBER_GRAD_BOTTOM: Color = rgba(0xFF, 0xB8, 0x4D, 1.0);
pub const AMBER_TEXT: Color = rgba(0xFF, 0xE3, 0xB0, 1.0);
pub const AMBER_DISABLED_BG: Color = rgba(0x2C, 0x27, 0x1F, 1.0);
pub const AMBER_DISABLED_TEXT: Color = rgba(0xC9, 0xB4, 0x8E, 1.0);
pub const SUCCESS: Color = rgba(0x4A, 0xDE, 0x80, 1.0);
pub const SUCCESS_TEXT: Color = rgba(0xD7, 0xF8, 0xE3, 1.0);
pub const SUCCESS_SOFT_TEXT: Color = rgba(0x83, 0xD8, 0xAD, 1.0);
pub const DANGER: Color = rgba(0xFF, 0x7A, 0x7A, 1.0);
pub const DANGER_TEXT: Color = rgba(0xFF, 0xC2, 0xC2, 1.0);
pub const DANGER_SOFT_TEXT: Color = rgba(0xE9, 0xB6, 0xB6, 1.0);
pub const DANGER_HOVER_TEXT: Color = rgba(0xFF, 0xB0, 0xB0, 1.0);
pub const IDLE_DOT: Color = rgba(0x87, 0x94, 0xAA, 1.0);
pub const IDLE_TEXT: Color = rgba(0xD4, 0xDD, 0xEB, 1.0);
pub const ERROR_TEXT: Color = rgba(0xFF, 0xD0, 0xD0, 1.0);
pub const RUNNING_DOT: Color = rgba(0x4A, 0xDE, 0x80, 1.0);
pub const WAITING_DOT: Color = rgba(0x5E, 0x6B, 0x80, 1.0);
pub const DEVICE_DISABLED_TEXT: Color = rgba(0x93, 0xA0, 0xB4, 1.0);
pub const DEVICE_DISABLED_CHEVRON: Color = rgba(0x56, 0x63, 0x77, 1.0);
pub const REFRESH_DISABLED: Color = rgba(0x5F, 0x6B, 0x7E, 0.55);
pub const KEYCAP_TEXT: Color = rgba(0xE7, 0xED, 0xF6, 1.0);
pub const HINT_TEXT: Color = rgba(0xAA, 0xB7, 0xCA, 1.0);

/// Resource label dot colours (radio / music / npc / police).
pub const RESOURCE_DOTS: [Color; 4] = [
    rgba(0xFF, 0xC1, 0x5A, 1.0),
    rgba(0xFF, 0x9F, 0x6E, 1.0),
    rgba(0x9D, 0xB7, 0xFF, 1.0),
    rgba(0x7B, 0xDD, 0xF2, 1.0),
];

// --- metrics --------------------------------------------------------------
pub const LOGICAL_W: f32 = 1040.0;
pub const LOGICAL_H: f32 = 690.0;
pub const VERSION: &str = "0.6.1";
/// macOS 系统界面字体（见 `draw::ct_font` 的级联表；保留该常量名以对齐 Windows 代码）。
pub const FONT_FAMILY: &str = "PingFang SC";

pub const TITLEBAR_H: f32 = 44.0;

pub const CARD_RADIUS: f32 = 20.0;

// Titlebar window buttons (logical).
pub const WIN_MIN: (f32, f32, f32, f32) = (942.0, 8.0, 32.0, 28.0);
pub const WIN_CLOSE: (f32, f32, f32, f32) = (982.0, 8.0, 32.0, 28.0);

// Audio card (logical).
pub const AUDIO_CARD: (f32, f32, f32, f32) = (36.0, 212.0, 968.0, 94.0);
pub const DEVICE_SELECT: (f32, f32, f32, f32) = (620.0, 237.0, 318.0, 44.0);
pub const DEVICE_REFRESH: (f32, f32, f32, f32) = (946.0, 241.0, 36.0, 36.0);
pub const DEVICE_DROPDOWN_X: f32 = 620.0;
pub const DEVICE_DROPDOWN_W: f32 = 360.0;
pub const DEVICE_DROPDOWN_Y_OFFSET: f32 = 6.0;
pub const DEVICE_ROW_H: f32 = 42.0;
pub const DEVICE_DROPDOWN_MAX_H: f32 = 312.0;
pub const DEVICE_VISIBLE_ROWS: usize = 6;

// Action row (logical).
pub const BTN_MAIN: (f32, f32, f32, f32) = (36.0, 322.0, 184.0, 58.0);
/// 识别模式预设，紧挨在“设置”左边、主按钮右边：音乐模式 / 游戏模式。
/// 96 x 58 能放下四个 13 px 汉字，并留出左右各约 22 px 的边距。
pub const BTN_PRESET_MUSIC: (f32, f32, f32, f32) = (232.0, 322.0, 96.0, 58.0);
pub const BTN_PRESET_GAME: (f32, f32, f32, f32) = (336.0, 322.0, 96.0, 58.0);
/// “设置”排在两个模式按钮之后（与上一个按钮间距 12 px）。
pub const BTN_SETTINGS: (f32, f32, f32, f32) = (444.0, 322.0, 132.0, 58.0);
pub const BTN_EXIT: (f32, f32, f32, f32) = (896.0, 322.0, 108.0, 58.0);
/// "隐藏到托盘" sits directly left of the exit button with a 12 px gap and
/// shares its height/baseline. 128 x 58 fits the 16 px tray glyph, a 9 px gap
/// and the five-character label at 14 px with even padding on both sides.
pub const BTN_TRAY: (f32, f32, f32, f32) = (756.0, 322.0, 128.0, 58.0);

// Status cards (logical).
pub const CARD_RESOURCES: (f32, f32, f32, f32) = (36.0, 396.0, 328.0, 160.0);
pub const CARD_RUNTIME: (f32, f32, f32, f32) = (378.0, 396.0, 340.0, 160.0);
pub const CARD_HOTKEYS: (f32, f32, f32, f32) = (732.0, 396.0, 272.0, 160.0);
pub const RESOURCES_CHOOSE: (f32, f32, f32, f32) = (58.0, 521.0, 126.0, 26.0);
pub const RESOURCES_IMPORT: (f32, f32, f32, f32) = (192.0, 521.0, 126.0, 26.0);
/// Recognition category chips in the resources card (logical pixels):
/// 电台 / 音乐 / NPC / 警察, in `RegionKey::ALL` order. Clicking one toggles
/// its entry in `Config.enabled_kinds`; drawing and hit-testing share these
/// rectangles.
pub const KIND_CHIPS: [(f32, f32, f32, f32); 4] = [
    (58.0, 474.0, 64.0, 24.0),
    (128.0, 474.0, 64.0, 24.0),
    (198.0, 474.0, 64.0, 24.0),
    (268.0, 474.0, 64.0, 24.0),
];

// Error bar slot (logical).
pub const ERROR_BAR: (f32, f32, f32, f32) = (36.0, 566.0, 968.0, 48.0);

pub const FOOTER_LINE_Y: f32 = 628.0;
