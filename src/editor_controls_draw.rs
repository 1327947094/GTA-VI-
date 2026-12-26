// Shared drawing primitives for Direct2D and CoreGraphics.
fn draw_presets(cv: &Canvas, ed: &Editor, bar: &BarGeom) {
    #[cfg(windows)]
    let center = DWRITE_TEXT_ALIGNMENT_CENTER;
    #[cfg(target_os = "macos")]
    let center = Align::Center;
    for (preset, id, rect) in preset_buttons(ed, bar) {
        let on = ed.draft.recognition_preset() == Some(preset);
        let hot = ed.hover.as_deref() == Some(id);
        let tint = if on { AMBER } else { TEXT1 };
        let alpha = if on {
            0.17
        } else if hot {
            0.12
        } else {
            0.04
        };
        cv.fill_rr(rect, 9. * cv.s, col(tint, alpha));
        cv.stroke_rr(
            rect,
            9. * cv.s,
            col(tint, if on { 0.48 } else { 0.12 }),
            cv.s,
        );
        let ink = if on { AMBER_TEXT } else { TEXT1 };
        let _ = cv.text_in(preset.label(), rect, 12. * cv.s, on, col(ink, 1.), center);
    }
}

fn draw_fold_button(cv: &Canvas, ed: &Editor, bg: &BarGeom) {
    #[cfg(windows)]
    let center = DWRITE_TEXT_ALIGNMENT_CENTER;
    #[cfg(target_os = "macos")]
    let center = Align::Center;
    let s = cv.s;
    let r = fold_rect(ed, bg);
    let hot = ed.hover.as_deref() == Some("editor.fold");
    if ed.folded {
        cv.soft_shadow(bg.rect, 15. * s, 6. * s, 18. * s, (0., 0., 0.), 0.44);
        cv.fill_rr(bg.rect, 15. * s, hexc("#101824", 0.98));
        cv.stroke_rr(bg.rect, 15. * s, col(TEXT1, 0.16), s);
        let fill = if ed.hover.as_deref() == Some("editor.save") {
            AMBER_HOVER
        } else {
            AMBER
        };
        cv.fill_rr(bg.save, 10. * s, col(fill, 1.));
        let _ = cv.text_in("保存", bg.save, 13. * s, true, col(DARK_INK, 1.), center);
    }
    cv.fill_rr(r, 10. * s, col(AMBER, if hot { 0.20 } else { 0.08 }));
    cv.stroke_rr(r, 10. * s, col(AMBER, if hot { 0.58 } else { 0.22 }), s);
    let ink = col(AMBER_TEXT, 1.);
    let (x, y) = (r.x + 16. * s, r.cy());
    let dy = if ed.folded { -2. * s } else { 2. * s };
    cv.line(x - 4. * s, y - dy, x, y + dy, ink, 1.6 * s);
    cv.line(x, y + dy, x + 4. * s, y - dy, ink, 1.6 * s);
    let label = if ed.folded {
        "展开设置"
    } else {
        "收起设置"
    };
    let _ = cv.text_in(
        label,
        R::new(r.x + 21. * s, r.y, r.w - 26. * s, r.h),
        12.5 * s,
        true,
        ink,
        center,
    );
}

fn draw_number_focus(cv: &Canvas, ed: &Editor) {
    if dragging(ed)
        || (ed.input.is_none() && !ed.hover.as_deref().is_some_and(|id| id.ends_with(".value")))
    {
        return;
    }
    let s = cv.s;
    for h in build_hits(ed) {
        let Some(n) = number_for(&h.act) else {
            continue;
        };
        if h.disabled {
            continue;
        }
        let r = R::new(h.rect.x, h.rect.y + 2. * s, h.rect.w, h.rect.h - 4. * s);
        if let Some(edit) = ed.input.as_ref().filter(|edit| edit.number == n) {
            #[cfg(windows)]
            let center = DWRITE_TEXT_ALIGNMENT_CENTER;
            #[cfg(target_os = "macos")]
            let center = Align::Center;
            let edge = if edit.parsed().is_none() {
                hexc("#FF887C", 1.)
            } else {
                col(AMBER, 1.)
            };
            cv.fill_rr(
                r,
                6. * s,
                hexc(if edit.selected { "#574125" } else { "#121D2B" }, 1.),
            );
            cv.stroke_rr(r, 6. * s, edge, 1.5 * s);
            let fs = (12.5 * s)
                .min((r.w - 7. * s) / cv.measure(&edit.text, 12.5 * s, true).max(1.) * 12.5 * s);
            let _ = cv.text_in(&edit.text, r, fs, true, col(TEXT1, 1.), center);
            if !edit.selected {
                let x = r.cx() + cv.measure(&edit.text, fs, true) * 0.5 + 2. * s;
                cv.line(x, r.cy() - 7. * s, x, r.cy() + 7. * s, edge, 1.2 * s);
            }
        } else if ed.hover.as_deref() == Some(h.id.as_str()) {
            cv.fill_rr(r, 6. * s, col(AMBER, 0.11));
            cv.stroke_rr(r, 6. * s, col(AMBER, 0.55), s);
        }
    }
}
