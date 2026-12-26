// Shared by the Windows and macOS layout editors. Coordinates are physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Number {
    Font(RegionKey),
    Linger(RegionKey),
    Lyrics,
    Style(RegionKey, Field),
    Opacity,
    Delay,
}

impl Number {
    fn range(self) -> (f32, f32, &'static str) {
        match self {
            Self::Font(_) => (16., 96., "字号 16–96 px"),
            Self::Linger(_) => (0., LINGER_MAX_MS as f32 / 1000., "延迟消失 0–60 秒"),
            Self::Lyrics => (
                MIN_LYRIC_LINES as f32,
                MAX_LYRIC_LINES as f32,
                "歌词 1–7 条",
            ),
            Self::Style(_, Field::BgOpacity | Field::ShOpacity) => (0., 100., "不透明度 0–100%"),
            Self::Style(_, Field::ShBlur) => (0., 16., "模糊 0–16 px"),
            Self::Style(_, Field::ShOffX | Field::ShOffY) => (-8., 8., "阴影偏移 −8–8 px"),
            Self::Opacity => (20., 100., "整体不透明度 20–100%"),
            Self::Delay => (0., 2000., "字幕延迟 0–2000 ms"),
        }
    }

    fn decimal(self) -> bool {
        matches!(
            self,
            Self::Linger(_) | Self::Style(_, Field::ShOffX | Field::ShOffY)
        )
    }

    fn value(self, cfg: &Config) -> String {
        match self {
            Self::Font(k) => format!("{:.0}", cfg.region(k).font_size),
            Self::Linger(k) => format!("{:.1}", cfg.region(k).linger_ms as f32 / 1000.),
            Self::Lyrics => cfg.region(RegionKey::Music).lyric_lines.to_string(),
            Self::Style(k, f) => field_value_text(f, cfg.region(k))
                .split([' ', '%'])
                .next()
                .unwrap_or_default()
                .to_owned(),
            Self::Opacity => format!("{:.0}", cfg.opacity * 100.),
            Self::Delay => cfg.delay_ms.to_string(),
        }
    }

    fn apply(self, cfg: &mut Config, v: f32) {
        match self {
            Self::Font(k) => cfg.region_mut(k).font_size = v,
            Self::Linger(k) => cfg.region_mut(k).linger_ms = (v * 1000.).round() as u32,
            Self::Lyrics => cfg.region_mut(RegionKey::Music).lyric_lines = v as u32,
            Self::Style(k, f) => {
                let rc = cfg.region_mut(k);
                if !f.is_shadow() || rc.shadow_enabled {
                    set_field(
                        rc,
                        f,
                        if matches!(f, Field::BgOpacity | Field::ShOpacity) {
                            v / 100.
                        } else {
                            v
                        },
                    );
                }
            }
            Self::Opacity => cfg.opacity = v / 100.,
            Self::Delay => cfg.delay_ms = v as i32,
        }
    }
}

struct NumberEdit {
    number: Number,
    text: String,
    selected: bool,
}

impl NumberEdit {
    fn parsed(&self) -> Option<f32> {
        let (lo, hi, _) = self.number.range();
        self.text
            .parse::<f32>()
            .ok()
            .filter(|v| (lo..=hi).contains(v))
    }
}

fn begin_number(ed: &mut Editor, number: Number) {
    ed.input = Some(NumberEdit {
        number,
        text: number.value(&ed.draft),
        selected: true,
    });
}

fn commit_number(ed: &mut Editor) {
    if let Some(input) = ed.input.take() {
        if !input.selected {
            if let Some(v) = input.parsed() {
                input.number.apply(&mut ed.draft, v);
            }
        }
    }
}

// Return false only when Escape should close the whole editor.
fn editor_key(ed: &mut Editor, c: char) -> bool {
    if c == '\u{1b}' {
        return ed.input.take().is_some();
    }
    if c == '\t' && ed.input.is_none() && ed.drag.is_none() {
        ed.popover = None;
        ed.folded = !ed.folded;
        ed.hover = None;
        return true;
    }
    let Some(input) = ed.input.as_mut() else {
        return true;
    };
    match c {
        '\r' | '\n' | '\t' => {
            if input.parsed().is_some() {
                commit_number(ed);
            } else {
                input.selected = true;
            }
        }
        '\u{1}' => input.selected = true,
        '\u{8}' | '\u{7f}' => {
            if input.selected {
                input.text.clear();
            } else {
                input.text.pop();
            }
            input.selected = false;
        }
        '0'..='9' | '.' | ',' | '-' => {
            let c = if c == ',' { '.' } else { c };
            let old = if input.selected { "" } else { &input.text };
            if c == '-' && (input.number.range().0 >= 0. || !old.is_empty()) {
                return true;
            }
            if c == '.' && (!input.number.decimal() || old.contains('.')) {
                return true;
            }
            if old.len() >= 5
                || old
                    .split_once('.')
                    .is_some_and(|(_, frac)| !frac.is_empty())
            {
                return true;
            }
            if input.selected {
                input.text.clear();
            }
            input.selected = false;
            input.text.push(c);
        }
        _ => {}
    }
    true
}

fn number_for(act: &Act) -> Option<Number> {
    match *act {
        Act::Toolbar(_, Ctl::Edit(n))
        | Act::Bottom(BotCtl::Edit(n))
        | Act::Pop(_, PopCtl::Edit(n)) => Some(n),
        _ => None,
    }
}

fn between(minus: R, plus: R) -> R {
    R::new(minus.r(), minus.y, plus.x - minus.r(), minus.h)
}

fn overlaps(a: R, b: R) -> bool {
    a.x < b.r() && b.x < a.r() && a.y < b.b() && b.y < a.b()
}

fn dragging(ed: &Editor) -> bool {
    ed.drag.as_ref().is_some_and(|d| d.active)
}

fn bar_geom(ed: &Editor) -> BarGeom {
    let s = ed.scale;
    if !ed.folded {
        return bar_geom_for(s, ed.cw, ed.ch);
    }
    let (w, h, gap) = (178. * s, 44. * s, 16. * s);
    let right = (ed.cw - w - gap).max(0.);
    let bottom = (ed.ch - h - gap).max(0.);
    let candidates = [(right, bottom), (gap, bottom), (right, gap), (gap, gap)];
    let rect = candidates
        .into_iter()
        .map(|(x, y)| R::new(x, y, w, h))
        .min_by_key(|r| {
            RegionKey::ALL
                .into_iter()
                .map(|k| {
                    let weight = if k == ed.selected { 10 } else { 1 };
                    weight
                        * (overlaps(*r, region_rect(ed, k).expand(12. * s)) as i32
                            + overlaps(*r, toolbar_geom(ed, k).rect) as i32)
                })
                .sum::<i32>()
        })
        .unwrap();
    BarGeom {
        rect,
        save: R::new(rect.r() - 70. * s, rect.y + 5. * s, 65. * s, 34. * s),
        ..BarGeom::default()
    }
}

fn fold_rect(ed: &Editor, bar: &BarGeom) -> R {
    let s = ed.scale;
    if ed.folded {
        R::new(bar.rect.x + 5. * s, bar.rect.y + 5. * s, 98. * s, 34. * s)
    } else {
        R::new(bar.rect.x + 16. * s, bar.rect.y + 15. * s, 94. * s, 34. * s)
    }
}

fn editor_hint(ed: &Editor) -> String {
    if let Some(input) = &ed.input {
        let label = input.number.range().2;
        let prefix = if input.parsed().is_none() {
            "请输入有效数值 · "
        } else {
            ""
        };
        format!("{prefix}{label}   ·   Enter 确认   ·   Esc 撤销")
    } else {
        "拖动卡片移动   ·   拖动圆点缩放   ·   点击数字输入   ·   Tab 收起或展开设置".into()
    }
}
fn end_drag(ed: &mut Editor) -> bool {
    let Some(d) = ed.drag.take() else {
        return false;
    };
    if d.active {
        let bar = bar_geom_for(ed.scale, ed.cw, ed.ch).rect;
        if overlaps(bar, region_rect(ed, d.key).expand(12. * ed.scale))
            || overlaps(bar, toolbar_geom(ed, d.key).rect)
        {
            ed.folded = true;
        }
    }
    true
}

fn push_region_inputs(ed: &Editor, k: RegionKey, tg: &ToolbarGeom, out: &mut Vec<Hit>) {
    let mut add = |name: &str, label: &str, r: R, n: Number| {
        out.push(
            Hit::new(
                format!("toolbar.{}.{name}.value", k.key()),
                r,
                Act::Toolbar(k, Ctl::Edit(n)),
                "input",
            )
            .region(k)
            .label(label)
            .value(n.value(&ed.draft)),
        );
    };
    add(
        "font",
        "字号",
        between(tg.font_minus, tg.font_plus),
        Number::Font(k),
    );
    add(
        "linger",
        "延迟消失（秒）",
        tg.linger.value,
        Number::Linger(k),
    );
    if k == RegionKey::Music && ed.selected == k {
        add("lyrics", "显示歌词条数", tg.lyrics.value, Number::Lyrics);
    }
}

use crate::config::RecognitionPreset;

fn preset_buttons(ed: &Editor, bar: &BarGeom) -> [(RecognitionPreset, &'static str, R); 2] {
    let s = ed.scale;
    let x = bar.rect.x + 120. * s;
    let width = ((bar.categories_label.x - x - 12. * s) / 2.).clamp(0., 78. * s);
    let button = |i: f32| {
        R::new(
            x + i * (width + 4. * s),
            bar.rect.y + 16. * s,
            width,
            32. * s,
        )
    };
    [
        (RecognitionPreset::Music, "editor.preset.music", button(0.)),
        (RecognitionPreset::Game, "editor.preset.game", button(1.)),
    ]
}

fn push_bar_inputs(ed: &Editor, b: &BarGeom, out: &mut Vec<Hit>) {
    if !ed.folded && !ed.categories_locked {
        for (preset, id, r) in preset_buttons(ed, b) {
            out.push(
                Hit::new(id.into(), r, Act::Bottom(BotCtl::Preset(preset)), "segment")
                    .label(preset.label())
                    .on(ed.draft.recognition_preset() == Some(preset)),
            );
        }
    }
    out.push(
        Hit::new(
            "editor.fold".into(),
            fold_rect(ed, b),
            Act::Bottom(BotCtl::Fold),
            "button",
        )
        .label(if ed.folded {
            "展开设置"
        } else {
            "收起设置"
        }),
    );
    if ed.folded {
        out.push(
            Hit::new(
                "editor.save".into(),
                b.save,
                Act::Bottom(BotCtl::Save),
                "button",
            )
            .label("保存并关闭"),
        );
        return;
    }
    for (name, n, rect) in [
        ("opacity", Number::Opacity, b.opacity.value),
        ("delay", Number::Delay, b.delay.value),
    ] {
        out.push(
            Hit::new(
                format!("editor.{name}.value"),
                rect,
                Act::Bottom(BotCtl::Edit(n)),
                "input",
            )
            .label(n.range().2)
            .value(n.value(&ed.draft)),
        );
    }
}
