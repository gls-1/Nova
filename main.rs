//! Nova • Native file browser and transfer manager.
//! Single-file map • Search for a section number or jump to an inline module.
//! 01 Dependencies   02 Interface   03 File manager   04 Downloads and queue
//! 05 Safety and storage   06 Desktop integration and startup   07 Tests
//! Workers communicate by channels or short mutex locks. Never hold a lock during I/O.
#![cfg_attr(
    all(windows, not(debug_assertions), not(feature = "browser-host")),
    windows_subsystem = "windows"
)]

// 01  Dependencies ═══════════════════════════════════════════════════════════
use eframe::egui::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use walkdir::WalkDir;
type Res<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// 02  Interface and interaction ══════════════════════════════════════════════
// Layout, drawing and input live here. Browser methods delegate disk work to the engine.
use interface::{skin, viewport};
mod interface {
    use super::*;

    // The two bars share one logical height at every display scale.
    const BAR_HEIGHT: f32 = 64.;
    const SCROLL_CLEARANCE: f32 = BAR_HEIGHT + 12.;
    const STRIP_CORNERS: CornerRadius = CornerRadius {
        nw: 20,
        ne: 20,
        sw: 0,
        se: 0,
    };

    fn strip_rect(ctx: &Context) -> Rect {
        let screen = ctx.screen_rect();
        Rect::from_min_max(
            pos2(screen.left(), screen.bottom() - BAR_HEIGHT),
            screen.max,
        )
    }
    // Content continues under the overlay. Only the scrollbar stops above it.
    fn scroll_track(ui: &Ui) -> Rect {
        let mut rect = ui.available_rect_before_wrap();
        rect.max.y = (strip_rect(ui.ctx()).top() - 6.).max(rect.top());
        rect
    }
    // ── Preferences and original Nova color tokens ──────────────────────────────
    const THEMES: [(usize, &str); 6] = [
        (NOVA_THEME, "Nova"),
        (0, "Red"),
        (1, "Blue"),
        (2, "Green"),
        (3, "Pink"),
        (5, "Dark"),
    ];
    fn theme_index(id: usize) -> usize {
        THEMES.iter().position(|t| t.0 == id).unwrap_or(0)
    }
    pub(super) fn saved_theme(id: usize) -> usize {
        THEMES[theme_index(id)].0
    }
    const SORT: [&str; 4] = ["Last modified", "Name", "Size", "Type"];
    #[derive(Clone, Copy)]
    pub(super) struct Ink {
        accent: Color32,
        folder: Color32,
        folder_tab: Color32,
        side: Color32,
        sel: Color32,
        bar: Color32,
        paper: Color32,
        text: Color32,
        muted: Color32,
    }
    fn rgb(n: u32) -> Color32 {
        Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
    }
    pub(super) fn palette(i: usize) -> Ink {
        let [accent, folder, side, sel, bar] = [
            [0xd62413, 0xffc400, 0xfff7ed, 0xffe4cc, 0x47211b],
            [0xbf3344, 0xee6671, 0xfff2f2, 0xffe0e1, 0x401e28],
            [0x2063be, 0x589bfa, 0xeff6ff, 0xdaeaff, 0x142e51],
            [0x087354, 0x29ad84, 0xeff9f4, 0xd5f4e6, 0x11382f],
            [0xb12877, 0xed70b1, 0xfff0f8, 0xffdff0, 0x45233c],
            [0xab9dff, 0x827bf0, 0x171d2a, 0x403c68, 0x101522],
        ][theme_index(i)]
        .map(rgb);
        let [paper, text, muted] = if i == 5 {
            [0x202635, 0xeef1fa, 0xbac4dc]
        } else {
            [0xffffff, 0x202941, 0x596781]
        };
        Ink {
            accent,
            folder,
            folder_tab: if i == NOVA_THEME {
                rgb(0xff6500)
            } else {
                accent
            },
            side,
            sel,
            bar,
            paper: rgb(paper),
            text: rgb(text),
            muted: rgb(muted),
        }
    }
    // RichText::strong changes color in egui. Use a real bold system face for headings.
    fn install_heading_font(ctx: &Context) {
        let id = Id::new("nova-heading-family");
        if ctx.data(|d| d.get_temp::<FontFamily>(id)).is_some() {
            return;
        }
        let win = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()));
        let candidates = [
            win.join("Fonts/segoeuib.ttf"),
            win.join("Fonts/arialbd.ttf"),
            PathBuf::from("/usr/share/fonts/TTF/DejaVuSans-Bold.ttf"),
            PathBuf::from("/usr/share/fonts/noto/NotoSans-Bold.ttf"),
            PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
            PathBuf::from("/usr/share/fonts/truetype/liberation2/LiberationSans-Bold.ttf"),
        ];
        let family = if let Some(bytes) = candidates.iter().find_map(|p| fs::read(p).ok()) {
            let mut fonts = FontDefinitions::default();
            let family = FontFamily::Name("Nova Bold".into());
            fonts
                .font_data
                .insert("bold".into(), Arc::new(FontData::from_owned(bytes)));
            let mut order = fonts.families[&FontFamily::Proportional].clone();
            order.insert(0, "bold".into());
            fonts.families.insert(family.clone(), order);
            ctx.set_fonts(fonts);
            family
        } else {
            FontFamily::Proportional
        };
        ctx.data_mut(|d| d.insert_temp(id, family));
    }
    fn section_heading(ui: &Ui, label: &str, size: f32, color: Color32) -> RichText {
        let family = ui
            .ctx()
            .data(|d| d.get_temp::<FontFamily>(Id::new("nova-heading-family")))
            .unwrap_or(FontFamily::Proportional);
        RichText::new(label)
            .font(FontId::new(size, family))
            .strong()
            .color(color)
    }

    // Each scrollbar has its own idle timer. Only opacity changes, never layout or hit area.
    const HOLD: f64 = 0.72;
    const FADE: f64 = 0.30;
    #[test]
    fn scrollbar_idle() {
        assert_eq!(scroll_alpha(HOLD), 0.7);
        assert!((scroll_alpha(HOLD + FADE / 2.) - 0.35).abs() < 0.001);
        assert_eq!(scroll_alpha(HOLD + FADE + 0.1), 0.);
    }
    fn scroll_alpha(age: f64) -> f32 {
        let t = ((age - HOLD) / FADE).clamp(0., 1.);
        (0.70 * (1. - t * t * (3. - 2. * t))) as f32
    }
    fn scrolling(ui: &mut Ui, salt: &'static str) -> ScrollArea {
        let id = ui.make_persistent_id(Id::new(salt));
        let offset = scroll_area::State::load(ui.ctx(), id).map_or(0., |s| s.offset.y);
        let bounds = ui.available_rect_before_wrap();
        let edge = bounds.with_min_x(bounds.right() - 15.);
        let (now, delta, down) =
            ui.input(|i| (i.time, i.smooth_scroll_delta.y, i.pointer.primary_down()));
        let active =
            ui.rect_contains_pointer(edge) || (delta != 0. && ui.rect_contains_pointer(bounds));
        let state = id.with("last-scroll");
        let (previous, mut last, dragging) = ui
            .ctx()
            .data(|d| d.get_temp::<(f32, f64, bool)>(state))
            .unwrap_or((0., f64::NEG_INFINITY, false));
        let dragging = down && (dragging || ui.rect_contains_pointer(edge));
        if active || dragging || (offset - previous).abs() > 0.01 {
            last = now;
        }
        ui.ctx()
            .data_mut(|d| d.insert_temp(state, (offset, last, dragging)));
        let age = now - last;
        if !active && !dragging && age < HOLD + FADE {
            if age < HOLD {
                ui.ctx()
                    .request_repaint_after(Duration::from_secs_f64(HOLD - age));
            } else {
                ui.ctx().request_repaint();
            }
        }
        let style = &mut ui.spacing_mut().scroll;
        style.dormant_handle_opacity = scroll_alpha(age);
        style.active_handle_opacity = style.dormant_handle_opacity;
        ScrollArea::vertical().id_salt(salt)
    }

    pub(super) fn skin(ctx: &Context, i: usize) {
        install_heading_font(ctx);
        let c = palette(i);
        let mut v = if i == 5 {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        v.panel_fill = c.paper;
        v.window_fill = match i {
            5 => rgb(0x30394c),
            NOVA_THEME => rgb(0xfff7ed),
            _ => rgb(0xf1f4fa),
        };
        v.window_stroke = Stroke::NONE;
        v.popup_shadow = epaint::Shadow::NONE;
        v.menu_corner_radius = CornerRadius::ZERO;
        v.override_text_color = Some(c.text);
        v.selection.bg_fill = c.accent;
        v.extreme_bg_color = c.paper;
        v.widgets.noninteractive.bg_stroke = Stroke::NONE;
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.bg_stroke = Stroke::NONE;
            w.corner_radius = CornerRadius::same(7);
            w.weak_bg_fill = c.sel;
            w.fg_stroke.color = c.text;
        }
        v.widgets.inactive.weak_bg_fill = c.side;
        ctx.set_visuals(v);
        ctx.style_mut(|s| {
            s.animation_time = 0.;
            s.spacing.menu_margin = Margin::same(5);
            s.spacing.button_padding = vec2(10., 6.);
            s.spacing.item_spacing = vec2(6., 5.);
            s.spacing.scroll = style::ScrollStyle {
                floating: true,
                floating_width: 7.,
                floating_allocated_width: 11.,
                foreground_color: true,
                active_background_opacity: 0.,
                interact_background_opacity: 0.,
                dormant_handle_opacity: 0.,
                active_handle_opacity: 0.,
                ..style::ScrollStyle::solid()
            };
            s.spacing.scroll.bar_width = 7.;
            s.spacing.scroll.bar_outer_margin = 1.;
            s.text_styles
                .insert(TextStyle::Body, FontId::proportional(15.));
            s.text_styles
                .insert(TextStyle::Button, FontId::proportional(15.));
        });
    }
    fn stamp(t: u64) -> String {
        chrono::DateTime::from_timestamp(t as i64, 0)
            .map(|v| {
                v.with_timezone(&chrono::Local)
                    .format("%b %d, %Y  %H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    }
    pub(super) fn bytes(n: u64) -> String {
        let mut s = n as f64;
        for unit in ["B", "KB", "MB", "GB", "TB", "PB"] {
            if s < 1024. || unit == "PB" {
                return if unit == "B" {
                    format!("{n} B")
                } else {
                    format!("{s:.1} {unit}")
                };
            }
            s /= 1024.;
        }
        String::new()
    }
    fn duration(sec: u64) -> String {
        if sec >= 3600 {
            format!("{}h {}m", sec / 3600, sec / 60 % 60)
        } else if sec >= 60 {
            format!("{}m {}s", sec / 60, sec % 60)
        } else {
            format!("{sec}s")
        }
    }
    // ── Scalable line icons. All dimensions are logical pixels. ─────────────────
    // A painted arrow stays crisp and does not depend on font glyph support.
    fn direction(p: &Painter, at: Pos2, prefs: &Prefs, color: Color32) {
        // Name reads from top to bottom: A through Z points down.
        let dy = if prefs.arrow_down() { 1. } else { -1. };
        let stroke = Stroke::new(1.9_f32, color);
        let tip = at + vec2(0., 7. * dy);
        p.line_segment([at - vec2(0., 7. * dy), tip], stroke);
        for x in [-5.5, 5.5] {
            p.line_segment([tip, at + vec2(x, 1.5 * dy)], stroke);
        }
    }
    fn icon(p: &Painter, at: Pos2, k: usize, color: Color32) {
        let st = Stroke::new(1.85_f32, color);
        let line = |a: f32, b: f32, x: f32, y: f32| {
            p.line_segment([at + vec2(a, b), at + vec2(x, y)], st);
        };
        match k {
            0 => {
                for y in [-6., 0., 6.] {
                    line(-8., y, 8., y)
                }
            }
            1 | 2 => {
                let d = if k == 1 { 1. } else { -1. };
                line(-8. * d, 0., 8. * d, 0.);
                for y in [-7., 7.] {
                    line(-8. * d, 0., -d, y)
                }
            }
            3 => {
                line(0., -8., 0., 8.);
                for x in [-7., 7.] {
                    line(0., -8., x, -1.)
                }
            }
            4 => {
                for x in [-5., 5.] {
                    for y in [-5., 5.] {
                        p.rect_filled(
                            Rect::from_center_size(at + vec2(x, y), Vec2::splat(7.)),
                            1.5,
                            color,
                        );
                    }
                }
            }
            5 => {
                for y in [-6., 0., 6.] {
                    line(-4., y, 9., y);
                    p.circle_filled(at + vec2(-8., y), 1.5, color);
                }
            }
            6 => {
                line(-7., -7., -7., 7.);
                for y in [0., 7.] {
                    line(-7., y, 8., y)
                }
                line(-7., -7., 0., -7.)
            }
            7 => {
                line(-3., -6., 3., 0.);
                line(3., 0., -3., 6.)
            }
            8 => {
                line(-6., -3., 0., 3.);
                line(0., 3., 6., -3.)
            }
            9 => {
                line(-5., -5., 5., 5.);
                line(5., -5., -5., 5.)
            }
            10 => {
                for x in [-4., 4.] {
                    p.rect_filled(
                        Rect::from_center_size(at + vec2(x, 0.), vec2(3.5, 18.)),
                        1,
                        color,
                    );
                }
            }
            _ => {
                p.add(Shape::convex_polygon(
                    vec![at + vec2(-6., -10.), at + vec2(9., 0.), at + vec2(-6., 10.)],
                    color,
                    Stroke::NONE,
                ));
            }
        }
    }
    fn tool(ui: &mut Ui, k: usize, tip: &str, active: bool, enabled: bool, c: Ink) -> Response {
        let (r, b) = ui.allocate_exact_size(
            Vec2::splat(if k < 4 { 36. } else { 32. }),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if active || enabled && b.hovered() {
            ui.painter().rect_filled(r, 8, c.sel);
        }
        icon(
            ui.painter(),
            r.center(),
            k,
            if !enabled {
                c.side.lerp_to_gamma(c.muted, 0.55)
            } else if active {
                c.accent
            } else {
                c.text
            },
        );
        b.on_hover_text(tip)
    }
    fn draw_file(p: &Painter, r: Rect, e: &Entry, c: Ink, texture: Option<&TextureHandle>) {
        let s = r.width();
        let at = r.center();
        if let Some(tex) = texture {
            let size = tex.size_vec2();
            p.image(
                tex.id(),
                Rect::from_center_size(at, size * (s / size.max_elem())),
                Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                Color32::WHITE,
            );
            return;
        }
        let shape = |x: f32, y: f32, w: f32, h: f32, col: Color32| {
            p.rect_filled(
                Rect::from_center_size(at + vec2(x, y) * s, vec2(w, h) * s),
                s * 0.065,
                col,
            );
        };
        if e.dir {
            shape(-0.23, -0.285, 0.43, 0.21, c.folder_tab);
            shape(0., 0.05, 0.9, 0.71, c.folder_tab);
            shape(0., 0.105, 0.94, 0.6, c.folder);
        } else {
            let color = match e.extension() {
                "pdf" | "pptx" => 0xd75057,
                "zip" | "7z" | "rar" => 0xd99125,
                "mp4" | "mp3" | "mkv" => 0x815ccd,
                "exe" | "docx" => 0x3580da,
                "xlsx" | "csv" => 0x21986a,
                _ => 0x8798b1,
            };
            shape(0., 0., 0.69, 0.89, rgb(color).gamma_multiply(0.22));
            shape(0., 0.13, 0.75, 0.32, rgb(color));
            if s >= 34. {
                p.text(
                    at + vec2(0., s * 0.13),
                    Align2::CENTER_CENTER,
                    e.kind.chars().take(5).collect::<String>(),
                    FontId::proportional(s * 0.17),
                    Color32::WHITE,
                );
            }
        }
    }
    fn text(p: &Painter, rect: Rect, label: &str, size: f32, col: Color32, center: bool) {
        if rect.width() < 3. {
            return;
        }
        let mut job =
            text::LayoutJob::simple_singleline(label.into(), FontId::proportional(size), col);
        job.wrap.max_width = rect.width();
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let g = p.layout_job(job);
        let x = if center {
            rect.center().x - g.size().x / 2.
        } else {
            rect.left()
        };
        p.galley(pos2(x, rect.center().y - g.size().y / 2.), g, col);
    }
    const ACTION_SIZE: Vec2 = Vec2::new(130., 40.);
    fn pill(ui: &mut Ui, label: &str, c: Ink) -> Response {
        ui.add(
            Button::new(RichText::new(label).color(Color32::WHITE).strong())
                .min_size(ACTION_SIZE)
                .fill(if c.accent == rgb(0xab9dff) {
                    rgb(0x6552c4)
                } else {
                    c.accent
                })
                .corner_radius(20),
        )
    }
    const MENU_WIDTH: f32 = 238.;
    // Menu geometry and accelerator labels are shared by all popup locations.
    fn menu_style(ui: &mut Ui) {
        let row = ((ui.ctx().screen_rect().height() - 52.) / 16.).clamp(25., 32.);
        ui.set_min_width(MENU_WIDTH);
        ui.spacing_mut().item_spacing.y = 1.;
        ui.spacing_mut().interact_size.y = row;
        ui.spacing_mut().button_padding = vec2(10., 3.);
        ui.style_mut()
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(14.));
        // Nova's selected tint used to match the popup background exactly.
        let nova = ui.visuals().window_fill == rgb(0xfff7ed)
            && ui.visuals().override_text_color != Some(Color32::WHITE);
        let widgets = &mut ui.visuals_mut().widgets;
        for state in [
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            state.corner_radius = CornerRadius::ZERO;
            state.expansion = 0.;
        }
        if nova {
            for state in [&mut widgets.hovered, &mut widgets.active, &mut widgets.open] {
                state.weak_bg_fill = rgb(0xffbe85);
                state.bg_fill = state.weak_bg_fill;
            }
        }
    }
    fn shortcut(label: &str) -> &'static str {
        match label {
            "New window" => "Ctrl+N",
            "Readme" => "F1",
            "Open" => "Enter",
            "Open in new window" => "Ctrl+Enter",
            "Rename" => "F2",
            "Properties" => "Alt+Enter",
            "Copy" => "Ctrl+C",
            "Cut" => "Ctrl+X",
            "Paste" => "Ctrl+V",
            "New folder" => "Ctrl+Shift+N",
            "Select all" => "Ctrl+A",
            "Move to Trash" => "Del",
            "Delete permanently…" => "Shift+Del",
            "Undo" => "Ctrl+Z",
            "Redo" => "Ctrl+Y",
            _ => "",
        }
    }
    fn choice(ui: &mut Ui, label: &str) -> bool {
        menu_style(ui);
        let r = ui.add(Button::new(label));
        menu_hint(ui, &r, label);
        if r.clicked() {
            ui.close_menu();
            true
        } else {
            false
        }
    }
    // egui anchors children at the parent’s right edge before constraining to screen.
    // Offset from that anchor so the child never slides back over its parent.
    fn cascade(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui, bool)) -> Response {
        menu_style(ui);
        let margin = Frame::menu(ui.style()).total_margin();
        let width = MENU_WIDTH + margin.sum().x;
        let left = ui.min_rect().left() - margin.left;
        let screen = ui.ctx().screen_rect();
        let right_space = screen.right() - left - width;
        let left_space = left - screen.left();
        let step = width + 2.;
        let needed = if label == "More" { 2. * step } else { step };
        let flip = right_space < needed && left_space > right_space;
        let space = if flip { left_space } else { right_space };
        let prev = ui.spacing().menu_spacing;
        ui.spacing_mut().menu_spacing = if flip { -width - step } else { 2. };
        let r = ui
            .menu_button(label, |ui| {
                menu_style(ui);
                ui.spacing_mut().menu_spacing = if flip { -width - step } else { 2. };
                f(ui, space >= 2. * step)
            })
            .response;
        ui.spacing_mut().menu_spacing = prev;
        r
    }
    fn split(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui)) -> bool {
        menu_style(ui);
        let r = cascade(ui, label, |ui, _| f(ui));
        menu_hint(ui, &r, label);
        if r.clicked() {
            ui.close_menu();
            true
        } else {
            false
        }
    }
    fn menu_hint(ui: &Ui, r: &Response, label: &str) {
        let hint = shortcut(label);
        if hint.is_empty() {
            return;
        }
        ui.painter().text(
            r.rect.right_center() - vec2(32., 0.),
            Align2::RIGHT_CENTER,
            hint,
            FontId::proportional(14.),
            if ui.visuals().override_text_color == Some(Color32::WHITE) {
                rgb(0xdce3ef)
            } else {
                ui.visuals().weak_text_color()
            },
        );
    }

    // Self-contained help is available offline even when only nova.exe is installed.
    fn readme(ui: &mut Ui, c: Ink) {
        ui.label(RichText::new(concat!("Nova   /   ", env!("CARGO_PKG_VERSION"))).color(c.muted));
        scrolling(ui,"readme").max_height((ui.ctx().screen_rect().height()-235.).clamp(230.,580.)).show(ui,|ui|{
            ui.spacing_mut().item_spacing.y=6.;
            for (section,keys) in [
                ("Navigation",&[
                    ("Arrows","Move between files. In Tree, Right expands and Left collapses."),
                    ("Tab / Shift+Tab","Cycle forward or backward through entries."),
                    ("Home / End","Select the first or last entry."),
                    ("Page Up / Page Down","Move by one visible page."),
                    ("Enter","Open the focused item."),
                    ("Ctrl+Enter / Middle click","Open a folder in another window."),
                    ("Backspace / Shift+Backspace","Go back or forward through folder history."),
                    ("Alt+Left / Alt+Right","Go back or forward."),
                    ("Alt+Up","Go to the parent folder."),
                    ("Ctrl+N","Open a new window."),
                    ("Ctrl+L / Ctrl+F","Edit the path or focus Search."),
                    ("F5","Refresh this folder. Restart in the menu relaunches Nova."),
                    ("Ctrl+Wheel","Zoom the current view."),
                    ("Esc","Clear selection, leave path editing or dismiss a dialog."),
                ][..]),
                ("Files and selection",&[
                    ("Ctrl+A","Select all entries."),("Shift+Arrow / Shift+Click","Extend a selection."),
                    ("Ctrl+Arrow","Move focus without changing selection."),
                    ("Ctrl+Space / Ctrl+Click","Toggle one entry."),
                    ("Ctrl+C / Ctrl+X / Ctrl+V","Copy, cut or paste."),
                    ("Ctrl+Shift+N","Create a folder."),("F2","Rename the selected item."),
                    ("Alt+Enter","Show properties."),("Ctrl+Z / Ctrl+Y","Undo or redo a move or rename."),
                    ("Delete","Move to Trash. Inside Trash, confirm permanent removal."),
                    ("Shift+Delete","Ask before permanently deleting selected items."),
                    ("F1","Open this Readme."),
                ][..]),
            ]{
                ui.add_space(8.);
                ui.label(RichText::new(section).color(c.accent).strong());
                Grid::new(section).num_columns(2).min_col_width(170.).max_col_width(310.).spacing(vec2(14.,9.)).show(ui,|ui|{
                    for &(key,description) in keys{
                        ui.label(RichText::new(key).strong());ui.label(description);ui.end_row();
                    }
                });
            }
            for (topic,detail) in [
                #[cfg(windows)]
                ("Connected devices",r"Use + beside Connected devices to open a folder another computer or a network drive already shares with you. Enter its Windows path, for example \\OfficePC\Shared, then choose Connect. Nova opens it and pins it to Quick access. Copy and paste files there to transfer them if you have write access. To remove the shortcut, right-click it and choose Unpin. If the path fails, check that it opens in Windows File Explorer first. Nova does not scan Wi-Fi, pair phones or grant access."),
                ("Downloads","Use + Download for a direct HTTP or HTTPS link. Leave File name blank to use the name from the link, or include the extension when naming it yourself. Destination path is the folder. Click Download to queue it directly. Existing names get a numbered copy. Cancel leaves the queue untouched."),
                ("From a browser","Install the optional Nova browser connector to send links from Chrome, Edge or Firefox. Right-click a link and choose Download with Nova. Automatic handling is optional. Sign-in cookies stay in the browser."),
                ("Processes","Click the bottom bar to view jobs and history. Drag waiting jobs to reorder them. Right-click a job for details, cancellation or retry. All Nova windows share the queue."),
                ("Search","Current-folder results appear first, followed by indexed drives. Try images, videos or <1gb. Add , here to search only this folder (e.g. images, here). Nova checks local drives in the background. Searching a title also finds EXEs inside matching installation folders. Rebuild the index in Settings for an immediate rescan."),
                #[cfg(target_os="linux")]
("Linux desktop","Install Nova with install.sh to enable default folder handling. Use Zenity or KDialog for Save As. Use Drives + to mount a partition. Right-click a mounted drive to unmount, eject or open the system format dialog. Connect to server accepts sftp:// and smb:// locations or a mounted folder. Set TERMINAL to your preferred terminal executable."),
#[cfg(windows)]
("Eject a drive","Right-click an external drive and choose Eject. Wait for confirmation before disconnecting it."),
#[cfg(windows)]
("Formatting a drive","On Windows, right-click a local drive under Drives and choose Format. Confirm the drive, then type its letter with the colon. Check the target in Windows before you choose Start. Formatting erases its contents."),
                #[cfg(windows)]
("Default file browser","On Windows, keep nova.exe in a permanent location. Enable Use Nova as default file browser in Settings to open ordinary folders in Nova. Uncheck it and save before moving the app. System locations and file pickers stay with Windows."),
                ("Creating and checking files","Right-click an item and choose New to create a folder or text document in the current folder. More → Check for duplicates scans the selection, or the current folder when opened on empty space. View the report in Processes."),
                ("File actions","Click an action for the default, or hover to see more choices. Drag onto a folder or breadcrumb to move. Pause on a folder to see subfolders. Keep hovering to go deeper, or hover the back arrow to return. Hold Ctrl to copy. Extract moves the ZIP inside the new folder after success."),
                #[cfg(windows)]
                ("Share by email","Select one or more items and choose Share… to open a desktop mail draft. Folders are attached as temporary ZIPs, including hidden contents. Review the attachments before sending. Requires Simple MAPI."),
                ("Zoom","Hold Ctrl and scroll over files. Grid and List/Tree remember separate sizes. Change the current size in Settings."),
                ("Sorting","Type with the down arrow puts folders first. Click the arrow beside Sort by to reverse direction. List and Tree sort from column headers. Folder sizes are calculated in the background."),
            ]{
                ui.add_space(9.);ui.label(RichText::new(topic).color(c.accent).strong());ui.label(detail);
            }
        });
    }
    fn folder_list() -> Vec<(&'static str, PathBuf)> {
        let mut v = vec![("Home", home())];
        for (name, path) in [
            ("Desktop", dirs::desktop_dir()),
            ("Documents", dirs::document_dir()),
            ("Downloads", dirs::download_dir()),
            ("Photos", dirs::picture_dir()),
            ("Music", dirs::audio_dir()),
            ("Videos", dirs::video_dir()),
            (
                "Applications",
                if cfg!(windows) {
                    std::env::var_os("ProgramFiles").map(PathBuf::from)
                } else {
                    Some("/usr/share/applications".into())
                },
            ),
        ] {
            v.push((
                name,
                path.unwrap_or_else(|| {
                    home().join(if name == "Photos" { "Pictures" } else { name })
                }),
            ))
        }
        v
    }
    pub(super) fn breadcrumb(ui: &mut Ui, path: &Path, c: Ink) -> Response {
        let text =
            ui.painter()
                .layout_no_wrap(title(path), TextStyle::Button.resolve(ui.style()), c.text);
        let (r, b) = ui.allocate_exact_size(vec2(text.size().x + 14., 28.), Sense::click());
        b.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), title(path)));
        let hot = b.hovered() || b.has_focus() || b.dnd_hover_payload::<Vec<PathBuf>>().is_some();
        if hot || b.is_pointer_button_down_on() {
            let fill = if b.is_pointer_button_down_on() {
                c.sel.lerp_to_gamma(c.accent, 0.24)
            } else {
                c.sel
            };
            ui.painter().rect_filled(r, 7, fill);
        }
        ui.painter()
            .galley(r.center() - text.size() * 0.5, text, c.text);
        b.on_hover_cursor(CursorIcon::PointingHand)
    }
    // A fixed field slot keeps both the text and hit targets on the toolbar axis.
    fn toolbar_field(ui: &mut Ui, width: f32, c: Ink, body: impl FnOnce(&mut Ui)) {
        let (rect, _) = ui.allocate_exact_size(vec2(width, ACTION_SIZE.y), Sense::hover());
        ui.painter().rect_filled(rect, 20, c.paper);
        let inner = rect.shrink2(vec2(12., 0.));
        let mut field = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
        );
        field.set_clip_rect(inner.intersect(ui.clip_rect()));
        body(&mut field);
    }
    fn toolbar_edit(value: &mut String, width: f32) -> TextEdit<'_> {
        TextEdit::singleline(value)
            .frame(false)
            .margin(Margin::ZERO)
            .font(TextStyle::Button)
            .desired_width(width)
            .min_size(vec2(width, ACTION_SIZE.y))
            .vertical_align(Align::Center)
    }
    // The list header and the virtualized rows share one usable width and column boundaries.
    const LIST_GUTTER: f32 = 10.;
    const CELL_INSET: f32 = 2.;
    const COLUMNS: [f32; 5] = [0., 0.45, 0.605, 0.755, 1.];
    fn column_bounds(r: Rect, i: usize) -> Rect {
        Rect::from_min_max(
            pos2(r.left() + r.width() * COLUMNS[i], r.top()),
            pos2(r.left() + r.width() * COLUMNS[i + 1] - 8., r.bottom()),
        )
    }
    // ── Application chrome, breadcrumb editor and sidebar ──────────────────────
    impl Browser {
        fn header(&mut self, ctx: &Context, s: &mut Shared, c: Ink) {
            TopBottomPanel::top("top").exact_height(BAR_HEIGHT).frame(Frame::new().fill(c.side).inner_margin(12)).show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                ui.set_height(40.);
                let m = menu::menu_custom_button(ui, Button::new("").min_size(Vec2::splat(36.)).frame(false), |ui| {
                    menu_style(ui);
                    // Paint behind the entire popup, including its margin, without a shadow.
                    let bg=ui.painter().add(Shape::Noop);
                    let light=s.prefs.theme!=5;
                    if light {
                        let v=ui.visuals_mut();
                        v.override_text_color=Some(Color32::WHITE);
                        for w in [&mut v.widgets.hovered,&mut v.widgets.active,&mut v.widgets.open]{
                            w.weak_bg_fill=Color32::from_white_alpha(40);
                            w.bg_fill=w.weak_bg_fill;
                        }
                    }
                    if choice(ui, "New window") {
                        s.windows.push(self.dir.clone())
                    }
                    if choice(ui, "Restart") {
                        if s.queue.jobs.is_empty() && s.queue.picker.is_none() && s.mail.is_none() {
                            s.restart = true
                        } else {
                            self.info("Finish or cancel current processes before restarting Nova.")
                        }
                    }
                    if choice(ui, "Settings") {
                        self.settings_status.clear();self.confirm_cache=false;
                        self.portable_requested=PORTABLE.get().is_some();
                        self.draft = s.prefs.clone();
                        #[cfg(any(windows,target_os="linux"))]
                        { self.folder_default=folder_handler::enabled().ok().map(|v|(v,v)); }
                        self.dialog = Some(Dialog::Settings)
                    }
                    if choice(ui,"Readme"){self.dialog=Some(Dialog::Readme)}
                    if light {ui.painter().set(bg,Shape::rect_filled(ui.min_rect().expand(5.),0,c.bar));}
                })
                .response;
                icon(ui.painter(), m.rect.center(), 0, c.text);
                if tool(ui, 1, "Back", false, self.pos > 0, c).clicked() {
                    self.step(-1, s)
                }
                if tool(ui, 2, "Forward", false, self.pos + 1 < self.history.len(), c).clicked() {
                    self.step(1, s)
                }
                if tool(ui, 3, "Parent folder", false, self.trash || self.dir.parent().is_some(), c).clicked() {
                    self.up(s)
                }
                ui.spacing_mut().item_spacing.x=8.;
                let space=ui.available_width()-ACTION_SIZE.x-2.*ui.spacing().item_spacing.x;
                let w=(space*0.5).floor();
                toolbar_field(ui,w,c,|ui| {
                    if self.trash {
                        ui.label("Trash");
                        return;
                    }
                    if self.edit {
                        let a=ui.add(toolbar_edit(&mut self.address,ui.available_width()));
                        if self.focus {
                            a.request_focus();
                            self.focus = false
                        }
                        if a.lost_focus() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            self.edit = false;
                            if ui.input(|i| i.key_pressed(Key::Enter)) {
                                let path = self.dir.join(self.address.trim());
                                self.visit(path, s)
                            }
                        }
                    } else {
                        let crumbs = self.dir.ancestors().map(Path::to_owned).collect::<Vec<_>>();
                        let mut go = None;
                        let edit = ui.interact(ui.max_rect(), ui.id().with("path_edit"), Sense::click());
                        let rail=ui.max_rect();
                        // Route ordinary wheel ticks to this horizontal strip only.
                        ui.style_mut().always_scroll_the_only_direction=true;
                        let crumbs_scroll=ScrollArea::horizontal()
                            .id_salt(("crumbs",&self.dir))
                            .scroll_bar_visibility(scroll_area::ScrollBarVisibility::AlwaysHidden)
                            .stick_to_right(true)
                            .max_width(ui.available_width())
                            .max_height(ACTION_SIZE.y)
                            .show(ui, |ui| {
                                ui.set_height(ACTION_SIZE.y);
                                ui.horizontal_centered(|ui| {
                                    ui.spacing_mut().item_spacing.x = 1.;
                                    for (i, p) in crumbs.iter().rev().enumerate() {
                                        if i > 0 {
                                            ui.colored_label(c.muted, "›");
                                        }
                                        let b = breadcrumb(ui,p,c);
                                        if b.clicked() {
                                            if p == &self.dir {
                                                self.edit_path()
                                            } else {
                                                go = Some(p.clone())
                                            }
                                        }
                                        if b.middle_clicked() {
                                            s.windows.push(p.clone())
                                        }
                                        if let Some(src) = b.dnd_release_payload::<Vec<PathBuf>>() {
                                            self.drop_files(s, (*src).clone(), p.clone(), !ui.input(|i| i.modifiers.ctrl));
                                        }
                                    }
                                });
                            });
                        // Soften only clipped ends. Keep the full breadcrumb hit areas.
                        let overflow=crumbs_scroll.content_size.x-rail.width();
                        for (distance,edge,sign) in [(crumbs_scroll.state.offset.x,rail.left(),1.),(overflow-crumbs_scroll.state.offset.x,rail.right(),-1.)] {
                            if distance>0.5 {
                                let mut fade=epaint::Mesh::default();
                                for (x,fill) in [(edge,c.paper),(edge+sign*16.,Color32::TRANSPARENT)]{
                                    fade.colored_vertex(pos2(x,rail.top()),fill);
                                    fade.colored_vertex(pos2(x,rail.bottom()),fill);
                                }
                                fade.add_triangle(0,1,2);
                                fade.add_triangle(2,1,3);
                                ui.painter().add(fade);
                            }
                        }
                        if let Some(p) = go {
                            self.visit(p, s)
                        } else if edit.clicked() {
                            self.edit_path()
                        }
                    }
                });

                toolbar_field(ui,space-w,c,|ui| {
                    let id = ui.make_persistent_id("query");
                    let hint = if ui.memory(|m| m.has_focus(id)) { "" } else { "Search" };
                    let a = ui.add_enabled(
                        !self.trash,
                        toolbar_edit(&mut self.query,ui.available_width()).id(id).hint_text(hint),
                    );
                    if std::mem::take(&mut self.focus_query){a.request_focus();}
                    if a.changed() {
                        self.manual_search_sort=false;
                        self.stop.store(true,Relaxed);
                        self.searching=false;
                        self.pending = Some(Instant::now());
                        self.clear_selection();
                        self.reset_scroll = true;
                    }
                    if a.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                        self.query.clear();
                        self.refresh(s)
                    }
                });
                if pill(ui, "+ Download", c).clicked() {
                    self.ask(Dialog::Download, vec![]);

                }
            });
        });
        }
        fn edit_path(&mut self) {
            self.address = self.dir.display().to_string();
            self.edit = true;
            self.focus = true
        }
        fn sidebar(&mut self, ctx: &Context, s: &mut Shared, c: Ink) {
            SidePanel::left("folders")
                .default_width(232.)
                .width_range(158.0..=460.)
                .show_separator_line(false)
                .frame(
                    Frame::new()
                        .fill(c.side)
                        .inner_margin(Margin::symmetric(10, 4)),
                )
                .show(ctx, |ui| {
                    scrolling(ui, "sidebar")
                        .scroll_bar_rect(scroll_track(ui))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 2.;
                            for (heading, links) in [
                                (
                                    "Folders",
                                    folder_list()
                                        .into_iter()
                                        .map(|(n, p)| (n.to_string(), p))
                                        .collect::<Vec<_>>(),
                                ),
                                ("Drives", s.drives.clone()),
                                (
                                    "Quick access",
                                    s.prefs.pins.iter().map(|p| (title(p), p.clone())).collect(),
                                ),
                                ("Connected devices", vec![]),
                            ] {
                                if heading == "Quick access" && links.is_empty() {
                                    continue;
                                }
                                ui.add_space(if heading == "Folders" { 3. } else { 10. });
                                ui.allocate_ui_with_layout(
                                    vec2(ui.available_width(), 32.),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.add_space(10.);
                                        let has_add =
                                            matches!(heading, "Drives" | "Connected devices");
                                        let width =
                                            ui.available_width() - if has_add { 36. } else { 0. };
                                        ui.allocate_ui_with_layout(
                                            vec2(width, 32.),
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.add(
                                                    Label::new(section_heading(
                                                        ui, heading, 15., c.text,
                                                    ))
                                                    .truncate(),
                                                );
                                            },
                                        );
                                        if has_add {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    let (r, b) = ui.allocate_exact_size(
                                                        Vec2::splat(28.),
                                                        Sense::click(),
                                                    );
                                                    if b.hovered() {
                                                        ui.painter().rect_filled(r, 7, c.sel);
                                                    }
                                                    let at = r.center();
                                                    for v in [vec2(5., 0.), vec2(0., 5.)] {
                                                        ui.painter().line_segment(
                                                            [at - v, at + v],
                                                            Stroke::new(1.6_f32, c.text),
                                                        );
                                                    }
                                                    if b.on_hover_text(if heading == "Drives" {
                                                        if cfg!(target_os = "linux") {
                                                            "Mount drive"
                                                        } else {
                                                            "Map network drive"
                                                        }
                                                    } else {
                                                        "Connect to server"
                                                    })
                                                    .clicked()
                                                    {
                                                        #[cfg(target_os = "linux")]
                                                        if heading == "Drives" {
                                                            self.ask(
                                                                Dialog::Mount(
                                                                    available_partitions(),
                                                                ),
                                                                vec![],
                                                            );
                                                        } else {
                                                            self.ask(Dialog::Server, vec![])
                                                        }
                                                        #[cfg(not(target_os = "linux"))]
                                                        if heading == "Drives" && cfg!(windows) {
                                                            if let Err(e) = command("rundll32.exe")
                                                    .arg("shell32.dll,SHHelpShortcuts_RunDLL")
                                                    .arg("Connect")
                                                    .spawn()
                                                {
                                                    self.info(e)
                                                }
                                                        } else {
                                                            self.ask(Dialog::Server, vec![])
                                                        }
                                                    }
                                                },
                                            );
                                        }
                                    },
                                );
                                ui.add_space(3.);
                                for (label, p) in links {
                                    let active = !self.trash && p == self.dir;
                                    let (rect, b) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), 34.),
                                        Sense::click(),
                                    );
                                    if active || b.hovered() {
                                        ui.painter().rect_filled(rect, 8, c.sel);
                                    }
                                    text(
                                        ui.painter(),
                                        rect.shrink2(vec2(10., 0.)),
                                        &label,
                                        if heading == "Drives" { 13. } else { 15. },
                                        if active { c.accent } else { c.text },
                                        false,
                                    );
                                    if b.clicked() {
                                        self.open(p.clone(), s)
                                    }
                                    if b.middle_clicked() {
                                        s.windows.push(p.clone())
                                    }
                                    if let Some(paths) = b.dnd_release_payload::<Vec<PathBuf>>() {
                                        self.drop_files(
                                            s,
                                            (*paths).clone(),
                                            p.clone(),
                                            !ui.input(|i| i.modifiers.ctrl),
                                        )
                                    }
                                    b.clone()
                                        .on_hover_text(format!("{}\n{}", label, p.display()));
                                    b.context_menu(|ui| {
                                        if split(ui, "Open", |ui| {
                                            if choice(ui, "Open in new window") {
                                                s.windows.push(p.clone())
                                            }
                                        }) {
                                            self.visit(p.clone(), s)
                                        }
                                        if choice(ui, "Open terminal here") {
                                            if let Err(e) = terminal(&p) {
                                                self.info(e)
                                            }
                                        }
                                        #[cfg(any(windows, target_os = "linux"))]
                                        if heading == "Drives" && choice(ui, "Format…") {
                                            match volume::Target::inspect(&p, &label) {
                                                Ok(target) => {
                                                    self.ask(Dialog::Format(target, false), vec![])
                                                }
                                                Err(e) => self.info(e),
                                            }
                                        }
                                        if heading == "Drives"
                                            && (p.parent().is_some() || cfg!(windows))
                                        {
                                            #[cfg(windows)]
                                            if choice(ui, "Eject") {
                                                let path = p.clone();
                                                if let Err(e) =
                                                    s.device_task(move || eject_windows(path))
                                                {
                                                    self.info(e)
                                                }
                                            }
                                            #[cfg(target_os = "linux")]
                                            for (action, eject) in
                                                [("Unmount", false), ("Eject", true)]
                                            {
                                                if choice(ui, action) {
                                                    let path = p.clone();
                                                    let title = label.clone();
                                                    if let Err(e) = s.device_task(move || {
                                                        volume::Target::inspect(&path, &title)?
                                                            .release(eject)
                                                    }) {
                                                        self.info(e)
                                                    }
                                                }
                                            }
                                        }
                                        if heading == "Quick access" && choice(ui, "Unpin") {
                                            s.prefs.pins.retain(|q| q != &p);
                                            s.save()
                                        }
                                        if choice(ui, "Properties") {
                                            self.ask(Dialog::Properties, vec![p.clone()])
                                        }
                                    });
                                }
                                if heading == "Folders" {
                                    let (rect, b) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), 34.),
                                        Sense::click(),
                                    );
                                    if self.trash || b.hovered() {
                                        ui.painter().rect_filled(rect, 8, c.sel);
                                    }
                                    text(
                                        ui.painter(),
                                        rect.shrink2(vec2(10., 0.)),
                                        "Trash",
                                        15.,
                                        if self.trash { c.accent } else { c.text },
                                        false,
                                    );
                                    if b.clicked() {
                                        self.go(Place::Trash, s, true)
                                    }
                                }
                            }
                            ui.add_space(SCROLL_CLEARANCE);
                        });
                });
        }
        fn columns(&mut self, ui: &mut Ui, s: &mut Shared, c: Ink) {
            let total_width = ui.available_width() - LIST_GUTTER;
            // Register behind the controls, then merge their responses so primary
            // clicks still sort and secondary clicks anywhere use the folder menu.
            let bounds =
                Rect::from_min_size(ui.next_widget_position(), vec2(ui.available_width(), 32.));
            let mut row_menu = ui.interact(bounds, ui.id().with("sort-row-menu"), Sense::click());
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = 32.;
                ui.add_space(4.);
                for (i, label) in ["Grid", "List", "Tree"].iter().enumerate() {
                    let view = tool(ui, i + 4, label, s.prefs.view == i, true, c);
                    row_menu |= view.clone();
                    if view.clicked() {
                        s.prefs.view = i;
                        self.reset_scroll = true;
                        self.rebuild(s);
                        s.save()
                    }
                }
                if s.prefs.view == 0 {
                    ui.add_space(6.);
                    ui.colored_label(c.muted, "Sort by");
                    let sort_box = ComboBox::from_id_salt("sort")
                        .selected_text(SORT[s.prefs.sort])
                        .width(152.)
                        .icon(move |ui, r, _, _, _| icon(ui.painter(), r.center(), 8, c.text))
                        .show_ui(ui, |ui| {
                            menu_style(ui);
                            for (i, label) in SORT.iter().enumerate() {
                                if ui.selectable_label(i == s.prefs.sort, *label).clicked()
                                    && i != s.prefs.sort
                                {
                                    self.sort(i, s)
                                }
                            }
                        });
                    let dropdown = sort_box.response.rect;
                    row_menu |= sort_box.response;
                    let (slot, button) =
                        ui.allocate_exact_size(Vec2::splat(dropdown.height()), Sense::click());
                    let rect = Rect::from_center_size(
                        pos2(slot.center().x, dropdown.center().y),
                        slot.size(),
                    );
                    ui.painter().rect_filled(
                        rect,
                        8,
                        if button.hovered() { c.sel } else { c.side },
                    );
                    direction(ui.painter(), rect.center(), &s.prefs, c.accent);
                    row_menu |= button.clone();
                    if button
                        .on_hover_text(if s.prefs.desc {
                            "Sort ascending"
                        } else {
                            "Sort descending"
                        })
                        .clicked()
                    {
                        self.sort(s.prefs.sort, s)
                    }
                } else {
                    let row = Rect::from_min_size(ui.max_rect().min, vec2(total_width, 32.))
                        .shrink2(vec2(CELL_INSET, 0.));
                    for (column, i) in [1, 2, 3, 0].into_iter().enumerate() {
                        let mut r = column_bounds(row, column);
                        if column == 0 {
                            r.min.x = ui.next_widget_position().x + 4.;
                        }
                        let b = ui.interact(r, ui.id().with(("column", i)), Sense::click());
                        row_menu |= b.clone();
                        let active = i == s.prefs.sort;
                        let len = ui
                            .painter()
                            .layout_no_wrap(SORT[i].to_string(), FontId::proportional(14.), c.text)
                            .size()
                            .x;
                        let mut label = r;
                        label.max.x =
                            (r.left() + len).min(r.right() - if active { 21. } else { 0. });
                        if active || b.hovered() {
                            let bubble = Rect::from_min_max(
                                pos2(r.left() - 7., r.top()),
                                pos2(
                                    (label.right() + if active { 23. } else { 7. })
                                        .min(r.right() + 3.),
                                    r.bottom(),
                                ),
                            );
                            ui.painter().rect_filled(
                                bubble,
                                8,
                                if active { c.sel } else { c.side },
                            );
                        }
                        if active {
                            direction(
                                ui.painter(),
                                pos2(label.right() + 12., r.center().y),
                                &s.prefs,
                                c.accent,
                            );
                        }
                        label.max.x += 1.;
                        text(
                            ui.painter(),
                            label,
                            SORT[i],
                            14.,
                            if active { c.accent } else { c.muted },
                            false,
                        );
                        if b.clicked() {
                            self.sort(i, s)
                        }
                    }
                }
            });
            if row_menu.secondary_clicked() {
                self.clear_selection();
            }
            row_menu.context_menu(|ui| self.context(ui, s, true));
        }
    }

    // Only render an overlay while carrying files. Releasing on a highlighted row
    // always targets that row, including before the hover timer has expired.
    impl DropPreview {
        fn route(
            &mut self,
            ctx: &Context,
            area: Rect,
            base: Option<PathBuf>,
            pos: Pos2,
            hidden_files: bool,
            c: Ink,
        ) -> Option<PathBuf> {
            let now = ctx.input(|i| i.time);
            let mut target = base;
            let mut next = target.clone();
            let mut inside = false;
            if let Some(pane) = self.pane.as_mut() {
                if pane.folders.is_none() && pane.error.is_none() {
                    match pane.read.try_recv() {
                        Ok(Ok(list)) => pane.folders = Some(list),
                        Ok(Err(e)) => pane.error = Some(e.to_string()),
                        Err(mpsc::TryRecvError::Disconnected) => {
                            pane.error = Some("Folder unavailable".into())
                        }
                        Err(_) => ctx.request_repaint_after(Duration::from_millis(30)),
                    }
                }
                // Fit short lists to their contents, keeping the pointer within reach
                // when entering a child near the bottom of the window.
                if let Some(anchor) = pane.lock {
                    let n = pane.folders.as_deref().map_or(1, |v| v.len().clamp(1, 8));
                    let h = (52. + n as f32 * 32.).min(area.height());
                    let top = pane
                        .rect
                        .top()
                        .max(anchor.y + 16. - h)
                        .clamp(area.top(), (area.bottom() - h).max(area.top()));
                    pane.rect.min.y = top;
                    pane.rect.max.y = top + h;
                    if pos.distance(anchor) >= 6.
                        && (pane.folders.is_some() || pane.error.is_some())
                    {
                        pane.lock = None;
                    }
                }
                let r = pane.rect;
                inside = r.contains(pos);
                if inside {
                    target = Some(pane.dir.clone());
                    next = None;
                    pane.entered = true;
                }
                let p = ctx.layer_painter(LayerId::new(Order::Foreground, Id::new("drop-preview")));
                p.rect(
                    r,
                    12,
                    c.paper,
                    Stroke::new(1.5_f32, c.accent),
                    StrokeKind::Inside,
                );
                let head = Rect::from_min_size(r.min + vec2(8., 6.), vec2(r.width() - 16., 34.));
                let nested = pane.dir != pane.root;
                let mut caption = head.shrink2(vec2(6., 0.));
                if nested {
                    let back = Rect::from_min_size(head.min, Vec2::splat(32.));
                    if back.contains(pos) && pane.lock.is_none() {
                        p.rect_filled(back, 8, c.sel);
                        next = pane.dir.parent().map(Path::to_owned);
                        target = next.clone();
                    }
                    icon(&p, back.center(), 1, c.accent);
                    caption.min.x += 36.;
                }
                text(
                    &p,
                    caption,
                    &format!("Drop in  {}", title(&pane.dir)),
                    15.,
                    c.accent,
                    false,
                );
                let folders = pane.folders.as_deref().unwrap_or_default();
                let count = ((r.height() - 52.) / 32.) as usize;
                let max = folders.len().saturating_sub(count);
                if inside {
                    let wheel = ctx.input_mut(|i| {
                        i.smooth_scroll_delta.y = 0.;
                        i.raw_scroll_delta.y
                    });
                    if wheel.abs() > 0.5 {
                        pane.offset = if wheel > 0. {
                            pane.offset.saturating_sub(1)
                        } else {
                            (pane.offset + 1).min(max)
                        };
                        self.waiting = None;
                    }
                }
                let body = Rect::from_min_max(r.min + vec2(8., 44.), r.max - vec2(8., 8.));
                if folders.is_empty() {
                    let msg = pane.error.as_deref().unwrap_or("No subfolders");
                    text(
                        &p,
                        body,
                        if pane.error.is_none() && pane.folders.is_none() {
                            "Loading…"
                        } else {
                            msg
                        },
                        14.,
                        c.muted,
                        true,
                    );
                }
                for (index, path) in folders.iter().skip(pane.offset).take(count).enumerate() {
                    let row = Rect::from_min_size(
                        body.min + vec2(0., index as f32 * 32.),
                        vec2(body.width(), 32.),
                    );
                    let hot = row.contains(pos) && pane.lock.is_none();
                    if hot {
                        p.rect_filled(row, 7, c.sel);
                        target = Some(path.clone());
                        next = target.clone();
                    }
                    let at = row.left_center() + vec2(14., 0.);
                    p.rect_filled(
                        Rect::from_center_size(at - vec2(4., 6.), vec2(8., 4.)),
                        1,
                        c.folder,
                    );
                    p.rect_filled(Rect::from_center_size(at, vec2(17., 12.)), 2, c.folder);
                    text(
                        &p,
                        row.shrink2(vec2(30., 0.)),
                        &title(path),
                        14.,
                        if hot { c.accent } else { c.text },
                        false,
                    );
                    icon(&p, row.right_center() - vec2(13., 0.), 7, c.muted);
                }
                if max > 0 {
                    let h = (body.height() * count as f32 / folders.len() as f32).max(14.);
                    let y = body.top() + (body.height() - h) * pane.offset as f32 / max as f32;
                    p.rect_filled(
                        Rect::from_min_size(pos2(r.right() - 6., y), vec2(3., h)),
                        2,
                        c.muted,
                    );
                }
                // A freshly opened level must not keep descending under a stationary mouse.
                if pane.lock.is_some() {
                    next = None;
                    if inside {
                        target = Some(pane.dir.clone())
                    }
                }
                if !inside && (pane.entered || r.distance_to_pos(pos) > 30.) {
                    self.pane = None;
                }
            }
            if let Some(path) = next {
                if self.waiting.as_ref().is_none_or(|(p, _)| *p != path) {
                    self.waiting = Some((path.clone(), now));
                }
                let remaining = 0.48 - (now - self.waiting.as_ref().unwrap().1);
                if remaining > 0. {
                    ctx.request_repaint_after(Duration::from_secs_f64(remaining));
                } else {
                    let (root, rect) = if let Some(pane) = self.pane.as_ref().filter(|_| inside) {
                        (pane.root.clone(), pane.rect)
                    } else {
                        let w = (area.width() * 0.48).min(312.);
                        let h = area.height().min(84.);
                        let x = if area.right() - pos.x >= w + 6. {
                            pos.x + 6.
                        } else {
                            pos.x - w - 6.
                        };
                        (
                            path.clone(),
                            Rect::from_min_size(
                                pos2(
                                    x.clamp(area.left(), (area.right() - w).max(area.left())),
                                    (pos.y - 60.)
                                        .clamp(area.top(), (area.bottom() - h).max(area.top())),
                                ),
                                vec2(w, h),
                            ),
                        )
                    };
                    self.pane = Some(PreviewPane::load(root, path, rect, pos, hidden_files));
                    self.waiting = None;
                    ctx.request_repaint();
                }
            } else {
                self.waiting = None;
            }
            target
        }
    }

    // ── Virtualized browser. Only visible entries allocate widgets or textures. ──
    impl Browser {
        fn files(&mut self, ctx: &Context, s: &mut Shared, c: Ink) {
            CentralPanel::default()
                .frame(Frame::new().fill(c.paper).inner_margin(Margin {
                    left: 10,
                    right: 1,
                    top: 7,
                    bottom: 0,
                }))
                .show(ctx, |ui| {
                    self.columns(ui, s, c);
                    if self.searching {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Searching…");
                        });
                    }
                    let area = ui.available_rect_before_wrap();
                    let mut drop_area = area;
                    drop_area.max.y = strip_rect(ctx).top() - 4.;
                    let internal = DragAndDrop::payload::<Vec<PathBuf>>(ctx);
                    let external = ctx.input(|i| {
                        !i.raw.hovered_files.is_empty() || !i.raw.dropped_files.is_empty()
                    });
                    let carrying = (internal.is_some() || external)
                        && !self.trash
                        && !self.processes
                        && self.dialog.is_none();
                    let pointer = ctx
                        .pointer_interact_pos()
                        .or_else(|| ctx.pointer_hover_pos());
                    let drop_pos = if carrying {
                        let pos = pointer.or(self.preview.last);
                        self.preview.last = pos;
                        pos.filter(|p| drop_area.contains(*p))
                    } else {
                        None
                    };
                    if drop_pos.is_none()
                        && (self.preview.last.is_some() || self.preview.pane.is_some())
                    {
                        self.preview = DropPreview::default();
                    }
                    let over_preview = drop_pos.is_some_and(|pos| {
                        self.preview
                            .pane
                            .as_ref()
                            .is_some_and(|v| v.rect.contains(pos))
                    });
                    let mut candidate = None;
                    let bg = ui.interact(area, ui.id().with("background"), Sense::click_and_drag());
                    let grid = s.prefs.view == 0;
                    let tree = s.prefs.view == 2 && self.query.is_empty() && !self.trash;
                    let zoom = if !carrying
                        && self.dialog.is_none()
                        && !self.processes
                        && ui.rect_contains_pointer(area)
                    {
                        ctx.input_mut(|i| {
                            if i.modifiers.ctrl && i.raw_scroll_delta.y != 0. {
                                i.smooth_scroll_delta = Vec2::ZERO;
                                i.raw_scroll_delta.y.signum() * 5.
                            } else {
                                0.
                            }
                        })
                    } else {
                        0.
                    };
                    let prefs = &mut s.prefs;
                    let old = if grid { prefs.grid } else { prefs.row_zoom };
                    let scale = if grid {
                        prefs.grid = (old + zoom).clamp(60., 180.);
                        prefs.grid
                    } else {
                        prefs.row_zoom = (old + zoom).clamp(80., 150.);
                        prefs.row_zoom
                    } / 100.;
                    let width = area.width() - LIST_GUTTER;
                    let cols = if grid {
                        ((width / (122. * scale)) as usize).max(1)
                    } else {
                        1
                    };
                    let cell = width / cols as f32;
                    let h = if grid {
                        116. * scale + 18.
                    } else {
                        (36. * scale).round()
                    };
                    let total = self.rows.len().div_ceil(cols);
                    self.columns_visible = cols;
                    self.page_items =
                        cols * ((area.height() - SCROLL_CLEARANCE) / h).floor().max(1.) as usize;
                    let mods = ctx.input(|i| i.modifiers);
                    let mut action = None;
                    let mut fold = None;
                    let mut hit = false;
                    if bg.drag_started_by(PointerButton::Primary) {
                        self.drag = ctx.input(|i| i.pointer.press_origin());
                        self.drag_set = if mods.command {
                            self.selected.clone()
                        } else {
                            HashSet::new()
                        }
                    }
                    let marquee = self
                        .drag
                        .zip(ctx.pointer_interact_pos())
                        .map(|(a, b)| Rect::from_two_pos(a, b).intersect(area));
                    if marquee.is_some() {
                        self.cursor = None;
                        self.anchor = None;
                        self.selected = self.drag_set.clone()
                    }
                    let mut scroll = scrolling(ui, "entries")
                        .enable_scrolling(!over_preview)
                        .drag_to_scroll(false)
                        .scroll_bar_rect(scroll_track(ui))
                        .auto_shrink([false, false]);
                    if zoom != 0. && !self.reset_scroll && !grid {
                        let id = ui.make_persistent_id(Id::new("entries"));
                        let offset = scroll_area::State::load(ctx, id).map_or(0., |st| st.offset.y);
                        let y = ctx.pointer_hover_pos().map_or(0., |p| p.y - area.top());
                        scroll = scroll.vertical_scroll_offset(
                            ((offset + y) * h / (36. * old / 100.).round() - y).max(0.),
                        );
                    }
                    if self.reset_scroll {
                        scroll = scroll.vertical_scroll_offset(0.);
                        if !self.rows.is_empty() {
                            self.reset_scroll = false
                        }
                    }
                    // Scroll just enough to keep the keyboard target above Processes.
                    if std::mem::take(&mut self.reveal_cursor) {
                        if let Some(index) = self.cursor_index() {
                            let id = ui.make_persistent_id(Id::new("entries"));
                            let offset = scroll_area::State::load(ctx, id)
                                .map_or(0., |state| state.offset.y);
                            let top = (index / cols) as f32 * h;
                            let bottom = top + h + SCROLL_CLEARANCE;
                            let next = offset.max(bottom - area.height()).min(top);
                            scroll = scroll.vertical_scroll_offset(next);
                        }
                    }
                    ui.spacing_mut().item_spacing.y = 0.;
                    scroll.show_viewport(ui, |ui, visible| {
                        // Virtual rows plus an exact trailing inset, independent of zoom.
                        ui.set_min_height(total as f32 * h + SCROLL_CLEARANCE);
                        let first = ((visible.top() / h).floor() as usize).min(total);
                        let end = ((visible.bottom() / h).ceil() as usize + 1).min(total);
                        ui.add_space(first as f32 * h);
                        ui.skip_ahead_auto_ids(first);
                        for row in first..end {
                            let (line, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
                            for col in 0..cols {
                                let i = row * cols + col;
                                if i >= self.rows.len() {
                                    break;
                                }
                                let e = self.rows[i].clone();
                                let r = Rect::from_min_size(
                                    line.min + vec2(col as f32 * cell, 0.),
                                    vec2(cell, h),
                                )
                                .shrink(CELL_INSET);
                                let b = ui.interact(
                                    r,
                                    ui.id().with(("item", i)),
                                    Sense::click_and_drag(),
                                );
                                if b.hovered() {
                                    hit = true;
                                }
                                if marquee.is_some_and(|a| a.intersects(r)) {
                                    self.selected.insert(e.path.clone());
                                }
                                let selected = self.selected.contains(&e.path);
                                let p = ui.painter();
                                if selected || b.hovered() {
                                    p.rect_filled(r, 7, if selected { c.sel } else { c.side });
                                }
                                if self.cursor.as_ref() == Some(&e.path)
                                    && (!selected || self.selected.len() > 1)
                                {
                                    p.rect_stroke(
                                        r,
                                        7,
                                        Stroke::new(1.4_f32, c.accent),
                                        StrokeKind::Inside,
                                    );
                                }
                                let size = e.size.map(bytes).unwrap_or_else(|| {
                                    if e.dir {
                                        "…".into()
                                    } else {
                                        String::new()
                                    }
                                });
                                let mut guide = None;
                                let icon_rect = if grid {
                                    Rect::from_center_size(
                                        pos2(
                                            r.center().x,
                                            r.top() + (h * 0.33).min((r.height() - 38.) * 0.5),
                                        ),
                                        Vec2::splat((h * 0.5).min(r.height() - 42.)),
                                    )
                                } else {
                                    let x = r.left()
                                        + if tree { e.depth as f32 * 19. + 24. } else { 6. };
                                    if tree {
                                        let mut ancestor = e.path.parent();
                                        for depth in (0..e.depth).rev() {
                                            let gx = r.left() + 12. + depth as f32 * 19.;
                                            let over = ctx.pointer_hover_pos().is_some_and(|pos| {
                                                (pos.x - gx).abs() < 7. && r.contains(pos)
                                            });
                                            p.line_segment(
                                                [pos2(gx, line.top()), pos2(gx, line.bottom())],
                                                Stroke::new(
                                                    if over { 2_f32 } else { 1_f32 },
                                                    if over {
                                                        c.accent
                                                    } else {
                                                        c.muted.gamma_multiply(0.42)
                                                    },
                                                ),
                                            );
                                            if over {
                                                guide = ancestor.map(Path::to_owned);
                                            }
                                            ancestor = ancestor.and_then(Path::parent);
                                        }
                                        if e.dir {
                                            icon(
                                                p,
                                                pos2(x - 12., r.center().y),
                                                if self.expanded.contains(&e.path) {
                                                    8
                                                } else {
                                                    7
                                                },
                                                c.muted,
                                            );
                                            if ctx
                                                .pointer_hover_pos()
                                                .is_some_and(|a| (a.x - x + 12.).abs() < 10.)
                                            {
                                                guide = Some(e.path.clone());
                                            }
                                        }
                                    }
                                    Rect::from_center_size(
                                        pos2(x + 12. * scale, r.center().y),
                                        Vec2::splat(24. * scale),
                                    )
                                };
                                draw_file(p, icon_rect, &e, c, s.thumbs.get(&e, s.prefs.cache));
                                if grid {
                                    let y = (r.top() + h * 0.66).min(r.bottom() - 38.);
                                    text(
                                        p,
                                        Rect::from_min_size(
                                            pos2(r.left() + 3., y),
                                            vec2(r.width() - 6., 20.),
                                        ),
                                        &e.name,
                                        15.,
                                        c.text,
                                        true,
                                    );
                                    text(
                                        p,
                                        Rect::from_min_size(
                                            pos2(r.left(), y + 20.),
                                            vec2(r.width(), 17.),
                                        ),
                                        &size,
                                        12.,
                                        c.muted,
                                        true,
                                    );
                                } else {
                                    let mut name = column_bounds(r, 0);
                                    name.min.x = icon_rect.right() + 8.;
                                    text(p, name, &e.name, 15. * scale, c.text, false);
                                    text(
                                        p,
                                        column_bounds(r, 1),
                                        &size,
                                        14. * scale,
                                        c.muted,
                                        false,
                                    );
                                    text(
                                        p,
                                        column_bounds(r, 2),
                                        &e.kind,
                                        14. * scale,
                                        c.muted,
                                        false,
                                    );
                                    text(
                                        p,
                                        column_bounds(r, 3),
                                        &stamp(e.modified),
                                        14. * scale,
                                        c.muted,
                                        false,
                                    );
                                }
                                if b.clicked() {
                                    if let Some(g) = guide.clone() {
                                        fold = Some(g)
                                    } else {
                                        self.select(i, mods)
                                    }
                                }
                                if b.double_clicked() && guide.is_none() && !self.trash {
                                    if tree && e.dir {
                                        fold = Some(e.path.clone())
                                    } else {
                                        action = Some(e.path.clone())
                                    }
                                }
                                if b.middle_clicked() && e.dir {
                                    s.windows.push(e.path.clone())
                                }
                                if b.secondary_clicked() && !selected {
                                    self.select(i, Modifiers::NONE)
                                }
                                if !self.trash {
                                    if b.drag_started_by(PointerButton::Primary) {
                                        if !selected {
                                            self.select(i, Modifiers::NONE)
                                        }
                                        self.drag_icon = Some((e.clone(), ctx.input(|i| i.time)));
                                        b.dnd_set_drag_payload(self.selected_paths());
                                    }
                                    if e.dir
                                        && !over_preview
                                        && drop_pos.is_some_and(|pos| r.contains(pos))
                                    {
                                        candidate = Some(e.path.clone());
                                        ui.painter().rect_stroke(
                                            r,
                                            7,
                                            Stroke::new(2_f32, c.accent),
                                            StrokeKind::Inside,
                                        );
                                    }
                                }
                                if !carrying {
                                    b.clone().on_hover_ui(|ui| {
                                        if self.trash {
                                            ui.label(&e.name);
                                        } else {
                                            ui.label(e.path.to_string_lossy().as_ref());
                                        }
                                    });
                                }
                                b.context_menu(|ui| self.context(ui, s, false));
                            }
                        }
                    });
                    let to = drop_pos.and_then(|pos| {
                        self.preview
                            .route(ctx, drop_area, candidate, pos, s.prefs.hidden, c)
                    });
                    if carrying {
                        if let Some(paths) = internal {
                            if ctx.input(|i| i.pointer.primary_released()) {
                                if let Some(dir) = to {
                                    DragAndDrop::clear_payload(ctx);
                                    self.drop_files(s, (*paths).clone(), dir, !mods.ctrl);
                                }
                                self.preview = DropPreview::default();
                            }
                        } else if drop_pos.is_some() || pointer.is_none() {
                            // Some OS file drops carry no pointer data at all. Keep
                            // the ordinary folder-copy fallback in that case.
                            let dropped: Vec<_> = ctx.input(|i| {
                                i.raw
                                    .dropped_files
                                    .iter()
                                    .filter_map(|f| f.path.clone())
                                    .collect()
                            });
                            if !dropped.is_empty() {
                                self.drop_files(
                                    s,
                                    dropped,
                                    to.unwrap_or_else(|| self.dir.clone()),
                                    false,
                                );
                                self.preview = DropPreview::default();
                            }
                        }
                    }
                    if let Some(g) = fold {
                        self.toggle(g, s)
                    }
                    if let Some(p) = action {
                        self.open(p, s)
                    }
                    if self.rows.is_empty() && !self.searching {
                        ui.painter().text(
                            area.center(),
                            Align2::CENTER_CENTER,
                            if self.trash {
                                "Trash is empty"
                            } else if self.query.is_empty() {
                                "This folder is empty"
                            } else {
                                if s.catalog.building.load(Relaxed) {
                                    "No matches yet"
                                } else {
                                    "No matches"
                                }
                            },
                            FontId::proportional(16.),
                            c.muted,
                        );
                    }
                    if !hit && bg.clicked() {
                        self.clear_selection()
                    }
                    if !hit && bg.secondary_clicked() {
                        self.clear_selection()
                    }
                    bg.context_menu(|ui| self.context(ui, s, true));
                    if let Some(rect) = marquee {
                        ui.painter().rect(
                            rect,
                            3,
                            c.accent.gamma_multiply(0.16),
                            Stroke::new(1_f32, c.accent),
                            StrokeKind::Inside,
                        );
                    }
                    if !ctx.input(|i| i.pointer.primary_down()) {
                        self.drag = None
                    }
                    ui.allocate_rect(area, Sense::hover());
                });
        }
    }
    impl Browser {
        // ── Context actions, clipboard and keyboard equivalents ──────────────────
        fn new_entries(&mut self, ui: &mut Ui) {
            if choice(ui, "New folder") {
                self.ask(Dialog::Folder, vec![])
            }
            if choice(ui, "New text document") {
                self.ask(Dialog::Text, vec![])
            }
        }
        fn context(&mut self, ui: &mut Ui, s: &mut Shared, blank: bool) {
            menu_style(ui);
            let ps = if blank { vec![] } else { self.selected_paths() };
            if self.trash {
                if !blank && !ps.is_empty() && choice(ui, "Restore") {
                    s.queue.add(
                        Work::Restore(self.bin_items()),
                        self.dir.clone(),
                        format!("{} items", ps.len()),
                    )
                }
                if !blank && !ps.is_empty() && choice(ui, "Delete permanently…") {
                    self.ask(Dialog::Purge, ps.clone())
                }
                if !self.bin.is_empty() && choice(ui, "Empty Trash…") {
                    self.ask(Dialog::Empty, vec![])
                }
                return;
            }
            if blank || ps.is_empty() {
                self.new_entries(ui);
                if s.read_clipboard().is_some() && choice(ui, "Paste") {
                    self.paste(s, self.dir.clone())
                }
                if choice(ui, "Select all") {
                    self.selected = self.rows.iter().map(|e| e.path.clone()).collect()
                }
                if choice(ui, "Open terminal here") {
                    if let Err(e) = terminal(&self.dir) {
                        self.info(e)
                    }
                }
            } else {
                let p = &ps[0];
                let one = ps.len() == 1;
                let dir = p.is_dir();
                if one && dir {
                    if split(ui, "Open", |ui| {
                        if choice(ui, "Open in new window") {
                            s.windows.push(p.clone())
                        }
                    }) {
                        self.open(p.clone(), s)
                    }
                    if choice(ui, "Open terminal here") {
                        if let Err(e) = terminal(p) {
                            self.info(e)
                        }
                    }
                } else if one {
                    if choice(ui, "Open") {
                        self.open(p.clone(), s)
                    }
                    #[cfg(target_os = "linux")]
                    if choice(ui, "Open with…") {
                        if let Err(e) = s.desktop_task("--nova-choose", p.clone()) {
                            self.info(e)
                        }
                    }
                    if cfg!(windows) && choice(ui, "Open with…") {
                        if let Err(e) = command("rundll32.exe")
                            .arg("shell32.dll,OpenAs_RunDLL")
                            .arg(p)
                            .spawn()
                        {
                            self.info(e)
                        }
                    }
                }
                cascade(ui, "New", |ui, _| self.new_entries(ui));
                if !one && choice(ui, "Bulk rename") {
                    self.ask(Dialog::Bulk, ps.clone())
                }
                if one && choice(ui, "Rename") {
                    self.ask(Dialog::Rename, ps.clone())
                }
                if one && !self.query.is_empty() && choice(ui, "Open file location") {
                    self.locate(p, s);
                }
                if choice(ui, "Properties") {
                    self.ask(Dialog::Properties, ps.clone())
                }
                #[cfg(windows)]
                if choice(ui, "Share…") {
                    if s.mail.is_some() {
                        self.info("Finish the open email first.")
                    } else {
                        let items = ps.clone();
                        let (tx, rx) = mpsc::channel();
                        match thread::Builder::new()
                            .name("Nova mail".into())
                            .spawn(move || {
                                let _ = tx.send(compose_email(items));
                            }) {
                            Ok(_) => s.mail = Some(rx),
                            Err(e) => self.info(e),
                        }
                    }
                }
                ui.separator();
                if split(ui, "Copy", |ui| {
                    if choice(ui, "Copy path") {
                        ui.ctx().copy_text(
                            ps.iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        )
                    }
                    if choice(ui, "Copy to…") {
                        self.ask(Dialog::CopyTo, ps.clone())
                    }
                }) {
                    s.clipboard(ps.clone(), false)
                }
                if choice(ui, "Cut") {
                    s.clipboard(ps.clone(), true)
                }
                if s.read_clipboard().is_some()
                    && (if dir {
                        split(ui, "Paste", |ui| {
                            if choice(ui, "Paste into") {
                                self.paste(s, p.clone())
                            }
                        })
                    } else {
                        choice(ui, "Paste")
                    })
                {
                    self.paste(s, self.dir.clone())
                }
                if one {
                    let pinned = s.prefs.pins.contains(p);
                    if choice(
                        ui,
                        if pinned {
                            "Unpin from Quick Access"
                        } else {
                            "Pin to Quick Access"
                        },
                    ) {
                        if pinned {
                            s.prefs.pins.retain(|q| q != p)
                        } else {
                            s.prefs.pins.push(p.clone())
                        }
                        s.save()
                    }
                }
                #[cfg(target_os = "linux")]
                if one && choice(ui, "Create symbolic link") {
                    let dest = unique(&p.with_file_name(format!("{} link", title(p))));
                    match std::os::unix::fs::symlink(p, &dest) {
                        Ok(()) => s.queue.changed("Symbolic link", dest),
                        Err(e) => self.info(e),
                    }
                }
                if cfg!(windows) && one && choice(ui, "Create shortcut") {
                    let dest = unique(&p.with_file_name(format!("{}.lnk", title(p))));
                    let result = command("powershell.exe")
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "$ErrorActionPreference='Stop'; $l=(New-Object -ComObject WScript.Shell).CreateShortcut($env:NOVA_LINK); $l.TargetPath=$env:NOVA_SRC; $l.Save()",
                    ])
                    .env("NOVA_SRC", p)
                    .env("NOVA_LINK", &dest)
                    .status();
                    if result.is_ok_and(|r| r.success()) {
                        s.queue.changed("Shortcut", dest)
                    } else {
                        self.info("Unable to create shortcut")
                    }
                }
                if one
                    && ext(p) == "zip"
                    && split(ui, "Extract", |ui| {
                        if choice(ui, "Extract to…") {
                            self.ask(Dialog::Extract, ps.clone())
                        }
                    })
                {
                    s.queue.add(
                        Work::Extract(p.clone(), true),
                        unique(&p.with_extension("")),
                        title(p),
                    )
                }
                if split(ui, "Compress", |ui| {
                    if choice(ui, "Compress to…") {
                        self.ask(Dialog::Zip, ps.clone())
                    }
                    for (label, level) in [("Fast", 1), ("Balanced", 6), ("Smallest ZIP", 9)] {
                        if choice(ui, label) {
                            let dst = unique(&p.with_extension("zip"));
                            s.queue
                                .add(Work::Zip(ps.clone(), level), dst.clone(), title(&dst))
                        }
                    }
                }) {
                    let dst = unique(&p.with_extension("zip"));
                    s.queue
                        .add(Work::Zip(ps.clone(), 6), dst.clone(), title(&dst))
                }
                if split(ui, "Move to Trash", |ui| {
                    if choice(ui, "Delete permanently…") {
                        self.ask(Dialog::Delete, ps.clone())
                    }
                }) {
                    s.queue.add(
                        Work::Trash(ps.clone()),
                        self.dir.clone(),
                        if one {
                            title(p)
                        } else {
                            format!("{} items", ps.len())
                        },
                    )
                }
            }
            if !s.queue.undo.is_empty() && choice(ui, "Undo") {
                if let Err(e) = s.queue.reverse(false) {
                    self.info(e)
                }
            }
            if !s.queue.redo.is_empty() && choice(ui, "Redo") {
                if let Err(e) = s.queue.reverse(true) {
                    self.info(e)
                }
            }
            cascade(ui, "More", |ui, room| {
                if choice(ui, "History") {
                    self.processes = true
                }
                if choice(ui, "Check for duplicates") {
                    let roots = if ps.is_empty() {
                        vec![self.dir.clone()]
                    } else {
                        ps.clone()
                    };
                    let label = if roots.len() == 1 {
                        title(&roots[0])
                    } else {
                        format!("{} items", roots.len())
                    };
                    s.queue
                        .add(Work::Duplicates(roots), self.dir.clone(), label);
                }
                if let Some(p) = ps.first() {
                    if choice(ui, "Move to…") {
                        self.ask(Dialog::MoveTo, ps.clone())
                    }
                    if ps.iter().all(|p| p.is_file())
                        && choice(ui, if ps.len() > 1 { "Compare" } else { "SHA-256" })
                    {
                        s.queue.add(Work::Hash(ps.clone()), p.clone(), title(p))
                    }
                    if ps.len() == 1
                        && p.is_file()
                        && choice(
                            ui,
                            if ext(p) == "novaenc" {
                                "Decrypt"
                            } else {
                                "Encrypt copy"
                            },
                        )
                    {
                        self.ask(Dialog::Crypt, ps.clone())
                    }
                    if ps.iter().all(|p| is_image(&ext(p)))
                        && choice(
                            ui,
                            if ps.len() == 1 {
                                "Save as PDF"
                            } else {
                                "Merge into PDF"
                            },
                        )
                    {
                        let dst = unique(&p.with_extension("pdf"));
                        s.queue.add(Work::Pdf(ps.clone()), dst.clone(), title(&dst))
                    }
                    if ps.len() > 1
                        && ps
                            .iter()
                            .all(|p| matches!(ext(p).as_str(), "md" | "txt" | "csv" | "log"))
                        && choice(ui, "Merge files")
                    {
                        let dst = unique(&self.dir.join("Merged.txt"));
                        s.queue
                            .add(Work::Merge(ps.clone()), dst.clone(), title(&dst))
                    }
                    if ps.len() == 1 && is_image(&ext(p)) {
                        let mut formats = |ui: &mut Ui| {
                            for format in ["png", "jpg", "bmp", "webp"] {
                                if choice(ui, &format.to_uppercase()) {
                                    let dst = unique(&p.with_extension(format));
                                    s.queue
                                        .add(Work::Convert(p.clone()), dst.clone(), title(&dst))
                                }
                            }
                        };
                        if room {
                            ui.menu_button("Convert", formats);
                        } else {
                            ui.label("Convert to");
                            formats(ui);
                        }
                    }
                }
            });
        }
    }

    // ── Modal forms. Validate paths before enqueuing any change. ────────────────
    // Keep empty form controls visible in every palette, without outlining toolbar pills.
    fn form_fields(ui: &mut Ui, c: Ink) {
        let v = ui.visuals_mut();
        v.extreme_bg_color = c.side;
        v.widgets.inactive.bg_stroke = Stroke::new(1_f32, c.paper.lerp_to_gamma(c.muted, 0.62));
        v.widgets.hovered.bg_stroke = Stroke::new(1_f32, c.accent);
        v.selection.stroke = Stroke::new(1.5_f32, c.accent);
    }
    fn field(ui: &mut Ui, label: &str, value: &mut String) {
        ui.label(label);
        ui.add(
            TextEdit::singleline(value)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(9, 8)),
        );
    }
    fn setting_checkbox(ui: &mut Ui, flag: &mut bool) {
        ui.scope(|ui| {
            ui.spacing_mut().icon_width = 27.;
            ui.spacing_mut().icon_width_inner = 16.;
            ui.spacing_mut().interact_size.y = 30.;
            let v = ui.visuals_mut();
            let ink = v.text_color();
            let fill = if *flag {
                v.selection.bg_fill
            } else {
                v.extreme_bg_color
            };
            let mark = if *flag && !v.dark_mode {
                Color32::WHITE
            } else if *flag {
                rgb(0x171d2a)
            } else {
                ink
            };
            let edge = ink.gamma_multiply(0.52);
            for w in [
                &mut v.widgets.inactive,
                &mut v.widgets.hovered,
                &mut v.widgets.active,
            ] {
                w.bg_fill = fill;
                w.bg_stroke = Stroke::new(1_f32, edge);
                w.fg_stroke = Stroke::new(2.25_f32, mark);
                w.corner_radius = CornerRadius::same(6);
            }
            ui.spacing_mut().button_padding.x = 0.;
            ui.spacing_mut().interact_size.x = 27.;
            ui.spacing_mut().icon_spacing = 0.;
            ui.add(Checkbox::without_text(flag));
        });
    }
    fn check(ui: &mut Ui, label: &str, flag: &mut bool) {
        ui.horizontal(|ui| {
            ui.label(label);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                setting_checkbox(ui, flag)
            });
        });
    }
    impl Browser {
        fn settings(&mut self, ui: &mut Ui, s: &mut Shared, c: Ink) {
            let d = &mut self.draft;
            ui.spacing_mut().interact_size.y = 30.;
            ui.spacing_mut().item_spacing.y = 7.;
            ui.label(section_heading(ui, "Appearance", 18., c.accent));
            ui.horizontal(|ui| {
                ui.label("Theme");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ComboBox::from_id_salt("theme")
                        .selected_text(THEMES[theme_index(d.theme)].1)
                        .show_ui(ui, |ui| {
                            for (i, label) in THEMES {
                                ui.selectable_value(&mut d.theme, i, label);
                            }
                        });
                });
            });
            for (label, zoom, range) in [
                ("Grid size", &mut d.grid, 60.0..=180.),
                ("List and tree size", &mut d.row_zoom, 80.0..=150.),
            ] {
                ui.horizontal(|ui| {
                    ui.label(label);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.allocate_ui_with_layout(
                            vec2(180., 30.),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                ui.spacing_mut().interact_size.y = 21.;
                                ui.add(
                                    Slider::new(zoom, range.clone())
                                        .step_by(5.)
                                        .show_value(false),
                                );
                                ui.spacing_mut().interact_size.y = 30.;
                                ui.add(
                                    DragValue::new(zoom)
                                        .range(range)
                                        .suffix("%")
                                        .speed(5.)
                                        .max_decimals(0),
                                );
                            },
                        );
                    });
                });
            }
            check(ui, "Show hidden files", &mut d.hidden);
            #[cfg(any(windows, target_os = "linux"))]
            if let Some((_, want)) = &mut self.folder_default {
                ui.scope(|ui|check(ui,"Use Nova as default file browser",want)).response.on_hover_text("Open ordinary folders in Nova for this account. Uncheck and save before moving or removing Nova.");
            } else {
                ui.label(if cfg!(windows) {
                    "Windows folder settings unavailable"
                } else {
                    "Install Nova and xdg-utils to enable default folder handling."
                });
            }
            ui.add_space(10.);
            ui.label(section_heading(ui, "Downloads", 18., c.accent));
            ui.horizontal(|ui| {
                ui.label("Simultaneous downloads");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add(DragValue::new(&mut d.limit).range(1..=16))
                });
            });
            ui.horizontal(|ui| {
                ui.label("Connections per large file").on_hover_text(
                    "Parallel sections of a file over 8 MiB when the server supports byte ranges.",
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for i in [4, 2, 1] {
                        ui.selectable_value(&mut d.lanes, i, i.to_string());
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label("Download cap · MiB/s (0 = unlimited)");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add(DragValue::new(&mut d.cap).range(0..=10000))
                });
            });
            ui.add_space(8.);
            if PORTABLE.get().is_some() {
                ui.label("Portable mode is active");
                ui.small(data("").display().to_string());
            } else {
                check(ui, "Portable mode", &mut self.portable_requested);
                if self.portable_requested {
                    ui.small("Save and restart to keep settings, history and cache in NovaData beside the app. Existing history stays on this PC.");
                }
            }
            ui.horizontal(|ui| {
                ui.label("Keep thumbnails on this PC");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    setting_checkbox(ui, &mut d.cache);
                });
            });
            ui.horizontal(|ui| {
                ui.label("Thumbnails and process history");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Clear cache").clicked() {
                        self.confirm_cache = true;
                    }
                });
            });
            if self.confirm_cache {
                ui.horizontal(|ui| {
                    ui.label("Clear thumbnails and past processes?");
                    if ui.button("Clear").clicked() {
                        self.confirm_cache = false;
                        self.settings_status = match s.clear_cache() {
                            Ok(()) => "Cache and history cleared.".into(),
                            Err(e) => e.to_string(),
                        };
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_cache = false;
                    }
                });
            }
            if !self.settings_status.is_empty() {
                ui.label(&self.settings_status);
            }
            ui.horizontal(|ui|{
              ui.label("File names and paths");
              ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
            if ui
                .add_enabled(
                    !s.catalog.building.load(Relaxed),
                    Button::new("Rebuild search index"),
                ).on_hover_text("Rescan file names and paths on local drives if search results are missing or outdated.")
                .clicked()
            {
                s.index();
                s.version += 1;
            }
              });
            });
        }
        fn review_dialog(&mut self, ctx: &Context, s: &mut Shared, c: Ink) {
            let Some(r) = self.review.as_mut() else {
                self.dialog = None;
                return;
            };
            let mut action = None;
            let mut cancel = false;
            let res=Modal::new(Id::new("review")).frame(Frame::popup(&ctx.style()).inner_margin(20).corner_radius(16).fill(c.paper)).show(ctx,|ui|{
                ui.set_width(475.);
                ui.spacing_mut().item_spacing.y=9.;
                let count=r.conflicts.len();
                let single=r.each || count==1 && !r.moving;
                let heading=if single{format!("Name already in use  ·  {} of {count}",r.current+1)}else{format!("{count} name conflict{}",if count==1{""}else{"s"})};
                ui.label(section_heading(ui,&heading,18.,c.text));
                let item=&r.items[r.conflicts[r.current]];
                ui.label(RichText::new(title(&item.to)).strong());
                if single {
                    ui.label(format!("Rename to “{}”",title(&unique(&item.to))));
                }else{
                    ui.label(format!("Destination  ·  {}",r.dest.display()));
                    ui.label("Skip leaves conflicting items in place and transfers the rest.");
                }
                let eligible=if single {usize::from(item.stamp.is_some())}else{r.conflicts.iter().filter(|&&i|r.items[i].stamp.is_some()).count()};
                if eligible>0 {ui.label("Rename other numbers the existing file. Replace sends it to Trash.");}
                if eligible<if single{1}else{count}{
                    ui.label("Folders, links and same-file conflicts cannot be replaced. Replace all skips them.");
                }
                ui.horizontal(|ui|{
                    if ui.selectable_label(r.comparing,"Compare").clicked(){r.comparing = !r.comparing;}
                    if !single && ui.button("Ask me for each").clicked(){r.each=true;r.current=0;}
                });
                if r.comparing{
                    let ids=if single{&r.conflicts[r.current..=r.current]}else{&r.conflicts[..]};
                    scrolling(ui,"compare-clashes").max_height(200.).show(ui,|ui|{
                        for &index in ids{
                            let pair=&r.items[index];
                            ui.separator();
                            for (which,path) in [("Incoming",&pair.from),("Existing",&pair.to)]{
                                let details=match file_stamp(path) {
                                    Some(FileStamp(len,t,_))=>format!("{}  ·  {}",bytes(len),stamp(t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs())),
                                    None if path.is_dir()=>"Folder".to_string(),
                                    None=>"Link or unavailable".to_string(),
                                };
                                ui.horizontal(|ui|{ui.strong(which);ui.label(details);});
                                ui.small(path.display().to_string());
                            }
                        }
                    });
                }
                ui.separator();
                ui.horizontal_wrapped(|ui|{
                    if ui.button(if single{"Rename"}else{"Keep both"}).clicked(){action=Some(Decision::Number)}
                    if ui.add_enabled(eligible>0,Button::new("Rename other")).on_hover_text("Keep the incoming name and number the existing file. Protected conflicts are skipped.").clicked(){action=Some(Decision::RenameOther)}
                    if ui.add_enabled(eligible>0,Button::new(RichText::new(if single{"Replace"}else{"Replace all"}).color(ui.visuals().error_fg_color))).clicked(){action=Some(Decision::Replace)}
                    if ui.button("Skip").clicked(){action=Some(Decision::Skip)}
                    cancel=ui.button("Cancel").clicked();
                });
            });
            if cancel || res.should_close() {
                self.dialog = None;
                self.review = None;
            } else if action.is_some_and(|d| r.choose(d)) {
                self.dialog = None;
                if let Some(plan) = self.review.take() {
                    plan.queue(s);
                }
            }
        }
        fn modal(&mut self, ctx: &Context, s: &mut Shared, c: Ink) {
            let Some(d) = self.dialog.clone() else { return };
            use Dialog::*;
            if d == Conflict {
                return self.review_dialog(ctx, s, c);
            }
            let (heading, ok) = match d {
                #[cfg(any(windows, target_os = "linux"))]
                Format(_, false) => ("Format drive?", "Continue"),
                #[cfg(any(windows, target_os = "linux"))]
                Format(_, true) => ("Confirm drive", "Open Format"),
                Clear => ("Clear process history?", "Clear"),
                ArchiveView => ("Archive", "Close"),
                Bulk => ("Bulk rename", "Rename"),
                Crypt => (
                    "File encryption",
                    if ext(&self.paths[0]) == "novaenc" {
                        "Decrypt"
                    } else {
                        "Encrypt"
                    },
                ),
                Readme => ("Readme", "Close"),
                Settings => ("Settings", "Save"),
                Download => ("Download from link", "Download"),
                Rename => ("Rename", "Rename"),
                RenameCollision(_) => ("Name already in use", "Rename"),
                Folder => ("New folder", "Create"),
                Text => ("New text document", "Create"),
                Delete | Purge => ("Delete permanently?", "Delete"),
                Empty => ("Empty Trash?", "Empty Trash"),
                Properties => ("Properties", "Close"),
                Zip => ("Compress to", "Compress"),
                Extract => ("Extract to", "Extract"),
                #[cfg(target_os = "linux")]
                Mount(_) => ("Mount drive", "Mount"),
                Server => ("Connect to server", "Connect"),
                CopyTo => ("Copy to", "Copy"),
                MoveTo => ("Move to", "Move"),
                Conflict => unreachable!(),
                NewConflict(..) => ("Name already in use", "Rename"),
                Notice => ("Nova", "Close"),
            };
            let mut apply = false;
            let mut replace = false;
            let mut keep = false;
            let mut cancel = false;
            let compact = matches!(d, Download | Server);
            let res = Modal::new(Id::new("form")).frame(Frame::popup(&ctx.style()).inner_margin(if compact {16} else {22}).corner_radius(16).fill(c.paper)).show(ctx, |ui| {
            ui.set_width(if d==Settings{444.}else if d==Readme{570.}else if matches!(d,RenameCollision(Some(_))|NewConflict(_,Some(_))){556.}else{432.});
            if !matches!(d,Settings|Readme|Notice|Properties|Delete|Purge|Empty|Clear|Conflict){form_fields(ui,c);}
            ui.spacing_mut().item_spacing.y = if compact {6.} else {10.};
            ui.label(section_heading(ui,heading,18.,c.text));
            ui.add_space(3.);
            match d {
                #[cfg(any(windows,target_os="linux"))]
                Format(ref target,second)=>{
                    ui.strong(&target.label);
                    ui.colored_label(Color32::from_rgb(210,60,45),"Formatting erases all files on this drive.");
                    if second {
                        field(ui,&format!("Type {} to open Format",target.prompt()),&mut self.input);
                        ui.label("Check the device again in the system dialog before formatting.");
                    }else{
                        ui.label("Back up anything you want to keep. Cancel to leave the drive unchanged.");
                    }
                }
                Clear => {
                    ui.label("This removes completed records. Files and active processes stay in place.");
                }
                ArchiveView => self.archive.draw(ui, s),
                Readme=>readme(ui,c),Settings => {
                    // Let the scroll track use 12 points of the right margin without widening the form.
                    let content = ui.available_rect_before_wrap();
                    let track = content.with_max_x(content.right()+12.);
                    let mut pane = ui.new_child(UiBuilder::new().max_rect(track));
                    let area = scrolling(&mut pane,"settings").auto_shrink([false,true])
                        .max_height((ctx.screen_rect().height()-165.).max(100.))
                        .show(&mut pane,|ui| {ui.set_width(421.);self.settings(ui,s,c)});
                    ui.allocate_space(vec2(content.width(),area.inner_rect.height()));
                },
                Bulk => {
                    field(ui, "Base name", &mut self.input);
                    ui.label("Files are numbered in the current sort order.");
                    match bulk_plan(&self.paths, self.input.trim()) {
                        Ok(plan) => {
                            for (a, b) in plan.iter().take(4) {
                                ui.label(format!("{}  →  {}", title(a), title(b)));
                            }
                        }
                        Err(e) => {
                            ui.label(e.to_string());
                        }
                    }
                }
                Crypt => {
                    ui.label("Password");
                    ui.add(TextEdit::singleline(&mut self.input).password(true).desired_width(f32::INFINITY));
                    ui.label("The original stays intact. A forgotten password cannot be recovered.");
                }
                Download => {
                    field(ui, "URL", &mut self.input);
                    field(ui, "File name", &mut self.download_name);
                    field(ui, "Destination path", &mut self.extra);
                    ui.horizontal_wrapped(|ui|{
                        ui.label("Suggestions");
                        for (label,path) in suggested_dirs(&self.input,&self.download_name){
                            if ui.selectable_label(Path::new(&self.extra)==path,label).on_hover_text(path.display().to_string()).clicked(){
                                self.extra=path.display().to_string();self.download_error.clear();
                            }
                        }
                    });
                    if !self.download_error.is_empty(){ui.colored_label(ui.visuals().error_fg_color,&self.download_error);}
                }
                Rename | Folder | Text => {
                    ui.label("Name");
                    let mut edit=TextEdit::singleline(&mut self.input).desired_width(f32::INFINITY).margin(Margin::symmetric(9,8)).show(ui);
                    if std::mem::take(&mut self.focus_name) {
                        edit.response.request_focus();
                        if d==Rename {
                            let p=&self.paths[0];
                            let end=if p.is_file(){p.file_stem().unwrap_or_default().to_string_lossy().chars().count()}else{self.input.chars().count()};
                            edit.state.cursor.set_char_range(Some(text::CCursorRange::two(text::CCursor::new(0),text::CCursor::new(end))));
                            edit.state.store(ui.ctx(),edit.response.id);
                        }
                    }
                },
                Delete | Purge | Empty => {
                    ui.label(format!("Permanently remove {} items? This cannot be undone.", if d == Empty { self.bin.len() } else { self.paths.len() }));
                }
                Properties => {
                    let total = self.rows.iter().filter(|e| self.paths.contains(&e.path)).filter_map(|e| e.size).sum();
                    ui.label(format!("{} items   ·   {} known size", self.paths.len(), bytes(total)));
                    scrolling(ui,"properties").max_height(260.).show(ui, |ui| {
                        for p in &self.paths {
                            ui.label(p.display().to_string());
                            if let Ok(m) = p.metadata() {
                                #[cfg(target_os="linux")]{
use std::os::unix::fs::MetadataExt;
ui.label(format!("Mode {:04o}   ·   UID {}   ·   GID {}",m.mode()&0o7777,m.uid(),m.gid()));
}
#[cfg(not(target_os="linux"))]
ui.label(if m.permissions().readonly() { "Read-only" } else { "Writable attribute" });
                                if let Ok(t) = m.modified() {
                                    ui.label(format!("Modified {}", stamp(t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs())));
                                }
                            }
                        }
                    });
                }
                Zip => {
                    field(ui, "ZIP file", &mut self.input);
                    ui.add(Slider::new(&mut self.level, 1..=9).text("Compression level"));
                }
                Extract => field(ui, "New folder", &mut self.input),
                CopyTo | MoveTo => field(ui, "Destination folder", &mut self.input),
                #[cfg(target_os="linux")]
Mount(ref list)=>{
field(ui,"Device path, e.g. /dev/sdb1",&mut self.input);
ui.label("Choose an unmounted filesystem. UDisks may ask for authorization.");
scrolling(ui,"mount-list").max_height(190.).show(ui,|ui|{
for (path,label) in list{
if ui.selectable_label(Path::new(&self.input)==path,label).clicked(){self.input=path.display().to_string();}
}
});
},
Server => field(ui,if cfg!(target_os="linux"){"sftp://user@host/path, smb://host/share or folder"}else{r"Shared folder path, e.g. \\OfficePC\Shared"},&mut self.input),
                RenameCollision(stamps) => {
                    ui.label(format!("“{}” already exists in this folder.",title(&self.paths[1])));
                    ui.label(format!("Rename to “{}”",title(&unique(&self.paths[1]))));
                    if stamps.is_some(){
                        ui.label("Rename other numbers the existing file. Replace sends it to Trash.");
                    } else {
                        ui.label("Only regular files can be replaced. Folders and links stay intact.");
                    }
                }
                Conflict=>unreachable!(),
                NewConflict(_,expected)=>{
                    let dst=&self.paths[0];
                    ui.label(format!("“{}” already exists.",title(dst)));
                    ui.label(format!("Rename to “{}”",title(&unique(dst))));
                    if expected.is_some(){ui.label("Rename other numbers the existing file. Replace sends it to Trash.");}
                    else{ui.label("Folders, active downloads and links cannot be replaced.");}
                }
                Notice => {
                    scrolling(ui,"notice").max_height(300.).show(ui, |ui| ui.label(&self.notice));
                    if ui.button("Copy details").clicked() {
                        ctx.copy_text(self.notice.clone())
                    }
                }
            }
            ui.add_space(8.);
            // Bound the footer so centering the buttons cannot stretch the modal.
            ui.allocate_ui_with_layout(vec2(ui.available_width(), ACTION_SIZE.y), Layout::right_to_left(Align::Center), |ui| {
                apply = pill(ui, ok, c).clicked();
                if ok != "Close" {
                    cancel = ui.add(Button::new("Cancel").min_size(ACTION_SIZE).corner_radius(20)).clicked();
                    if matches!(d,RenameCollision(Some(_))|NewConflict(_,Some(_))) {
                        keep=ui.add(Button::new("Rename other").min_size(ACTION_SIZE).corner_radius(20)).clicked();
                        replace=ui.add(Button::new(RichText::new("Replace").color(ui.visuals().error_fg_color)).min_size(ACTION_SIZE).corner_radius(20)).clicked();
                    }
                }
            });
        });
            #[cfg(any(windows, target_os = "linux"))]
            let allow_enter = !matches!(d, Format(..));
            #[cfg(not(any(windows, target_os = "linux")))]
            let allow_enter = true;
            if cancel || res.should_close() {
                if d == Crypt {
                    zeroize::Zeroize::zeroize(&mut self.input)
                }
                self.dialog = None
            } else if replace || keep {
                self.dialog = None;
                if let NewConflict(download, Some(expected)) = d {
                    let p = self.paths[0].clone();
                    if download {
                        if s.queue.jobs.iter().any(|j| j.path == p) {
                            self.info("This file is already in the queue.")
                        } else {
                            s.queue.add(
                                Work::ReplaceDownload(self.input.clone(), expected, keep),
                                p.clone(),
                                title(&p),
                            );
                        }
                    } else {
                        match replace_file(&p, expected, keep, || {
                            File::create_new(&p)?;
                            Ok(())
                        }) {
                            Ok(backup) => {
                                s.queue.changed("Create", p);
                                if let Some(b) = backup {
                                    self.info(format!("Previous file preserved at {}", b.display()))
                                }
                            }
                            Err(e) => self.info(e),
                        }
                    }
                } else if let RenameCollision(Some(stamps)) = d {
                    if let Err(e) = self.replace_rename(s, stamps, keep) {
                        self.info(e)
                    }
                }
            } else if apply
                || (allow_enter
                    && !matches!(
                        d,
                        Delete
                            | Purge
                            | Empty
                            | Clear
                            | Conflict
                            | NewConflict(..)
                            | RenameCollision(_)
                            | Settings
                            | Properties
                    )
                    && ctx.input(|i| i.key_pressed(Key::Enter)))
            {
                self.dialog = None;
                let direct = d == Download;
                if let Err(e) = self.submit(d, s, ctx) {
                    if direct {
                        self.download_error = e.to_string();
                        self.dialog = Some(Download)
                    } else {
                        self.info(e)
                    }
                }
            }
        }
    }
    impl Archive {
        fn draw(&mut self, ui: &mut Ui, s: &mut Shared) {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.inside.as_os_str().is_empty(), Button::new("↑"))
                    .clicked()
                {
                    self.inside.pop();
                }
                ui.label(format!(
                    "{}  /  {}",
                    title(&self.source),
                    self.inside.display()
                ));
            });
            let mut dest = self.target.display().to_string();
            field(ui, "Save files in", &mut dest);
            self.target = dest.into();
            let entries = self.level().into_iter().collect::<Vec<_>>();
            scrolling(ui, "archive").max_height(240.).show_rows(
                ui,
                30.,
                entries.len(),
                |ui, range| {
                    for (p, member) in &entries[range] {
                        ui.horizontal(|ui| {
                            if let Some((i, size)) = member {
                                if ui.small_button("Save").clicked() {
                                    let target = unique(&self.target.join(title(p)));
                                    s.queue.add(
                                        Work::Member(self.source.clone(), *i, p.clone()),
                                        target,
                                        title(p),
                                    )
                                }
                                ui.label(bytes(*size));
                                ui.label(title(p));
                            } else if ui.button(format!("›   {}", title(p))).clicked() {
                                self.inside = p.clone()
                            }
                        });
                    }
                },
            );
        }
    }
    // ── One process strip and history across all open folders ───────────────────
    impl Job {
        fn eta(&self) -> Option<u64> {
            let done = self.m.done.load(Relaxed);
            let total = self.m.total.load(Relaxed);
            let elapsed = self.start?.elapsed().as_secs_f64();
            if done == 0 || total == 0 || self.m.pause.load(Relaxed) {
                None
            } else {
                Some((total.saturating_sub(done) as f64 * elapsed / done as f64).ceil() as u64)
            }
        }
        fn progress(&self) -> String {
            let done = bytes(self.m.done.load(Relaxed));
            let total = self.m.total.load(Relaxed);
            if total == 0 {
                done
            } else {
                format!("{done} / {}", bytes(total))
            }
        }
        fn status(&self) -> String {
            if self.m.cancel.load(Relaxed) {
                "Canceling".into()
            } else if self.m.pause.load(Relaxed) {
                "Paused".into()
            } else if self.start.is_none() {
                "Waiting".into()
            } else {
                self.eta().map(duration).unwrap_or_else(|| "Running".into())
            }
        }
        fn switch(&self) {
            self.m.pause.fetch_xor(true, Relaxed);
        }
    }
    fn process_toggle(
        ui: &Ui,
        b: &Response,
        r: Rect,
        j: &Job,
        fg: Color32,
        hover: Color32,
    ) -> bool {
        if b.hovered() && ui.rect_contains_pointer(r) {
            ui.painter().rect_filled(r, 12, hover);
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        icon(
            ui.painter(),
            r.center(),
            if j.m.pause.load(Relaxed) { 11 } else { 10 },
            fg,
        );
        let pressed = b.clicked() && b.interact_pointer_pos().is_some_and(|p| r.contains(p));
        if pressed {
            j.switch()
        }
        pressed
    }
    fn bar_text(ui: &Ui, r: Rect, parts: &[(&str, f32)], color: Color32) {
        let mut start = 0.;
        for &(label, end) in parts {
            let part = Rect::from_min_max(
                pos2(r.left() + r.width() * start, r.top()),
                pos2(r.left() + r.width() * end - 6., r.bottom()),
            );
            text(ui.painter(), part, label, 14., color, false);
            start = end;
        }
    }
    impl Browser {
        fn strip(&mut self, ctx: &Context, s: &mut Shared, c: Ink) {
            let q = &mut s.queue;
            if !self.processes {
                let bounds = strip_rect(ctx);
                Area::new(Id::new("process-strip"))
                    .order(Order::Middle)
                    .fixed_pos(bounds.min)
                    .default_size(bounds.size())
                    .movable(false)
                    .constrain(false)
                    .show(ctx, |ui| {
                        ui.set_min_size(bounds.size());
                        let r = bounds;
                        ui.painter().rect_filled(r, STRIP_CORNERS, c.bar);
                        let pause = Rect::from_center_size(
                            r.right_center() - vec2(36., 0.),
                            Vec2::splat(48.),
                        );
                        let b = ui.interact(r, ui.id().with("strip"), Sense::click());
                        if let Some(j) = q
                            .jobs
                            .iter()
                            .find(|j| j.start.is_some() && !j.m.pause.load(Relaxed))
                            .or(q.jobs.first())
                        {
                            bar_text(
                                ui,
                                r.shrink2(vec2(22., 0.)),
                                &[
                                    (&format!("{} active", q.jobs.len()), 0.16),
                                    (&j.name, 0.58),
                                    (&j.progress(), 0.8),
                                    (&j.status(), 0.93),
                                ],
                                Color32::WHITE,
                            );
                            if !process_toggle(
                                ui,
                                &b,
                                pause,
                                j,
                                Color32::WHITE,
                                Color32::from_white_alpha(48),
                            ) && b.clicked()
                            {
                                self.processes = true
                            }
                        } else {
                            ui.painter().text(
                                r.center(),
                                Align2::CENTER_CENTER,
                                if s.mail.is_some() {
                                    "Sharing by email…"
                                } else {
                                    "No active processes"
                                },
                                FontId::proportional(15.),
                                Color32::WHITE,
                            );
                            if b.clicked() {
                                self.processes = true
                            }
                        }
                    });
            } else {
                let id = Id::new("processes");
                let screen = ctx.screen_rect();
                // Frame padding is inside the target footprint. Keep an exposed dismissal edge.
                let w = screen.width() * 0.92 - 32.;
                let h = screen.height() * 0.92 - 32.;
                let mut close = false;
                let mut clear = false;
                let mut verify = None;
                let mut retry = None;
                let mut swap = None;
                let mut notice = None;
                let mut folder = None;
                let res = Modal::new(id)
                    .area(
                        Area::new(id)
                            .kind(UiKind::Modal)
                            .sense(Sense::hover())
                            .order(Order::Foreground)
                            .anchor(Align2::CENTER_CENTER, Vec2::ZERO),
                    )
                    .frame(
                        Frame::new()
                            .inner_margin(16)
                            .corner_radius(18)
                            .fill(c.paper),
                    )
                    .backdrop_color(Color32::from_black_alpha(45))
                    .show(ctx, |ui| {
                        ui.set_width(w);
                        ui.set_height(h);
                        ui.allocate_ui_with_layout(
                            vec2(w, 32.),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.add_space(8.);
                                ui.label(section_heading(ui, "Processes", 18., c.text));
                                if !q.jobs.is_empty() {
                                    ui.colored_label(c.muted, format!("{} active", q.jobs.len()));
                                    if let Some(eta) = q.jobs.iter().filter_map(Job::eta).max() {
                                        ui.colored_label(c.muted, format!("ETA {}", duration(eta)));
                                    }
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if tool(ui, 9, "Close", false, true, c).clicked() {
                                        close = true
                                    }
                                });
                            },
                        );
                        ui.add_space(5.);
                        scrolling(ui, "tasks")
                            .max_height(ui.available_height())
                            .show(ui, |ui| {
                                for (i, j) in q.jobs.iter().enumerate() {
                                    let (r, b) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), 43.),
                                        Sense::click_and_drag(),
                                    );
                                    if b.hovered() {
                                        ui.painter().rect_filled(r, 8, c.side);
                                    }
                                    let total = j.m.total.load(Relaxed);
                                    if total > 0 {
                                        let x =
                                            (j.m.done.load(Relaxed) as f32 / total as f32).min(1.);
                                        ui.painter().rect_filled(
                                            Rect::from_min_size(
                                                r.left_bottom() - vec2(0., 3.),
                                                vec2(r.width() * x, 3.),
                                            ),
                                            1,
                                            c.accent,
                                        );
                                    }
                                    bar_text(
                                        ui,
                                        r.shrink2(vec2(8., 0.)),
                                        &[
                                            (j.work.kind(), 0.16),
                                            (&j.name, 0.55),
                                            (&j.progress(), 0.79),
                                            (&j.status(), 0.93),
                                        ],
                                        c.text,
                                    );
                                    let toggle = Rect::from_center_size(
                                        r.right_center() - vec2(24., 0.),
                                        vec2(46., (r.height() - 4.).min(46.)),
                                    );
                                    process_toggle(ui, &b, toggle, j, c.accent, c.sel);
                                    if b.drag_started() && j.start.is_none() {
                                        self.queue_drag = Some(j.id)
                                    }
                                    if r.contains(ctx.pointer_hover_pos().unwrap_or_default())
                                        && ctx.input(|i| i.pointer.any_released())
                                        && j.start.is_none()
                                    {
                                        if let Some(from) = self
                                            .queue_drag
                                            .and_then(|id| q.jobs.iter().position(|a| a.id == id))
                                        {
                                            swap = Some((from, i))
                                        }
                                    }
                                    b.context_menu(|ui| {
                                        if choice(ui, "Cancel") {
                                            j.m.cancel.store(true, Relaxed)
                                        }
                                        if choice(ui, "Details") {
                                            notice = Some(format!(
                                                "{}\n{}\n{}",
                                                j.path.display(),
                                                j.progress(),
                                                j.status()
                                            ))
                                        }
                                        if choice(ui, "Show in folder") {
                                            folder =
                                                Some(j.path.parent().unwrap_or(&j.path).to_owned());
                                            close = true;
                                        }
                                    });
                                }
                                if !q.past.is_empty() {
                                    ui.add_space(7.);
                                    ui.horizontal(|ui| {
                                        ui.add_space(8.);
                                        ui.label(section_heading(ui, "History", 15., c.muted));
                                    });
                                    for r in &q.past {
                                        let (rect, b) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), 34.),
                                            Sense::click(),
                                        );
                                        if ui.is_rect_visible(rect) {
                                            if b.hovered() {
                                                ui.painter().rect_filled(rect, 7, c.side);
                                            }
                                            bar_text(
                                                ui,
                                                rect.shrink2(vec2(8., 0.)),
                                                &[
                                                    (&r.kind, 0.16),
                                                    (&r.name, 0.55),
                                                    (&stamp(r.when), 0.79),
                                                    (&r.status, 1.),
                                                ],
                                                c.text,
                                            );
                                            if b.double_clicked()
                                                && r.status == "Complete"
                                                && r.dest.exists()
                                            {
                                                if r.dest.is_dir() {
                                                    folder = Some(r.dest.clone());
                                                    close = true;
                                                } else {
                                                    let _ = reveal(&r.dest);
                                                }
                                            }
                                            b.context_menu(|ui| {
                                                if choice(ui, "Details") {
                                                    notice = Some(format!(
                                                        "{}\n{}\n{}\n{}",
                                                        r.dest.display(),
                                                        r.status,
                                                        bytes(r.bytes),
                                                        r.note
                                                    ))
                                                }
                                                if choice(ui, "Show in folder") {
                                                    folder = Some(if r.dest.is_dir() {
                                                        r.dest.clone()
                                                    } else {
                                                        r.dest
                                                            .parent()
                                                            .unwrap_or(&r.dest)
                                                            .to_owned()
                                                    });
                                                    close = true;
                                                }
                                                if r.kind == "Download"
                                                    && r.status == "Complete"
                                                    && r.dest.is_file()
                                                    && choice(ui, "Verify SHA-256…")
                                                {
                                                    verify = Some(r.dest.clone())
                                                }
                                                if r.kind == "Download" && r.status != "Complete" {
                                                    if let Some(url) =
                                                        q.retry.get(&(r.dest.clone(), r.when))
                                                    {
                                                        if choice(ui, "Retry") {
                                                            retry =
                                                                Some((url.clone(), unique(&r.dest)))
                                                        }
                                                    }
                                                }
                                                if choice(ui, "Clear process history…") {
                                                    clear = true
                                                }
                                            });
                                        }
                                    }
                                } else if q.jobs.is_empty() {
                                    ui.painter().text(
                                        ctx.screen_rect().center(),
                                        Align2::CENTER_CENTER,
                                        "No processes yet",
                                        FontId::proportional(16.),
                                        c.muted,
                                    );
                                }
                            });
                    });
                if let Some(p) = verify {
                    q.add(Work::Hash(vec![p.clone()]), p.clone(), title(&p));
                }
                if let Some((url, p)) = retry {
                    q.add(Work::Download(url), p.clone(), title(&p))
                }
                if clear {
                    self.dialog = Some(Dialog::Clear);
                    close = true;
                }
                if let Some((a, b)) = swap {
                    let j = q.jobs.remove(a);
                    q.jobs.insert(b, j)
                }
                if ctx.input(|i| i.pointer.any_released()) {
                    self.queue_drag = None
                }
                if close || res.should_close() || notice.is_some() {
                    self.processes = false
                }
                if let Some(p) = folder {
                    self.visit(p, s)
                }
                if let Some(n) = notice {
                    self.info(n)
                }
            }
        }
    }

    // ── Input routing and native viewport lifecycle ─────────────────────────────
    impl Browser {
        // Arrow and Tab movement follows the actual column count, including a
        // partial last row. Paths survive sorting and asynchronous search updates.
        fn navigate(&mut self, key: Key, mods: Modifiers, s: &Shared) {
            let len = self.rows.len();
            if len == 0 {
                return;
            }
            let current = self.cursor_index();
            let tab = key == Key::Tab;
            let cols = self.columns_visible.max(1);
            let tree = s.prefs.view == 2 && self.query.is_empty() && !self.trash;
            let mut target = 0;
            if let Some(i) = current {
                let row = &self.rows[i];
                let open = self.expanded.contains(&row.path);
                target = match key {
                    Key::Home => 0,
                    Key::End => len - 1,
                    Key::PageUp => i.saturating_sub(self.page_items),
                    Key::PageDown => (i + self.page_items).min(len - 1),
                    Key::Tab if mods.shift => (i + len - 1) % len,
                    Key::Tab => (i + 1) % len,
                    Key::ArrowLeft if tree => {
                        if open {
                            self.toggle(row.path.clone(), s);
                            return;
                        }
                        let Some(parent) = row.path.parent() else {
                            return;
                        };
                        let Some(index) = self.rows[..i].iter().rposition(|r| r.path == parent)
                        else {
                            return;
                        };
                        index
                    }
                    Key::ArrowRight if tree => {
                        if !row.dir {
                            return;
                        }
                        if !open {
                            self.toggle(row.path.clone(), s);
                            return;
                        }
                        if !self.rows.get(i + 1).is_some_and(|e| e.depth > row.depth) {
                            return;
                        }
                        i + 1
                    }
                    Key::ArrowLeft => i.saturating_sub(1),
                    Key::ArrowRight => (i + 1).min(len - 1),
                    Key::ArrowUp => {
                        if i < cols {
                            i
                        } else {
                            i - cols
                        }
                    }
                    Key::ArrowDown => {
                        if i / cols == (len - 1) / cols {
                            i
                        } else {
                            (i + cols).min(len - 1)
                        }
                    }
                    _ => return,
                };
            } else if key == Key::End || tab && mods.shift {
                target = len - 1
            }
            if !tab && mods.shift {
                if self.anchor.is_none() {
                    self.anchor = Some(self.rows[current.unwrap_or(target)].path.clone())
                }
                self.select(target, mods);
            } else if !tab && (mods.ctrl || mods.command) {
                self.cursor = Some(self.rows[target].path.clone());
            } else {
                self.select(target, Modifiers::NONE)
            }
            self.reveal_cursor = true;
        }
        fn keys(&mut self, ctx: &Context, s: &mut Shared) {
            // Side buttons are navigation commands even during text entry. Consume
            // each press once, without depending on release timing or pointer travel.
            if self.dialog.is_none() && !self.processes {
                let mut steps = Vec::new();
                ctx.input_mut(|i| {
                    i.events.retain(|e| {
                        match e {
                            Event::PointerButton {
                                button: PointerButton::Extra1,
                                pressed: true,
                                ..
                            } => steps.push(-1),
                            Event::PointerButton {
                                button: PointerButton::Extra2,
                                pressed: true,
                                ..
                            } => steps.push(1),
                            _ => return true,
                        }
                        false
                    })
                });
                if !steps.is_empty() {
                    ctx.memory_mut(|m| {
                        m.close_popup();
                        if let Some(id) = m.focused() {
                            m.surrender_focus(id);
                        }
                    });
                    self.focus = false;
                    self.focus_query = false;
                    for n in steps {
                        self.step(n, s);
                    }
                    return;
                }
            }
            if self.edit
                || ctx.wants_keyboard_input()
                || self.dialog.is_some()
                || self.processes
                || ctx.memory(|m| m.any_popup_open())
            {
                return;
            }
            let mods = ctx.input(|i| i.modifiers);
            let ctrl = mods.command || mods.ctrl;
            let pressed = |key| ctx.input(|i| i.key_pressed(key));
            if pressed(Key::F1) {
                self.dialog = Some(Dialog::Readme);
                return;
            }
            if ctrl && pressed(Key::F) && !self.trash {
                self.focus_query = true;
                return;
            }
            if pressed(Key::Backspace) {
                self.step(if mods.shift { 1 } else { -1 }, s);
                return;
            }
            if !mods.alt {
                for key in [
                    Key::Tab,
                    Key::ArrowLeft,
                    Key::ArrowRight,
                    Key::ArrowUp,
                    Key::ArrowDown,
                    Key::Home,
                    Key::End,
                    Key::PageUp,
                    Key::PageDown,
                ] {
                    if pressed(key) {
                        if key == Key::Tab {
                            // Reserve focus for this frame so egui does not also tab to the toolbar.
                            ctx.memory_mut(|m| m.request_focus(Id::new("cycle-files")));
                        }
                        self.navigate(key, mods, s);
                        return;
                    }
                }
                if pressed(Key::Space) && ctrl {
                    if let Some(i) = self.cursor_index() {
                        self.select(i, Modifiers::CTRL);
                    }
                    return;
                }
            }
            if ctrl && pressed(Key::N) && !ctx.input(|i| i.modifiers.shift) {
                s.windows.push(self.dir.clone())
            }
            if ctrl && pressed(Key::L) && !self.trash {
                self.edit_path()
            }
            if pressed(Key::F5) {
                self.refresh(s)
            }
            if pressed(Key::Escape) {
                self.clear_selection();
                if !self.query.is_empty() {
                    self.query.clear();
                    self.refresh(s)
                }
            }
            if ctx.input(|i| i.modifiers.alt && i.key_pressed(Key::ArrowLeft)) {
                self.step(-1, s)
            }
            if ctx.input(|i| i.modifiers.alt && i.key_pressed(Key::ArrowRight)) {
                self.step(1, s)
            }
            if ctx.input(|i| i.modifiers.alt && i.key_pressed(Key::ArrowUp)) {
                self.up(s)
            }
            if ctrl && pressed(Key::A) {
                self.selected = self.rows.iter().map(|r| r.path.clone()).collect()
            }
            // Ignore key repeats for destructive actions. Trash IDs must never
            // be passed to the ordinary filesystem deletion path.
            let delete = ctx.input(|i| {
                i.events.iter().any(|e| {
                    matches!(
                        e,
                        Event::Key {
                            key: Key::Delete,
                            pressed: true,
                            repeat: false,
                            ..
                        }
                    )
                })
            });
            if self.trash {
                if delete && !self.selected.is_empty() {
                    self.ask(Dialog::Purge, self.selected_paths());
                }
                return;
            }
            if ctrl && pressed(Key::Z) {
                if let Err(e) = s.queue.reverse(false) {
                    self.info(e)
                }
            }
            if ctrl && pressed(Key::Y) {
                if let Err(e) = s.queue.reverse(true) {
                    self.info(e)
                }
            }
            if ctrl && pressed(Key::V)
                || ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Paste(_))))
            {
                self.paste(s, self.dir.clone())
            }
            if ctrl && pressed(Key::N) && ctx.input(|i| i.modifiers.shift) {
                self.ask(Dialog::Folder, vec![])
            }
            if ctx.input_mut(|i| i.consume_key(mods, Key::Enter)) {
                if let Some(i) = self.cursor_index() {
                    let path = self.rows[i].path.clone();
                    if mods.alt {
                        let paths = if self.selected.contains(&path) {
                            self.selected_paths()
                        } else {
                            vec![path]
                        };
                        self.ask(Dialog::Properties, paths)
                    } else if ctrl && self.rows[i].dir {
                        s.windows.push(path)
                    } else {
                        self.open(path, s)
                    }
                }
                return;
            }
            let (copy, cut) = ctx.input(|i| {
                (
                    i.events.contains(&Event::Copy),
                    i.events.contains(&Event::Cut),
                )
            });
            if self.selected.is_empty()
                || !(delete
                    || pressed(Key::F2)
                    || copy
                    || cut
                    || ctrl && (pressed(Key::C) || pressed(Key::X)))
            {
                return;
            }
            let ps = self.selected_paths();
            if ps.is_empty() {
                return;
            }
            if pressed(Key::F2) && ps.len() == 1 {
                self.ask(Dialog::Rename, ps.clone())
            }
            if delete {
                if ctx.input(|i| i.modifiers.shift) {
                    self.ask(Dialog::Delete, ps.clone())
                } else {
                    s.queue
                        .add(Work::Trash(ps.clone()), self.dir.clone(), title(&ps[0]))
                }
            }
            if copy || cut || ctrl && (pressed(Key::C) || pressed(Key::X)) {
                s.clipboard(ps, cut || pressed(Key::X))
            }
        }
        // The preview only paints. Drop targets still receive the actual pointer.
        fn drag_card(&mut self, ctx: &Context, s: &mut Shared, c: Ink) {
            let Some((entry, started)) = &self.drag_icon else {
                return;
            };
            let Some(paths) = DragAndDrop::payload::<Vec<PathBuf>>(ctx)
                .filter(|v| !v.is_empty() && ctx.input(|i| i.pointer.primary_down()))
            else {
                self.drag_icon = None;
                return;
            };
            let Some(pos) = ctx.pointer_hover_pos() else {
                return;
            };
            let (now, copy) = ctx.input(|i| (i.time, i.modifiers.ctrl));
            let t = (((now - *started) / 0.11) as f32).clamp(0., 1.);
            let lift = 1. - (1. - t).powi(3);
            if t < 1. {
                ctx.request_repaint()
            }
            let p = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::new("file-drag-card")));
            let count = paths.len();
            let label = if count == 1 {
                entry.name.clone()
            } else {
                format!("{count} items")
            };
            let font = FontId::proportional(15.);
            let w = p
                .layout_no_wrap(label.clone(), font, c.text)
                .size()
                .x
                .clamp(68., 186.);
            let size = vec2(w + 76., 58.);
            let screen = ctx.screen_rect().shrink(14.);
            let pane = self.preview.pane.as_ref().map(|v| v.rect);
            let mut origin = pos + vec2(16., 18.);
            // Prefer a free quadrant. Keep the spring-loaded folder list readable.
            for x in [pos.x + 16., pos.x - size.x - 16.] {
                let y = if pos.y + 18. + size.y > screen.bottom() {
                    pos.y - size.y - 18.
                } else {
                    pos.y + 18.
                };
                let rect = Rect::from_min_size(pos2(x, y), size);
                if screen.contains_rect(rect) && !pane.is_some_and(|r| r.intersects(rect)) {
                    origin = rect.min;
                    break;
                }
            }
            if let Some(r) = pane {
                if r.intersects(Rect::from_min_size(origin, size)) {
                    origin.x = if r.left() - size.x - 12. >= screen.left() {
                        r.left() - size.x - 12.
                    } else {
                        r.right() + 12.
                    };
                }
            }
            let rect = Rect::from_min_size(origin.max(screen.min).min(screen.max - size), size);
            let border = Stroke::new(1_f32, c.muted.gamma_multiply(0.5));
            for n in (1..count.min(3)).rev() {
                let offset = n as f32 * 4. * lift;
                p.rect(
                    rect.translate(vec2(offset, -offset)),
                    10,
                    c.sel,
                    border,
                    StrokeKind::Inside,
                );
            }
            p.rect(
                rect,
                10,
                c.paper,
                Stroke::new(1.5_f32, c.accent),
                StrokeKind::Inside,
            );
            let icon = Rect::from_center_size(
                rect.left_center() + vec2(30., 0.),
                Vec2::splat(32. + 10. * lift),
            );
            draw_file(&p, icon, entry, c, s.thumbs.get(entry, s.prefs.cache));
            let mut title = rect.shrink2(vec2(0., 6.));
            title.min.x += 58.;
            title.max.x -= 12.;
            if copy {
                title.max.y = rect.center().y + 2.;
                p.text(
                    pos2(title.left(), title.bottom()),
                    Align2::LEFT_TOP,
                    "Copy",
                    FontId::proportional(12.),
                    c.accent,
                );
            }
            text(&p, title, &label, 15., c.text, false);
        }
        pub(super) fn frame(&mut self, ctx: &Context, s: &mut Shared) {
            self.tick(s);
            self.keys(ctx, s);
            let c = palette(s.prefs.theme);
            self.header(ctx, s, c);
            self.sidebar(ctx, s, c);
            self.files(ctx, s, c);
            self.strip(ctx, s, c);
            self.modal(ctx, s, c);
            self.drag_card(ctx, s, c);
            ctx.memory_mut(|m| m.surrender_focus(Id::new("cycle-files")));
            ctx.request_repaint_after(Duration::from_millis(
                if self.searching || !s.queue.jobs.is_empty() || self.pending.is_some() {
                    65
                } else {
                    180
                },
            ));
        }
    }
    pub(super) fn app_icon() -> Arc<IconData> {
        static ICON: std::sync::OnceLock<Arc<IconData>> = std::sync::OnceLock::new();
        ICON.get_or_init(|| {
            let image =
                image::load_from_memory(include_bytes!(concat!(env!("OUT_DIR"), "/window.png")))
                    .expect("embedded Nova icon")
                    .into_rgba8();
            Arc::new(IconData {
                width: image.width(),
                height: image.height(),
                rgba: image.into_raw(),
            })
        })
        .clone()
    }
    pub(super) fn viewport(max: bool) -> ViewportBuilder {
        ViewportBuilder::default()
            .with_title("Nova")
            .with_app_id("nova")
            .with_icon(app_icon())
            .with_inner_size([1120., 760.])
            .with_min_inner_size([820., 600.])
            .with_maximized(max)
    }
}

// 03  File manager and browser state ═════════════════════════════════════════
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
    theme: usize,
    grid: f32,
    row_zoom: f32,
    hidden: bool,
    limit: usize,
    lanes: usize,
    cap: u32,
    cache: bool,
    pins: Vec<PathBuf>,
    view: usize,
    sort: usize,
    desc: bool,
}
// Append theme IDs so saved choices retain their original colors.
const NOVA_THEME: usize = 6;
impl Prefs {
    fn arrow_down(&self) -> bool {
        self.desc ^ matches!(self.sort, 1 | 3)
    }
}
impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: NOVA_THEME,
            grid: 100.,
            row_zoom: 100.,
            hidden: false,
            limit: 3,
            lanes: 4,
            cap: 0,
            cache: true,
            pins: vec![],
            view: 0,
            sort: 0,
            desc: true,
        }
    }
}
// ── Directory snapshots, natural-language filters and lazy tree rows ─────────
#[derive(Clone)]
struct Entry {
    // A viewport and its directory cache share immutable strings and metadata.
    info: Arc<EntryInfo>,
    size: Option<u64>,
    depth: usize,
}
struct EntryInfo {
    path: PathBuf,
    name: String,
    key: String,
    dir: bool,
    modified: u64,
    kind: String,
}
impl std::ops::Deref for Entry {
    type Target = EntryInfo;
    fn deref(&self) -> &EntryInfo {
        &self.info
    }
}
impl Entry {
    // Reuse the case-folded filename for painting, thumbnails and search.
    fn extension(&self) -> &str {
        Path::new(&self.key)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
    }
    #[cfg(test)]
    fn read(p: PathBuf) -> Option<Self> {
        let m = p.symlink_metadata().ok()?;
        Some(Self::from_meta(p, m))
    }
    fn from_meta(p: PathBuf, m: fs::Metadata) -> Self {
        let dir = m.is_dir() && !m.is_symlink();
        let name = title(&p);
        let key = name.to_lowercase();
        let extension = Path::new(&key)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or_default();
        let kind = if m.is_symlink() {
            "Link".into()
        } else if dir {
            "Folder".into()
        } else if extension.is_empty() {
            "File".into()
        } else {
            extension.to_uppercase()
        };
        Self {
            info: Arc::new(EntryInfo {
                key,
                name,
                path: p,
                dir,
                modified: m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .unwrap_or_default()
                    .as_secs(),
                kind,
            }),
            size: (!dir).then_some(m.len()),
            depth: 0,
        }
    }
    fn matches(&self, q: &str) -> bool {
        let e = self.extension();
        q.split_whitespace().all(|s| match s {
            "images" | "photos" => !self.dir && is_photo(e),
            "videos" => ["mp4", "mkv", "mov", "avi", "webm"].contains(&e),
            "music" | "audio" => ["mp3", "wav", "ogg", "flac", "m4a"].contains(&e),
            "documents" => ["pdf", "txt", "doc", "docx", "odt", "rtf", "md", "xlsx"].contains(&e),
            "folders" => self.dir,
            "files" => !self.dir,
            _ if s.starts_with(['<', '>']) => {
                let raw = &s[1..];
                let n = raw.trim_end_matches(|c: char| c.is_ascii_alphabetic());
                let scale = match &raw[n.len()..] {
                    "k" | "kb" => 1024.,
                    "m" | "mb" => 1048576.,
                    "g" | "gb" => 1073741824.,
                    "t" | "tb" => 1099511627776.,
                    _ => 1.,
                };
                n.parse::<f64>().is_ok_and(|x| {
                    self.size.is_some_and(|z| {
                        if s.starts_with('<') {
                            (z as f64) < x * scale
                        } else {
                            z as f64 > x * scale
                        }
                    })
                })
            }
            _ => search_word(&self.path, &self.key, s),
        })
    }
}
// A trailing comma qualifier scopes any filter without reserving the filename "here".
fn search_scope(q: &str) -> (&str, bool) {
    if let Some((filter, scope)) = q.rsplit_once(',') {
        if scope.trim().eq_ignore_ascii_case("here") && !filter.trim().is_empty() {
            return (filter.trim(), true);
        }
    }
    (q, false)
}
fn is_photo(e: &str) -> bool {
    is_image(e)
        || matches!(
            e,
            "heic"
                | "heif"
                | "avif"
                | "tif"
                | "tiff"
                | "svg"
                | "jxl"
                | "jfif"
                | "dng"
                | "raw"
                | "cr2"
                | "cr3"
                | "nef"
                | "arw"
                | "raf"
                | "rw2"
                | "orf"
        )
}
fn is_image(e: &str) -> bool {
    ["jpg", "jpeg", "png", "bmp", "gif", "webp"].contains(&e)
}
// Some games use internal executable names. Check nearby installation folders
// for executables only, so a game title does not return every asset it ships.
fn search_word(path: &Path, name: &str, word: &str) -> bool {
    name.contains(word)
        || (name.ends_with(".exe")
            && word.len() >= 3
            && path
                .ancestors()
                .skip(1)
                .take(3)
                .filter_map(Path::file_name)
                .any(|part| part.to_string_lossy().to_lowercase().contains(word)))
}
fn hidden(p: &Path) -> bool {
    // Windows can set HIDDEN on the volume root itself.
    if p.parent().is_none() {
        return false;
    }
    hidden_meta(p, None)
}
fn hidden_meta(p: &Path, _known: Option<&fs::Metadata>) -> bool {
    let dot = p
        .file_name()
        .is_some_and(|n| n.as_encoded_bytes().first() == Some(&b'.'));
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        dot || _known.map_or_else(
            || {
                p.symlink_metadata()
                    .is_ok_and(|m| m.file_attributes() & 2 != 0)
            },
            |m| m.file_attributes() & 2 != 0,
        )
    }
    #[cfg(not(windows))]
    {
        dot
    }
}
fn search_rank(e: &Entry, root: &Path, q: &str) -> (bool, u8) {
    let remote = e.path.parent() != Some(root);
    let rank = if q.is_empty()
        || q.starts_with(['<', '>'])
        || e.key == q
        || e.key.strip_suffix(".exe") == Some(q)
        || matches!(
            q,
            "files" | "folders" | "images" | "photos" | "music" | "audio" | "videos" | "documents"
        ) {
        0
    } else if e.kind == "EXE" && e.key.starts_with(q) {
        1
    } else if e.kind == "EXE" {
        2
    } else if e.key.starts_with(q) {
        3
    } else {
        4
    };
    (remote, rank)
}
fn sort_rows(rows: &mut [Entry], pref: &Prefs) {
    rows.sort_by(|a, b| compare_rows(a, b, pref));
}
fn compare_rows(a: &Entry, b: &Entry, pref: &Prefs) -> std::cmp::Ordering {
    let cmp = match pref.sort {
        1 => a.key.cmp(&b.key),
        2 => a.size.cmp(&b.size),
        3 => b.dir.cmp(&a.dir).then_with(|| a.kind.cmp(&b.kind)),
        _ => a.modified.cmp(&b.modified),
    };
    (if pref.desc { cmp.reverse() } else { cmp }).then_with(|| a.key.cmp(&b.key))
}
fn tree(
    root: &Path,
    cache: &HashMap<PathBuf, Vec<Entry>>,
    expanded: &HashSet<PathBuf>,
    prefs: &Prefs,
    depth: usize,
    out: &mut Vec<Entry>,
) {
    if let Some(list) = cache.get(root) {
        // Sort the new slice in place for the common flat view. Tree traversal
        // sorts cheap references so no directory path or display string is copied.
        if prefs.view != 2 || expanded.is_empty() {
            let start = out.len();
            out.extend_from_slice(list);
            sort_rows(&mut out[start..], prefs);
            return;
        }
        let mut sorted: Vec<_> = list.iter().collect();
        sorted.sort_by(|a, b| compare_rows(a, b, prefs));
        for item in sorted {
            let mut row = item.clone();
            row.depth = depth;
            out.push(row);
            if item.dir && expanded.contains(&item.path) {
                tree(&item.path, cache, expanded, prefs, depth + 1, out)
            }
        }
    }
}
enum Scan {
    Rows(PathBuf, Vec<Entry>),
    Sizes(HashMap<PathBuf, u64>),
    Error(String),
    Results(Vec<Entry>),
    Bin(Vec<trash::TrashItem>),
    CaughtUp,
    Done,
}
// Limit recursive scans even when many tree branches are restored together.
static SCANNERS: AtomicU64 = AtomicU64::new(0);
struct ScanPermit;
impl Drop for ScanPermit {
    fn drop(&mut self) {
        SCANNERS.fetch_sub(1, Relaxed);
    }
}
fn virtual_root(p: &Path) -> bool {
    cfg!(target_os = "linux")
        && ["/proc", "/sys", "/dev", "/run"]
            .iter()
            .any(|root| p.starts_with(root))
        && !p.starts_with("/run/media")
}
fn scan(root: PathBuf, show: bool, tx: Sender<Scan>, stop: Arc<AtomicBool>) {
    thread::spawn(move || {
        let Ok(rd) = fs::read_dir(&root) else {
            let _ = tx.send(Scan::Error(format!("Cannot read {}", root.display())));
            return;
        };
        let rows: Vec<_> = rd
            .flatten()
            .take_while(|_| !stop.load(Relaxed))
            .filter_map(|d| {
                // DirEntry supplies the enumeration metadata directly on Windows.
                let p = d.path();
                let m = d.metadata().ok()?;
                (show || !hidden_meta(&p, Some(&m))).then(|| Entry::from_meta(p, m))
            })
            .collect();
        if stop.load(Relaxed) {
            return;
        }
        let dirs: Vec<_> = rows
            .iter()
            .filter(|e| e.dir && !virtual_root(&e.path))
            .map(|e| e.path.clone())
            .collect();
        if tx.send(Scan::Rows(root, rows)).is_err() || dirs.is_empty() {
            return;
        }
        loop {
            let count = SCANNERS.load(Relaxed);
            if count < 2
                && SCANNERS
                    .compare_exchange(count, count + 1, Relaxed, Relaxed)
                    .is_ok()
            {
                break;
            }
            if stop.load(Relaxed) {
                return;
            }
            thread::sleep(Duration::from_millis(80));
        }
        let _permit = ScanPermit;
        let mut sizes = HashMap::new();
        let mut last = Instant::now();
        for p in dirs {
            let mut n = 0u64;
            let mut complete = true;
            for d in WalkDir::new(&p).same_file_system(true).follow_links(false) {
                if stop.load(Relaxed) {
                    return;
                }
                match d {
                    Ok(d) if d.file_type().is_file() => match d.metadata() {
                        Ok(m) => n = n.saturating_add(m.len()),
                        Err(_) => complete = false,
                    },
                    Err(_) => complete = false,
                    _ => {}
                }
            }
            if complete {
                sizes.insert(p, n);
            }
            if last.elapsed().as_millis() > 150 {
                if tx.send(Scan::Sizes(std::mem::take(&mut sizes))).is_err() {
                    return;
                }
                last = Instant::now();
            }
        }
        let _ = tx.send(Scan::Sizes(sizes));
    });
}

use file_ops::{bulk_apply, bulk_plan, compress, copy_item, extract, pdf_images};
mod file_ops {
    use super::*;
    pub(super) fn copy_item(src: &Path, dst: &Path, m: &Meter) -> Res {
        regular(src)?;
        if src.is_dir() {
            if dst
                .parent()
                .unwrap()
                .canonicalize()?
                .starts_with(src.canonicalize()?)
            {
                return Err("Cannot copy a folder into itself".into());
            }
            safety::staged_tree(dst, m, |tmp| copy_contents(src, tmp, m))?;
        } else {
            staged(dst, |f, _temp| {
                #[cfg(windows)]
                windows_zone::write(_temp, &windows_zone::read(src)?)?;
                #[cfg(target_os = "linux")]
                let input = {
                    use std::os::unix::fs::OpenOptionsExt;
                    let input = OpenOptions::new()
                        .read(true)
                        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                        .open(src)?;
                    if !input.metadata()?.is_file() {
                        return Err("Expected a regular file".into());
                    }
                    input
                };
                #[cfg(not(target_os = "linux"))]
                let input = File::open(src)?;
                let metadata = input.metadata()?;
                let expected = metadata.len();
                #[cfg(target_os = "linux")]
                {
                    use std::os::unix::fs::PermissionsExt;
                    // Keep execute bits without granting extra access beyond the creation mask.
                    let created = f.metadata()?.permissions().mode();
                    let mask = created | ((created & 0o444) >> 2);
                    f.set_permissions(fs::Permissions::from_mode(
                        metadata.permissions().mode() & mask & 0o777,
                    ))?;
                }
                if pump(input, f, m, None)? != expected {
                    return Err("Source size changed while copying".into());
                }
                Ok(())
            })?
        }
        Ok(())
    }
    fn copy_contents(src: &Path, dst: &Path, m: &Meter) -> Res {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                src.metadata()?.permissions().mode() & dst.metadata()?.permissions().mode() & 0o777;
            fs::set_permissions(dst, fs::Permissions::from_mode(mode | 0o700))?;
        }
        for d in fs::read_dir(src)? {
            m.check()?;
            let d = d?;
            let to = dst.join(d.file_name());
            regular(&d.path())?;
            if d.path().is_dir() {
                fs::create_dir(&to)?;
                copy_contents(&d.path(), &to, m)?
            } else {
                copy_item(&d.path(), &to, m)?
            }
        }
        Ok(())
    }
    pub(super) fn compress(src: &[PathBuf], dst: &Path, level: i64, m: &Meter) -> Res {
        let mut list = vec![];
        for p in src {
            regular(p)?;
            for d in WalkDir::new(p) {
                m.check()?;
                let d = d?;
                regular(d.path())?;
                let name = d
                    .path()
                    .strip_prefix(p.parent().ok_or("Cannot archive a drive root")?)?
                    .to_string_lossy()
                    .replace('\\', "/");
                if d.file_type().is_file() {
                    m.total.fetch_add(d.metadata()?.len(), Relaxed);
                }
                list.push((d.into_path(), name));
            }
        }
        staged(dst, |f, _| {
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default().compression_level(Some(level));
            for (p, name) in list {
                m.check()?;
                if p.is_dir() {
                    z.add_directory(name, opt)?;
                } else {
                    z.start_file(name, opt)?;
                    pump(File::open(p)?, &mut z, m, None)?;
                }
            }
            z.finish()?.sync_all()?;
            Ok(())
        })
    }
    pub(super) fn extract(src: &Path, dst: &Path, move_zip: bool, m: &Meter) -> Res {
        let mut z = zip::ZipArchive::new(File::open(src)?)?;
        let mut entries = vec![];
        let mut total = 0u64;
        for i in 0..z.len() {
            m.check()?;
            let f = z.by_index(i)?;
            let rel = f.enclosed_name().ok_or("Unsafe archive path")?;
            if f.is_symlink()
                || rel.components().any(|c| {
                    !matches!(c, std::path::Component::Normal(_))
                        || c.as_os_str().to_string_lossy().contains([':', '\\'])
                })
            {
                return Err("Archive contains links or invalid names".into());
            }
            total = total.checked_add(f.size()).ok_or("Archive too large")?;
            for part in rel.iter() {
                child(Path::new(""), part.to_str().ok_or("Invalid archive name")?)?;
            }
            entries.push(rel);
        }
        m.total.store(total, Relaxed);
        check_space(dst.parent().ok_or("Missing destination")?, total)?;
        #[cfg(windows)]
        let zone = windows_zone::read(src)?;
        safety::staged_tree(dst, m, |dst| {
            for (i, rel) in entries.iter().enumerate() {
                m.check()?;
                let f = z.by_index(i)?;
                let path = dst.join(rel);
                if f.is_dir() {
                    fs::create_dir_all(path)?
                } else {
                    fs::create_dir_all(path.parent().unwrap())?;
                    let size = f.size();
                    if pump(
                        f.take(size.saturating_add(1)),
                        File::create_new(&path)?,
                        m,
                        None,
                    )? != size
                    {
                        return Err("Bad archive length".into());
                    }
                    #[cfg(windows)]
                    windows_zone::write(&path, &zone)?;
                }
            }
            Ok(())
        })?;
        drop(z);
        if move_zip {
            rename(src, &unique(&dst.join(title(src))))?
        }
        Ok(())
    }
    pub(super) fn pdf_images(paths: &[PathBuf], dst: &Path, m: &Meter) -> Res {
        use pdf_writer::{Content, Filter, Finish, Name, Pdf, Ref};
        let mut doc = Pdf::new();
        let pages = Ref::new(2);
        doc.catalog(Ref::new(1)).pages(pages);
        let ids = (0..paths.len() as i32).map(|i| Ref::new(3 + i * 3));
        doc.pages(pages).kids(ids.clone()).count(paths.len() as i32);
        for (i, (path, id)) in paths.iter().zip(ids).enumerate() {
            m.check()?;
            let source = image::open(path)?.into_rgba8();
            let mut white = image::RgbaImage::from_pixel(
                source.width(),
                source.height(),
                image::Rgba([255; 4]),
            );
            image::imageops::overlay(&mut white, &source, 0, 0);
            let mut jpg = vec![];
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 95)
                .encode_image(&image::DynamicImage::ImageRgba8(white).into_rgb8())?;
            let w = source.width() as f32 * 0.75;
            let h = source.height() as f32 * 0.75;
            let img = Ref::new(4 + i as i32 * 3);
            let stream = Ref::new(5 + i as i32 * 3);
            let mut page = doc.page(id);
            page.parent(pages)
                .contents(stream)
                .media_box(pdf_writer::Rect::new(0., 0., w, h));
            page.resources().x_objects().pair(Name(b"Photo"), img);
            page.finish();
            let mut embedded = doc.image_xobject(img, &jpg);
            embedded.filter(Filter::DctDecode);
            embedded
                .width(source.width() as i32)
                .height(source.height() as i32)
                .bits_per_component(8);
            embedded.color_space().device_rgb();
            embedded.finish();
            let mut commands = Content::new();
            commands
                .transform([w, 0., 0., h, 0., 0.])
                .x_object(Name(b"Photo"));
            doc.stream(stream, &commands.finish());
            m.add(path.metadata()?.len());
        }
        staged(dst, |mut f, _| {
            f.write_all(&doc.finish())?;
            Ok(())
        })
    }
    pub(super) fn bulk_plan(ps: &[PathBuf], base: &str) -> Res<Moves> {
        let mut plan = Vec::with_capacity(ps.len());
        let selected: HashSet<&Path> = ps.iter().map(PathBuf::as_path).collect();
        if base.trim().is_empty() {
            return Err("Enter a base name".into());
        }
        for (i, p) in ps.iter().enumerate() {
            let suffix = if p.is_file() {
                p.extension()
                    .map(|e| format!(".{}", e.to_string_lossy()))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let new = child(
                p.parent().ok_or("Cannot rename a drive")?,
                &format!("{base} {:02}{suffix}", i + 1),
            )?;
            if new.try_exists()? || p.ancestors().skip(1).any(|q| selected.contains(q)) {
                return Err(
                    "Rename conflict. Choose a new base name and avoid nested selections.".into(),
                );
            }
            plan.push((p.clone(), new));
        }
        Ok(plan)
    }
    pub(super) fn bulk_apply(plan: &Moves) -> Res {
        for (i, (src, dst)) in plan.iter().enumerate() {
            if let Err(e) = relocate(src, dst, &Meter::default()) {
                for (a, b) in plan[..i].iter().rev() {
                    relocate(b, a, &Meter::default())
                        .map_err(|err| format!("Partial rename. Rollback failed: {err}"))?
                }
                return Err(e);
            }
        }
        Ok(())
    }
}

type Moves = Vec<(PathBuf, PathBuf)>;
// ── Read-only ZIP browser. Listing an archive never writes its members. ────
#[derive(Default)]
struct Archive {
    source: PathBuf,
    inside: PathBuf,
    members: Vec<(PathBuf, usize, u64, bool)>,
    target: PathBuf,
}
impl Archive {
    fn read(source: &Path, to: PathBuf) -> Res<Self> {
        let mut zip = zip::ZipArchive::new(File::open(source)?)?;
        let mut members = vec![];
        for i in 0..zip.len() {
            let f = zip.by_index(i)?;
            if let Some(rel) = f.enclosed_name() {
                if !f.is_symlink()
                    && rel
                        .components()
                        .all(|x| matches!(x, std::path::Component::Normal(_)))
                {
                    members.push((rel, i, f.size(), f.is_dir()))
                }
            }
        }
        Ok(Self {
            source: source.to_owned(),
            inside: PathBuf::new(),
            members,
            target: to,
        })
    }
    fn level(&self) -> std::collections::BTreeMap<PathBuf, Option<(usize, u64)>> {
        let mut rows = std::collections::BTreeMap::new();
        for (path, index, size, is_dir) in &self.members {
            if let Ok(rest) = path.strip_prefix(&self.inside) {
                if let Some(part) = rest.iter().next() {
                    let p = self.inside.join(part);
                    if p == *path && !*is_dir {
                        rows.insert(p, Some((*index, *size)));
                    } else {
                        rows.insert(p, None);
                    }
                }
            }
        }
        rows
    }
}
// ── Shared thumbnail service and search catalog ──────────────────────────────
type ThumbKey = (PathBuf, u64);
struct Thumbs {
    tx: mpsc::SyncSender<(ThumbKey, bool)>,
    rx: Receiver<(ThumbKey, Option<ColorImage>)>,
    cache: HashMap<ThumbKey, Option<TextureHandle>>,
}
fn thumbnail(k: &ThumbKey, store: bool) -> Option<ColorImage> {
    let path = store.then(|| {
        data("thumbnails").join(format!(
            "{:x}.png",
            Sha256::digest(format!("{k:?}").as_bytes())
        ))
    });
    let im = if let Some(img) = path.as_ref().and_then(|path| {
        let mut reader = image::ImageReader::open(path).ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(160);
        limits.max_image_height = Some(160);
        limits.max_alloc = Some(4 << 20);
        reader.limits(limits);
        reader.decode().ok()
    }) {
        img
    } else {
        let mut reader = image::ImageReader::open(&k.0).ok()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(128 << 20);
        reader.limits(limits);
        let img = reader.decode().ok()?.thumbnail(160, 160);
        if let Some(path) = path {
            let _ = fs::create_dir_all(path.parent()?);
            let _ = staged(&path, |mut f, _| {
                img.write_to(&mut f, image::ImageFormat::Png)?;
                Ok(())
            });
        }
        img
    };
    let img = im.into_rgba8();
    Some(ColorImage::from_rgba_unmultiplied(
        [img.width() as usize, img.height() as usize],
        img.as_raw(),
    ))
}
impl Thumbs {
    fn new() -> Self {
        let (tx, requests) = mpsc::sync_channel::<(ThumbKey, bool)>(64);
        let (done, rx) = mpsc::sync_channel(32);
        thread::spawn(move || {
            while let Ok((key, b)) = requests.recv() {
                let result = std::panic::catch_unwind(|| {
                    #[cfg(target_os = "linux")]
                    if !is_image(&ext(&key.0)) {
                        return desktop::icon(&key.0);
                    }
                    thumbnail(&key, b)
                })
                .unwrap_or(None);
                if done.send((key, result)).is_err() {
                    break;
                }
            }
        });
        Self {
            tx,
            rx,
            cache: HashMap::new(),
        }
    }
    fn get(&mut self, e: &Entry, store: bool) -> Option<&TextureHandle> {
        if e.dir || (!cfg!(target_os = "linux") && !is_image(e.extension())) {
            return None;
        }
        use std::collections::hash_map::Entry as Slot;
        match self.cache.entry((e.path.clone(), e.modified)) {
            Slot::Occupied(slot) => slot.into_mut().as_ref(),
            Slot::Vacant(slot) => {
                if self.tx.try_send((slot.key().clone(), store)).is_ok() {
                    slot.insert(None);
                }
                None
            }
        }
    }
    fn tick(&mut self, ctx: &Context) {
        if self.cache.len() > 800 {
            self.cache.clear()
        }
        for (key, img) in self.rx.try_iter().take(12) {
            if let Some(img) = img {
                self.cache.insert(
                    key,
                    Some(ctx.load_texture("thumb", img, TextureOptions::LINEAR)),
                );
            }
        }
    }
}
// Publish immutable pages as the walker advances. New queries can replay earlier
// pages and follow the same in-progress scan without traversing the drive again.
// Keep ordinary paths in one allocation per page. Native paths that cannot
// round-trip through UTF-8 stay in their original representation.
type IndexPage = Arc<PathPage>;
struct PathPage {
    packed: String,
    native: Vec<PathBuf>,
}
impl PathPage {
    fn pack(paths: Vec<PathBuf>) -> IndexPage {
        let bytes = paths.iter().map(|p| p.as_os_str().len() + 1).sum();
        let mut packed = String::with_capacity(bytes);
        for path in &paths {
            if let Some(s) = path.to_str().filter(|s| !s.contains('\0')) {
                packed.push_str(s);
                packed.push('\0');
            } else {
                return Arc::new(Self {
                    packed: String::new(),
                    native: paths,
                });
            }
        }
        Arc::new(Self {
            packed,
            native: Vec::new(),
        })
    }
    fn iter(&self) -> impl Iterator<Item = &Path> {
        self.packed
            .split_terminator('\0')
            .map(Path::new)
            .chain(self.native.iter().map(PathBuf::as_path))
    }
}
#[derive(Default, Clone)]
struct Catalog {
    pages: Arc<Mutex<Vec<IndexPage>>>,
    building: Arc<AtomicBool>,
    cached: Arc<Mutex<Vec<IndexPage>>>,
    updated: Arc<Mutex<Option<Instant>>>,
}
#[derive(Default)]
struct Snapshot(Vec<IndexPage>);
// Preserve the original flat JSON format without materializing every PathBuf at once.
impl<'de> Deserialize<'de> for Snapshot {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Pages;
        impl<'de> serde::de::Visitor<'de> for Pages {
            type Value = Snapshot;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a list of paths")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = Snapshot::default();
                let mut batch = Vec::new();
                while let Some(p) = seq.next_element::<PathBuf>()? {
                    batch.push(p);
                    if batch.len() == 1024 {
                        out.0.push(PathPage::pack(std::mem::take(&mut batch)));
                    }
                }
                if !batch.is_empty() {
                    out.0.push(PathPage::pack(batch));
                }
                Ok(out)
            }
        }
        d.deserialize_seq(Pages)
    }
}
impl Serialize for Snapshot {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.collect_seq(self.0.iter().flat_map(|page| page.iter()))
    }
}
impl Catalog {
    // Serve the previous snapshot immediately while streaming newly installed files.
    fn needs_refresh(&self) -> bool {
        !self.building.load(Relaxed)
            && self
                .updated
                .lock()
                .unwrap()
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(900))
    }
    fn rebuild(&self, roots: Vec<PathBuf>) {
        if self.building.swap(true, Relaxed) {
            return;
        }
        {
            let mut cached = self.cached.lock().unwrap();
            let mut pages = self.pages.lock().unwrap();
            if !pages.is_empty() {
                *cached = std::mem::take(&mut *pages);
            }
        }
        let cat = self.clone();
        thread::spawn(move || {
            // Give secondary game drives a chance before a large system disk finishes.
            let queue = Mutex::new(roots.into_iter());
            thread::scope(|scope| {
                for _ in 0..3 {
                    scope.spawn(|| loop {
                        let next = queue.lock().unwrap().next();
                        let Some(root) = next else { break };
                        cat.walk(&root);
                    });
                }
            });
            let snapshot = Snapshot(cat.pages.lock().unwrap().clone());
            if !snapshot.0.is_empty() {
                *cat.updated.lock().unwrap() = Some(Instant::now());
                cat.cached.lock().unwrap().clear();
                #[cfg(not(test))]
                let _ = save("index.json", &snapshot);
            }
            cat.building
                .store(false, std::sync::atomic::Ordering::Release);
        });
    }
    fn walk(&self, root: &Path) {
        let mut batch = Vec::new();
        let mut last = Instant::now();
        // Order only the top of a volume. Deep folders retain cheap directory order.
        let priority = |d: &walkdir::DirEntry| {
            if d.depth() > 4 || !d.file_type().is_dir() {
                return 2;
            }
            let name = d.file_name().to_string_lossy();
            if [
                "SteamLibrary",
                "Steam",
                "steamapps",
                "common",
                "Games",
                "XboxGames",
                "GOG Games",
                "Epic Games",
            ]
            .iter()
            .any(|v| name.eq_ignore_ascii_case(v))
            {
                0
            } else if name.starts_with("Program Files") {
                1
            } else {
                2
            }
        };
        for e in WalkDir::new(root)
            .same_file_system(true)
            .min_depth(1)
            .sort_by_key(priority)
            .into_iter()
            .filter_entry(|e| {
                !matches!(
                    e.file_name().to_str(),
                    Some("$Recycle.Bin" | "System Volume Information")
                ) && !matches!(e.path().to_str(), Some("/proc" | "/sys" | "/dev" | "/run"))
            })
            .flatten()
        {
            batch.push(e.into_path());
            if batch.len() >= 1024 || last.elapsed() >= Duration::from_millis(90) {
                self.publish(&mut batch);
                last = Instant::now();
            }
        }
        self.publish(&mut batch);
    }
    fn publish(&self, batch: &mut Vec<PathBuf>) {
        if !batch.is_empty() {
            let page = PathPage::pack(std::mem::take(batch));
            self.pages.lock().unwrap().push(page);
        }
    }
    fn search(
        &self,
        query: String,
        root: PathBuf,
        tx: Sender<Scan>,
        stop: Arc<AtomicBool>,
        show: bool,
    ) {
        let cat = self.clone();
        thread::spawn(move || {
            let mut seen = HashSet::new();
            let mut batch = vec![];
            let mut last = Instant::now();
            let (query, here) = search_scope(&query);
            let pictures_only = query
                .split_whitespace()
                .any(|w| matches!(w, "images" | "photos"));
            let words: Vec<_> = query
                .split_whitespace()
                .filter(|s| {
                    !s.starts_with(['<', '>'])
                        && !matches!(
                            *s,
                            "photos"
                                | "images"
                                | "videos"
                                | "music"
                                | "audio"
                                | "documents"
                                | "folders"
                                | "files"
                        )
                })
                .collect();
            let mut visibility = HashMap::new();
            let mut folded = String::new();
            let mut check = |p: &Path, indexed: bool, batch: &mut Vec<Entry>| -> bool {
                if stop.load(Relaxed) {
                    return false;
                }
                if !batch.is_empty() && last.elapsed().as_millis() >= 80 {
                    last = Instant::now();
                    if tx.send(Scan::Results(std::mem::take(batch))).is_err() {
                        return false;
                    }
                }
                if pictures_only
                    && !p.extension().and_then(|x| x.to_str()).is_some_and(|x| {
                        let mut b = [0u8; 4];
                        if x.len() > 4 || !x.is_ascii() {
                            return false;
                        }
                        let ext = &mut b[..x.len()];
                        ext.copy_from_slice(x.as_bytes());
                        ext.make_ascii_lowercase();
                        is_photo(std::str::from_utf8(ext).unwrap_or_default())
                    })
                {
                    return true;
                }
                if !words.is_empty() {
                    let raw = p.file_name().unwrap_or_default().to_string_lossy();
                    let name = if raw.is_ascii() {
                        folded.clear();
                        folded.push_str(&raw);
                        folded.make_ascii_lowercase();
                        folded.as_str()
                    } else {
                        folded = raw.to_lowercase();
                        folded.as_str()
                    };
                    if !words.iter().all(|w| search_word(p, name, w)) {
                        return true;
                    }
                }
                if indexed && (p.parent() == Some(root.as_path()) || seen.contains(p)) {
                    return true;
                }
                let Ok(metadata) = p.symlink_metadata() else {
                    return true;
                };
                if !show
                    && (hidden_meta(p, Some(&metadata))
                        || p.ancestors()
                            .skip(1)
                            .take_while(|a| *a != root && a.parent().is_some())
                            .any(|a| {
                                if let Some(&h) = visibility.get(a) {
                                    return h;
                                }
                                let h = hidden(a);
                                visibility.insert(a.to_owned(), h);
                                h
                            }))
                {
                    return true;
                }
                let e = Entry::from_meta(p.to_owned(), metadata);
                if e.matches(query) {
                    if indexed {
                        seen.insert(p.to_owned());
                    }
                    batch.push(e)
                }
                if batch.len() >= 128 {
                    last = Instant::now();
                    return tx.send(Scan::Results(std::mem::take(batch))).is_ok();
                }
                true
            };
            // Flush even one current-directory match before checking the catalog.
            if let Ok(items) = fs::read_dir(&root) {
                for item in items.flatten() {
                    if !check(&item.path(), false, &mut batch) {
                        return;
                    }
                }
            }
            if !batch.is_empty() && tx.send(Scan::Results(std::mem::take(&mut batch))).is_err() {
                return;
            }
            if here {
                let _ = tx.send(Scan::Done);
                return;
            }
            let cached = cat.cached.lock().unwrap().clone();
            for paths in cached {
                for p in paths.iter() {
                    if !check(p, true, &mut batch) {
                        return;
                    }
                }
            }
            if !batch.is_empty() && tx.send(Scan::Results(std::mem::take(&mut batch))).is_err() {
                return;
            }
            let mut page = 0;
            let mut caught_up = false;
            loop {
                if stop.load(Relaxed) {
                    return;
                }
                let building = cat.building.load(std::sync::atomic::Ordering::Acquire);
                let next = cat.pages.lock().unwrap().get(page).cloned();
                if let Some(paths) = next {
                    page += 1;
                    for p in paths.iter() {
                        if !check(p, true, &mut batch) {
                            return;
                        }
                    }
                } else {
                    if !batch.is_empty()
                        && tx.send(Scan::Results(std::mem::take(&mut batch))).is_err()
                    {
                        return;
                    }
                    if !building {
                        break;
                    }
                    // The query has consumed all available pages. Future index pages
                    // still stream results, but no longer keep the foreground spinner alive.
                    if !caught_up {
                        if tx.send(Scan::CaughtUp).is_err() {
                            return;
                        }
                        caught_up = true;
                    }
                    thread::sleep(Duration::from_millis(35));
                }
            }
            let _ = tx.send(Scan::Done);
        });
    }
}

// ── Shared application state, drives and system clipboard ────────────────
// UDisks owns authorization. Nova only requests a mount of an existing filesystem.
#[cfg(target_os = "linux")]
fn available_partitions() -> Vec<(PathBuf, String)> {
    command("lsblk")
        .args([
            "--json",
            "--list",
            "--output",
            "PATH,LABEL,FSTYPE,SIZE,MOUNTPOINTS",
        ])
        .output()
        .ok()
        .and_then(|r| mount_candidates(&r.stdout).ok())
        .unwrap_or_default()
}
#[cfg(target_os = "linux")]
fn mount_candidates(data: &[u8]) -> Res<Vec<(PathBuf, String)>> {
    let result: serde_json::Value = serde_json::from_slice(data)?;
    let mut list = vec![];
    for d in result["blockdevices"]
        .as_array()
        .ok_or("Invalid lsblk response")?
    {
        let Some(path) = d["path"].as_str() else {
            continue;
        };
        let Some(kind) = d["fstype"].as_str() else {
            continue;
        };
        if !Path::new(path).starts_with("/dev")
            || kind.is_empty()
            || matches!(
                kind,
                "swap" | "crypto_LUKS" | "LVM2_member" | "linux_raid_member"
            )
            || !d["mountpoints"]
                .as_array()
                .is_some_and(|v| v.iter().all(|x| x.is_null()))
        {
            continue;
        }
        let label = d["label"].as_str().unwrap_or("");
        let size = d["size"].as_str().unwrap_or("");
        list.push((path.into(), format!("{path}   {label}   {kind}   {size}")));
    }
    Ok(list)
}
#[cfg(target_os = "linux")]
fn request_mount(device: PathBuf) -> Res<String> {
    use std::os::unix::fs::FileTypeExt;
    if !device.starts_with("/dev") || !device.symlink_metadata()?.file_type().is_block_device() {
        return Err("Select a block device under /dev.".into());
    }
    let result = command("udisksctl")
        .args(["mount", "--block-device"])
        .arg(device)
        .output()
        .map_err(|e| format!("Could not run udisksctl. Install udisks2. {e}"))?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr)
            .trim()
            .to_string()
            .into());
    }
    Ok(String::from_utf8_lossy(&result.stdout).trim().to_owned())
}

// Mail attachments borrow existing files. Only folders produce temporary ZIPs.
// Keep their lifetime tied to the modal mail composer, including errors and Cancel.
#[cfg(any(windows, test))]
struct Attachments {
    files: Vec<PathBuf>,
    archives: Vec<PathBuf>,
    temp: Option<PathBuf>,
}
#[cfg(any(windows, test))]
impl Attachments {
    fn prepare(items: &[PathBuf]) -> Res<Self> {
        if items.is_empty() {
            return Err("Select files or folders to share.".into());
        }
        let mut set = Self {
            files: Vec::new(),
            archives: Vec::new(),
            temp: None,
        };
        for path in items {
            regular(path)?;
            if !path.is_dir() {
                set.files.push(path.clone());
                continue;
            }
            if path.parent().is_none() {
                return Err("Choose a folder inside the drive.".into());
            }
            if set.temp.is_none() {
                let temp = std::env::temp_dir().join(format!(
                    "Nova-Mail-{}-{}",
                    std::process::id(),
                    SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
                ));
                fs::create_dir(&temp)?;
                set.temp = Some(temp);
            }
            let temp = set.temp.as_ref().unwrap();
            if temp.canonicalize()?.starts_with(path.canonicalize()?) {
                return Err(
                    "Choose a folder that does not contain the temporary mail directory.".into(),
                );
            }
            let mut zip = unique(&temp.join(format!("{}.zip", title(path))));
            if items.iter().any(|i| i.file_name() == zip.file_name()) {
                zip = unique(&temp.join(format!("{} (folder).zip", title(path))))
            }
            compress(std::slice::from_ref(path), &zip, 6, &Meter::default())?;
            set.archives.push(zip.clone());
            set.files.push(zip);
        }
        Ok(set)
    }
}
#[cfg(any(windows, test))]
impl Drop for Attachments {
    fn drop(&mut self) {
        for p in &self.archives {
            let _ = fs::remove_file(p);
        }
        if let Some(root) = &self.temp {
            let _ = fs::remove_dir(root);
        }
    }
}

#[cfg(windows)]
fn compose_email(items: Vec<PathBuf>) -> Res {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Mapi::*;
    const HELP: &str = "Set up a desktop mail app that supports Simple MAPI, then try Share again.";
    // Load only the system MAPI stub. A missing provider must not prevent startup.
    let lib = unsafe { libloading::os::windows::Library::load_with_flags("mapi32.dll", 0x800) }
        .map_err(|_| HELP)?;
    let compose = unsafe {
        *lib.get::<LPMAPISENDMAILW>(b"MAPISendMailW\0")
            .map_err(|_| HELP)?
    }
    .ok_or(HELP)?;
    let attachments = Attachments::prepare(&items)?;
    let mut paths: Vec<Vec<u16>> = attachments
        .files
        .iter()
        .map(|p| p.as_os_str().encode_wide().chain([0]).collect())
        .collect();
    let mut files: Vec<_> = paths
        .iter_mut()
        .map(|p| MapiFileDescW {
            nPosition: u32::MAX,
            lpszPathName: p.as_mut_ptr(),
            ..Default::default()
        })
        .collect();
    let message = MapiMessageW {
        nFileCount: files.len().try_into()?,
        lpFiles: files.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: MAPI receives terminated UTF-16 paths and valid descriptors for
    // the synchronous call. No recipient is provided. Always show the compose UI.
    match unsafe { compose(0, 0, &message, MAPI_DIALOG | MAPI_LOGON_UI, 0) } {
        0 | MAPI_E_USER_ABORT => Ok(()),
        MAPI_E_ATTACHMENT_TOO_LARGE => {
            Err("The attachment exceeds your mail provider's size limit.".into())
        }
        code => Err(format!("Windows could not share the selection (MAPI {code}). {HELP}").into()),
    }
}

struct Shared {
    mail: Option<Receiver<Res>>,
    #[cfg(target_os = "linux")]
    desktop: Option<Receiver<Res<Option<PathBuf>>>>,
    mount: Option<Receiver<Res<String>>>,
    prefs: Prefs,
    queue: Queue,
    clip: Option<(Vec<PathBuf>, bool)>,
    #[cfg(target_os = "linux")]
    system_clip: std::cell::RefCell<Option<arboard::Clipboard>>,
    windows: Vec<PathBuf>,
    drives: Vec<(String, PathBuf)>,
    thumbs: Thumbs,
    catalog: Catalog,
    restart: bool,
    version: u64,
}
impl Shared {
    fn clear_cache(&mut self) -> Res {
        self.queue.clear_history()?;
        self.thumbs.cache.clear();
        let p = data("thumbnails");
        if p.try_exists()? {
            fs::remove_dir_all(p)?
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    fn desktop_task(&mut self, mode: &'static str, path: PathBuf) -> Res {
        if self.desktop.is_some() {
            return Err("Finish the open desktop prompt first.".into());
        }
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("Nova desktop".into())
            .spawn(move || {
                let _ = tx.send(desktop::run(mode, &path));
            })?;
        self.desktop = Some(rx);
        Ok(())
    }
    fn device_task(&mut self, work: impl FnOnce() -> Res<String> + Send + 'static) -> Res {
        if self.mail.is_some()
            || self.mount.is_some()
            || !self.queue.jobs.is_empty()
            || self.queue.picker.is_some()
        {
            return Err("Finish active operations before changing drives.".into());
        }
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("Nova device".into())
            .spawn(move || {
                let _ = tx.send(work());
            })?;
        self.mount = Some(rx);
        Ok(())
    }
    fn list_drives() -> Vec<(String, PathBuf)> {
        let mut drives = vec![];
        for d in sysinfo::Disks::new_with_refreshed_list().list() {
            let p = d.mount_point();
            let label = d.name().to_string_lossy();
            let name = if label.is_empty() {
                "Local disk"
            } else {
                &label
            };
            let total = d.total_space();
            if total == 0
                || virtual_root(p)
                || drives.iter().any(|(_, m): &(String, PathBuf)| m == p)
            {
                continue;
            }
            drives.push((
                format!(
                    "{name} ({})  {:.1}/{:.1} GB",
                    p.display().to_string().trim_end_matches('\\'),
                    total.saturating_sub(d.available_space()) as f64 / 1073741824.,
                    total as f64 / 1073741824.
                ),
                p.to_owned(),
            ));
        }
        drives
    }
    fn clipboard(&mut self, paths: Vec<PathBuf>, moving: bool) {
        #[cfg(windows)]
        if let Ok(mut clip) = arboard::Clipboard::new() {
            let _ = clip.set().file_list(&paths);
        }
        #[cfg(target_os = "linux")]
        {
            let mut c = self.system_clip.borrow_mut();
            if c.is_none() {
                *c = arboard::Clipboard::new().ok()
            }
            if let Some(clip) = c.as_mut() {
                if clip.set().file_list(&paths).is_err() {
                    *c = None;
                }
            }
        }
        self.clip = Some((paths, moving));
    }
    fn read_clipboard(&self) -> Option<(Vec<PathBuf>, bool)> {
        #[cfg(windows)]
        if let Ok(mut clip) = arboard::Clipboard::new() {
            let list = clip.get().file_list().ok()?;
            let cut = self.clip.as_ref().is_some_and(|(p, c)| *c && p == &list);
            return Some((list, cut));
        }
        #[cfg(target_os = "linux")]
        {
            let mut c = self.system_clip.borrow_mut();
            if c.is_none() && self.clip.is_none() {
                *c = arboard::Clipboard::new().ok()
            }
            if let Some(clip) = c.as_mut() {
                let list = clip.get().file_list().ok().filter(|v| !v.is_empty())?;
                let cut = self.clip.as_ref().is_some_and(|(p, c)| *c && p == &list);
                return Some((list, cut));
            }
        }
        self.clip.clone()
    }
    fn new() -> Self {
        let mut prefs: Prefs = load("settings.json");
        prefs.limit = prefs.limit.clamp(1, 16);
        prefs.lanes = match prefs.lanes {
            1 | 2 | 4 => prefs.lanes,
            _ => 4,
        };
        prefs.cap = prefs.cap.min(10000);
        prefs.view = prefs.view.min(2);
        prefs.theme = interface::saved_theme(prefs.theme);
        prefs.sort = prefs.sort.min(3);
        prefs.grid = prefs.grid.clamp(60., 180.);
        prefs.row_zoom = prefs.row_zoom.clamp(80., 150.);
        let drives = Self::list_drives();
        let catalog = Catalog::default();
        let c = catalog.clone();
        thread::spawn(move || {
            let snapshot: Snapshot = load("index.json");
            let mut cached = c.cached.lock().unwrap();
            if cached.is_empty() && c.updated.lock().unwrap().is_none() {
                *cached = snapshot.0;
            }
        });
        Self {
            prefs,
            queue: Queue::new(),
            clip: None,
            mail: None,
            mount: None,
            #[cfg(target_os = "linux")]
            desktop: None,
            #[cfg(target_os = "linux")]
            system_clip: std::cell::RefCell::new(None),
            windows: vec![],
            drives,
            thumbs: Thumbs::new(),
            catalog,
            restart: false,
            version: 0,
        }
    }
    fn index(&self) {
        #[cfg(windows)]
        let roots = {
            use std::os::windows::ffi::OsStrExt;
            #[link(name = "kernel32")]
            extern "system" {
                fn GetDriveTypeW(root: *const u16) -> u32;
            }
            let mut local = vec![];
            #[link(name = "kernel32")]
            extern "system" {
                fn GetLogicalDrives() -> u32;
            }
            // SAFETY: no arguments or external memory. Include drives mounted since startup.
            let mask = unsafe { GetLogicalDrives() };
            for i in 0..26 {
                if mask & (1 << i) == 0 {
                    continue;
                }
                let p = PathBuf::from(format!(r"{}:\", (b'A' + i) as char));

                let wide: Vec<_> = p.as_os_str().encode_wide().chain([0]).collect();
                // SAFETY: wide is NUL-terminated and valid for the duration of the call.
                let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
                if matches!(kind, 2 | 3 | 6) {
                    local.push(p)
                }
            }
            if local.is_empty() {
                local.push(home())
            }
            local
        };
        #[cfg(not(windows))]
        let roots = std::iter::once(PathBuf::from("/"))
            .chain(
                self.drives
                    .iter()
                    .map(|(_, p)| p)
                    .filter(|p| p.is_dir() && **p != Path::new("/"))
                    .cloned(),
            )
            .collect();
        self.catalog.rebuild(roots)
    }
    fn save(&mut self) {
        self.version += 1;
        #[cfg(not(test))]
        if let Err(e) = save("settings.json", &self.prefs) {
            self.queue.message = e.to_string()
        }
    }
}
// 03a  Transfer decisions. Only approved paths may be replaced.
#[derive(Clone, Copy, PartialEq)]
enum Decision {
    Number,
    RenameOther,
    Replace,
    Skip,
}
#[derive(Clone)]
struct Clash {
    from: PathBuf,
    to: PathBuf,
    stamp: Option<[FileStamp; 2]>,
    decision: Decision,
}
struct Review {
    dest: PathBuf,
    moving: bool,
    items: Vec<Clash>,
    conflicts: Vec<usize>,
    current: usize,
    each: bool,
    comparing: bool,
}
fn occupied(p: &Path) -> bool {
    !matches!(p.symlink_metadata(), Err(e) if e.kind()==std::io::ErrorKind::NotFound)
}
impl Review {
    fn new(paths: Vec<PathBuf>, dest: PathBuf, moving: bool) -> Self {
        let mut items = vec![];
        let mut conflicts = vec![];
        let mut seen = HashSet::new();
        for from in paths {
            let to = dest.join(from.file_name().unwrap_or_default());
            let repeated = !seen.insert(to.clone());
            let stamp = if repeated || occupied(&to) {
                conflicts.push(items.len());
                if repeated {
                    None
                } else {
                    regular_pair(&from, &to)
                }
            } else {
                None
            };
            items.push(Clash {
                from,
                to,
                stamp,
                decision: Decision::Number,
            });
        }
        Self {
            dest,
            moving,
            items,
            conflicts,
            current: 0,
            each: false,
            comparing: false,
        }
    }
    fn choose(&mut self, d: Decision) -> bool {
        let set = |item: &mut Clash| {
            item.decision =
                if matches!(d, Decision::Replace | Decision::RenameOther) && item.stamp.is_none() {
                    Decision::Skip
                } else {
                    d
                };
        };
        if self.each {
            set(&mut self.items[self.conflicts[self.current]]);
            self.current += 1;
            self.comparing = false;
            self.current == self.conflicts.len()
        } else {
            for i in &self.conflicts {
                set(&mut self.items[*i]);
            }
            true
        }
    }
    fn queue(mut self, s: &mut Shared) {
        self.items.retain(|item| item.decision != Decision::Skip);
        if self.items.is_empty() {
            return;
        }
        let name = if self.items.len() == 1 {
            title(&self.items[0].from)
        } else {
            format!("{} items", self.items.len())
        };
        s.queue
            .add(Work::Reviewed(self.items, self.moving), self.dest, name);
    }
}

// Do not touch an existing file until its replacement is ready. If Trash fails,
// preserve the numbered backup. Never remove a path after a failed commit.
fn replace_file(
    dst: &Path,
    expected: FileStamp,
    keep: bool,
    commit: impl FnOnce() -> Res,
) -> Res<Option<PathBuf>> {
    if file_stamp(dst) != Some(expected) {
        return Err(format!("{} changed. Please compare again.", dst.display()).into());
    }
    let backup = unique(dst);
    rename(dst, &backup)?;
    let result = if file_stamp(&backup) != Some(expected) {
        Err("File changed during replacement.".into())
    } else {
        commit()
    };
    if let Err(e) = result {
        if rename(&backup, dst).is_err() {
            return Err(format!("Previous file preserved at {}. {e}", backup.display()).into());
        }
        return Err(e);
    }
    if keep {
        return Ok(None);
    }
    if file_stamp(&backup) != Some(expected) || trash::delete(&backup).is_err() {
        return Ok(Some(backup));
    }
    Ok(None)
}
fn replace_ready(ready: &Path, dst: &Path, stamp: FileStamp, keep: bool) -> Res<Option<PathBuf>> {
    let result = replace_file(dst, stamp, keep, || rename(ready, dst));
    result.map_err(|e| format!("{e} Incoming file saved at {}.", ready.display()).into())
}
fn reviewed(items: &[Clash], moving: bool, m: &Meter) -> Res<(String, Moves)> {
    let mut moves = vec![];
    let mut note = String::new();
    let mut failed = 0;
    for x in items {
        m.check()?;
        if x.decision == Decision::Skip {
            continue;
        }
        let mut operation = || -> Res<Option<PathBuf>> {
            let src = &x.from;
            let dst = &x.to;
            let keep = x.decision == Decision::RenameOther;
            if keep || x.decision == Decision::Replace {
                let expected = x.stamp.ok_or("Cannot replace this item")?;
                if regular_pair(src, dst) != Some(expected) {
                    return Err("Files changed after comparison.".into());
                }
                let backup = if moving {
                    replace_file(dst, expected[1], keep, || {
                        if file_stamp(src) != Some(expected[0]) {
                            return Err("Source changed.".into());
                        }
                        relocate(src, dst, m)
                    })?
                } else {
                    let ready = unique(&dst.with_file_name(format!(
                        ".nova-incoming-{}-{}",
                        std::process::id(),
                        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
                    )));
                    copy_item(src, &ready, m)?;
                    if file_stamp(src) != Some(expected[0]) {
                        return Err(format!("Source changed. Check {}.", ready.display()).into());
                    }
                    replace_ready(&ready, dst, expected[1], keep)?
                };
                if moving {
                    moves.push((src.clone(), dst.clone()));
                }
                Ok(backup)
            } else {
                let to = unique(dst);
                if moving {
                    relocate(src, &to, m)?;
                    moves.push((src.clone(), to));
                } else {
                    copy_item(src, &to, m)?;
                }
                Ok(None)
            }
        };
        match operation() {
            Ok(Some(p)) => note += &format!("Previous file kept at {}.\n", p.display()),
            Ok(None) => {}
            Err(e) => {
                failed += 1;
                note += &format!("{} · {e}\n", x.from.display());
            }
        }
    }
    if failed > 0 {
        return Err(format!("{failed} transfer(s) failed. {note}").into());
    }
    Ok((note, moves))
}

// Portable state is bound to the original AppImage or EXE, never the temporary mount.
fn portable_folder() -> Res<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(path) = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(path.with_file_name("NovaData"));
    }
    Ok(std::env::current_exe()?.with_file_name("NovaData"))
}
static PORTABLE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
fn enable_portable(prefs: &Prefs) -> Res {
    let root = portable_folder()?;
    if root.exists() {
        return Err("NovaData already exists. Restart Nova to use it.".into());
    }
    fs::create_dir(&root)?;
    let mut created = false;
    let result = (|| -> Res {
        let mut out = File::create_new(root.join("settings.json"))?;
        created = true;
        out.write_all(&serde_json::to_vec(prefs)?)?;
        out.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        if created {
            let _ = fs::remove_file(root.join("settings.json"));
        }
        let _ = fs::remove_dir(root);
    }
    result
}

#[cfg(target_os = "linux")]
fn free_space(dir: &Path) -> Option<u64> {
    let st = rustix::fs::statvfs(dir).ok()?;
    Some(st.f_bavail.saturating_mul(st.f_frsize))
}
#[cfg(windows)]
fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            path: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let mut wide: Vec<_> = dir.as_os_str().encode_wide().collect();
    if !wide.ends_with(&[92]) {
        wide.push(92)
    }
    wide.push(0);
    let mut bytes = 0u64;
    // SAFETY: the name is terminated, output is writable, and the other outputs are optional.
    (unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } != 0)
        .then_some(bytes)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn free_space(_: &Path) -> Option<u64> {
    None
}
fn check_capacity(available: Option<u64>, need: u64, dir: &Path) -> Res {
    if let Some(free) = available.filter(|n| *n < need) {
        return Err(format!("Low disk space on {}. Need {} but only {} is available. Free space or choose another location.",dir.display(),interface::bytes(need),interface::bytes(free)).into());
    }
    Ok(())
}
fn check_space(dir: &Path, need: u64) -> Res {
    if need > 0 {
        check_capacity(free_space(dir), need, dir)?
    }
    Ok(())
}
fn check_transfer_space<'a>(
    paths: impl Iterator<Item = &'a PathBuf>,
    dir: &Path,
    moving: bool,
    m: &Meter,
) -> Res {
    let mut size = 0u64;
    for path in paths {
        if moving {
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::MetadataExt;
                if path.symlink_metadata()?.dev() == dir.metadata()?.dev() {
                    continue;
                }
            }
            #[cfg(windows)]
            if path.components().next() == dir.components().next() {
                continue;
            }
        }
        for entry in WalkDir::new(path).follow_root_links(false) {
            m.check()?;
            let entry = entry?;
            if entry.file_type().is_file() {
                size = size.saturating_add(entry.metadata()?.len());
            }
        }
    }
    check_space(dir, size)
}

fn suggested_dirs(link: &str, name: &str) -> Vec<(&'static str, PathBuf)> {
    let inferred = if name.trim().is_empty() {
        reqwest::Url::parse(link.trim())
            .ok()
            .and_then(|u| {
                u.path_segments()?.next_back().map(|v| {
                    percent_encoding::percent_decode_str(v)
                        .decode_utf8_lossy()
                        .into_owned()
                })
            })
            .unwrap_or_default()
    } else {
        name.trim().to_owned()
    };
    let default = dirs::download_dir().unwrap_or_else(|| home().join("Downloads"));
    let category = match ext(Path::new(&inferred)).as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "heic" => Some((
            "Photos",
            dirs::picture_dir().unwrap_or_else(|| home().join("Pictures")),
        )),
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "aac" => Some((
            "Music",
            dirs::audio_dir().unwrap_or_else(|| home().join("Music")),
        )),
        "mp4" | "webm" | "avi" | "mkv" | "mov" => Some((
            "Videos",
            dirs::video_dir().unwrap_or_else(|| home().join("Videos")),
        )),
        "pdf" | "txt" | "doc" | "docx" | "xls" | "xlsx" | "csv" | "pptx" | "odt" | "epub" => {
            Some((
                "Documents",
                dirs::document_dir().unwrap_or_else(|| home().join("Documents")),
            ))
        }
        _ => None,
    };
    category
        .into_iter()
        .chain([("Downloads", default)])
        .collect()
}

// ── Window navigation. Each window owns its location and selection only. ───
#[derive(Clone, PartialEq)]
enum Place {
    Dir(PathBuf),
    Trash,
}
#[derive(Clone, Copy, PartialEq)]
struct FileStamp(u64, SystemTime, Option<SystemTime>);
fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || regular(path).is_err() {
        return None;
    }
    Some(FileStamp(
        meta.len(),
        meta.modified().ok()?,
        meta.created().ok(),
    ))
}
fn regular_pair(a: &Path, b: &Path) -> Option<[FileStamp; 2]> {
    if a.canonicalize().ok()? == b.canonicalize().ok()? {
        return None;
    }
    Some([file_stamp(a)?, file_stamp(b)?])
}
#[derive(Clone, PartialEq)]
enum Dialog {
    #[cfg(target_os = "linux")]
    Mount(Vec<(PathBuf, String)>),
    #[cfg(any(windows, target_os = "linux"))]
    Format(volume::Target, bool),
    Readme,
    Clear,
    ArchiveView,
    Bulk,
    Crypt,
    Settings,
    Download,
    Rename,
    RenameCollision(Option<[FileStamp; 2]>),
    Folder,
    Text,
    Delete,
    Purge,
    Empty,
    Properties,
    Zip,
    Extract,
    Server,
    CopyTo,
    MoveTo,
    Notice,
    Conflict,
    NewConflict(bool, Option<FileStamp>),
}
// A spring-loaded destination is separate from navigation history and selection.
#[derive(Default)]
struct DropPreview {
    waiting: Option<(PathBuf, f64)>,
    pane: Option<PreviewPane>,
    last: Option<Pos2>,
}
struct PreviewPane {
    root: PathBuf,
    dir: PathBuf,
    rect: Rect,
    read: Receiver<Res<Vec<PathBuf>>>,
    folders: Option<Vec<PathBuf>>,
    error: Option<String>,
    offset: usize,
    lock: Option<Pos2>,
    entered: bool,
}
impl PreviewPane {
    fn load(root: PathBuf, dir: PathBuf, rect: Rect, pos: Pos2, hidden_files: bool) -> Self {
        let (tx, read) = mpsc::channel();
        let parent = dir.clone();
        thread::spawn(move || {
            let result = (|| -> Res<Vec<PathBuf>> {
                let mut dirs = vec![];
                for item in fs::read_dir(parent)? {
                    let entry = item?;
                    if entry.file_type()?.is_dir() {
                        let path = entry.path();
                        if (hidden_files || !hidden(&path)) && regular(&path).is_ok() {
                            dirs.push(path)
                        }
                    }
                }
                dirs.sort_by_cached_key(|p| title(p).to_lowercase());
                Ok(dirs)
            })();
            let _ = tx.send(result);
        });
        let entered = rect.contains(pos);
        Self {
            root,
            dir,
            rect,
            read,
            folders: None,
            error: None,
            offset: 0,
            lock: Some(pos),
            entered,
        }
    }
}

struct Browser {
    review: Option<Review>,
    portable_requested: bool,
    confirm_cache: bool,
    settings_status: String,
    preview: DropPreview,
    archive: Archive,
    dir: PathBuf,
    history: Vec<Place>,
    pos: usize,
    trash: bool,
    bin: Vec<trash::TrashItem>,
    rows: Vec<Entry>,
    cache: HashMap<PathBuf, Vec<Entry>>,
    expanded: HashSet<PathBuf>,
    selected: HashSet<PathBuf>,
    anchor: Option<PathBuf>,
    cursor: Option<PathBuf>,
    locate_after_scan: Option<PathBuf>,
    manual_search_sort: bool,
    columns_visible: usize,
    page_items: usize,
    reveal_cursor: bool,
    focus_query: bool,
    focus_name: bool,
    query: String,
    searching: bool,
    pending: Option<Instant>,
    edit: bool,
    address: String,
    focus: bool,
    tx: Sender<Scan>,
    rx: Receiver<Scan>,
    stop: Arc<AtomicBool>,
    watch: Instant,
    mtime: Option<SystemTime>,
    revision: u64,
    version: u64,
    dialog: Option<Dialog>,
    #[cfg(any(windows, target_os = "linux"))]
    folder_default: Option<(bool, bool)>,
    draft: Prefs,
    input: String,
    extra: String,
    download_name: String,
    download_error: String,
    notice: String,
    paths: Vec<PathBuf>,
    level: i64,
    processes: bool,
    drag_icon: Option<(Entry, f64)>,
    drag: Option<Pos2>,
    drag_set: HashSet<PathBuf>,
    queue_drag: Option<u64>,
    reset_scroll: bool,
}
impl Drop for Browser {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}
impl Browser {
    fn new(dir: PathBuf, s: &Shared) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut b = Self {
            review: None,
            portable_requested: false,
            confirm_cache: false,
            settings_status: String::new(),
            archive: Archive::default(),
            dir: dir.clone(),
            history: vec![Place::Dir(dir)],
            pos: 0,
            trash: false,
            bin: vec![],
            rows: vec![],
            cache: HashMap::new(),
            expanded: HashSet::new(),
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            locate_after_scan: None,
            manual_search_sort: false,
            columns_visible: 1,
            page_items: 1,
            reveal_cursor: false,
            focus_query: false,
            focus_name: false,
            query: String::new(),
            searching: false,
            pending: None,
            edit: false,
            address: String::new(),
            focus: false,
            tx,
            rx,
            stop: Arc::default(),
            watch: Instant::now(),
            mtime: None,
            revision: s.queue.revision,
            version: s.version,
            dialog: None,
            #[cfg(any(windows, target_os = "linux"))]
            folder_default: None,
            draft: s.prefs.clone(),
            input: String::new(),
            extra: String::new(),
            download_name: String::new(),
            download_error: String::new(),
            notice: String::new(),
            paths: vec![],
            level: 6,
            processes: false,
            drag_icon: None,
            drag: None,
            drag_set: HashSet::new(),
            preview: DropPreview::default(),
            queue_drag: None,
            reset_scroll: true,
        };
        b.refresh(s);
        b
    }
    fn refresh(&mut self, s: &Shared) {
        self.stop.store(true, Relaxed);
        self.stop = Arc::default();
        (self.tx, self.rx) = mpsc::channel();
        self.watch = Instant::now();
        self.mtime = self.dir.metadata().and_then(|m| m.modified()).ok();
        self.revision = s.queue.revision;
        self.version = s.version;
        self.pending = None;
        let tx = self.tx.clone();
        self.searching = false;
        if self.trash {
            thread::spawn(move || {
                let _ = tx.send(match trash::os_limited::list() {
                    Ok(items) => Scan::Bin(items),
                    Err(e) => Scan::Error(e.to_string()),
                });
            });
        } else if !self.query.trim().is_empty() {
            self.searching = true;
            self.rows.clear();
            if !search_scope(&self.query).1 && s.catalog.needs_refresh() {
                s.index()
            }
            s.catalog.search(
                self.query.trim().trim_matches('"').to_lowercase(),
                self.dir.clone(),
                tx,
                self.stop.clone(),
                s.prefs.hidden,
            )
        } else {
            self.cache.clear();
            self.scan(&self.dir, s);
            if s.prefs.view == 2 {
                for p in &self.expanded {
                    self.scan(p, s)
                }
            }
        }
    }
    fn scan(&self, p: &Path, s: &Shared) {
        scan(
            p.to_owned(),
            s.prefs.hidden,
            self.tx.clone(),
            self.stop.clone(),
        )
    }
    fn rebuild(&mut self, s: &Shared) {
        if self.trash || !self.query.is_empty() {
            sort_rows(&mut self.rows, &s.prefs);
            // Stable partition preserves the chosen order within each scope.
            if !self.trash {
                let q = self.query.trim().trim_matches('"').to_lowercase();
                let relevance = if self.manual_search_sort {
                    ""
                } else {
                    search_scope(&q).0
                };
                if self.rows.len() > 1024 {
                    self.rows
                        .sort_by_cached_key(|e| search_rank(e, &self.dir, relevance));
                } else {
                    self.rows
                        .sort_by_key(|e| search_rank(e, &self.dir, relevance));
                }
            }
        } else {
            self.rows.clear();
            tree(
                &self.dir,
                &self.cache,
                &self.expanded,
                &s.prefs,
                0,
                &mut self.rows,
            )
        }
    }
    fn tick(&mut self, s: &Shared) {
        let changed =
            self.watch.elapsed().as_secs() >= 2 && !self.trash && self.query.is_empty() && {
                self.watch = Instant::now();
                self.dir.metadata().and_then(|m| m.modified()).ok() != self.mtime
            };
        if changed
            || self.version != s.version
            || self.revision != s.queue.revision
            || self.pending.is_some_and(|t| t.elapsed().as_millis() >= 160)
        {
            self.refresh(s)
        }
        let mut dirty = false;
        for msg in self.rx.try_iter().take(64) {
            match msg {
                Scan::Rows(root, list) => {
                    self.cache.insert(root, list);
                    dirty = true
                }
                Scan::Sizes(sizes) => {
                    if !sizes.is_empty() {
                        let update = |e: &mut Entry| {
                            if e.dir {
                                if let Some(n) = sizes.get(&e.path) {
                                    e.size = Some(*n);
                                }
                            }
                        };
                        // A size batch belongs to a single directory. Only a size
                        // sort can change order when a folder total arrives.
                        if let Some(list) = sizes
                            .keys()
                            .next()
                            .and_then(|p| p.parent())
                            .and_then(|p| self.cache.get_mut(p))
                        {
                            list.iter_mut().for_each(update);
                            if s.prefs.sort == 2 {
                                dirty = true;
                            } else if !dirty {
                                self.rows.iter_mut().for_each(update);
                            }
                        }
                    }
                }
                Scan::Results(mut r) => {
                    self.rows.append(&mut r);
                    dirty = true
                }
                Scan::CaughtUp | Scan::Done => self.searching = false,
                Scan::Error(e) => {
                    self.notice = e;
                    self.dialog = Some(Dialog::Notice);
                    self.searching = false
                }
                Scan::Bin(items) => {
                    self.bin = items;
                    self.rows = self
                        .bin
                        .iter()
                        .map(|i| {
                            let name = i.name.to_string_lossy().into_owned();
                            Entry {
                                info: Arc::new(EntryInfo {
                                    path: PathBuf::from(&i.id),
                                    key: name.to_lowercase(),
                                    name,
                                    dir: false,
                                    modified: i.time_deleted.max(0) as u64,
                                    kind: "Trash".into(),
                                }),
                                size: None,
                                depth: 0,
                            }
                        })
                        .collect();
                    dirty = true
                }
            }
        }
        if dirty {
            self.rebuild(s);
            if let Some(path) = self.locate_after_scan.take() {
                if let Some(i) = self.rows.iter().position(|e| e.path == path) {
                    self.select(i, Modifiers::NONE);
                    self.reveal_cursor = true;
                }
            }
            if !self.selected.is_empty() {
                let existing: HashSet<_> = self.rows.iter().map(|e| &e.path).collect();
                self.selected.retain(|p| existing.contains(p));
            }
        }
    }
    fn go(&mut self, place: Place, s: &Shared, append: bool) {
        if let Place::Dir(p) = &place {
            if !p.is_dir() {
                return self.info(format!("Folder unavailable\n{}", p.display()));
            }
            self.dir = p.clone();
        }
        if append && self.history[self.pos] != place {
            self.history.truncate(self.pos + 1);
            self.history.push(place.clone());
            self.pos += 1
        }
        self.locate_after_scan = None;
        self.manual_search_sort = false;
        self.trash = place == Place::Trash;
        self.expanded.clear();
        self.clear_selection();
        self.rows.clear();
        self.edit = false;
        self.query.clear();
        self.reset_scroll = true;
        self.refresh(s)
    }
    fn locate(&mut self, path: &Path, s: &Shared) {
        if let Some(parent) = path.parent() {
            self.visit(parent.to_owned(), s);
            if self.dir == parent && self.query.is_empty() {
                self.locate_after_scan = Some(path.to_owned());
            }
        }
    }
    fn visit(&mut self, p: PathBuf, s: &Shared) {
        self.go(Place::Dir(p), s, true)
    }
    fn step(&mut self, n: isize, s: &Shared) {
        let mut i = self.pos;
        while let Some(next) = i
            .checked_add_signed(n)
            .filter(|&v| v < self.history.len() && v != i)
        {
            i = next;
            if matches!(&self.history[i], Place::Dir(path) if !path.is_dir()) {
                continue;
            }
            self.pos = i;
            self.go(self.history[i].clone(), s, false);
            break;
        }
    }
    fn up(&mut self, s: &Shared) {
        if self.trash {
            self.step(-1, s)
        } else if let Some(p) = self.dir.parent() {
            self.visit(p.to_owned(), s)
        }
    }
    fn info(&mut self, t: impl ToString) {
        self.notice = t.to_string();
        self.dialog = Some(Dialog::Notice)
    }
    fn selected_paths(&self) -> Vec<PathBuf> {
        self.rows
            .iter()
            .filter(|r| self.selected.contains(&r.path))
            .map(|r| r.path.clone())
            .collect()
    }
    fn clear_selection(&mut self) {
        self.selected.clear();
        self.cursor = None;
        self.anchor = None;
        self.reveal_cursor = false;
    }
    fn cursor_index(&self) -> Option<usize> {
        self.cursor
            .as_ref()
            .and_then(|p| self.rows.iter().position(|e| &e.path == p))
            .or_else(|| {
                self.rows
                    .iter()
                    .position(|e| self.selected.contains(&e.path))
            })
    }
    fn select(&mut self, i: usize, mods: Modifiers) {
        self.cursor = Some(self.rows[i].path.clone());
        let p = self.rows[i].path.clone();
        if !mods.command && !mods.ctrl {
            self.selected.clear()
        }
        if mods.shift {
            let a = self
                .anchor
                .as_ref()
                .and_then(|p| self.rows.iter().position(|e| &e.path == p))
                .unwrap_or(i);
            for e in &self.rows[i.min(a)..=i.max(a)] {
                self.selected.insert(e.path.clone());
            }
        } else {
            if !self.selected.insert(p.clone()) {
                self.selected.remove(&p);
            }
            self.anchor = Some(p);
        }
    }
    fn toggle(&mut self, p: PathBuf, s: &Shared) {
        if !self.expanded.remove(&p) {
            self.expanded.insert(p.clone());
            if !self.cache.contains_key(&p) {
                self.scan(&p, s)
            }
        }
        self.rebuild(s)
    }
    fn sort(&mut self, i: usize, s: &mut Shared) {
        s.prefs.desc = if s.prefs.sort == i {
            !s.prefs.desc
        } else {
            i == 0 || i == 2
        };
        s.prefs.sort = i;
        self.manual_search_sort = !self.query.is_empty();
        self.rebuild(s);
        self.reset_scroll = true;
        s.save();
        self.version = s.version;
    }
}
impl Browser {
    fn open(&mut self, p: PathBuf, s: &Shared) {
        if p.is_dir() {
            self.visit(p, s)
        } else if ext(&p) == "zip" {
            match Archive::read(&p, self.dir.clone()) {
                Ok(a) => {
                    self.archive = a;
                    self.dialog = Some(Dialog::ArchiveView)
                }
                Err(e) => self.info(e),
            }
        } else if let Err(e) = reveal(&p) {
            self.info(e)
        }
    }
    fn ask(&mut self, d: Dialog, paths: Vec<PathBuf>) {
        #[cfg(windows)]
        if d == Dialog::Properties && !paths.is_empty() {
            let tx = self.tx.clone();
            thread::spawn(move || {
                if let Err(e) = native_properties(&paths) {
                    let _ = tx.send(Scan::Error(e.to_string()));
                }
            });
            return;
        }
        self.focus_name = matches!(d, Dialog::Rename | Dialog::Folder | Dialog::Text);
        self.input.clear();
        self.extra.clear();
        if d == Dialog::Download {
            self.download_name.clear();
            self.download_error.clear();
            self.extra = if self.trash {
                dirs::download_dir().unwrap_or_else(home)
            } else {
                self.dir.clone()
            }
            .display()
            .to_string();
        }
        self.level = 6;
        if let Some(p) = paths.first() {
            self.input = match d {
                Dialog::Rename => title(p),
                Dialog::Zip => unique(&p.with_extension("zip")).display().to_string(),
                Dialog::Extract => unique(&p.with_extension("")).display().to_string(),
                Dialog::CopyTo | Dialog::MoveTo => self.dir.display().to_string(),
                _ => String::new(),
            };
        }
        self.paths = paths;
        self.dialog = Some(d)
    }
    // An unchanged drag is a cancellation. Explicit Copy and Move commands
    // still run through normal validation and conflict resolution.
    fn drop_files(&mut self, s: &mut Shared, mut paths: Vec<PathBuf>, dest: PathBuf, moving: bool) {
        if paths.contains(&dest) {
            return;
        }
        if moving {
            paths.retain(|p| p.parent() != Some(dest.as_path()))
        }
        self.transfer(s, paths, dest, moving)
    }
    fn transfer(&mut self, s: &mut Shared, paths: Vec<PathBuf>, dest: PathBuf, moving: bool) {
        if paths.is_empty() {
            return;
        }
        if !dest.is_dir() {
            return self.info("Choose an existing folder");
        }
        if paths
            .iter()
            .any(|p| dest.starts_with(p) || moving && p.parent() == Some(&dest))
        {
            return self.info("Choose a different destination outside the selection.");
        }
        if paths.iter().any(|p| p.file_name().is_none()) {
            return self.info("Cannot transfer a filesystem root.");
        }
        let plan = Review::new(paths, dest, moving);
        if !plan.conflicts.is_empty() {
            self.review = Some(plan);
            self.dialog = Some(Dialog::Conflict);
            return;
        }
        Self::send(
            s,
            plan.items.into_iter().map(|i| i.from).collect(),
            plan.dest,
            moving,
        )
    }
    fn send(s: &mut Shared, paths: Vec<PathBuf>, dest: PathBuf, moving: bool) {
        let label = if paths.len() == 1 {
            title(&paths[0])
        } else {
            format!("{} items", paths.len())
        };
        s.queue.add(
            if moving {
                Work::Move(paths)
            } else {
                Work::Copy(paths)
            },
            dest,
            label,
        );
    }
    fn paste(&mut self, s: &mut Shared, to: PathBuf) {
        if let Some((paths, moving)) = s.read_clipboard() {
            self.transfer(s, paths, to, moving);
            if moving {
                s.clip = None
            }
        }
    }
    fn bin_items(&self) -> Vec<trash::TrashItem> {
        self.bin
            .iter()
            .filter(|t| self.selected.contains(Path::new(&t.id)))
            .cloned()
            .collect()
    }

    // Preserve both files until the incoming name has been committed.
    fn replace_rename(&mut self, s: &mut Shared, expected: [FileStamp; 2], keep: bool) -> Res {
        let src = &self.paths[0];
        let dst = &self.paths[1];
        if regular_pair(src, dst) != Some(expected) {
            return Err("Files changed. Please rename again.".into());
        }
        let backup = replace_file(dst, expected[1], keep, || {
            if file_stamp(src) != Some(expected[0]) {
                return Err("Source changed during rename.".into());
            }
            rename(src, dst)
        })?;
        s.queue.remember(vec![(src.clone(), dst.clone())]);
        s.queue
            .changed(if keep { "Rename other" } else { "Replace" }, dst.clone());
        if let Some(backup) = backup {
            return Err(format!(
                "Renamed successfully. Could not trash the previous file. Check {}.",
                backup.display()
            )
            .into());
        }
        Ok(())
    }
    // Dispatch validated dialog actions here. Form layout belongs in interface.
    fn submit(&mut self, d: Dialog, s: &mut Shared, ctx: &Context) -> Res {
        use Dialog::*;
        let name = self.input.trim();
        let dest = PathBuf::from(name);
        let ps = std::mem::take(&mut self.paths);
        match d {
            #[cfg(any(windows, target_os = "linux"))]
            Format(target, second) => {
                if s.mount.is_some()
                    || !s.queue.jobs.is_empty()
                    || s.queue.picker.is_some()
                    || s.mail.is_some()
                {
                    return Err(
                        "Finish or cancel active processes before formatting a drive.".into(),
                    );
                }
                if !second {
                    self.ask(Format(target, true), vec![]);
                } else {
                    if !target.matches(name) {
                        return Err("Device name did not match. No changes were made.".into());
                    }
                    let result = target.show();
                    s.drives = Shared::list_drives();
                    s.version += 1;
                    result?;
                }
            }
            Clear => s.queue.clear_history()?,
            Bulk => {
                let plan = bulk_plan(&ps, name)?;
                bulk_apply(&plan)?;
                s.queue.remember(plan);
                s.queue.changed("Bulk rename", self.dir.clone())
            }
            Crypt => {
                let src = &ps[0];
                let decrypt = ext(src) == "novaenc";
                let path = unique(&if decrypt {
                    src.with_extension("")
                } else {
                    src.with_file_name(format!("{}.novaenc", title(src)))
                });
                let key = zeroize::Zeroizing::new(std::mem::take(&mut self.input));
                if key.is_empty() {
                    return Err("Enter a password".into());
                }
                s.queue.add(
                    Work::Crypt(src.clone(), key, decrypt),
                    path.clone(),
                    title(&path),
                )
            }
            Settings => {
                if self.portable_requested && PORTABLE.get().is_none() {
                    enable_portable(&self.draft)?;
                    self.portable_requested = false;
                    self.info("Portable mode is ready. Restart Nova to switch to NovaData.");
                }
                #[cfg(any(windows, target_os = "linux"))]
                if let Some((before, want)) = self.folder_default {
                    if before != want {
                        folder_handler::apply(want)?;
                    }
                }
                self.draft.pins = s.prefs.pins.clone();
                self.draft.view = s.prefs.view;
                self.draft.sort = s.prefs.sort;
                self.draft.desc = s.prefs.desc;
                s.prefs = self.draft.clone();
                skin(ctx, s.prefs.theme);
                s.save()
            }
            Download => {
                let folder = Path::new(self.extra.trim());
                let path = requested_download(name, &self.download_name, folder)?;
                if occupied(&path) {
                    let stamp = if s.queue.jobs.iter().any(|j| j.path == path) {
                        None
                    } else {
                        file_stamp(&path)
                    };
                    self.paths = vec![path];
                    self.input = name.to_owned();
                    self.dialog = Some(NewConflict(true, stamp));
                } else {
                    s.queue.queue_destination(name.to_owned(), &path)?
                }
            }
            Rename | RenameCollision(_) => {
                let p = &ps[0];
                let q = if d == Rename {
                    local_child(p.parent().ok_or("No parent folder")?, name)?
                } else {
                    unique(&ps[1])
                };
                if p != &q {
                    if d == Rename && (q.try_exists()? || q.is_symlink()) {
                        let stamps = regular_pair(p, &q);
                        self.ask(RenameCollision(stamps), vec![p.clone(), q]);
                        return Ok(());
                    }
                    rename(p, &q)?;
                    s.queue.remember(vec![(p.clone(), q.clone())]);
                    s.queue.changed("Rename", q)
                }
            }
            Folder | Text => {
                let p = local_child(&self.dir, name)?;
                if occupied(&p) {
                    self.extra = if d == Folder { "folder" } else { "text" }.into();
                    self.dialog = Some(NewConflict(
                        false,
                        if d == Text { file_stamp(&p) } else { None },
                    ));
                    self.paths = vec![p];
                    return Ok(());
                }
                if d == Folder {
                    fs::create_dir(&p)?
                } else {
                    File::create_new(&p)?;
                }
                s.queue.changed("Create", p)
            }
            Delete => {
                if ps.iter().any(|p| p.parent().is_none()) {
                    return Err("Cannot delete a root folder".into());
                }
                s.queue.add(
                    Work::Delete(ps.clone()),
                    self.dir.clone(),
                    format!("{} items", ps.len()),
                )
            }
            Purge => {
                let items: Vec<_> = self
                    .bin
                    .iter()
                    .filter(|item| ps.contains(&PathBuf::from(&item.id)))
                    .cloned()
                    .collect();
                if !self.trash || items.is_empty() || items.len() != ps.len() {
                    return Err("Trash selection changed. Select the items again.".into());
                }
                s.queue.add(
                    Work::Purge(items),
                    self.dir.clone(),
                    format!("{} items", ps.len()),
                )
            }
            Empty => s.queue.add(
                Work::Purge(self.bin.clone()),
                self.dir.clone(),
                format!("{} items", self.bin.len()),
            ),
            Zip => s
                .queue
                .add(Work::Zip(ps, self.level), dest.clone(), title(&dest)),
            Extract => s.queue.add(
                Work::Extract(ps[0].clone(), false),
                dest.clone(),
                title(&dest),
            ),
            #[cfg(target_os = "linux")]
            Mount(_) => s.device_task(move || request_mount(dest))?,
            Server => {
                #[cfg(target_os = "linux")]
                if name.contains("://") {
                    desktop::validate(name)?;
                    return s.desktop_task("--nova-connect", dest);
                }
                if !dest.is_dir() {
                    return Err("Enter an accessible network share.".into());
                }
                if !s.prefs.pins.contains(&dest) {
                    s.prefs.pins.push(dest.clone());
                    s.save()
                }
                self.visit(dest, s)
            }
            CopyTo | MoveTo => self.transfer(s, ps, dest, d == MoveTo),
            Conflict => {}
            NewConflict(download, _) => {
                if download {
                    s.queue.queue_destination(name.to_owned(), &ps[0])?
                } else {
                    let new = unique(&ps[0]);
                    if self.extra == "folder" {
                        fs::create_dir(&new)?
                    } else {
                        File::create_new(&new)?;
                    }
                    s.queue.changed("Create", new)
                }
            }
            _ => {}
        }
        Ok(())
    }
}

// 04  Downloads and shared job engine ════════════════════════════════════════
use downloads::{download, download_path};
mod downloads {
    use super::*;
    pub(super) fn download_path(link: &str, folder: &Path) -> Res<PathBuf> {
        let url = reqwest::Url::parse(link)?;
        if !matches!(url.scheme(), "https" | "http") || !folder.is_dir() {
            return Err("Enter an HTTP(S) link and an existing destination folder.".into());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("Use a link without embedded credentials.".into());
        }
        let name = url
            .path_segments()
            .and_then(|mut it| it.next_back())
            .filter(|s| !s.is_empty())
            .unwrap_or("download");
        let decoded = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
        child(folder, &decoded).or_else(|_| child(folder, "download"))
    }
    pub(super) fn download(url: &str, dest: &Path, m: &Meter, rate: &Rate, lanes: usize) -> Res {
        use reqwest::{blocking::Client, header::*};
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(86400))
            .redirect(reqwest::redirect::Policy::custom(|r| {
                let url = r.url();
                if r.previous().len() >= 10
                    || !matches!(url.scheme(), "http" | "https")
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || (url.scheme() == "http"
                        && r.previous()
                            .last()
                            .is_some_and(|prev| prev.scheme() == "https"))
                {
                    r.error("Unsafe or excessive download redirect")
                } else {
                    r.follow()
                }
            }))
            .user_agent(concat!("Nova/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let res = client
            .get(url)
            .header(ACCEPT_ENCODING, "identity")
            .send()?
            .error_for_status()?;
        if res.status().as_u16() != 200 {
            return Err("Expected a complete file response".into());
        }
        let length = res.content_length();
        let total = length.unwrap_or(0);
        check_space(dest.parent().ok_or("Missing download folder")?, total)?;
        m.total.store(total, Relaxed);
        let tag = res
            .headers()
            .get(ETAG)
            .and_then(|h| h.to_str().ok())
            .filter(|h| h.starts_with('"') && h.ends_with('"'))
            .map(str::to_owned);
        let split = lanes > 1
            && total >= 8 * 1024 * 1024
            && tag.is_some()
            && res
                .headers()
                .get(ACCEPT_RANGES)
                .is_some_and(|h| h == "bytes")
            && !res.headers().contains_key(CONTENT_ENCODING);
        staged(dest, |mut file, tmp| {
            #[cfg(windows)]
            windows_zone::write(tmp, b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
            if split {
                let tag = tag.unwrap();
                let step = total.div_ceil(lanes as u64);
                let ok = thread::scope(|scope| {
                    let mut workers = vec![];
                    for i in 0..lanes as u64 {
                        let start = i * step;
                        let end = ((i + 1) * step).min(total) - 1;
                        let request = client
                            .get(res.url().clone())
                            .header(ACCEPT_ENCODING, "identity")
                            .header(RANGE, format!("bytes={start}-{end}"))
                            .header(IF_RANGE, &tag);
                        let expected = tag.clone();
                        workers.push(scope.spawn(move || -> Res {
                            let r = request.send()?;
                            let range = format!("bytes {start}-{end}/{total}");
                            if r.status().as_u16() != 206
                                || r.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok())
                                    != Some(&range)
                                || r.headers().get(ETAG).and_then(|v| v.to_str().ok())
                                    != Some(&expected)
                                || r.headers().contains_key(CONTENT_ENCODING)
                            {
                                return Err("Range unavailable".into());
                            }
                            let mut f = OpenOptions::new().write(true).open(tmp)?;
                            f.seek(SeekFrom::Start(start))?;
                            if pump(r.take(end - start + 1), f, m, Some(rate))? != end - start + 1 {
                                return Err("Incomplete range".into());
                            }
                            Ok(())
                        }));
                    }
                    workers
                        .into_iter()
                        .map(|w| matches!(w.join(), Ok(Ok(()))))
                        .fold(true, |a, b| a & b)
                });
                if ok {
                    m.check()?;
                    file.sync_all()?;
                    return Ok(());
                }
                m.check()?;
                m.done.store(0, Relaxed);
                file.set_len(0)?;
            }
            let n = pump(res, &mut file, m, Some(rate))?;
            if length.is_some_and(|v| n != v) {
                return Err("Incomplete download".into());
            }
            file.sync_all()?;
            Ok(())
        })
    }
}
// ── Transfer engine. Queue order is shared by every viewport. ───────────────
#[derive(Clone)]
enum Work {
    Member(PathBuf, usize, PathBuf),
    Crypt(PathBuf, zeroize::Zeroizing<String>, bool),
    Pdf(Vec<PathBuf>),
    Merge(Vec<PathBuf>),
    Download(String),
    ReplaceDownload(String, FileStamp, bool),
    Reviewed(Vec<Clash>, bool),
    Copy(Vec<PathBuf>),
    Move(Vec<PathBuf>),
    Zip(Vec<PathBuf>, i64),
    Extract(PathBuf, bool),
    Trash(Vec<PathBuf>),
    Delete(Vec<PathBuf>),
    Hash(Vec<PathBuf>),
    Restore(Vec<trash::TrashItem>),
    Purge(Vec<trash::TrashItem>),
    Convert(PathBuf),
    Duplicates(Vec<PathBuf>),
}
impl Work {
    fn kind(&self) -> &'static str {
        match self {
            Self::Member(..) => "Extract",
            Self::Crypt(_, _, true) => "Decrypt",
            Self::Crypt(..) => "Encrypt",
            Self::Pdf(_) => "Save as PDF",
            Self::Merge(_) => "Merge",
            Self::Download(_) | Self::ReplaceDownload(..) => "Download",
            Self::Reviewed(_, true) => "Move",
            Self::Reviewed(_, false) => "Copy",
            Self::Copy(_) => "Copy",
            Self::Move(_) => "Move",
            Self::Zip(..) => "Compress",
            Self::Extract(..) => "Extract",
            Self::Trash(_) => "Trash",
            Self::Delete(_) => "Delete",
            Self::Hash(_) => "SHA-256",
            Self::Restore(_) => "Restore",
            Self::Purge(_) => "Delete permanently",
            Self::Convert(_) => "Convert",
            Self::Duplicates(_) => "Duplicates",
        }
    }
}
#[derive(Default)]
struct Meter {
    done: AtomicU64,
    total: AtomicU64,
    pause: AtomicBool,
    cancel: AtomicBool,
}
impl Meter {
    fn check(&self) -> Res {
        loop {
            if self.cancel.load(Relaxed) {
                return Err("Canceled".into());
            }
            if !self.pause.load(Relaxed) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(70));
        }
    }
    fn add(&self, n: u64) {
        self.done.fetch_add(n, Relaxed);
    }
}
#[derive(Default)]
struct Rate {
    cap: AtomicU64,
    next: Mutex<Option<Instant>>,
}
impl Rate {
    fn take(&self, n: usize, m: &Meter) -> Res {
        let cap = self.cap.load(Relaxed);
        if cap == 0 {
            return Ok(());
        }
        let at = {
            let mut lock = self.next.lock().unwrap();
            let t = Instant::now();
            let start = lock.unwrap_or(t).max(t);
            *lock = Some(start + Duration::from_secs_f64(n as f64 / cap as f64));
            start
        };
        while Instant::now() < at {
            m.check()?;
            thread::sleep(
                at.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50)),
            );
        }
        Ok(())
    }
}
fn pump(mut r: impl Read, mut w: impl Write, m: &Meter, rate: Option<&Rate>) -> Res<u64> {
    let mut buf = vec![0; 65536];
    let mut total = 0;
    loop {
        m.check()?;
        let n = match r.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        m.check()?;
        if n == 0 {
            break;
        }
        if let Some(rate) = rate {
            rate.take(n, m)?
        }
        w.write_all(&buf[..n])?;
        m.add(n as u64);
        total += n as u64;
    }
    Ok(total)
}
// The no-replace fast path stays atomic. Only EXDEV enters copy/verify/commit.
fn relocate(src: &Path, dst: &Path, m: &Meter) -> Res {
    m.check()?;
    #[cfg(not(target_os = "linux"))]
    {
        rename(src, dst)
    }
    #[cfg(target_os = "linux")]
    {
        match rename(src, dst) {
            Err(e) if e.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::XDEV) => {
                cross_move(src, dst, m)
            }
            r => r,
        }
    }
}
#[cfg(target_os = "linux")]
fn cross_move(src: &Path, dst: &Path, m: &Meter) -> Res {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    #[derive(PartialEq)]
    struct Stamp(u64, u64, u64, i64, i64, i64, i64, u32);
    fn stamp(p: &Path) -> Res<Stamp> {
        let f = p.symlink_metadata()?;
        if !(f.is_file() || f.is_dir()) {
            return Err("Cross-device moves exclude links and special files.".into());
        }
        Ok(Stamp(
            f.dev(),
            f.ino(),
            f.len(),
            f.mtime(),
            f.mtime_nsec(),
            f.ctime(),
            f.ctime_nsec(),
            f.mode(),
        ))
    }
    fn snapshot(root: &Path, m: &Meter) -> Res<HashMap<PathBuf, Stamp>> {
        let device = root.symlink_metadata()?.dev();
        let mut map = HashMap::new();
        for e in WalkDir::new(root)
            .follow_root_links(false)
            .follow_links(false)
        {
            m.check()?;
            let e = e?;
            let t = stamp(e.path())?;
            if t.0 != device {
                return Err("Move contains another mounted filesystem.".into());
            }
            map.insert(e.path().strip_prefix(root)?.to_owned(), t);
        }
        Ok(map)
    }
    let parent = dst.parent().ok_or("Missing destination")?;
    if parent.canonicalize()?.starts_with(src.canonicalize()?) {
        return Err("Cannot move a folder into itself.".into());
    }
    let before = snapshot(src, m)?;
    let tmp = parent.join(format!(
        ".nova-move-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::DirBuilder::new().mode(0o700).create(&tmp)?;
    let payload = tmp.join("payload");
    let join = |base: &Path, rel: &Path| {
        if rel.as_os_str().is_empty() {
            base.to_owned()
        } else {
            base.join(rel)
        }
    };
    let result = (|| -> Res {
        copy_item(src, &payload, m)?;
        for (rel, original) in &before {
            m.check()?;
            let a = join(src, rel);
            let b = join(&payload, rel);
            if stamp(&a)? != *original {
                return Err("Source changed during the move.".into());
            }
            if a.is_file() {
                File::open(&b)?.sync_all()?;
                if digest(&a, m)? != digest(&b, m)? {
                    return Err("Verification failed. Original retained.".into());
                }
            } else if !b.is_dir() {
                return Err("Incomplete folder copy.".into());
            }
        }
        if snapshot(src, m)? != before {
            return Err("Source changed during verification.".into());
        }
        m.check()?;
        rename(&payload, dst)?;
        File::open(parent)?.sync_all()?;
        // Once published, never roll back the verified copy. Delete only known entries
        // from the bottom up. A new child prevents rmdir instead of being deleted.
        let mut paths: Vec<_> = before.into_iter().collect();
        paths.sort_unstable_by_key(|(p, _)| std::cmp::Reverse(p.components().count()));
        for (rel, original) in paths {
            let path = join(src, &rel);
            let now = stamp(&path)?;
            if now.0 != original.0 || now.1 != original.1 {
                return Err("Source replaced. Both copies retained.".into());
            }
            if path.is_dir() {
                fs::remove_dir(&path)?
            } else if now == original {
                fs::remove_file(&path)?
            } else {
                return Err("Source changed. Both copies retained.".into());
            }
        }
        Ok(())
    })();
    if payload.is_dir() {
        let _ = fs::remove_dir_all(payload);
    } else {
        let _ = fs::remove_file(payload);
    }
    let _ = fs::remove_dir(tmp);
    result.map_err(|e| {
        if dst.exists() {
            format!("Check both locations before retrying. {e}").into()
        } else {
            e
        }
    })
}

fn run(w: Work, dst: &Path, m: &Meter, rate: &Rate, lanes: usize) -> Res<(String, Moves)> {
    m.check()?;
    let mut note = String::new();
    let mut moves = vec![];
    match &w {
        Work::Member(src, i, name) => {
            let mut archive = zip::ZipArchive::new(File::open(src)?)?;
            let member = archive.by_index(*i)?;
            if member.enclosed_name().as_ref() != Some(name) || member.is_symlink() {
                return Err("The archive changed".into());
            }
            let size = member.size();
            m.total.store(size, Relaxed);
            check_space(dst.parent().ok_or("Missing destination")?, size)?;
            staged(dst, |file, _temp| {
                #[cfg(windows)]
                windows_zone::write(_temp, &windows_zone::read(src)?)?;
                if pump(member.take(size.saturating_add(1)), file, m, None)? != size {
                    return Err("Bad archive length".into());
                }
                Ok(())
            })?
        }
        Work::Crypt(src, pass, decrypt) => crypt(src, dst, pass, *decrypt, m)?,
        Work::Pdf(ps) => pdf_images(ps, dst, m)?,
        Work::Merge(ps) => staged(dst, |mut f, _| {
            for (i, path) in ps.iter().enumerate() {
                if i > 0 {
                    f.write_all(b"\n")?
                }
                pump(File::open(path)?, &mut f, m, None)?;
            }
            Ok(())
        })?,
        Work::Download(url) => download(url, dst, m, rate, lanes)?,
        Work::ReplaceDownload(link, expected, keep) => {
            let ready = unique(&dst.with_file_name(format!(
                ".nova-incoming-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            )));
            if ready == dst || file_stamp(dst) != Some(*expected) {
                return Err("Destination changed. Please download again.".into());
            }
            download(link, &ready, m, rate, lanes)?;
            if let Some(p) = replace_ready(&ready, dst, *expected, *keep)? {
                note = format!("Previous file kept at {}", p.display());
            }
        }
        Work::Reviewed(items, moving) => {
            check_transfer_space(items.iter().map(|i| &i.from), dst, *moving, m)?;
            return reviewed(items, *moving, m);
        }
        Work::Copy(paths) | Work::Move(paths) => {
            check_transfer_space(paths.iter(), dst, matches!(w, Work::Move(_)), m)?;
            for p in paths {
                m.check()?;
                let to =
                    unique(&dst.join(p.file_name().ok_or("Cannot transfer a filesystem root")?));
                if matches!(w, Work::Move(_)) {
                    relocate(p, &to, m)?;
                    moves.push((p.clone(), to));
                } else {
                    copy_item(p, &to, m)?
                }
            }
        }
        Work::Zip(src, level) => compress(src, dst, *level, m)?,
        Work::Extract(src, auto) => extract(src, dst, *auto, m)?,
        Work::Trash(ps) => {
            trash::delete_all(ps)?;
        }
        Work::Restore(items) => trash::os_limited::restore_all(items.clone())?,
        Work::Purge(items) => trash::os_limited::purge_all(items.clone())?,
        Work::Delete(ps) => {
            for p in ps {
                m.check()?;
                if p.is_dir() && !p.is_symlink() {
                    fs::remove_dir_all(p)?
                } else {
                    fs::remove_file(p)?
                }
            }
        }
        Work::Convert(src) => {
            let img = image::open(src)?;
            staged(dst, |mut f, _| {
                img.write_to(&mut f, image::ImageFormat::from_path(dst)?)?;
                Ok(())
            })?
        }
        Work::Hash(ps) => {
            let mut hashes = vec![];
            for p in ps {
                let h = digest(p, m)?;
                note += &format!("{}\n{h}\n", p.display());
                hashes.push(h);
            }
            if hashes.len() > 1 {
                note += if hashes.windows(2).all(|v| v[0] == v[1]) {
                    "Identical contents"
                } else {
                    "Contents differ"
                }
            }
        }
        Work::Duplicates(ps) => {
            let mut groups: HashMap<u64, Vec<PathBuf>> = HashMap::new();
            for p in ps {
                for d in WalkDir::new(p) {
                    m.check()?;
                    let d = d?;
                    if d.file_type().is_file() {
                        groups
                            .entry(d.metadata()?.len())
                            .or_default()
                            .push(d.into_path());
                    }
                }
            }
            for group in groups.values_mut().filter(|g| g.len() > 1) {
                group.sort_unstable();
                group.dedup();
                if group.len() < 2 {
                    continue;
                }
                let mut seen = HashMap::new();
                for p in group {
                    let hash = digest(p, m)?;
                    if let Some(first) = seen.get(&hash) {
                        note += &format!("{}\n{}\n\n", first, p.display())
                    } else {
                        seen.insert(hash, p.display().to_string());
                    }
                }
            }
            if note.is_empty() {
                note = "No duplicates found".into();
            }
        }
    }
    Ok((note, moves))
}
#[derive(Serialize, Deserialize, Clone)]
struct Record {
    kind: String,
    name: String,
    dest: PathBuf,
    status: String,
    when: u64,
    bytes: u64,
    note: String,
}
struct Job {
    id: u64,
    work: Work,
    path: PathBuf,
    name: String,
    m: Arc<Meter>,
    start: Option<Instant>,
}
struct Finished(u64, Res<(String, Moves)>);
// ── Shared job scheduler, reversible moves and finished records ─────────────
struct Queue {
    picker: Option<SaveRequest>,
    retry: HashMap<(PathBuf, u64), String>,
    jobs: Vec<Job>,
    past: Vec<Record>,
    counter: u64,
    rate: Arc<Rate>,
    tx: Sender<Finished>,
    rx: Receiver<Finished>,
    undo: Vec<Moves>,
    redo: Vec<Moves>,
    revision: u64,
    message: String,
}
impl Queue {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            picker: None,
            retry: HashMap::new(),
            jobs: vec![],
            past: load("history.json"),
            counter: 0,
            rate: Arc::default(),
            tx,
            rx,
            undo: vec![],
            redo: vec![],
            revision: 0,
            message: String::new(),
        }
    }
    fn add(&mut self, w: Work, path: PathBuf, name: String) {
        self.counter += 1;
        self.jobs.push(Job {
            id: self.counter,
            work: w,
            path,
            name,
            m: Arc::default(),
            start: None,
        });
    }
    fn record(&mut self, r: Record) {
        self.past.insert(0, r);
        self.revision += 1;
        self.persist_history();
    }
    fn clear_history(&mut self) -> Res {
        save("history.json", &Vec::<Record>::new())?;
        self.past.clear();
        self.retry.clear();
        Ok(())
    }
    fn persist_history(&mut self) {
        if let Err(e) = save("history.json", &self.past) {
            self.message = e.to_string()
        }
    }
    fn changed(&mut self, kind: &str, p: PathBuf) {
        self.record(Record {
            kind: kind.into(),
            name: title(&p),
            dest: p,
            status: "Complete".into(),
            when: now(),
            bytes: 0,
            note: String::new(),
        })
    }
    fn remember(&mut self, m: Moves) {
        if !m.is_empty() {
            self.undo.push(m);
            self.redo.clear()
        }
    }
    fn reverse(&mut self, redo: bool) -> Res {
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let Some(list) = from.last() else {
            return Ok(());
        };
        for (a, b) in list {
            if !b.try_exists()? || a.try_exists()? || a.is_symlink() {
                return Err("Paths changed. Undo would cause a conflict.".into());
            }
        }
        let back: Moves = list
            .iter()
            .rev()
            .map(|(a, b)| (b.clone(), a.clone()))
            .collect();
        bulk_apply(&back)?;
        let p = back[0].1.clone();
        from.pop();
        to.push(back);
        self.changed(if redo { "Redo" } else { "Undo" }, p);
        Ok(())
    }
    fn tick(&mut self, p: &Prefs) {
        self.finish_picker();
        self.rate.cap.store(p.cap as u64 * 1048576, Relaxed);
        let mut completed = Vec::new();
        while let Ok(Finished(id, result)) = self.rx.try_recv() {
            if let Some(i) = self.jobs.iter().position(|j| j.id == id) {
                let j = self.jobs.remove(i);
                let (status, note) = match result {
                    Ok((n, moves)) => {
                        self.remember(moves);
                        ("Complete", n)
                    }
                    Err(e) => {
                        if e.to_string() == "Canceled" {
                            ("Canceled", String::new())
                        } else {
                            (
                                "Failed",
                                if let Some(http) = e.downcast_ref::<reqwest::Error>() {
                                    format!(
                                        "HTTP transfer failed ({})",
                                        http.status().map(|s| s.to_string()).unwrap_or_else(|| {
                                            if http.is_timeout() {
                                                "timeout".into()
                                            } else {
                                                "connection or response error".into()
                                            }
                                        })
                                    )
                                } else {
                                    e.to_string()
                                },
                            )
                        }
                    }
                };
                if !note.is_empty() {
                    self.message = format!("{} · {}\n{}", j.work.kind(), j.name, note);
                }
                let when = now();
                if status != "Complete" {
                    if let Work::Download(url) = &j.work {
                        self.retry.insert((j.path.clone(), when), url.clone());
                    }
                }
                completed.push(Record {
                    kind: j.work.kind().into(),
                    name: j.name,
                    dest: j.path,
                    status: status.into(),
                    when,
                    bytes: j.m.done.load(Relaxed),
                    note,
                });
            }
        }
        if !completed.is_empty() {
            self.revision += completed.len() as u64;
            self.past.splice(0..0, completed.into_iter().rev());
            self.persist_history();
        }
        let mut downloads = 0;
        let mut file = false;
        for j in &self.jobs {
            if j.start.is_some() {
                if matches!(j.work, Work::Download(_) | Work::ReplaceDownload(..)) {
                    downloads += 1
                } else {
                    file = true
                }
            }
        }
        for j in &mut self.jobs {
            if j.start.is_some() {
                continue;
            }
            if j.m.cancel.load(Relaxed) {
                j.start = Some(Instant::now());
                let _ = self.tx.send(Finished(j.id, Err("Canceled".into())));
                continue;
            }
            if j.m.pause.load(Relaxed) {
                continue;
            }
            if matches!(j.work, Work::Download(_) | Work::ReplaceDownload(..)) {
                if downloads >= p.limit.max(1) {
                    continue;
                }
                downloads += 1
            } else if file {
                continue;
            } else {
                file = true
            }
            j.start = Some(Instant::now());
            let (id, w, d, m, r, tx, lanes) = (
                j.id,
                j.work.clone(),
                j.path.clone(),
                j.m.clone(),
                self.rate.clone(),
                self.tx.clone(),
                p.lanes.clamp(1, 4),
            );
            thread::spawn(move || {
                let result = std::panic::catch_unwind(|| run(w, &d, &m, &r, lanes))
                    .unwrap_or_else(|_| Err("Worker interrupted".into()));
                let _ = tx.send(Finished(id, result));
            });
        }
    }
}

// 05  Safety, integrity and persistence ══════════════════════════════════════

use safety::{
    child, crypt, data, digest, ext, home, load, local_child, now, regular, rename, save, staged,
    title, unique,
};
mod safety {
    use super::*;
    // ── Path validation, settings storage and safe file publication ────────────
    pub(super) fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
    pub(super) fn home() -> PathBuf {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
    }
    pub(super) fn title(p: &Path) -> String {
        p.file_name()
            .unwrap_or(p.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
    pub(super) fn ext(p: &Path) -> String {
        p.extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    }
    pub(super) fn data(name: &str) -> PathBuf {
        if let Some(dir) = PORTABLE.get() {
            return dir.join(name);
        }
        dirs::data_local_dir()
            .unwrap_or_else(home)
            .join("NovaRust")
            .join(name)
    }
    pub(super) fn load<T: serde::de::DeserializeOwned + Default>(name: &str) -> T {
        fs::read(data(name))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub(super) fn save(name: &str, v: &impl Serialize) -> Res {
        let path = data(name);
        fs::create_dir_all(path.parent().unwrap())?;
        let temp = path.with_extension(format!(
            "{}-{}.tmp",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let output = options.open(&temp)?;
        // Stream large catalogs and histories to avoid a second full-size copy.
        let temp = Temp(temp);
        {
            let mut writer = std::io::BufWriter::with_capacity(64 * 1024, output);
            serde_json::to_writer(&mut writer, v)?;
            writer.flush()?;
        }
        fs::rename(&temp.0, path)?;
        Ok(())
    }
    // Locally typed names can use Unix punctuation. Untrusted archives and URLs
    // still use the stricter portable validator below.
    pub(super) fn local_child(parent: &Path, name: &str) -> Res<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            if matches!(name, "" | "." | "..")
                || name.contains('/')
                || name.chars().any(char::is_control)
            {
                return Err("Enter one valid filename.".into());
            }
            Ok(parent.join(name))
        }
        #[cfg(not(target_os = "linux"))]
        child(parent, name)
    }
    pub(super) fn child(parent: &Path, name: &str) -> Res<PathBuf> {
        let stem = name
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(
                &stem[3..],
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            ))
        {
            return Err("Reserved Windows file name".into());
        }
        if name.trim().is_empty()
            || name.ends_with([' ', '.'])
            || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            || name.chars().any(char::is_control)
        {
            return Err("Enter a single valid file name.".into());
        }
        Ok(parent.join(name))
    }
    pub(super) fn unique(path: &Path) -> PathBuf {
        if path.file_name().is_none() || fs::symlink_metadata(path).is_err() {
            return path.to_owned();
        }
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let suffix = path
            .extension()
            .map(|x| format!(".{}", x.to_string_lossy()))
            .unwrap_or_default();
        for i in 2.. {
            let p = path.with_file_name(format!("{stem} ({i}){suffix}"));
            if fs::symlink_metadata(&p).is_err() {
                return p;
            }
        }
        unreachable!()
    }
    // Publish a completed sibling file atomically without replacing an existing name.
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    // Publish complete directory trees only. Never clean up a pre-existing destination.
    pub(super) fn staged_tree(dest: &Path, m: &Meter, build: impl FnOnce(&Path) -> Res) -> Res {
        m.check()?;
        if dest.try_exists()? || dest.is_symlink() {
            return Err("Destination exists".into());
        }
        let tmp = dest.with_file_name(format!(
            ".nova-{}-{}.part",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&tmp)?;
        let result = build(&tmp)
            .and_then(|_| m.check())
            .and_then(|_| rename(&tmp, dest));
        if result.is_err() {
            let _ = fs::remove_dir_all(&tmp);
        }
        result
    }
    pub(super) fn staged(dest: &Path, write: impl FnOnce(File, &Path) -> Res) -> Res {
        if dest.try_exists()? {
            return Err("Destination exists".into());
        }
        let path = dest.with_file_name(format!(
            ".nova-{}-{}.part",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let f = File::create_new(&path)?;
        let tmp = Temp(path);
        write(f, &tmp.0)?;
        #[cfg(windows)]
        move_new(&tmp.0, dest)?;
        #[cfg(target_os = "linux")]
        rename(&tmp.0, dest)?;
        #[cfg(not(any(windows, target_os = "linux")))]
        fs::hard_link(&tmp.0, dest)
            .map_err(|e| format!("Cannot publish without overwriting on this filesystem: {e}"))?;
        Ok(())
    }
    pub(super) fn regular(p: &Path) -> Res {
        let meta = p.symlink_metadata()?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err("Skipped a Windows reparse point".into());
            }
        }
        if !meta.is_dir() && !meta.is_file() {
            return Err("Links and special files are excluded".into());
        }
        Ok(())
    }
    #[cfg(windows)]
    fn move_new(src: &Path, dst: &Path) -> Res {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileW(from: *const u16, to: *const u16) -> i32;
        }
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
        let (a, b) = (wide(src), wide(dst));
        // SAFETY: Both buffers are NUL terminated and live through this synchronous call.
        if unsafe { MoveFileW(a.as_ptr(), b.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
    pub(super) fn rename(src: &Path, dst: &Path) -> Res {
        if dst.try_exists()? || dst.is_symlink() {
            return Err("That name is already taken".into());
        }
        #[cfg(windows)]
        move_new(src, dst)?;
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{renameat_with, RenameFlags, CWD};
            renameat_with(CWD, src, CWD, dst, RenameFlags::NOREPLACE)?;
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        fs::rename(src, dst)?;
        Ok(())
    }
    pub(super) fn digest(p: &Path, m: &Meter) -> Res<String> {
        let mut hash = Sha256::new();
        pump(File::open(p)?, &mut hash, m, None)?;
        Ok(format!("{:x}", hash.finalize()))
    }
    // ── File utilities. NOVAENC1 preserves the Python edition's envelope. ───────
    pub(super) fn crypt(src: &Path, dst: &Path, password: &str, decrypt: bool, m: &Meter) -> Res {
        use aes_gcm::{
            aead::{rand_core::RngCore, AeadInPlace, OsRng},
            Aes256Gcm, KeyInit, Nonce,
        };
        use zeroize::Zeroizing;
        if password.is_empty() {
            return Err("Enter a password".into());
        }
        let mut reader = File::open(src)?;
        let len = reader.metadata()?.len();
        m.total.store(len, Relaxed);
        if len > 256 * 1024 * 1024 + if decrypt { 52 } else { 0 } {
            return Err("Nova supports encryption up to 256 MiB.".into());
        }
        let mut header = [0u8; 36];
        header[..8].copy_from_slice(b"NOVAENC1");
        if decrypt {
            reader.read_exact(&mut header)?;
            if &header[..8] != b"NOVAENC1" || len < 52 {
                return Err("Invalid Nova file".into());
            }
        } else {
            OsRng
                .try_fill_bytes(&mut header[8..])
                .map_err(|_| "System randomness unavailable")?
        }
        let mut key = Zeroizing::new([0u8; 32]);
        let params = scrypt::Params::new(16, 8, 1, 32).map_err(|_| "Invalid parameters")?;
        scrypt::scrypt(password.as_bytes(), &header[8..24], &params, &mut *key)
            .map_err(|_| "Key derivation failed")?;
        m.check()?;
        let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|_| "Key error")?;
        let mut body = Zeroizing::new(Vec::with_capacity(len as usize + 16));
        reader.take(len + 1).read_to_end(&mut body)?;
        if body.len() as u64 + if decrypt { 36 } else { 0 } != len {
            return Err("File changed during processing".into());
        }
        let nonce = Nonce::from_slice(&header[24..]);
        if decrypt {
            cipher
                .decrypt_in_place(nonce, &header, &mut *body)
                .map_err(|_| "Wrong password or damaged file")?
        } else {
            cipher
                .encrypt_in_place(nonce, &header, &mut *body)
                .map_err(|_| "Encryption failed")?
        }
        m.check()?;
        staged(dst, |mut f, _temp| {
            #[cfg(windows)]
            windows_zone::write(_temp, &windows_zone::read(src)?)?;
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            if !decrypt {
                f.write_all(&header)?
            }
            f.write_all(&body)?;
            f.sync_all()?;
            Ok(())
        })?;
        m.add(len);
        Ok(())
    }
}

// 06  Desktop integration, session and startup ═══════════════════════════════
// Per-user filesystem directories only. Never replace Explorer's open command.
#[cfg(windows)]
mod folder_handler {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        System::Registry::*,
        UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST},
    };
    const ROOT: &str = r"Software\Classes\Directory\shell";
    const VERB: &str = "Nova.OpenDirectory";
    const BACKUP: &str = r"Software\NovaRust\PreviousDirectoryVerb";
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    fn check(code: u32) -> Res {
        if code == 0 {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(code as i32).into())
        }
    }
    fn read(key: &str) -> Res<Option<String>> {
        let mut buf = vec![0u16; 32768];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: default REG_SZ only, with a bounded, writable UTF-16 buffer.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide(key).as_ptr(),
                null(),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status == 2 {
            return Ok(None);
        }
        check(status)?;
        let n = buf.iter().position(|&x| x == 0).unwrap_or(buf.len());
        Ok(Some(String::from_utf16(&buf[..n])?))
    }
    fn write(key: &str, value: &str) -> Res {
        let data = wide(value);
        let mut handle = null_mut();
        // SAFETY: NUL-terminated input, writable handle, and one close per successful create.
        unsafe {
            check(RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(key).as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                null(),
                &mut handle,
                null_mut(),
            ))?;
            let status = RegSetValueExW(
                handle,
                null(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            );
            RegCloseKey(handle);
            check(status)
        }
    }
    pub(super) fn enabled() -> Res<bool> {
        Ok(read(ROOT)?.is_some_and(|s| s.eq_ignore_ascii_case(VERB)))
    }
    pub(super) fn apply(want: bool) -> Res {
        let verb = format!(r"{ROOT}\{VERB}");
        let previous = read(ROOT)?;
        if previous
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case(VERB))
            == want
        {
            return Ok(());
        }
        if want {
            let exe = std::env::current_exe()?;
            let exe = exe.to_str().ok_or("Unsupported executable path")?;
            // Commit the default last, only once the recovery data and command exist.
            write(BACKUP, &serde_json::to_string(&previous)?)?;
            write(&format!(r"{verb}\command"), &format!(r#""{exe}" "%1""#))?;
            write(&verb, "Open in Nova")?;
            write(ROOT, VERB)?;
        } else {
            let restore: Option<String> =
                serde_json::from_str(&read(BACKUP)?.ok_or("Missing previous folder action")?)?;
            if let Some(value) = restore {
                write(ROOT, &value)?
            } else {
                // SAFETY: remove only the unnamed default value, never the shell key.
                check(unsafe {
                    RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(ROOT).as_ptr(), null())
                })?;
            }
            // SAFETY: remove only our own explicitly named verb.
            unsafe {
                RegDeleteTreeW(HKEY_CURRENT_USER, wide(&verb).as_ptr());
            }
        }
        // SAFETY: association refresh takes no item pointers.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) }
        Ok(())
    }
}

// Native format handoff. No command line, raw writes or automatic confirmation.
#[cfg(any(windows, test))]
fn drive_index(root: &str) -> Option<u32> {
    match root.as_bytes() {
        [letter, b':', b'\\'] if letter.is_ascii_alphabetic() => {
            Some((letter.to_ascii_uppercase() - b'A') as u32)
        }
        _ => None,
    }
}
#[cfg(any(windows, test))]
fn confirmed_letter(index: u32, value: &str) -> bool {
    index < 26 && value.eq_ignore_ascii_case(&format!("{}:", (b'A' + index as u8) as char))
}
// Desktop requests run off the UI thread. Only the operating system can eject.
#[cfg(windows)]
fn eject_windows(root: PathBuf) -> Res<String> {
    let target = volume::Target::inspect(&root, "Eject")?;
    let letter = (b'A' + target.index as u8) as char;
    // Resolve a physical plug-and-play disk. Do not interpolate user paths into code.
    let probe=command("powershell.exe").args(["-NoProfile","-NonInteractive","-Command",r#"
$ErrorActionPreference='Stop'
$disk=Get-Partition -DriveLetter $env:NOVA_LETTER | Get-Disk
if (@($disk).Count -ne 1 -or $disk.IsBoot -or $disk.IsSystem -or $disk.BusType -notin @('USB','SD','MMC','1394')) {exit 2}
$drive=Get-CimInstance Win32_DiskDrive -Filter ("Index="+$disk.Number)
if (!$drive.PNPDeviceID) {exit 3}
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
[Console]::Write($drive.PNPDeviceID)
"#]).env("NOVA_LETTER",letter.to_string()).output()?;
    if !probe.status.success() || probe.stdout.is_empty() {
        return Err("Select an external USB drive or removable card. Windows could not verify a removable device.".into());
    }
    let instance = String::from_utf8(probe.stdout)?;
    if instance.contains('\0') || volume::Target::inspect(&root, "Eject")? != target {
        return Err("The selected drive changed. Select it again.".into());
    }
    #[link(name = "cfgmgr32")]
    extern "system" {
        fn CM_Locate_DevNodeW(dev: *mut u32, id: *mut u16, flags: u32) -> u32;
        fn CM_Request_Device_EjectW(
            dev: u32,
            veto: *mut u32,
            name: *mut u16,
            len: u32,
            flags: u32,
        ) -> u32;
    }
    let mut id: Vec<u16> = instance.encode_utf16().chain([0]).collect();
    let mut dev = 0;
    let mut veto = 0;
    let mut name = [0u16; 512];
    // SAFETY: id is terminated. The output pointers remain valid for both calls.
    unsafe {
        if CM_Locate_DevNodeW(&mut dev, id.as_mut_ptr(), 0) != 0 {
            return Err("Windows could not locate the device.".into());
        }
        let code =
            CM_Request_Device_EjectW(dev, &mut veto, name.as_mut_ptr(), name.len() as u32, 0);
        if code != 0 {
            return Err(format!("Windows declined eject (code {code}, veto {veto}). Close open files and try again. Leave the drive connected.").into());
        }
    }
    Ok(format!("Windows ejected the device containing {letter}:."))
}

#[cfg(target_os = "linux")]
mod volume {
    use super::*;
    #[derive(Clone, PartialEq, Debug)]
    pub struct Target {
        pub root: PathBuf,
        pub label: String,
        device: PathBuf,
        identity: String,
    }
    fn parse(root: &Path, label: &str, json: &[u8]) -> Res<Target> {
        let doc: serde_json::Value = serde_json::from_slice(json)?;
        let disks = doc["blockdevices"]
            .as_array()
            .ok_or("Invalid disk information")?;
        let path = root.to_str().ok_or("Invalid mount path")?;
        let mut matches = disks.iter().filter(|d| {
            d["mountpoints"]
                .as_array()
                .is_some_and(|m| m.len() == 1 && m[0].as_str() == Some(path))
        });
        let d = matches
            .next()
            .ok_or("Choose a mounted local volume with one mount point.")?;
        let device = PathBuf::from(d["path"].as_str().ok_or("No block device")?);
        let uuid = d["uuid"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Cannot verify the filesystem UUID")?;
        if matches.next().is_some()
            || device.parent() != Some(Path::new("/dev"))
            || !matches!(d["type"].as_str(), Some("part" | "disk" | "rom"))
            || root == Path::new("/")
            || [
                "/boot", "/etc", "/usr", "/var", "/opt", "/bin", "/lib", "/sbin", "/sys", "/proc",
                "/dev",
            ]
            .iter()
            .any(|p| root.starts_with(p))
        {
            return Err("Protected or unsupported volume.".into());
        }
        let identity = format!("{}:{}:{}", uuid, d["maj:min"], d["size"]);
        Ok(Target {
            root: root.to_owned(),
            label: label.into(),
            device,
            identity,
        })
    }
    impl Target {
        pub fn inspect(root: &Path, label: &str) -> Res<Self> {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            let output = command("lsblk")
                .args(["-bJlo", "PATH,TYPE,MAJ:MIN,UUID,SIZE,MOUNTPOINTS"])
                .output()?;
            if !output.status.success() {
                return Err("Cannot read lsblk device information.".into());
            }
            let t = parse(root, label, &output.stdout)?;
            let meta = t.device.symlink_metadata()?;
            if !meta.file_type().is_block_device() || root.metadata()?.dev() != meta.rdev() {
                return Err("Mount identity changed.".into());
            }
            for path in [
                home(),
                data(""),
                std::env::current_exe()?,
                PathBuf::from("/"),
                PathBuf::from("/boot"),
                PathBuf::from("/boot/efi"),
                PathBuf::from("/tmp"),
            ] {
                if path.starts_with(root) || path.metadata().is_ok_and(|m| m.dev() == meta.rdev()) {
                    return Err(
                        "This filesystem is used by Linux, your home folder or Nova.".into(),
                    );
                }
            }
            Ok(t)
        }
        pub fn prompt(&self) -> String {
            self.device.display().to_string()
        }
        pub fn matches(&self, input: &str) -> bool {
            input == self.prompt()
        }
        pub fn show(&self) -> Res {
            if Self::inspect(&self.root, &self.label)? != *self {
                return Err("Device changed. Select it again.".into());
            }
            command("gnome-disks")
                .arg("--block-device")
                .arg(&self.device)
                .arg("--format-device")
                .spawn()
                .map_err(|e| format!("Install GNOME Disks to open Format Volume. {e}"))?;
            Ok(())
        }
        pub fn release(self, eject: bool) -> Res<String> {
            if Self::inspect(&self.root, &self.label)? != self {
                return Err("Drive changed. Select it again.".into());
            }
            let output = if eject {
                command("gio")
                    .args(["mount", "--eject"])
                    .arg(&self.root)
                    .output()?
            } else {
                command("udisksctl")
                    .args(["unmount", "--block-device"])
                    .arg(&self.device)
                    .output()?
            };
            if !output.status.success() {
                return Err(format!(
                    "Leave the drive connected. {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )
                .into());
            }
            if self.root.metadata().is_ok_and(|m| {
                use std::os::unix::fs::MetadataExt;
                self.device.metadata().is_ok_and(|d| m.dev() == d.rdev())
            }) {
                return Err("The volume is still mounted. Leave it connected.".into());
            }
            Ok(if eject {
                "Device ejected."
            } else {
                "Volume unmounted."
            }
            .into())
        }
    }
    #[cfg(test)]
    #[test]
    fn reject_system_and_replaced_volumes() {
        let info = |mount: &str, id: &str| {
            serde_json::to_vec(&serde_json::json!({"blockdevices":[{"path":"/dev/sdb1","uuid":id,"type":"part","mountpoints":[mount]}]})).unwrap()
        };
        for m in ["/", "/boot", "/usr", "/var/lib"] {
            assert!(parse(Path::new(m), "", &info(m, "abcd")).is_err())
        }
        let m = "/run/media/luke/Backup";
        let t = parse(Path::new(m), "", &info(m, "a")).unwrap();
        assert!(t.matches("/dev/sdb1"));
        assert!(!t.matches("sdb1"));
        assert_ne!(t, parse(Path::new(m), "", &info(m, "b")).unwrap());
        assert!(parse(Path::new(m), "", &info(m, "")).is_err());
    }
}

#[cfg(windows)]
mod volume {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::*;
    #[link(name = "user32")]
    extern "system" {
        fn GetActiveWindow() -> windows_sys::Win32::Foundation::HWND;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDriveTypeW(path: *const u16) -> u32;
        fn GetVolumeNameForVolumeMountPointW(path: *const u16, name: *mut u16, len: u32) -> i32;
        fn GetWindowsDirectoryW(path: *mut u16, len: u32) -> u32;
        fn GetVolumePathNameW(path: *const u16, root: *mut u16, len: u32) -> i32;
    }
    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }
    fn id(root: &[u16]) -> Res<[u16; 64]> {
        let mut name = [0; 64];
        // SAFETY: every caller supplies a terminated root and a sized output buffer.
        if unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), 64) } == 0 {
            return Err("Cannot identify this volume. Formatting is unavailable.".into());
        }
        Ok(name)
    }
    #[derive(Clone, PartialEq)]
    pub(super) struct Target {
        pub root: PathBuf,
        pub label: String,
        guid: [u16; 64],
        pub index: u32,
    }
    impl Target {
        pub fn inspect(root: &Path, label: &str) -> Res<Self> {
            let index =
                drive_index(root.to_str().unwrap_or("")).ok_or("Select a local drive letter.")?;
            let path = wide(root);
            // SAFETY: the root was validated and is NUL terminated.
            if !matches!(unsafe { GetDriveTypeW(path.as_ptr()) }, 2 | 3) {
                return Err("Only local fixed and removable drives can be formatted.".into());
            }
            let guid = id(&path)?;
            let mut windows = vec![0u16; 32768];
            // SAFETY: all output lengths are in UTF-16 code units.
            let n = unsafe { GetWindowsDirectoryW(windows.as_mut_ptr(), 32768) };
            if n == 0 || n >= 32768 {
                return Err("Cannot verify the Windows drive.".into());
            }
            for protected in [windows, wide(&std::env::current_exe()?)] {
                let mut mount = vec![0u16; 32768];
                // SAFETY: terminated absolute paths, writable output buffer.
                if unsafe { GetVolumePathNameW(protected.as_ptr(), mount.as_mut_ptr(), 32768) } == 0
                    || id(&mount)? == guid
                {
                    return Err("Cannot change a drive used by Windows or Nova, or one whose safety cannot be verified.".into());
                }
            }
            Ok(Self {
                root: root.to_owned(),
                label: label.into(),
                guid,
                index,
            })
        }
        pub fn prompt(&self) -> String {
            format!("{}:", (b'A' + self.index as u8) as char)
        }
        pub fn matches(&self, value: &str) -> bool {
            confirmed_letter(self.index, value)
        }
        pub fn show(&self) -> Res {
            if Self::inspect(&self.root, &self.label)? != *self {
                return Err("Drive changed. Select the drive again.".into());
            }
            // SAFETY: the index is 0..25. Windows owns the dialog and requires Start.
            match unsafe { SHFormatDrive(GetActiveWindow(), self.index, SHFMT_ID_DEFAULT, 0) } {
                SHFMT_CANCEL => Ok(()),
                SHFMT_NOFORMAT => Err("Windows cannot format this drive.".into()),
                SHFMT_ERROR => {
                    Err("Windows reported a format error. Check the drive and permissions.".into())
                }
                _ => Ok(()),
            }
        }
    }
}

// Windows owns the property sheets, including shell extension tabs.
#[cfg(windows)]
fn native_properties(paths: &[PathBuf]) -> Res {
    use windows::{
        core::HSTRING,
        Win32::{System::Com::*, UI::Shell::*},
    };
    use windows_sys::Win32::UI::Shell::{SHObjectProperties, SHOP_FILEPATH};
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    struct Item(*mut Common::ITEMIDLIST);
    impl Drop for Item {
        fn drop(&mut self) {
            unsafe { CoTaskMemFree(Some(self.0.cast())) }
        }
    }
    // SAFETY: STA worker owns all shell items and buffers until the call returns.
    // The data object, item list and PIDLs drop before the apartment.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apt = Apartment;
        if let [path] = paths {
            let name = HSTRING::from(path.as_os_str());
            if SHObjectProperties(
                std::ptr::null_mut(),
                SHOP_FILEPATH as u32,
                name.as_ptr(),
                std::ptr::null(),
            ) == 0
            {
                return Err(
                    format!("Windows could not open Properties for {}", path.display()).into(),
                );
            }
        } else {
            let mut items = Vec::new();
            for path in paths {
                let mut ptr = std::ptr::null_mut();
                SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut ptr, 0, None)?;
                items.push(Item(ptr));
            }
            let ids: Vec<_> = items.iter().map(|p| p.0.cast_const()).collect();
            let array = SHCreateShellItemArrayFromIDLists(&ids)?;
            let data: IDataObject = array.BindToHandler(None, &BHID_DataObject)?;
            SHMultiFileProperties(&data, 0)?;
        }
    }
    Ok(())
}

// Keep Windows Internet-zone protection on downloads, copies and extracted files.
#[cfg(windows)]
mod windows_zone {
    use super::*;
    fn stream(p: &Path) -> PathBuf {
        let mut s = p.as_os_str().to_owned();
        s.push(":Zone.Identifier");
        s.into()
    }
    pub(super) fn read(p: &Path) -> Res<Vec<u8>> {
        let mut v = Vec::new();
        match File::open(stream(p)) {
            Ok(f) => {
                f.take(65537).read_to_end(&mut v)?;
                if v.len() > 65536 {
                    return Err("Oversized file origin metadata.".into());
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || matches!(e.raw_os_error(), Some(1 | 50 | 123)) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(v)
    }
    pub(super) fn write(p: &Path, zone: &[u8]) -> Res {
        if zone.is_empty() {
            return Ok(());
        }
        match File::create_new(stream(p)) {
            Ok(mut f) => f.write_all(zone)?,
            // FAT and some remote filesystems do not support named streams.
            Err(e) if matches!(e.raw_os_error(), Some(1 | 50 | 123)) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}
fn command(name: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Never resolve Windows system utilities relative to a browsed folder or portable drive.
        let mut c = match name {
            "powershell.exe" | "rundll32.exe" | "cmd.exe" => {
                #[link(name = "kernel32")]
                extern "system" {
                    fn GetSystemDirectoryW(buf: *mut u16, len: u32) -> u32;
                }
                let mut buf = [0u16; 32768];
                // SAFETY: the supplied buffer has exactly the reported length.
                let len =
                    unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
                let mut dir = if len > 0 && len < buf.len() {
                    use std::os::windows::ffi::OsStringExt;
                    PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]))
                } else {
                    return Command::new("");
                };
                if name == "powershell.exe" {
                    dir.push(r"WindowsPowerShell\v1.0");
                }
                Command::new(dir.join(name))
            }
            _ => Command::new(name),
        };
        c.creation_flags(0x08000000);
        c
    }
    #[cfg(not(windows))]
    Command::new(name)
}
fn reveal(p: &Path) -> Res {
    #[cfg(target_os = "linux")]
    if ext(p) == "desktop"
        && p.parent() == Some(Path::new("/usr/share/applications"))
        && !p.is_symlink()
    {
        command("gio").arg("launch").arg(p).spawn()?;
        return Ok(());
    }
    open::that_detached(p)?;
    Ok(())
}
#[cfg(target_os = "linux")]
fn terminal(p: &Path) -> Res {
    let preferred = std::env::var("TERMINAL").ok();
    for tool in preferred.as_deref().into_iter().chain([
        "xdg-terminal-exec",
        "x-terminal-emulator",
        "foot",
        "kitty",
        "alacritty",
        "konsole",
        "gnome-terminal",
        "xfce4-terminal",
        "xterm",
    ]) {
        if command(tool).current_dir(p).spawn().is_ok() {
            return Ok(());
        }
    }
    Err("Set TERMINAL to your terminal executable.".into())
}
#[cfg(not(target_os = "linux"))]
fn terminal(p: &Path) -> Res {
    command(if cfg!(windows) {
        "wt.exe"
    } else {
        "x-terminal-emulator"
    })
    .current_dir(p)
    .spawn()
    .or_else(|_| command("cmd.exe").arg("/D").current_dir(p).spawn())?;
    Ok(())
}
// ── Save As. Windows owns shell navigation, folder creation and file naming. ──
#[cfg(windows)]
fn native_save(initial: &Path, host: &str) -> Res<Option<PathBuf>> {
    use windows::{
        core::{HRESULT, HSTRING},
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND},
            System::Com::*,
            UI::Shell::*,
        },
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: initialization succeeded on this worker before the guard was created.
            unsafe { CoUninitialize() }
        }
    }
    // SAFETY: the COM objects below belong to a single STA worker and are dropped
    // before its apartment. Shell strings are copied before their buffers are freed.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let _apt = Apartment;
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        let flags = dialog.GetOptions()?
            | FOS_FORCEFILESYSTEM
            | FOS_PATHMUSTEXIST
            | FOS_NOCHANGEDIR
            | FOS_NODEREFERENCELINKS;
        // Nova never replaces an existing path, even if another transfer finishes first.
        dialog.SetOptions(flags & !FOS_OVERWRITEPROMPT)?;
        dialog.SetTitle(&HSTRING::from(format!("Save As — Nova  ·  {host}")))?;
        dialog.SetOkButtonLabel(&HSTRING::from("Save"))?;
        let folder = initial.parent().ok_or("Missing destination folder")?;
        let item: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(folder.as_os_str()), None)?;
        dialog.SetFolder(&item)?;
        dialog.SetFileName(&HSTRING::from(title(initial)))?;
        dialog.SetFileTypes(&[Common::COMDLG_FILTERSPEC {
            pszName: windows::core::w!("All files"),
            pszSpec: windows::core::w!("*.*"),
        }])?;
        if let Err(e) = dialog.Show(HWND::default()) {
            if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(e.into());
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(PathBuf::from(path?)))
    }
}
// Linux desktop integration. Only change associations on explicit Settings saves.
#[cfg(target_os = "linux")]
mod folder_handler {
    use super::*;
    const ID: &str = "nova.desktop";
    const PREVIOUS: &str = "previous-folder-handler.json";
    fn current() -> Res<String> {
        let r = command("xdg-mime")
            .args(["query", "default", "inode/directory"])
            .output()?;
        if !r.status.success() {
            return Err("Cannot query desktop folder preferences.".into());
        }
        Ok(String::from_utf8(r.stdout)?.trim().to_owned())
    }
    pub fn enabled() -> Res<bool> {
        let launcher = dirs::data_dir()
            .ok_or("Missing XDG data directory")?
            .join("applications")
            .join(ID);
        if !launcher.is_file()
            && !Path::new("/usr/share/applications/nova.desktop").is_file()
            && !Path::new("/usr/local/share/applications/nova.desktop").is_file()
        {
            return Err("Run install.sh before setting Nova as default.".into());
        }
        Ok(current()? == ID)
    }
    pub fn apply(want: bool) -> Res {
        let old = current()?;
        if (old == ID) == want {
            return Ok(());
        }
        let target = if want {
            if !old.ends_with(".desktop") {
                return Err("Set a desktop folder handler first so Nova can restore it.".into());
            }
            save(PREVIOUS, &old)?;
            ID.to_owned()
        } else {
            load::<String>(PREVIOUS)
        };
        if !target.ends_with(".desktop")
            || target.starts_with('-')
            || target.contains(['/', '\n', '\r'])
        {
            return Err(
                "Choose a file manager in your desktop's default applications settings.".into(),
            );
        }
        if !command("xdg-mime")
            .args(["default", &target, "inode/directory"])
            .status()?
            .success()
            || current()? != target
        {
            return Err("The desktop did not accept the folder association.".into());
        }
        Ok(())
    }
}
#[cfg(target_os = "linux")]
fn linux_picker() -> Option<&'static str> {
    static TOOL: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *TOOL.get_or_init(find_picker)
}
#[cfg(target_os = "linux")]
fn find_picker() -> Option<&'static str> {
    let paths = std::env::var_os("PATH")?;
    let names = if std::env::var_os("KDE_FULL_SESSION").is_some() {
        ["kdialog", "zenity"]
    } else {
        ["zenity", "kdialog"]
    };
    names
        .into_iter()
        .find(|n| std::env::split_paths(&paths).any(|p| p.join(n).is_file()))
}
#[cfg(target_os = "linux")]
fn native_save(initial: &Path, host: &str) -> Res<Option<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    let Some(tool) = linux_picker() else {
        return Ok(Some(initial.to_owned()));
    };
    let title = format!("Nova — Download from {host}");
    let mut cmd = command(tool);
    if tool == "kdialog" {
        cmd.arg("--getsavefilename")
            .arg(initial)
            .arg("--title")
            .arg(title);
    } else {
        cmd.args(["--file-selection", "--save", "--title"])
            .arg(title)
            .arg("--filename")
            .arg(initial);
    }
    let result = cmd.output()?;
    if result.status.code() == Some(1) {
        return Ok(None);
    }
    if !result.status.success() {
        return Err("Could not open the Save As dialog.".into());
    }
    let mut name = result.stdout;
    if name.last() == Some(&b'\n') {
        name.pop();
    }
    let p = PathBuf::from(std::ffi::OsString::from_vec(name));
    if !p.is_absolute() || p.is_dir() {
        return Err("Choose a local file name.".into());
    }
    Ok(Some(p))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn native_save(initial: &Path, _: &str) -> Res<Option<PathBuf>> {
    Ok(Some(initial.to_owned()))
}

fn has_picker() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_picker().is_some()
    }
    #[cfg(not(target_os = "linux"))]
    {
        cfg!(windows)
    }
}
struct SaveRequest {
    link: String,
    receipt: Option<PathBuf>,
    result: Receiver<Res<Option<PathBuf>>>,
}
fn requested_download(link: &str, filename: &str, folder: &Path) -> Res<PathBuf> {
    if !folder.is_absolute() {
        return Err("Enter the full path to a destination folder.".into());
    }
    let default = download_path(link, folder)?;
    if filename.trim().is_empty() {
        Ok(default)
    } else {
        child(folder, filename.trim())
    }
}
impl Queue {
    fn pick_download(&mut self, link: &str, folder: &Path, receipt: Option<PathBuf>) -> Res {
        if self.picker.is_some() {
            return Err("Finish the open Save As dialog first.".into());
        }
        if receipt.is_some() && !has_picker() {
            return Err("Install Zenity or KDialog to approve browser downloads.".into());
        }
        let initial = unique(&download_path(link, folder)?);
        let host = reqwest::Url::parse(link)?
            .host_str()
            .ok_or("Invalid host")?
            .to_owned();
        let (tx, result) = mpsc::channel();
        thread::Builder::new()
            .name("Nova Save As".into())
            .spawn(move || {
                let _ = tx.send(native_save(&initial, &host));
            })?;
        self.picker = Some(SaveRequest {
            link: link.into(),
            receipt,
            result,
        });
        Ok(())
    }
    fn finish_picker(&mut self) {
        let Some(picker) = &self.picker else { return };
        let response = match picker.result.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("Save As closed unexpectedly.".into()),
        };
        let Some(picker) = self.picker.take() else {
            return;
        };
        let mut accepted = false;
        match response {
            Ok(Some(path)) => {
                if picker.receipt.as_ref().is_some_and(|file| !file.exists()) {
                    self.message = "The browser request expired. Try the link again.".into();
                } else if let Err(e) = self.queue_destination(picker.link, &path) {
                    self.message = e.to_string()
                } else {
                    accepted = true
                }
            }
            Ok(None) => {}
            Err(e) => self.message = e.to_string(),
        }
        if let Some(file) = picker.receipt {
            let _ = fs::write(
                file.with_extension(if accepted { "accepted" } else { "declined" }),
                b"",
            );
            let _ = fs::remove_file(file);
        }
    }
    fn queue_destination(&mut self, link: String, path: &Path) -> Res {
        let folder = path
            .parent()
            .filter(|p| p.is_dir())
            .ok_or("Destination folder is unavailable")?;
        let path = local_child(
            folder,
            path.file_name()
                .and_then(|n| n.to_str())
                .ok_or("Invalid filename")?,
        )?;
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let extension = path
            .extension()
            .map(|x| format!(".{}", x.to_string_lossy()))
            .unwrap_or_default();
        for i in 1..=10000 {
            let candidate = if i == 1 {
                path.clone()
            } else {
                path.with_file_name(format!("{stem} ({i}){extension}"))
            };
            if candidate.try_exists()?
                || candidate.is_symlink()
                || self.jobs.iter().any(|j| j.path == candidate)
            {
                continue;
            }
            self.add(Work::Download(link), candidate.clone(), title(&candidate));
            return Ok(());
        }
        Err("Too many naming conflicts. Choose another filename.".into())
    }
}

// ── Optional browser connector. One framed message per host process. ─────────
// Only a URL crosses the boundary. The destination always comes from Save As.
mod browser {
    use super::*;
    #[derive(Deserialize)]
    struct Link {
        url: String,
    }
    fn validate(url: &str) -> Res {
        if url.is_empty()
            || url.len() > 65536
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("Invalid link".into());
        }
        let u = reqwest::Url::parse(url)?;
        if !matches!(u.scheme(), "http" | "https")
            || u.host_str().is_none()
            || !u.username().is_empty()
            || u.password().is_some()
        {
            return Err("Expected an HTTP(S) link without credentials".into());
        }
        Ok(())
    }
    pub(super) fn read_link(mut stream: impl Read) -> Res<String> {
        let mut header = [0; 4];
        stream.read_exact(&mut header)?;
        let length = u32::from_le_bytes(header) as usize;
        if !(1..=65536).contains(&length) {
            return Err("Invalid browser message".into());
        }
        let mut bytes = vec![0; length];
        stream.read_exact(&mut bytes)?;
        let link: Link = serde_json::from_slice(&bytes)?;
        validate(&link.url)?;
        Ok(link.url)
    }
    fn handoff() -> Res<bool> {
        let url = read_link(std::io::stdin().lock())?;
        let app = std::env::current_exe()?.with_file_name(if cfg!(windows) {
            "nova.exe"
        } else {
            "nova"
        });
        if !app.is_file() {
            return Err("Keep the Nova application beside the browser host".into());
        }
        let dir = data("incoming");
        fs::create_dir_all(&dir)?;
        let file = dir.join(format!(
            "{}-{}.link",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let temp = file.with_extension("tmp");
        File::create_new(&temp)?.write_all(url.as_bytes())?;
        fs::rename(temp, &file)?;
        let result = (|| -> Res<bool> {
            command(app.to_str().ok_or("Invalid Nova location")?)
                .arg("--browser-inbox")
                .spawn()?;
            for _ in 0..1500 {
                if file.with_extension("accepted").is_file() {
                    return Ok(true);
                }
                if file.with_extension("declined").is_file() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            Ok(false)
        })();
        for ext in ["link", "waiting", "accepted", "declined"] {
            let _ = fs::remove_file(file.with_extension(ext));
        }
        result
    }
    pub(super) fn host() {
        let ok = handoff().unwrap_or(false);
        let reply = serde_json::json!({"ok":ok}).to_string();
        let mut output = std::io::stdout().lock();
        let _ = output.write_all(&(reply.len() as u32).to_le_bytes());
        let _ = output.write_all(reply.as_bytes());
        let _ = output.flush();
    }
    pub(super) fn receive(q: &mut Queue) {
        if q.picker.is_some() {
            return;
        }
        let Ok(entries) = fs::read_dir(data("incoming")) else {
            return;
        };
        for item in entries.flatten() {
            let file = item.path();
            if file.is_symlink() || !file.is_file() {
                continue;
            }
            let Ok(meta) = file.metadata() else { continue };
            if meta
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_none_or(|age| age.as_secs() > 160)
            {
                let _ = fs::remove_file(&file);
                continue;
            }
            if ext(&file) != "link" {
                continue;
            }
            let claim = file.with_extension("waiting");
            if fs::rename(file, &claim).is_err() {
                continue;
            }
            let result = (|| -> Res {
                if meta.len() > 65536 {
                    return Err("Invalid browser link".into());
                }
                let link = fs::read_to_string(&claim)?;
                validate(&link)?;
                let start = dirs::download_dir()
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(home);
                q.pick_download(&link, &start, Some(claim.clone()))
            })();
            if let Err(error) = result {
                let _ = fs::write(claim.with_extension("declined"), b"");
                let _ = fs::remove_file(claim);
                q.message = error.to_string();
            }
            break;
        }
    }
}

struct Nova {
    inbox: Instant,
    shared: Shared,
    root: Browser,
    children: Vec<(ViewportId, Browser)>,
    serial: u64,
}
impl Nova {
    fn new(ctx: &Context, mut folders: Vec<PathBuf>) -> Self {
        let mut shared = Shared::new();
        skin(ctx, shared.prefs.theme);
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        if folders.is_empty() {
            folders.push(home())
        }
        let root = Browser::new(folders.remove(0), &shared);
        shared.windows = folders;
        Self {
            inbox: Instant::now(),
            shared,
            root,
            children: vec![],
            serial: 0,
        }
    }
}
impl eframe::App for Nova {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        let s = &mut self.shared;
        if self.inbox.elapsed().as_millis() > 350 {
            self.inbox = Instant::now();
            s.windows.extend(forwarded());
            if let Some(result) = s.mail.as_ref().and_then(|r| match r.try_recv() {
                Ok(v) => Some(v),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Email composer stopped.".into())),
            }) {
                s.mail = None;
                if let Err(e) = result {
                    s.queue.message = e.to_string()
                }
            }
            #[cfg(target_os = "linux")]
            if let Some(r) = s.desktop.as_ref().and_then(|r| match r.try_recv() {
                Ok(v) => Some(v),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Desktop service stopped.".into())),
            }) {
                s.desktop = None;
                match r {
                    Ok(Some(p)) => {
                        if !s.prefs.pins.contains(&p) {
                            s.prefs.pins.push(p.clone());
                            s.save()
                        }
                        self.root.visit(p, s);
                    }
                    Ok(None) => {}
                    Err(e) => s.queue.message = e.to_string(),
                }
            }
            if let Some(result) = s.mount.as_ref().and_then(|r| match r.try_recv() {
                Ok(v) => Some(v),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Device service stopped.".into())),
            }) {
                s.mount = None;
                s.drives = Shared::list_drives();
                if result.is_ok() {
                    s.version += 1;
                    if !self.root.dir.is_dir() {
                        self.root.visit(home(), s);
                    }
                }
                s.queue.message = result.unwrap_or_else(|e| e.to_string());
            }
            if self.root.dialog.is_none() {
                browser::receive(&mut s.queue)
            }
        }
        s.queue.tick(&s.prefs);
        s.thumbs.tick(ctx);
        if ctx.input(|i| i.viewport().close_requested())
            && (!s.queue.jobs.is_empty() || s.queue.picker.is_some() || s.mail.is_some())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            s.queue.message =
                "Finish or cancel current processes before closing the main window.".into();
        }
        if self.root.dialog.is_none() && !self.root.processes && !s.queue.message.is_empty() {
            self.root.info(std::mem::take(&mut s.queue.message))
        }
        self.root.frame(ctx, s);
        for dir in std::mem::take(&mut s.windows) {
            self.serial += 1;
            self.children.push((
                ViewportId::from_hash_of(("Nova", self.serial)),
                Browser::new(dir, s),
            ))
        }
        self.children.retain_mut(|(id, b)| {
            let mut keep = true;
            ctx.show_viewport_immediate(*id, viewport(false), |ctx, _| {
                b.frame(ctx, s);
                if ctx.input(|i| i.viewport().close_requested()) {
                    keep = false
                }
            });
            keep
        });
        if s.restart {
            s.restart = false;
            if s.queue.jobs.is_empty() {
                let folders = std::iter::once(&self.root.dir)
                    .chain(self.children.iter().map(|(_, w)| &w.dir));
                match std::env::current_exe()
                    .and_then(|p| Command::new(p).arg("--refresh").args(folders).spawn())
                {
                    Ok(_) => ctx.send_viewport_cmd(ViewportCommand::Close),
                    Err(e) => self.root.info(e),
                }
            }
        }
    }
    fn save(&mut self, _: &mut dyn eframe::Storage) {
        let _ = save("settings.json", &self.shared.prefs);
    }
}
// ── Single-instance coordination. Only directory requests reach the UI. ─────
// File locks are owned by the OS, so a crash cannot leave a stale PID lock.
fn session(paths: &[PathBuf], restart: bool) -> Res<Option<File>> {
    let dir = data("windows");
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("session.lock"))?;
    for i in 0..=100 {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(std::fs::TryLockError::WouldBlock) if restart && i < 100 => {
                thread::sleep(Duration::from_millis(70))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                if paths.is_empty() {
                    return Ok(None);
                }
                let name = format!(
                    "windows/{}-{}.json",
                    std::process::id(),
                    SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
                );
                save(&name, &paths)?;
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(None)
}
fn forwarded() -> Vec<PathBuf> {
    let mut out = vec![];
    if let Ok(list) = fs::read_dir(data("windows")) {
        for item in list.flatten() {
            let p = item.path();
            if ext(&p) != "json" || p.is_symlink() {
                continue;
            }
            if let Ok(meta) = p.metadata() {
                if meta.len() < 65536
                    && meta
                        .modified()
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|t| t.as_secs() < 60)
                {
                    if let Ok(paths) =
                        serde_json::from_slice::<Vec<PathBuf>>(&fs::read(&p).unwrap_or_default())
                    {
                        out.extend(
                            paths
                                .into_iter()
                                .filter(|p| p.is_absolute() && p.is_dir())
                                .take(24),
                        );
                    }
                }
            }
            let _ = fs::remove_file(p);
        }
    }
    out
}
fn notify(error: impl std::fmt::Display) {
    let msg = error.to_string();
    eprintln!("{msg}");
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(owner: usize, text: *const u16, title: *const u16, flags: u32) -> i32;
        }
        let caption: Vec<u16> = "Nova".encode_utf16().chain([0]).collect();
        let body: Vec<u16> = msg.encode_utf16().chain([0]).collect();
        // SAFETY: Both UTF-16 buffers live until MessageBoxW returns.
        unsafe {
            MessageBoxW(0, body.as_ptr(), caption.as_ptr(), 16);
        }
    }
}
// Optional GTK 3 / GIO desktop services. Dialogs run in a short-lived child so
// GTK can run its own main loop independently from the egui render loop.
#[cfg(target_os = "linux")]
mod desktop {
    use super::*;
    use std::{
        ffi::{c_char, c_void, CStr, CString},
        os::unix::ffi::{OsStrExt, OsStringExt},
        ptr::null_mut,
    };
    type Ptr = *mut c_void;
    type Str = *const c_char;
    type Callback = unsafe extern "C" fn(Ptr, Ptr, Ptr);
    #[repr(C)]
    struct Error {
        domain: u32,
        code: i32,
        message: Str,
    }
    // Resolve exact C signatures from the GTK 3 ABI. No GTK dependency at startup.
    macro_rules! api {
    ($($name:ident($($t:ty),*)-> $ret:ty;)+)=>{
        struct Gtk{$($name:unsafe extern "C" fn($($t),*)->$ret,)+ _lib:libloading::Library}
        impl Gtk {
            fn init()->Res<Self>{
                // SAFETY: no symbol outlives the loaded library. GTK and GIO use
                // opaque pointers except GError and buffers copied before unref.
                unsafe {
                    let lib=libloading::Library::new("libgtk-3.so.0")?;
                    let api=Self{$($name:*lib.get(concat!(stringify!($name),"\0").as_bytes())?,)+_lib:lib};
                    if (api.gtk_init_check)(null_mut(),null_mut())==0{return Err("GTK cannot connect to this display.".into())}
                    Ok(api)
                }
            }
        }
    }
}
    api! {
    gtk_init_check(Ptr,Ptr)->i32;
    g_file_new_for_path(Str)->Ptr;
    g_file_new_for_uri(Str)->Ptr;
    g_file_get_path(Ptr)->*mut c_char;
    g_file_query_info(Ptr,Str,i32,Ptr,Ptr)->Ptr;
    g_file_info_get_icon(Ptr)->Ptr;
    g_desktop_app_info_new_from_filename(Str)->Ptr;
    g_app_info_get_icon(Ptr)->Ptr;
    gtk_icon_theme_get_default()->Ptr;
    gtk_icon_theme_lookup_by_gicon(Ptr,Ptr,i32,i32)->Ptr;
    gtk_icon_info_load_icon(Ptr,Ptr)->Ptr;
    gdk_pixbuf_get_width(Ptr)->i32;
    gdk_pixbuf_get_height(Ptr)->i32;
    gdk_pixbuf_get_rowstride(Ptr)->i32;
    gdk_pixbuf_get_n_channels(Ptr)->i32;
    gdk_pixbuf_get_pixels(Ptr)->*const u8;
    g_object_unref(Ptr)->();
    gtk_app_chooser_dialog_new(Ptr,i32,Ptr)->Ptr;
    gtk_dialog_run(Ptr)->i32;
    gtk_app_chooser_get_app_info(Ptr)->Ptr;
    g_list_append(Ptr,Ptr)->Ptr;
    g_app_info_launch(Ptr,Ptr,Ptr,*mut *mut Error)->i32;
    gtk_mount_operation_new(Ptr)->Ptr;
    g_file_mount_enclosing_volume(Ptr,i32,Ptr,Ptr,Callback,Ptr)->();
    g_file_mount_enclosing_volume_finish(Ptr,Ptr,*mut *mut Error)->i32;
    g_main_context_iteration(Ptr,i32)->i32;
    }
    struct Object<'a>(Ptr, &'a Gtk);
    impl Drop for Object<'_> {
        fn drop(&mut self) {
            // SAFETY: Object wraps exactly one owned GObject reference.
            unsafe { (self.1.g_object_unref)(self.0) }
        }
    }
    impl Gtk {
        fn owned(&self, p: Ptr) -> Option<Object<'_>> {
            (!p.is_null()).then_some(()).map(|_| Object(p, self))
        }
        fn icon(&self, path: &Path) -> Option<ColorImage> {
            let file = CString::new(path.as_os_str().as_bytes()).ok()?;
            // SAFETY: borrowed icons stay valid while owner is alive. GdkPixbuf stores
            // 8-bit RGB or RGBA rows, including optional padding after each row.
            unsafe {
                let f = self.owned((self.g_file_new_for_path)(file.as_ptr()))?;
                let app = if ext(path) == "desktop" {
                    self.owned((self.g_desktop_app_info_new_from_filename)(file.as_ptr()))
                } else {
                    None
                };
                let info = self.owned((self.g_file_query_info)(
                    f.0,
                    c"standard::icon".as_ptr(),
                    1,
                    null_mut(),
                    null_mut(),
                ))?;
                let mut icon = app
                    .as_ref()
                    .map_or(null_mut(), |a| (self.g_app_info_get_icon)(a.0));
                if icon.is_null() {
                    icon = (self.g_file_info_get_icon)(info.0)
                }
                if icon.is_null() {
                    return None;
                }
                let theme = (self.gtk_icon_theme_get_default)();
                if theme.is_null() {
                    return None;
                }
                let picked =
                    self.owned((self.gtk_icon_theme_lookup_by_gicon)(theme, icon, 96, 16))?;
                let pix = self.owned((self.gtk_icon_info_load_icon)(picked.0, null_mut()))?;
                let w = (self.gdk_pixbuf_get_width)(pix.0) as usize;
                let h = (self.gdk_pixbuf_get_height)(pix.0) as usize;
                let channels = (self.gdk_pixbuf_get_n_channels)(pix.0) as usize;
                let stride = (self.gdk_pixbuf_get_rowstride)(pix.0) as usize;
                let data = (self.gdk_pixbuf_get_pixels)(pix.0);
                if data.is_null()
                    || !(1..=512).contains(&w)
                    || !(1..=512).contains(&h)
                    || !matches!(channels, 3 | 4)
                    || stride < w * channels
                {
                    return None;
                }
                let mut rgba = Vec::with_capacity(w * h * 4);
                for y in 0..h {
                    let row = std::slice::from_raw_parts(data.add(y * stride), w * channels);
                    for p in row.chunks_exact(channels) {
                        rgba.extend_from_slice(&p[..3]);
                        rgba.push(*p.get(3).unwrap_or(&255));
                    }
                }
                Some(ColorImage::from_rgba_unmultiplied([w, h], &rgba))
            }
        }
    }
    pub fn icon(path: &Path) -> Option<ColorImage> {
        thread_local! {static GTK:Option<&'static Gtk>=if cfg!(test){None}else{Gtk::init().ok().map(|g|&*Box::leak(Box::new(g)))};}
        GTK.with(|g| g.as_ref()?.icon(path))
    }
    pub fn validate(uri: &str) -> Res {
        let url = reqwest::Url::parse(uri)?;
        if !matches!(url.scheme(), "sftp" | "smb")
            || url.host_str().is_none()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || uri.chars().any(char::is_control)
        {
            return Err("Use sftp://user@host/path or smb://host/share. Enter passwords only in the desktop prompt.".into());
        }
        if url.scheme() == "smb" && url.path().trim_matches('/').is_empty() {
            return Err("Include the share name after the SMB server.".into());
        }
        Ok(())
    }
    struct Pending<'a> {
        gtk: &'a Gtk,
        done: std::cell::Cell<bool>,
        error: std::cell::Cell<*mut Error>,
    }
    unsafe extern "C" fn mounted(file: Ptr, result: Ptr, user: Ptr) {
        // SAFETY: caller keeps Pending alive until this main-context callback returns.
        let p = &*(user as *const Pending<'_>);
        let mut error = null_mut();
        (p.gtk.g_file_mount_enclosing_volume_finish)(file, result, &mut error);
        p.error.set(error);
        p.done.set(true);
    }
    fn failure(error: *mut Error) -> String {
        if error.is_null() {
            return "Desktop operation failed.".into();
        }
        // SAFETY: GIO owns a terminated message for this error until process exit.
        unsafe {
            CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned()
        }
    }
    pub fn child(mode: &str, value: &std::ffi::OsStr) -> Res {
        let gtk = Gtk::init().map_err(|e| format!("GTK 3 is required for this action. {e}"))?;
        let arg = CString::new(value.as_bytes())?;
        // SAFETY: the child owns its main loop, C strings and GObjects through exit.
        unsafe {
            if mode == "--nova-choose" {
                if !Path::new(value).is_absolute() {
                    return Err("Choose a local file.".into());
                }
                let file = gtk
                    .owned((gtk.g_file_new_for_path)(arg.as_ptr()))
                    .ok_or("Invalid file")?;
                let dlg = (gtk.gtk_app_chooser_dialog_new)(null_mut(), 0, file.0);
                if dlg.is_null() {
                    return Err("Cannot open the application chooser.".into());
                }
                if (gtk.gtk_dialog_run)(dlg) != -5 {
                    return Ok(());
                }
                let app = gtk
                    .owned((gtk.gtk_app_chooser_get_app_info)(dlg))
                    .ok_or("No application selected")?;
                let mut error = null_mut();
                if (gtk.g_app_info_launch)(
                    app.0,
                    (gtk.g_list_append)(null_mut(), file.0),
                    null_mut(),
                    &mut error,
                ) == 0
                {
                    return Err(failure(error).into());
                }
                return Ok(());
            }
            validate(value.to_str().ok_or("Invalid address")?)?;
            let file = gtk
                .owned((gtk.g_file_new_for_uri)(arg.as_ptr()))
                .ok_or("Invalid server")?;
            let op = gtk
                .owned((gtk.gtk_mount_operation_new)(null_mut()))
                .ok_or("Cannot open authentication prompt")?;
            let pending = Pending {
                gtk: &gtk,
                done: false.into(),
                error: null_mut::<Error>().into(),
            };
            (gtk.g_file_mount_enclosing_volume)(
                file.0,
                0,
                op.0,
                null_mut(),
                mounted,
                (&pending as *const Pending<'_>).cast_mut().cast(),
            );
            while !pending.done.get() {
                (gtk.g_main_context_iteration)(null_mut(), 1);
            }
            let error = pending.error.get();
            let path = (gtk.g_file_get_path)(file.0);
            if !path.is_null() {
                let path = CStr::from_ptr(path).to_bytes();
                if Path::new(std::ffi::OsStr::from_bytes(path)).is_dir() {
                    std::io::stdout().write_all(path)?;
                    return Ok(());
                }
            }
            if !error.is_null() {
                return Err(failure(error).into());
            }
            Err("The share is unavailable as a folder. Install GVfs FUSE and the SFTP or SMB backend.".into())
        }
    }
    pub fn run(mode: &str, arg: &Path) -> Res<Option<PathBuf>> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(mode).arg(arg);
        if mode == "--nova-choose" {
            if !cmd.status()?.success() {
                return Err(
                    "Open With failed. Check GTK 3 and the application association.".into(),
                );
            }
            return Ok(None);
        }
        let r = cmd.output()?;
        if !r.status.success() {
            return Err(String::from_utf8_lossy(&r.stderr).trim().to_string().into());
        }
        let p = PathBuf::from(std::ffi::OsString::from_vec(r.stdout));
        if !p.is_absolute() || !p.is_dir() {
            return Err("Cannot browse this mount.".into());
        }
        Ok(Some(p))
    }
}

fn main() {
    if let Ok(folder) = portable_folder() {
        if folder.is_dir() {
            let _ = PORTABLE.set(folder);
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(mode @ ("--nova-choose" | "--nova-connect")) = std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|a| a.to_str())
    {
        if let Some(arg) = std::env::args_os().nth(2) {
            if let Err(e) = desktop::child(mode, &arg) {
                eprintln!("{e}");
                std::process::exit(1)
            }
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if !cfg!(feature = "browser-host")
        && std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
        && std::env::args_os().nth(1).is_none_or(|a| a != "--version")
    {
        eprintln!("Nova needs an X11 or Wayland desktop session.");
        std::process::exit(1)
    }
    if cfg!(feature = "browser-host") {
        browser::host();
        return;
    }
    let mut args = std::env::args_os().skip(1).peekable();
    let restart = args.peek().is_some_and(|x| x == "--refresh");
    let incoming = args.peek().is_some_and(|x| x == "--browser-inbox");
    if restart || incoming {
        args.next();
    }
    if args.peek().is_some_and(|x| x == "--version") {
        println!("Nova {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let mut paths: Vec<_> = args
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .filter_map(|p| std::path::absolute(p).ok())
        .collect();
    if paths.is_empty() && !incoming {
        paths.push(home())
    }
    let _lock = match session(&paths, restart) {
        Ok(Some(f)) => f,
        Ok(None) => return,
        Err(e) => return notify(e),
    };
    let options = eframe::NativeOptions {
        viewport: viewport(true),
        persistence_path: PORTABLE.get().map(|root| root.join("window.ron")),
        vsync: true,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    if let Err(e) = eframe::run_native(
        "Nova",
        options,
        Box::new(move |cc| Ok(Box::new(Nova::new(&cc.egui_ctx, paths)))),
    ) {
        notify(e)
    }
}

// 07  Tests ══════════════════════════════════════════════════════════════════
// ── Regression suite. Uses isolated temporary files and headless egui frames. ─
#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "nova-test-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn never_replace_existing() -> Res {
        let f = Fixture::new();
        let a = f.0.join("file.txt");
        fs::write(&a, "original")?;
        assert!(staged(&a, |_, _| Ok(())).is_err());
        assert_eq!(title(&unique(&a)), "file (2).txt");
        assert!(child(&f.0, "../escape").is_err());
        assert!(child(&f.0, "C:\\escape").is_err());
        assert_eq!(fs::read_to_string(a)?, "original");
        Ok(())
    }
    #[test]
    fn zip_roundtrip() -> Res {
        let f = Fixture::new();
        let src = f.0.join("folder");
        fs::create_dir(&src)?;
        fs::write(src.join("☀.txt"), "Nova")?;
        let z = f.0.join("test.zip");
        compress(&[src], &z, 6, &Meter::default())?;
        let out = f.0.join("out");
        extract(&z, &out, true, &Meter::default())?;
        assert!(out.join("test.zip").is_file());
        assert!(!z.exists());
        assert_eq!(fs::read_to_string(out.join("folder/☀.txt"))?, "Nova");
        Ok(())
    }
    #[test]
    fn zip_traversal_rejected() -> Res {
        let f = Fixture::new();
        let z = f.0.join("bad.zip");
        let mut writer = zip::ZipWriter::new(File::create_new(&z)?);
        writer.start_file("../escape", zip::write::SimpleFileOptions::default())?;
        writer.write_all(b"bad")?;
        writer.finish()?;
        assert!(extract(&z, &f.0.join("out"), true, &Meter::default()).is_err());
        assert!(z.exists() && !f.0.join("escape").exists());
        Ok(())
    }
    #[test]
    fn cancel_and_nested_copy() -> Res {
        let f = Fixture::new();
        let a = f.0.join("a");
        fs::create_dir(&a)?;
        let b = a.join("b");
        fs::write(&b, b"abc")?;
        assert!(copy_item(&a, &a.join("loop"), &Meter::default()).is_err());
        let meter = Meter::default();
        meter.cancel.store(true, Relaxed);
        assert!(copy_item(&b, &f.0.join("cancelled"), &meter).is_err());
        assert!(!f.0.join("cancelled").exists());
        assert_eq!(
            digest(&b, &Meter::default())?,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        Ok(())
    }
    #[test]
    fn mixed_size_sort() -> Res {
        let f = Fixture::new();
        let a = f.0.join("a.png");
        let b = f.0.join("b");
        fs::write(&a, [0u8; 32])?;
        fs::create_dir(&b)?;
        let mut list = vec![Entry::read(a).unwrap(), Entry::read(b).unwrap()];
        list[1].size = Some(512);
        assert!(list[0].matches("images <1gb"));
        assert!(!list[0].matches(">1mb"));
        let mut prefs = Prefs {
            sort: 2,
            ..Default::default()
        };
        sort_rows(&mut list, &prefs);
        assert!(list[0].dir);
        prefs.sort = 1;
        prefs.desc = false;
        sort_rows(&mut list, &prefs);
        assert!(!list[0].dir);
        Ok(())
    }
    #[test]
    fn streaming_and_ranges() -> Res {
        let m = Meter::default();
        let rate = Rate::default();
        let mut bytes = vec![];
        assert_eq!(pump(&b"abc"[..], &mut bytes, &m, Some(&rate))?, 3);
        assert_eq!(bytes, b"abc");
        let f = Fixture::new();
        assert!(download_path("file:///etc/passwd", &f.0).is_err());
        assert_eq!(
            download_path("https://example.org/file.zip?token=abc", &f.0)?,
            f.0.join("file.zip")
        );
        Ok(())
    }
    #[test]
    fn ui_smoke() -> Res {
        let f = Fixture::new();
        for n in ["A", "B", "C"] {
            fs::write(f.0.join(n), b"a")?;
        }
        let ctx = Context::default();
        let mut s = Shared::new();
        s.prefs = Prefs::default();
        skin(&ctx, 4);
        let mut b = Browser::new(f.0.clone(), &s);
        for _ in 0..50 {
            b.tick(&s);
            if b.rows.len() == 3 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(b.rows.len(), 3);
        b.select(0, Modifiers::NONE);
        b.select(2, Modifiers::SHIFT);
        assert_eq!(b.selected.len(), 3);
        b.select(1, Modifiers::CTRL);
        assert_eq!(b.selected.len(), 2);
        for i in 0..12 {
            s.prefs.view = i / 2 % 3;
            b.processes = i == 6 || i == 7;
            b.dialog = match i {
                8 | 9 => Some(Dialog::Settings),
                10 | 11 => Some(Dialog::Download),
                _ => None,
            };
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                ..Default::default()
            };
            let out = ctx.run(raw, |ctx| b.frame(ctx, &mut s));
            let labels: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|v| {
                    if let Shape::Text(t) = &v.shape {
                        Some((t.galley.text(), t.pos))
                    } else {
                        None
                    }
                })
                .collect();

            assert!(labels.iter().any(|(label, _)| *label == "+ Download"));
            if i == 1 {
                assert!(labels.iter().any(|(label, _)| *label == "A"))
            }
            if i == 7 {
                assert!(labels.iter().any(|(label, _)| *label == "Processes"))
            }
            if i == 9 {
                assert!(labels.iter().any(|(label, _)| *label == "Save"))
            }
        }
        Ok(())
    }
    #[test]
    fn pointer_routing() -> Res {
        let f = Fixture::new();
        fs::write(f.0.join("example.txt"), "hello")?;
        let ctx = Context::default();
        let mut s = Shared::new();
        s.prefs = Prefs::default();
        skin(&ctx, 4);
        let mut b = Browser::new(f.0.clone(), &s);
        let mut tick = |events: Vec<Event>| {
            let raw = RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                ..Default::default()
            };
            let out = ctx.run(raw, |ctx| b.frame(ctx, &mut s));
            let labels = out
                .shapes
                .into_iter()
                .filter_map(|v| {
                    if let Shape::Text(t) = v.shape {
                        Some(t.galley.text().to_owned())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            (labels, b.selected.len(), b.processes)
        };
        for _ in 0..8 {
            tick(vec![]);
            thread::sleep(Duration::from_millis(8))
        }
        let mut click = |x, y, button| {
            let pos = pos2(x, y);
            tick(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                tick(vec![Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            tick(vec![]);
            tick(vec![])
        };
        let primary = PointerButton::Primary;
        let secondary = PointerButton::Secondary;
        assert_eq!(click(307., 160., primary).1, 1);
        let labels = click(307., 160., secondary).0;
        assert!(labels.iter().any(|t| t == "Rename"), "{labels:?}");
        click(800., 130., primary);
        let labels = click(30., 30., primary).0;
        assert!(labels.iter().any(|t| t == "Settings"), "{labels:?}");
        click(800., 130., primary);
        assert!(click(520., 696., primary).2);
        let (_, n, open) = click(20., 160., primary);
        assert!(!open);
        assert_eq!(n, 0);
        Ok(())
    }
    // Generated with the Python 0.10.5 scrypt and AES-GCM settings, fixed test salt and nonce.
    #[test]
    fn python_envelope() -> Res {
        let f = Fixture::new();
        let encrypted = f.0.join("test.novaenc");
        let plain = f.0.join("test");
        fs::write(
            &encrypted,
            [
                78, 79, 86, 65, 69, 78, 67, 49, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14,
                15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 57, 101, 107, 8, 57, 131, 59,
                126, 93, 140, 167, 178, 140, 29, 8, 173, 13, 167, 32, 212, 250, 5, 228, 138, 50,
                25, 133,
            ],
        )?;
        crypt(&encrypted, &plain, "nova-test", true, &Meter::default())?;
        assert_eq!(fs::read_to_string(plain)?, "Nova 0.10.5");
        let other = f.0.join("wrong");
        assert!(crypt(&encrypted, &other, "wrong", true, &Meter::default()).is_err());
        assert!(!other.exists());
        Ok(())
    }
    #[test]
    fn png_to_pdf_and_bulk_rename() -> Res {
        let f = Fixture::new();
        let src = f.0.join("a.png");
        image::RgbImage::new(16, 16).save(&src)?;
        let pdf = f.0.join("out.pdf");
        pdf_images(&[src.clone(), src.clone()], &pdf, &Meter::default())?;
        assert!(fs::read(&pdf)?.starts_with(b"%PDF-"));
        let plan = bulk_plan(&[src, pdf], "Nova")?;
        bulk_apply(&plan)?;
        assert!(f.0.join("Nova 01.png").is_file());
        assert!(f.0.join("Nova 02.pdf").is_file());
        Ok(())
    }
    #[test]
    fn archive_folders() -> Res {
        let f = Fixture::new();
        let root = f.0.join("source");
        fs::create_dir(&root)?;
        fs::write(root.join("data"), b"hello")?;
        let z = f.0.join("file.zip");
        compress(&[root], &z, 1, &Meter::default())?;
        let mut a = Archive::read(&z, f.0.clone())?;
        assert_eq!(a.level().len(), 1);
        a.inside = "source".into();
        assert_eq!(a.level().values().next().unwrap().unwrap().1, 5);
        Ok(())
    }
    #[test]
    #[ignore = "requires an Internet connection"]
    fn https_download() -> Res {
        let f = Fixture::new();
        let p = f.0.join("egui.crate");
        download(
            "https://static.crates.io/crates/egui/egui-0.31.1.crate",
            &p,
            &Meter::default(),
            &Rate::default(),
            4,
        )?;
        assert_eq!(
            digest(&p, &Meter::default())?,
            "25dd34cec49ab55d85ebf70139cb1ccd29c977ef6b6ba4fe85489d6877ee9ef3"
        );
        Ok(())
    }
    #[test]
    fn drag_and_navigation() -> Res {
        let f = Fixture::new();
        fs::create_dir(f.0.join("Child"))?;
        fs::write(f.0.join("file.txt"), "text")?;
        let ctx = Context::default();
        let mut s = Shared::new();
        s.prefs = Prefs::default();
        skin(&ctx, 4);
        let mut b = Browser::new(f.0.clone(), &s);
        let mut tick = |events: Vec<Event>| {
            let raw = RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| b.frame(ctx, &mut s));
            (b.selected.len(), b.edit, b.rows.len())
        };
        for _ in 0..8 {
            tick(vec![]);
            thread::sleep(Duration::from_millis(6))
        }
        let start = pos2(630., 344.);
        let end = pos2(261., 122.);
        let press = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        tick(vec![Event::PointerMoved(start)]);
        tick(vec![press(start, true)]);
        tick(vec![Event::PointerMoved(end)]);
        tick(vec![]);
        let (n, _, count) = tick(vec![press(end, false)]);
        assert_eq!(count, 2);
        assert_eq!(n, 2);
        let path = pos2(390., 30.);
        tick(vec![Event::PointerMoved(path)]);
        tick(vec![press(path, true)]);
        tick(vec![press(path, false)]);
        assert!(tick(vec![]).1);
        tick(vec![Event::PointerMoved(start)]);
        tick(vec![press(start, true)]);
        tick(vec![press(start, false)]);
        assert!(!tick(vec![]).1);
        Ok(())
    }

    #[test]
    fn process_overlay_and_scroll_clearance() -> Res {
        let f = Fixture::new();
        for i in 0..90 {
            fs::write(f.0.join(format!("entry-{i:02}")), b"x")?;
        }
        let ctx = Context::default();
        let mut s = Shared::new();
        s.prefs = Prefs {
            sort: 1,
            desc: false,
            view: 1,
            ..Prefs::default()
        };
        s.drives.clear();
        skin(&ctx, 4);
        let mut b = Browser::new(f.0.clone(), &s);
        for _ in 0..100 {
            b.tick(&s);
            if b.rows.len() == 90 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(b.rows.len(), 90);
        for size in [vec2(1100., 720.), vec2(820., 600.)] {
            let mut last = None;
            for i in 0..9 {
                let mut events = vec![Event::PointerMoved(pos2(470., 310.))];
                if i >= 4 {
                    events.push(Event::MouseWheel {
                        unit: MouseWheelUnit::Point,
                        delta: vec2(0., -8000.),
                        modifiers: Modifiers::NONE,
                    });
                }
                let output = ctx.run(
                    RawInput {
                        events,
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |c| b.frame(c, &mut s),
                );
                let mut panels = Vec::new();
                for shape in output.shapes {
                    match shape.shape {
                        Shape::Rect(r) if r.rect.width() > 150. && r.rect.height() >= 60. => {
                            panels.push(r.rect)
                        }
                        Shape::Text(t) if t.galley.text() == "entry-89" => {
                            last = Some(t.pos.y + t.galley.size().y)
                        }
                        _ => {}
                    }
                }
                if i == 3 {
                    assert!(
                        panels
                            .iter()
                            .any(|r| r.width() == size.x && r.top() == 0. && r.height() == 64.),
                        "{panels:?}"
                    );
                    assert!(
                        panels.iter().any(|r| r.width() == size.x
                            && r.bottom() == size.y
                            && r.height() == 64.),
                        "{panels:?}"
                    );
                    assert!(
                        panels
                            .iter()
                            .any(|r| r.left() == 0. && r.top() == 64. && r.bottom() == size.y),
                        "{panels:?}"
                    );
                    assert!(
                        panels
                            .iter()
                            .any(|r| r.left() > 150. && r.top() == 64. && r.bottom() == size.y),
                        "{panels:?}"
                    );
                }
            }
            assert!(
                last.is_some_and(|y| y <= size.y - 64.),
                "Last row bottom {last:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn live_catalog_keeps_local_results_first() -> Res {
        let temp = Fixture::new();
        let root = temp.0.join("current");
        let other = temp.0.join("other");
        fs::create_dir(&root)?;
        fs::create_dir(&other)?;
        let local = root.join("Z-match.txt");
        let remote = other.join("A-match.txt");
        for file in [&local, &remote] {
            fs::write(file, "match")?
        }
        let cat = Catalog::default();
        cat.building.store(true, Relaxed);
        let (tx, rx) = mpsc::channel();
        cat.search("match".into(), root.clone(), tx, Arc::default(), true);
        let receive = || rx.recv_timeout(Duration::from_secs(3));
        let Scan::Results(mut rows) = receive()? else {
            panic!("missing local results")
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, local);
        assert!(matches!(receive()?, Scan::CaughtUp));
        cat.publish(&mut vec![local.clone(), remote.clone(), remote.clone()]);
        let Scan::Results(mut next) = receive()? else {
            panic!("missing live results")
        };
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].path, remote);
        cat.building
            .store(false, std::sync::atomic::Ordering::Release);
        assert!(matches!(receive()?, Scan::Done));
        let mut s = Shared::new();
        s.prefs = Prefs {
            sort: 1,
            desc: false,
            ..Default::default()
        };
        let mut b = Browser::new(root, &s);
        b.query = "match".into();
        rows.append(&mut next);
        b.rows = rows;
        b.rebuild(&s);
        assert_eq!(b.rows[0].path, local);
        Ok(())
    }
    #[test]
    fn sort_control_and_expanded_geometry() -> Res {
        let f = Fixture::new();
        let ctx = Context::default();
        let mut s = Shared::new();
        s.prefs = Prefs::default();
        skin(&ctx, 4);
        let mut browser = Browser::new(f.0.clone(), &s);
        let render = |b: &mut Browser, s: &mut Shared, size: Vec2, events: Vec<Event>| {
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |c| b.frame(c, s),
            )
        };
        let size = vec2(1100., 720.);
        for _ in 0..3 {
            render(&mut browser, &mut s, size, vec![]);
        }
        let frame = render(&mut browser, &mut s, size, vec![]);
        let pos = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                Shape::Rect(r)
                    if r.rect.size() == Vec2::splat(32.)
                        && r.rect.left() > 500.
                        && r.rect.top() < 100. =>
                {
                    Some(r.rect.center())
                }
                _ => None,
            })
            .expect("standalone direction button");
        let dropdown = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                Shape::Rect(r)
                    if r.rect.right() < pos.x
                        && (pos.x - r.rect.right()) < 30.
                        && r.rect.width() > 120.
                        && (r.rect.center().y - pos.y).abs() < 8. =>
                {
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("sort dropdown");
        assert!(
            (dropdown.center().y - pos.y).abs() < 0.6 && (dropdown.height() - 32.).abs() < 1.,
            "{dropdown:?} vs {pos:?}"
        );
        for expected in [false, true] {
            render(&mut browser, &mut s, size, vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                render(
                    &mut browser,
                    &mut s,
                    size,
                    vec![Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    }],
                );
            }
            assert_eq!(s.prefs.sort, 0);
            assert_eq!(s.prefs.desc, expected);
            assert!(!ctx.memory(|m| m.any_popup_open()));
        }
        browser.processes = true;
        for size in [size, vec2(1920., 1080.), vec2(820., 600.)] {
            for _ in 0..3 {
                render(&mut browser, &mut s, size, vec![]);
            }
            let output = render(&mut browser, &mut s, size, vec![]);
            let found=output.shapes.iter().any(|shape|matches!(&shape.shape,Shape::Rect(r)
                if (r.rect.width()-size.x*0.92).abs()<2.&&(r.rect.height()-size.y*0.92).abs()<2.&&(r.rect.center()-size.to_pos2()*0.5).length()<2.));
            assert!(found, "popup size at {size:?}");
            assert!(!output
                .shapes
                .iter()
                .any(|sh| matches!(&sh.shape,Shape::Text(t) if t.galley.text()=="Close")));
        }
        Ok(())
    }

    // Drive the same egui event path used by the Windows build.
    fn key_frame(
        ctx: &Context,
        b: &mut Browser,
        s: &mut Shared,
        key: Option<Key>,
        mods: Modifiers,
    ) -> FullOutput {
        let events = key
            .into_iter()
            .flat_map(|key| {
                [true, false].map(|pressed| Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: mods,
                })
            })
            .collect();
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                events,
                modifiers: mods,
                ..Default::default()
            },
            |ctx| b.frame(ctx, s),
        )
    }
    fn keyboard_fixture(dir: &Path, count: usize, view: usize) -> (Context, Browser, Shared) {
        let ctx = Context::default();
        let mut s = Shared::new();
        s.prefs = Prefs {
            sort: 1,
            desc: false,
            view,
            ..Default::default()
        };
        skin(&ctx, 4);
        let mut b = Browser::new(dir.to_owned(), &s);
        for _ in 0..80 {
            key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
            if b.rows.len() == count {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(b.rows.len(), count);
        (ctx, b, s)
    }
    #[test]
    fn sort_arrow_orientation() {
        for sort in 0..4 {
            for desc in [true, false] {
                let prefs = Prefs {
                    sort,
                    desc,
                    ..Default::default()
                };
                assert_eq!(
                    prefs.arrow_down(),
                    if matches!(sort, 1 | 3) { !desc } else { desc }
                );
            }
        }
    }
    #[test]
    fn keyboard_grid_cycle_and_scroll() -> Res {
        use Key::*;
        let f = Fixture::new();
        for i in 0..90 {
            fs::write(f.0.join(format!("sample-{i:02}")), b"x")?;
        }
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 90, 0);
        let cols = b.columns_visible;
        assert!(cols > 1);
        for (key, mods, target) in [
            (Tab, Modifiers::NONE, 0),
            (Tab, Modifiers::NONE, 1),
            (Tab, Modifiers::SHIFT, 0),
            (Tab, Modifiers::SHIFT, 89),
            (Tab, Modifiers::NONE, 0),
            (ArrowRight, Modifiers::NONE, 1),
            (ArrowDown, Modifiers::NONE, cols + 1),
            (ArrowUp, Modifiers::NONE, 1),
            (ArrowRight, Modifiers::SHIFT, 2),
            (ArrowRight, Modifiers::SHIFT, 3),
        ] {
            key_frame(&ctx, &mut b, &mut s, Some(key), mods);
            assert_eq!(b.cursor_index(), Some(target), "{key:?} {mods:?}");
        }
        assert_eq!(b.selected.len(), 3);
        let out = key_frame(&ctx, &mut b, &mut s, Some(End), Modifiers::NONE);
        assert_eq!(b.cursor_index(), Some(89));
        assert!(out.shapes.iter().any(
            |sh| matches!(&sh.shape,Shape::Text(t) if t.galley.text()=="sample-89" && t.pos.y<656.)
        ));
        key_frame(&ctx, &mut b, &mut s, Some(Home), Modifiers::NONE);
        assert_eq!(b.cursor_index(), Some(0));
        Ok(())
    }
    #[test]
    fn keyboard_tree_history_and_text_guard() -> Res {
        use Key::*;
        let f = Fixture::new();
        let dir = f.0.join("Folder");
        fs::create_dir(&dir)?;
        fs::write(dir.join("file.txt"), b"ok")?;
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 1, 2);
        let press = |b: &mut Browser, s: &mut Shared, key, mods| {
            key_frame(&ctx, b, s, Some(key), mods);
        };
        press(&mut b, &mut s, ArrowDown, Modifiers::NONE);
        press(&mut b, &mut s, ArrowRight, Modifiers::NONE);
        assert!(b.expanded.contains(&dir));
        for _ in 0..80 {
            b.tick(&s);
            if b.rows.len() == 2 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        press(&mut b, &mut s, ArrowRight, Modifiers::NONE);
        assert_eq!(b.cursor_index(), Some(1));
        press(&mut b, &mut s, ArrowLeft, Modifiers::NONE);
        assert_eq!(b.cursor_index(), Some(0));
        press(&mut b, &mut s, ArrowLeft, Modifiers::NONE);
        assert!(!b.expanded.contains(&dir));
        press(&mut b, &mut s, Enter, Modifiers::NONE);
        assert_eq!(b.dir, dir);
        press(&mut b, &mut s, Backspace, Modifiers::NONE);
        assert_eq!(b.dir, f.0);
        press(&mut b, &mut s, Backspace, Modifiers::SHIFT);
        assert_eq!(b.dir, dir);
        press(&mut b, &mut s, F, Modifiers::CTRL);
        assert!(ctx.wants_keyboard_input());
        press(&mut b, &mut s, Backspace, Modifiers::NONE);
        assert_eq!(b.dir, dir);
        assert!(s.queue.jobs.is_empty());
        Ok(())
    }
    #[test]
    fn delete_keys_are_separate_from_history() -> Res {
        use Key::*;
        let f = Fixture::new();
        let path = f.0.join("file.txt");
        fs::write(&path, b"file")?;
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 1, 1);
        key_frame(&ctx, &mut b, &mut s, Some(Home), Modifiers::NONE);
        key_frame(&ctx, &mut b, &mut s, Some(Backspace), Modifiers::NONE);
        assert!(s.queue.jobs.is_empty() && b.dialog.is_none());
        key_frame(&ctx, &mut b, &mut s, Some(Delete), Modifiers::SHIFT);
        assert!(b.dialog == Some(Dialog::Delete) && s.queue.jobs.is_empty());
        key_frame(&ctx, &mut b, &mut s, Some(Enter), Modifiers::NONE);
        assert!(s.queue.jobs.is_empty());
        b.dialog = None;
        key_frame(&ctx, &mut b, &mut s, Some(Delete), Modifiers::NONE);
        assert!(
            matches!(&s.queue.jobs[0].work,Work::Trash(paths) if paths==std::slice::from_ref(&path))
        );
        assert!(path.exists());
        Ok(())
    }
    #[test]
    fn rename_focus_and_enter_archive() -> Res {
        let f = Fixture::new();
        let p = f.0.join("first.txt");
        fs::write(&p, b"demo")?;
        compress(&[p], &f.0.join("second.zip"), 3, &Meter::default())?;
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 2, 1);
        for k in [Key::Home, Key::F2] {
            key_frame(&ctx, &mut b, &mut s, Some(k), Modifiers::NONE);
        }
        assert!(b.dialog == Some(Dialog::Rename));
        let _ = ctx.run(
            RawInput {
                events: vec![Event::Text("replacement".into())],
                ..Default::default()
            },
            |ctx| b.frame(ctx, &mut s),
        );
        assert_eq!(b.input, "replacement.txt");
        for k in [Key::Escape, Key::End, Key::Enter] {
            key_frame(&ctx, &mut b, &mut s, Some(k), Modifiers::NONE);
        }
        assert!(b.dialog == Some(Dialog::ArchiveView));
        Ok(())
    }

    #[test]
    fn picker_waits_and_preserves_files() -> Res {
        let temp = Fixture::new();
        let link = "https://example.org/one%20two.pdf?token=hidden";
        let target = download_path(link, &temp.0)?;
        assert_eq!(title(&target), "one two.pdf");
        assert_eq!(
            download_path("https://example.org/a%2Fb", &temp.0)?,
            temp.0.join("download")
        );
        let mut q = Queue::new();
        for selection in [None, Some(target.clone()), Some(target.clone())] {
            let (tx, result) = mpsc::channel();
            q.picker = Some(SaveRequest {
                link: link.into(),
                receipt: None,
                result,
            });
            let before = q.jobs.len();
            q.finish_picker();
            assert_eq!(q.jobs.len(), before);
            let accepted = selection.is_some();
            tx.send(Ok(selection)).unwrap();
            q.finish_picker();
            assert_eq!(q.jobs.len(), before + usize::from(accepted));
        }
        assert_eq!(q.jobs[0].path, target);
        assert_eq!(title(&q.jobs[1].path), "one two (2).pdf");
        fs::write(&target, "keep me")?;
        q.queue_destination(link.into(), &target)?;
        assert_eq!(title(&q.jobs[2].path), "one two (3).pdf");
        assert_eq!(fs::read_to_string(target)?, "keep me");
        Ok(())
    }

    #[test]
    fn browser_protocol_only_accepts_web_links() -> Res {
        for (url, valid) in [
            ("https://example.org/a.zip", true),
            ("http://example.org/image.jpg", true),
            ("file:///C:/temp/a", false),
            ("https://name:secret@example.org/x", false),
            ("javascript:void(0)", false),
        ] {
            let raw = serde_json::json!({"url":url}).to_string();
            let mut buf = (raw.len() as u32).to_le_bytes().to_vec();
            buf.extend(raw.as_bytes());
            assert_eq!(browser::read_link(buf.as_slice()).is_ok(), valid);
        }
        assert!(browser::read_link(&u32::MAX.to_le_bytes()[..]).is_err());
        Ok(())
    }

    #[test]
    fn cascade_edges() -> Res {
        for (x, sign) in [(307., 1.), (1070., -1.), (425., 1.)] {
            let tmp = Fixture::new();
            fs::write(tmp.0.join("report.png"), "hello")?;
            let (ctx, mut b, mut s) = keyboard_fixture(&tmp.0, 1, 1);
            let menu = Frame::menu(&ctx.style());
            assert_eq!(menu.shadow, epaint::Shadow::NONE);
            assert_eq!(menu.corner_radius, CornerRadius::ZERO);
            let mut render = |events: Vec<Event>| {
                let result = ctx.run(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                        events,
                        ..Default::default()
                    },
                    |ctx| b.frame(ctx, &mut s),
                );
                result
                    .shapes
                    .into_iter()
                    .filter_map(|x| match x.shape {
                        Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos)),
                        _ => None,
                    })
                    .collect::<HashMap<_, _>>()
            };

            let pos = pos2(x, 125.);
            render(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                render(vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Secondary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            for _ in 0..4 {
                render(vec![]);
            }
            let parent = render(vec![]);
            let row = parent["More"];
            render(vec![Event::PointerMoved(row + vec2(8., 6.))]);
            for _ in 0..4 {
                render(vec![]);
            }
            let child = render(vec![]);
            assert!(child.contains_key("History"), "{child:?}");
            let dx = child["History"].x - row.x;
            assert!(dx * sign >= 248., "Offset {dx} at {x}: {child:?}");
            if x == 425. {
                assert!(child.contains_key("PNG"), "{child:?}");
                continue;
            }
            assert!(child.contains_key("Convert"), "{x}: {child:?}");
            let convert = child["Convert"];
            render(vec![Event::PointerMoved(convert + vec2(5., 5.))]);
            for _ in 0..5 {
                render(vec![]);
            }
            let nested = render(vec![]);
            assert!(nested.contains_key("PNG"), "{nested:?}");
            assert!((nested["PNG"].x - convert.x) * sign >= 248.);
        }
        Ok(())
    }
    #[test]
    fn menu_geometry_and_readme() -> Res {
        let tmp = Fixture::new();
        fs::write(tmp.0.join("report.txt"), "hello")?;
        let (ctx, mut b, mut s) = keyboard_fixture(&tmp.0, 1, 0);
        let menu = Frame::menu(&ctx.style());
        assert_eq!(menu.shadow, epaint::Shadow::NONE);
        assert_eq!(menu.corner_radius, CornerRadius::ZERO);
        let mut render = |events: Vec<Event>| {
            let result = ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| b.frame(ctx, &mut s),
            );
            result
                .shapes
                .into_iter()
                .filter_map(|x| match x.shape {
                    Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos)),
                    _ => None,
                })
                .collect::<HashMap<_, _>>()
        };
        let mut click = |pos: Pos2, button| {
            render(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                render(vec![Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            render(vec![]);
            render(vec![])
        };
        let ctx_menu = click(pos2(307., 160.), PointerButton::Secondary);
        for label in ["New", "Rename", "F2", "Ctrl+C", "Alt+Enter", "Del"] {
            assert!(ctx_menu.contains_key(label), "{ctx_menu:?}");
        }
        assert!(ctx_menu["Properties"].y - ctx_menu["Rename"].y >= 32.);
        click(pos2(900., 160.), PointerButton::Primary);
        let menu = click(pos2(30., 30.), PointerButton::Primary);
        assert!(menu["Readme"].y > menu["Settings"].y);
        assert!(menu.contains_key("Restart") && !menu.contains_key("Refresh"));
        let help = click(menu["Readme"] + vec2(8., 7.), PointerButton::Primary);
        assert!(
            help.contains_key("Navigation") && help.contains_key("Ctrl+N"),
            "{help:?}"
        );
        Ok(())
    }
    #[test]
    fn outlined_dialog_fields() {
        let f = Fixture::new();
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 0, 0);
        for d in [Dialog::Download, Dialog::Server] {
            b.ask(d, vec![]);
            for _ in 0..3 {
                key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
            }
            let out = key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
            assert!(out.shapes.iter().any(|v|matches!(&v.shape,Shape::Rect(r) if r.rect.width()>300. && (27.0..46.0).contains(&r.rect.height()) && r.stroke.width>0. && r.fill.a()>0 && r.fill!=r.stroke.color)));
        }
    }
    #[test]
    fn compact_forms_and_equal_actions() {
        let f = Fixture::new();
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 0, 0);
        for (d, max) in [
            (Dialog::Settings, 720.),
            (Dialog::Download, 385.),
            (Dialog::Server, 195.),
        ] {
            b.ask(d.clone(), vec![]);
            for _ in 0..4 {
                key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
            }
            let out = key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
            let rects: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|v| {
                    if let Shape::Rect(r) = &v.shape {
                        Some(r.rect)
                    } else {
                        None
                    }
                })
                .collect();
            let buttons: Vec<_> = rects
                .iter()
                .filter(|r| (r.size() - vec2(130., 40.)).length() < 1.)
                .collect();
            assert!(
                buttons
                    .windows(2)
                    .any(|w| w[0].top() == w[1].top() && !w[0].intersects(*w[1])),
                "{buttons:?}"
            );
            if d != Dialog::Settings {
                let panel = rects
                    .iter()
                    .find(|r| (460.0..470.0).contains(&r.width()) && r.height() > 100.)
                    .expect("compact dialog");
                assert!(
                    panel.height() < max
                        && (panel.bottom() - buttons.last().unwrap().bottom() - 16.).abs() < 3.,
                    "{panel:?} {buttons:?}"
                );
            }
        }
    }
    #[test]
    fn breadcrumb_feedback() {
        for theme in 0..=NOVA_THEME {
            let ctx = Context::default();
            skin(&ctx, theme);
            let frame = |pos| {
                ctx.run(
                    RawInput {
                        events: vec![Event::PointerMoved(pos)],
                        ..Default::default()
                    },
                    |ctx| {
                        CentralPanel::default().show(ctx, |ui| {
                            interface::breadcrumb(
                                ui,
                                Path::new("Documents"),
                                interface::palette(theme),
                            );
                        });
                    },
                )
            };
            let idle = frame(pos2(300., 200.));
            let hover = frame(pos2(30., 20.));
            assert_eq!(hover.platform_output.cursor_icon, CursorIcon::PointingHand);
            assert_eq!(hover.shapes.len(), idle.shapes.len() + 1);
            assert_ne!(
                frame(pos2(300., 200.)).platform_output.cursor_icon,
                CursorIcon::PointingHand
            );
        }
    }
    #[test]
    fn staged_cancel_and_collision() -> Res {
        let f = Fixture::new();
        let dest = f.0.join("tree");
        let m = Meter::default();
        assert!(safety::staged_tree(&dest, &m, |tmp| {
            fs::write(tmp.join("partial"), b"data")?;
            m.cancel.store(true, Relaxed);
            Ok(())
        })
        .is_err());
        assert_eq!(fs::read_dir(&f.0)?.count(), 0);
        assert!(safety::staged_tree(&dest, &Meter::default(), |_| {
            fs::create_dir(&dest)?;
            fs::write(dest.join("existing"), b"keep")?;
            Ok(())
        })
        .is_err());
        assert_eq!(fs::read(dest.join("existing"))?, b"keep");
        assert_eq!(fs::read_dir(&f.0)?.count(), 1);
        Ok(())
    }
    #[test]
    fn bad_member_leaves_no_partial_folder() -> Res {
        let f = Fixture::new();
        for name in ["NUL.txt", "a/COM²", "folder. /x", "valid/child"] {
            let z = f.0.join("test.zip");
            let mut w = zip::ZipWriter::new(File::create(&z)?);
            for entry in ["valid", name] {
                w.start_file(entry, zip::write::SimpleFileOptions::default())?;
                w.write_all(b"content")?;
            }
            w.finish()?;
            assert!(extract(&z, &f.0.join("out"), true, &Meter::default()).is_err());
            assert!(z.exists());
            assert_eq!(fs::read_dir(&f.0)?.count(), 1);
        }
        Ok(())
    }
    #[test]
    fn overlapping_duplicate_scan() -> Res {
        let f = Fixture::new();
        let path = f.0.join("file");
        fs::write(&path, b"one")?;
        let (note, _) = run(
            Work::Duplicates(vec![f.0.clone(), path]),
            &f.0,
            &Meter::default(),
            &Rate::default(),
            1,
        )?;
        assert_eq!(note, "No duplicates found");
        Ok(())
    }
    #[test]
    fn cancelled_at_eof() -> Res {
        struct LastRead<'a>(&'a Meter);
        impl Read for LastRead<'_> {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                self.0.cancel.store(true, Relaxed);
                Ok(0)
            }
        }
        let m = Meter::default();
        assert!(pump(LastRead(&m), std::io::sink(), &m, None).is_err());
        Ok(())
    }
    #[test]
    fn side_button_press_navigation() -> Res {
        let f = Fixture::new();
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 0, 0);
        for name in ["a", "b", "c"] {
            let dir = f.0.join(name);
            fs::create_dir(&dir)?;
            b.visit(dir, &s);
        }
        let event = |button, pressed| Event::PointerButton {
            pos: pos2(55., 150.),
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let back = PointerButton::Extra1;
        let forward = PointerButton::Extra2;
        let tick = |b: &mut Browser, s: &mut Shared, events| {
            let _ = ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| b.frame(ctx, s),
            );
        };
        b.edit = true;
        tick(&mut b, &mut s, vec![event(back, true)]);
        assert_eq!(b.pos, 2);
        assert!(!b.edit);
        tick(
            &mut b,
            &mut s,
            vec![Event::PointerMoved(pos2(900., 400.)), event(back, false)],
        );
        assert_eq!(b.pos, 2);
        tick(
            &mut b,
            &mut s,
            vec![
                event(back, true),
                event(back, false),
                event(back, true),
                event(back, false),
            ],
        );
        assert_eq!(b.pos, 0);
        fs::remove_dir(f.0.join("a"))?;
        tick(
            &mut b,
            &mut s,
            vec![event(forward, true), event(forward, false)],
        );
        assert_eq!(b.pos, 2);
        b.dialog = Some(Dialog::Settings);
        tick(
            &mut b,
            &mut s,
            vec![event(forward, true), event(forward, false)],
        );
        assert_eq!(b.pos, 2);
        Ok(())
    }
    #[test]
    fn format_target_requires_exact_letter() {
        assert_eq!(drive_index(r"A:\"), Some(0));
        assert_eq!(drive_index(r"z:\"), Some(25));
        for bad in [r"\\host\share", r"D:\data", "C:", "/", "4:\\", ""] {
            assert_eq!(drive_index(bad), None);
        }
        assert!(confirmed_letter(3, "d:"));
        for bad in ["", "D", "D:/", "C:", "E:"] {
            assert!(!confirmed_letter(3, bad));
        }
    }
    #[test]
    fn icon_is_shared() {
        let icon = interface::app_icon();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        assert!(Arc::ptr_eq(&icon, &interface::app_icon()));
    }
    #[test]
    fn stale_catalog_finds_new_game_on_other_drive() -> Res {
        let tmp = Fixture::new();
        let local = tmp.0.join("Downloads");
        let drive = tmp.0.join("OtherDrive");
        let steam = drive.join("SteamLibrary/steamapps/common/Skyrim Special Edition");
        fs::create_dir_all(&steam)?;
        fs::create_dir_all(&local)?;
        let first = local.join("Skyrim notes.txt");
        let exe = steam.join("SkyrimSE.exe");
        let classic = steam.join("TESV.EXE");
        let unrelated = drive.join("Other.exe");
        let old = drive.join("skyrim manual.pdf");
        for p in [
            &first,
            &exe,
            &classic,
            &unrelated,
            &old,
            &steam.join("textures.bsa"),
        ] {
            fs::write(p, b"test")?;
        }
        let cat = Catalog::default();
        cat.publish(&mut vec![old.clone(), drive.join("skyrim-deleted.exe")]);
        assert!(cat.needs_refresh());
        cat.rebuild(vec![local.clone(), drive.clone()]);
        let (tx, rx) = mpsc::channel();
        cat.search("skyrim".into(), local.clone(), tx, Arc::default(), false);
        let mut results = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(5))? {
                Scan::Results(mut rows) => results.append(&mut rows),
                Scan::CaughtUp => continue,
                Scan::Done => break,
                _ => panic!("unexpected response"),
            }
        }
        assert_eq!(results[0].path, first);
        results.sort_by_key(|e| search_rank(e, &local, "skyrim"));
        let paths: Vec<_> = results.iter().map(|e| e.path.clone()).collect();
        assert_eq!(paths[1], exe);
        assert!(paths.contains(&classic));
        assert_eq!(paths.iter().filter(|p| **p == old).count(), 1);
        assert!(!paths.contains(&unrelated));
        assert_eq!(paths.len(), 5, "{paths:?}");
        assert!(!cat.needs_refresh());
        Ok(())
    }
    #[test]
    fn search_hidden_and_filters() -> Res {
        let f = Fixture::new();
        let hidden_dir = f.0.join(".private");
        fs::create_dir(&hidden_dir)?;
        let path = hidden_dir.join("Skyrim.exe");
        fs::write(&path, b"test")?;
        let cat = Catalog::default();
        cat.walk(&f.0);
        for (show, q, count) in [
            (false, "skyrim", 0),
            (true, "skyrim files <1gb", 1),
            (true, "skyrim >1gb", 0),
        ] {
            let (tx, rx) = mpsc::channel();
            cat.search(q.into(), f.0.clone(), tx, Arc::default(), show);
            let mut hits = 0;
            while let Scan::Results(rows) = rx.recv_timeout(Duration::from_secs(3))? {
                hits += rows.len();
            }
            assert_eq!(hits, count);
        }
        Ok(())
    }
    #[test]
    fn locate_selects_result_after_navigation() -> Res {
        let tmp = Fixture::new();
        let dir = tmp.0.join("game");
        fs::create_dir(&dir)?;
        let path = dir.join("Game.exe");
        fs::write(&path, b"test")?;
        let s = Shared::new();
        let mut b = Browser::new(tmp.0.clone(), &s);
        b.query = "game".into();
        b.locate(&path, &s);
        for _ in 0..100 {
            b.tick(&s);
            if b.selected.contains(&path) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(b.dir, dir);
        assert!(b.selected.contains(&path) && b.reveal_cursor && b.query.is_empty());
        Ok(())
    }
    #[test]
    fn toolbar_alignment_at_display_scales() -> Res {
        let tmp = Fixture::new();
        let dir = tmp.0.join("Projects");
        fs::create_dir(&dir)?;
        for (width, scale) in [(820., 1.), (1061., 1.25), (1366., 1.5), (1920., 2.)] {
            let (ctx, mut b, mut s) = keyboard_fixture(&dir, 0, 0);
            ctx.set_pixels_per_point(scale);
            for editing in [false, true] {
                b.edit = editing;
                b.address = "Address".into();
                let mut out = FullOutput::default();
                for _ in 0..4 {
                    out = ctx.run(
                        RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 700.))),
                            ..Default::default()
                        },
                        |c| b.frame(c, &mut s),
                    );
                }
                assert!((out.pixels_per_point - scale).abs() < 0.01);
                let mut fields = Vec::new();
                let mut labels = Vec::new();
                for clip in out.shapes {
                    match clip.shape {
                        Shape::Text(t)
                            if [
                                "Search",
                                "+ Download",
                                if editing { "Address" } else { "Projects" },
                            ]
                            .contains(&t.galley.text())
                                && t.pos.y < 60. =>
                        {
                            labels.push((
                                t.galley.text().to_owned(),
                                t.pos.y + t.galley.size().y / 2.,
                            ));
                        }
                        Shape::Rect(r)
                            if r.rect.top() < 20.
                                && (r.rect.height() - 40.).abs() < 0.6
                                && r.rect.width() > 120. =>
                        {
                            fields.push(r.rect)
                        }
                        _ => {}
                    }
                }
                assert_eq!(labels.len(), 3, "{labels:?} at {scale}");
                assert!(
                    labels.iter().all(|(_, y)| (*y - 32.).abs() <= 1.0),
                    "{labels:?} at {scale}"
                );
                assert_eq!(fields.len(), 3, "{fields:?}");
                assert!(fields.iter().all(|r| (r.center().y - 32.).abs() < 0.6));
                assert!((fields[2].right() - width + 12.).abs() < 1.1, "{fields:?}");
                assert!(fields
                    .windows(2)
                    .all(|p| (p[1].left() - p[0].right() - 8.).abs() < 1.));
            }
        }
        Ok(())
    }
    #[test]
    fn list_header_alignment() -> Res {
        let f = Fixture::new();
        fs::write(f.0.join("example.txt"), b"Nova")?;
        for view in [1, 2] {
            let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 1, view);
            let out = key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
            let labels = out
                .shapes
                .into_iter()
                .filter_map(|v| {
                    if let Shape::Text(t) = v.shape {
                        Some((t.galley.text().to_owned(), t.pos.x))
                    } else {
                        None
                    }
                })
                .collect::<HashMap<_, _>>();
            for (column, value) in [("Size", "4 B"), ("Type", "TXT")] {
                assert!((labels[column] - labels[value]).abs() < 1., "{labels:?}");
            }
        }
        Ok(())
    }
    #[test]
    fn all_compression_levels() -> Res {
        let f = Fixture::new();
        let src = f.0.join("input.txt");
        let payload = b"Compression check".repeat(1000);
        fs::write(&src, &payload)?;
        for n in 1..=9 {
            let archive = f.0.join(format!("{n}.zip"));
            let output = f.0.join(n.to_string());
            compress(std::slice::from_ref(&src), &archive, n, &Meter::default())?;
            extract(&archive, &output, false, &Meter::default())?;
            assert_eq!(fs::read(output.join("input.txt"))?, payload);
        }
        Ok(())
    }
    #[test]
    fn compatible_index_pages() -> Res {
        let paths: Vec<_> = (0..2051)
            .map(|i| PathBuf::from(format!("D:/Games/日本語/Ω-{i}.exe")))
            .collect();
        let bytes = serde_json::to_vec(&paths)?;
        let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
        assert_eq!(snapshot.0.len(), 3);
        assert_eq!(serde_json::to_vec(&snapshot)?, bytes);
        assert_eq!(
            snapshot.0.iter().flat_map(|p| p.iter()).collect::<Vec<_>>(),
            paths.iter().map(PathBuf::as_path).collect::<Vec<_>>()
        );
        Ok(())
    }
    #[test]
    #[cfg(unix)]
    fn non_utf8_index_page() {
        use std::os::unix::ffi::OsStringExt;
        let p = PathBuf::from(std::ffi::OsString::from_vec(vec![0xff, b'x']));
        let page = PathPage::pack(vec![p.clone()]);
        assert_eq!(page.iter().next(), Some(p.as_path()));
    }
    #[test]
    fn shared_tree_metadata() -> Res {
        let f = Fixture::new();
        let dir = f.0.join("folder");
        fs::create_dir(&dir)?;
        fs::write(dir.join("inner.TXT"), b"42")?;
        let list = vec![Entry::read(dir.clone()).unwrap()];
        let cache = HashMap::from([
            (f.0.clone(), list),
            (
                dir.clone(),
                vec![Entry::read(dir.join("inner.TXT")).unwrap()],
            ),
        ]);
        let mut rows = vec![];
        tree(
            &f.0,
            &cache,
            &HashSet::from([dir.clone()]),
            &Prefs {
                view: 2,
                ..Default::default()
            },
            0,
            &mut rows,
        );
        assert_eq!(rows[1].depth, 1);
        assert_eq!(cache[&dir][0].depth, 0);
        assert!(Arc::ptr_eq(&rows[1].info, &cache[&dir][0].info));
        Ok(())
    }
    #[test]
    fn folder_totals_across_sorts() -> Res {
        let f = Fixture::new();
        let a = f.0.join("a");
        let b = f.0.join("b");
        fs::create_dir(&a)?;
        fs::create_dir(&b)?;
        let (_, mut browser, mut s) = keyboard_fixture(&f.0, 2, 1);
        (browser.tx, browser.rx) = mpsc::channel();
        for sort in 0..4 {
            s.prefs.sort = sort;
            s.prefs.desc = true;
            browser
                .tx
                .send(Scan::Rows(
                    f.0.clone(),
                    vec![
                        Entry::read(a.clone()).unwrap(),
                        Entry::read(b.clone()).unwrap(),
                    ],
                ))
                .unwrap();
            browser.tick(&s);
            let first = browser.rows[0].path.clone();
            let second = browser.rows[1].path.clone();
            browser
                .tx
                .send(Scan::Sizes(HashMap::from([
                    (first.clone(), 1),
                    (second.clone(), 99),
                ])))
                .unwrap();
            browser.tick(&s);
            assert_eq!(
                browser.rows[0].path,
                if sort == 2 { second.clone() } else { first }
            );
            for rows in [&browser.rows, &browser.cache[&f.0]] {
                assert_eq!(
                    rows.iter().find(|e| e.path == second).unwrap().size,
                    Some(99)
                );
            }
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_copy_modes_and_links() -> Res {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let f = Fixture::new();
        let src = f.0.join("run");
        let copy = f.0.join("copy");
        fs::write(&src, b"contents")?;
        fs::set_permissions(&src, fs::Permissions::from_mode(0o4700))?;
        copy_item(&src, &copy, &Meter::default())?;
        assert_eq!(copy.metadata()?.permissions().mode() & 0o7777, 0o700);
        let link = f.0.join("link");
        symlink(&src, &link)?;
        assert!(copy_item(&link, &f.0.join("bad"), &Meter::default()).is_err());
        assert!(rename(&link, &copy).is_err());
        assert!(link.is_symlink());
        assert_eq!(fs::read(copy)?, b"contents");
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_names_and_publish() -> Res {
        let f = Fixture::new();
        for bad in [".", "..", "a/b", "/absolute", ""] {
            assert!(local_child(&f.0, bad).is_err())
        }
        let path = local_child(&f.0, "CON: <test>?")?;
        staged(&path, |mut out, _| Ok(out.write_all(b"original")?))?;
        assert!(staged(&path, |mut out, _| Ok(out.write_all(b"replacement")?)).is_err());
        assert_eq!(fs::read(path)?, b"original");
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_mount_filters() -> Res {
        let disks=mount_candidates(br#"{"blockdevices":[{"path":"/dev/sda1","fstype":"ext4","mountpoints":["/"]},{"path":"/dev/sdb2","fstype":"exfat","label":"Backup","size":"500G","mountpoints":[null]},{"path":"/dev/sdc","fstype":"swap","mountpoints":[null]}]}"#)?;
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0].0, Path::new("/dev/sdb2"));
        assert!(request_mount("/dev/null".into()).is_err());
        assert!(virtual_root(Path::new("/proc/1")));
        assert!(!virtual_root(Path::new("/run/media/user/Backup")));
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_trash_restore() -> Res {
        if std::env::var_os("NOVA_ISOLATED_TRASH").is_none() {
            let f = Fixture::new();
            let status = Command::new(std::env::current_exe()?)
                .args(["--exact", "tests::linux_trash_restore"])
                .env("HOME", &f.0)
                .env("XDG_DATA_HOME", f.0.join("data"))
                .env("NOVA_ISOLATED_TRASH", "1")
                .status()?;
            assert!(status.success());
            return Ok(());
        }
        let f = Fixture::new();
        let p = f.0.join("restore.txt");
        fs::write(&p, b"test")?;
        trash::delete(&p)?;
        assert!(!p.exists());
        let item = trash::os_limited::list()?
            .into_iter()
            .find(|i| i.original_path() == p)
            .ok_or("Missing trash item")?;
        trash::os_limited::restore_all([item])?;
        assert_eq!(fs::read(p)?, b"test");
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn remote_uri_validation() {
        for good in [
            "sftp://luke@host:2222/home/luke",
            "smb://server/Shared%20Folder",
        ] {
            assert!(desktop::validate(good).is_ok())
        }
        for bad in [
            "file:///tmp",
            "smb://server",
            "sftp://user:secret@host/home",
            "https://host/share",
            "smb://host/share?password=x",
            "sftp:///",
        ] {
            assert!(desktop::validate(bad).is_err(), "{bad}")
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn cross_filesystem_roundtrip() -> Res {
        use std::os::unix::fs::MetadataExt;
        let f = Fixture::new();
        if !Path::new("/dev/shm").is_dir()
            || f.0.metadata()?.dev() == fs::metadata("/dev/shm")?.dev()
        {
            return Ok(());
        }
        let other = Path::new("/dev/shm").join(f.0.file_name().unwrap());
        fs::create_dir(&other)?;
        let other = Fixture(other);
        let src = f.0.join("tree");
        let dst = other.0.join("tree");
        fs::create_dir_all(src.join("empty"))?;
        let content = b"nova".repeat(40000);
        fs::write(src.join("file"), &content)?;
        relocate(&src, &dst, &Meter::default())?;
        assert!(!src.exists() && dst.join("empty").is_dir());
        assert_eq!(fs::read(dst.join("file"))?, content);
        bulk_apply(&vec![(dst.clone(), src.clone())])?;
        assert!(src.exists() && !dst.exists());
        assert_eq!(fs::read(src.join("file"))?, content);
        let file = src.join("file");
        relocate(&file, &dst, &Meter::default())?;
        assert!(!file.exists());
        assert_eq!(fs::read(&dst)?, content);
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn move_refuses_collision_cancel_and_link() -> Res {
        let f = Fixture::new();
        let src = f.0.join("source");
        let dst = f.0.join("target");
        fs::write(&src, b"remain")?;
        fs::write(&dst, b"original")?;
        assert!(cross_move(&src, &dst, &Meter::default()).is_err());
        assert_eq!(fs::read(&dst)?, b"original");
        fs::remove_file(&dst)?;
        let m = Meter::default();
        m.cancel.store(true, Relaxed);
        assert!(cross_move(&src, &dst, &m).is_err());
        let link = f.0.join("link");
        std::os::unix::fs::symlink(&src, &link)?;
        assert!(cross_move(&link, &dst, &Meter::default()).is_err());
        assert!(!dst.exists());
        assert_eq!(fs::read(src)?, b"remain");
        Ok(())
    }
    #[test]
    fn email_attachments_keep_originals() -> Res {
        let f = Fixture::new();
        let folder = f.0.join("Notes");
        fs::create_dir_all(folder.join("Nested"))?;
        fs::write(folder.join("Nested/plan.txt"), b"draft")?;
        let file = f.0.join("existing.zip");
        fs::write(&file, b"unchanged")?;
        let temp;
        {
            let set = Attachments::prepare(&[file.clone(), folder.clone()])?;
            assert_eq!(set.files[0], file);
            assert_eq!(set.files[1].file_name().unwrap(), "Notes.zip");
            temp = set.temp.clone().unwrap();
            let mut zip = zip::ZipArchive::new(File::open(&set.files[1])?)?;
            let mut body = String::new();
            zip.by_name("Notes/Nested/plan.txt")?
                .read_to_string(&mut body)?;
            assert_eq!(body, "draft");
        }
        assert!(!temp.exists());
        assert_eq!(fs::read(file)?, b"unchanged");
        assert!(folder.join("Nested/plan.txt").is_file());
        Ok(())
    }
    fn wheel_frame(
        ctx: &Context,
        b: &mut Browser,
        s: &mut Shared,
        pos: Pos2,
        dy: f32,
        ctrl: bool,
    ) -> FullOutput {
        let modifiers = Modifiers {
            ctrl,
            command: ctrl,
            ..Modifiers::default()
        };
        let events = vec![
            Event::PointerMoved(pos),
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: vec2(0., dy),
                modifiers,
            },
        ];
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                events,
                modifiers,
                ..Default::default()
            },
            |ctx| b.frame(ctx, s),
        )
    }
    #[test]
    fn wheel_pans_long_path() -> Res {
        let f = Fixture::new();
        let dir =
            f.0.join("One long folder/Second lengthy folder/Another folder/Final folder");
        fs::create_dir_all(&dir)?;
        let (ctx, mut b, mut s) = keyboard_fixture(&dir, 0, 1);
        let read = |out: FullOutput| {
            out.shapes
                .into_iter()
                .find_map(|sh| match sh.shape {
                    Shape::Text(t) if t.galley.text() == "Final folder" && t.pos.y < 65. => {
                        Some(t.pos.x)
                    }
                    _ => None,
                })
                .unwrap()
        };
        let pos = pos2(320., 32.);
        let before = read(wheel_frame(&ctx, &mut b, &mut s, pos, 0., false));
        wheel_frame(&ctx, &mut b, &mut s, pos, 35., false);
        let after = read(wheel_frame(&ctx, &mut b, &mut s, pos, 0., false));
        assert!(after > before + 1., "{before} -> {after}");
        assert_eq!(b.dir, dir);
        Ok(())
    }
    #[test]
    fn wheel_scales_rows_and_preserves_grid() -> Res {
        let f = Fixture::new();
        fs::write(f.0.join("Demo.txt"), b"")?;
        for view in [1, 2] {
            let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 1, view);
            let pos = pos2(400., 165.);
            let measure = |out: FullOutput| {
                out.shapes
                    .into_iter()
                    .find_map(|sh| match sh.shape {
                        Shape::Text(t) if t.galley.text() == "Demo.txt" => Some(t.galley.size().x),
                        _ => None,
                    })
                    .unwrap()
            };
            let before = measure(wheel_frame(&ctx, &mut b, &mut s, pos, 0., false));
            for _ in 0..4 {
                wheel_frame(&ctx, &mut b, &mut s, pos, 30., true);
            }
            let after = measure(wheel_frame(&ctx, &mut b, &mut s, pos, 0., false));
            assert!(after > before);
            assert_eq!(s.prefs.row_zoom, 120.);
            assert_eq!(s.prefs.grid, 100.);
        }
        Ok(())
    }
    #[test]
    fn nested_drop_queues_only_deepest_folder() -> Res {
        let f = Fixture::new();
        let first = f.0.join("Destination");
        let child = first.join("Child");
        let deep = child.join("Grandchild");
        fs::create_dir_all(&deep)?;
        let src = f.0.join("source.txt");
        fs::write(&src, b"data")?;
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 2, 1);
        let out = key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
        let pos = out
            .shapes
            .into_iter()
            .find_map(|sh| match sh.shape {
                Shape::Text(t) if t.galley.text() == "Destination" => Some(t.pos + vec2(8., 7.)),
                _ => None,
            })
            .unwrap();
        let frame = |b: &mut Browser, s: &mut Shared, time: f64, pt: Pos2, release: bool| {
            let mut events = vec![Event::PointerMoved(pt)];
            if release {
                events.push(Event::PointerButton {
                    pos: pt,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                })
            }
            let _ = ctx.run(
                RawInput {
                    events,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| b.frame(ctx, s),
            );
        };
        DragAndDrop::set_payload(&ctx, vec![src.clone()]);
        frame(&mut b, &mut s, 2., pos, false);
        assert!(b.preview.pane.is_none());
        frame(&mut b, &mut s, 2.55, pos, false);
        let r = b.preview.pane.as_ref().unwrap().rect;
        for i in 0..50 {
            frame(&mut b, &mut s, 2.56 + i as f64 * 0.005, pos, false);
            if b.preview.pane.as_ref().unwrap().folders.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(3));
        }
        let first_row = r.min + vec2(56., 58.);
        frame(&mut b, &mut s, 3., first_row, false);
        frame(&mut b, &mut s, 3.55, first_row, false);
        assert_eq!(b.preview.pane.as_ref().unwrap().dir, child);
        for i in 0..50 {
            frame(&mut b, &mut s, 3.56 + i as f64 * 0.005, first_row, false);
            if b.preview.pane.as_ref().unwrap().folders.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(3));
        }
        frame(&mut b, &mut s, 4., first_row + vec2(16., 0.), true);
        assert_eq!(s.queue.jobs.len(), 1);
        assert_eq!(s.queue.jobs[0].path, deep);
        assert!(matches!(&s.queue.jobs[0].work,Work::Move(v) if v==&[src]));
        assert_eq!(b.dir, f.0);
        assert!(b.preview.pane.is_none());
        Ok(())
    }
    #[test]
    fn selected_sort_has_one_pill_and_trailing_arrow() -> Res {
        let f = Fixture::new();
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 0, 1);
        for view in [1, 2] {
            s.prefs.view = view;
            for (sort, name) in ["Last modified", "Name", "Size", "Type"]
                .into_iter()
                .enumerate()
            {
                s.prefs.sort = sort;
                let out = key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
                let mut labels = 0;
                for shape in &out.shapes {
                    let Shape::Text(t) = &shape.shape else {
                        continue;
                    };
                    if t.pos.y > 105.
                        || !["Last modified", "Name", "Size", "Type"].contains(&t.galley.text())
                    {
                        continue;
                    }
                    labels += 1;
                    let r = Rect::from_min_size(t.pos, t.galley.size());
                    let bubble = out.shapes.iter().find_map(|p| match &p.shape {
                        Shape::Rect(bg)
                            if bg.rect.contains(r.center())
                                && (bg.rect.height() - 32.).abs() < 1. =>
                        {
                            Some(bg.rect)
                        }
                        _ => None,
                    });
                    assert_eq!(bubble.is_some(), t.galley.text() == name);
                    if let Some(rect) = bubble {
                        assert!(out.shapes.iter().any(|s|matches!(&s.shape,Shape::LineSegment{points,..} if points.iter().all(|pt|rect.contains(*pt)&&pt.x>r.right()))));
                    }
                }
                assert_eq!(labels, 4);
            }
        }
        Ok(())
    }
    #[test]
    fn folders_lead_only_in_downward_type_sort() -> Res {
        let tmp = Fixture::new();
        fs::create_dir(tmp.0.join("Middle"))?;
        fs::write(tmp.0.join("A.aaa"), "a")?;
        fs::write(tmp.0.join("Z.zzz"), "z")?;
        let (_, mut b, mut s) = keyboard_fixture(&tmp.0, 3, 1);
        assert!(!b.rows[0].dir);
        b.sort(3, &mut s);
        assert!(s.prefs.arrow_down() && b.rows[0].dir);
        assert_eq!(b.rows[1].name, "A.aaa");
        b.sort(3, &mut s);
        assert!(!s.prefs.arrow_down() && b.rows[2].dir);
        assert_eq!(b.rows[0].name, "Z.zzz");
        Ok(())
    }
    #[test]
    fn dropping_back_cancels_without_masking_invalid_moves() -> Res {
        let f = Fixture::new();
        let folder = f.0.join("Folder");
        let sub = folder.join("Nested");
        fs::create_dir_all(&sub)?;
        let file = f.0.join("Demo.txt");
        fs::write(&file, "example")?;
        let (_, mut b, mut s) = keyboard_fixture(&f.0, 2, 1);
        b.drop_files(
            &mut s,
            vec![file.clone(), folder.clone()],
            f.0.clone(),
            true,
        );
        b.drop_files(&mut s, vec![folder.clone()], folder.clone(), true);
        assert!(b.dialog.is_none() && s.queue.jobs.is_empty() && s.queue.undo.is_empty());
        b.drop_files(&mut s, vec![folder], sub, true);
        assert!(b.dialog == Some(Dialog::Notice) && s.queue.jobs.is_empty());
        b.dialog = None;
        b.drop_files(&mut s, vec![file], f.0.clone(), false);
        assert!(b.dialog == Some(Dialog::Conflict));
        Ok(())
    }
    #[test]
    fn process_button_hover_and_click() -> Res {
        let f = Fixture::new();
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 0, 0);
        s.queue.add(Work::Hash(vec![]), f.0.clone(), "test".into());
        let pos = pos2(1085., 688.);
        let mut render = |events| {
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| b.frame(ctx, &mut s),
            )
        };
        render(vec![Event::PointerMoved(pos)]);
        let out = render(vec![]);
        assert!(out.shapes.iter().any(|sh|matches!(&sh.shape,Shape::Rect(r) if r.rect.contains(pos)&&r.rect.size()==Vec2::splat(48.))));
        for pressed in [true, false] {
            render(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        assert!(s.queue.jobs[0].m.pause.load(Relaxed));
        assert!(!b.processes);
        Ok(())
    }
    #[test]
    fn connect_opens_and_pins_once() -> Res {
        let f = Fixture::new();
        let folder = f.0.join("Shared documents");
        fs::create_dir(&folder)?;
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 1, 0);
        for _ in 0..2 {
            b.input = folder.display().to_string();
            b.submit(Dialog::Server, &mut s, &ctx)?;
            assert_eq!(b.dir, folder);
            assert_eq!(s.prefs.pins, std::slice::from_ref(&folder));
        }
        b.input = folder.join("missing").display().to_string();
        assert!(b.submit(Dialog::Server, &mut s, &ctx).is_err());
        assert_eq!(s.prefs.pins, vec![folder]);
        Ok(())
    }
    #[test]
    fn sort_row_folder_context_and_hover() -> Res {
        let f = Fixture::new();
        fs::write(f.0.join("first.txt"), "a")?;
        fs::write(f.0.join("second.txt"), "b")?;
        for (view, x) in [(0, 450.), (0, 980.), (1, 450.), (1, 750.), (2, 450.)] {
            let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 2, view);
            s.prefs.theme = NOVA_THEME;
            skin(&ctx, NOVA_THEME);
            b.select(0, Modifiers::NONE);
            let previous = (s.prefs.view, s.prefs.sort, s.prefs.desc);
            let mut draw = |events| {
                ctx.run(
                    RawInput {
                        events,
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                        ..Default::default()
                    },
                    |ctx| b.frame(ctx, &mut s),
                )
                .shapes
            };
            let pos = pos2(x, 87.);
            for _ in 0..4 {
                draw(vec![Event::PointerMoved(pos)]);
            }
            for pressed in [true, false] {
                draw(vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Secondary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            draw(vec![]);
            let menu = draw(vec![]);
            let item = menu
                .iter()
                .find_map(|p| match &p.shape {
                    Shape::Text(t) if t.galley.text() == "New folder" => Some(t.pos + vec2(6., 6.)),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing folder menu at {pos:?}, view {view}"));
            draw(vec![Event::PointerMoved(item)]);
            let highlighted = draw(vec![]);
            assert!(highlighted.iter().any(|p|matches!(&p.shape,Shape::Rect(r) if r.rect.contains(item)&&r.fill==Color32::from_rgb(255,190,133))));
            assert!(b.selected.is_empty());
            assert_eq!(previous, (s.prefs.view, s.prefs.sort, s.prefs.desc));
        }
        Ok(())
    }
    #[test]
    fn blank_context_creation_and_more() -> Res {
        let f = Fixture::new();
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 0, 1);
        let mut draw = |events| {
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| b.frame(ctx, &mut s),
            )
            .shapes
            .into_iter()
            .filter_map(|x| match x.shape {
                Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos)),
                _ => None,
            })
            .collect::<HashMap<_, _>>()
        };
        let mut click = |pos, button| {
            draw(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                draw(vec![Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            draw(vec![]);
            draw(vec![])
        };
        let menu = click(pos2(380., 156.), PointerButton::Secondary);
        assert!(menu.contains_key("New folder") && menu.contains_key("New text document"));
        assert!(!menu.contains_key("Check for duplicates"));
        let more = click(menu["More"] + vec2(6., 6.), PointerButton::Primary);
        assert!(more.contains_key("Check for duplicates"), "{more:?}");
        click(
            more["Check for duplicates"] + vec2(8., 6.),
            PointerButton::Primary,
        );
        assert!(
            matches!(&s.queue.jobs[0].work,Work::Duplicates(roots) if roots==std::slice::from_ref(&f.0))
        );
        Ok(())
    }
    #[test]
    fn direct_download_form() -> Res {
        let f = Fixture::new();
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 0, 1);
        let url = "https://example.org/a%20b.zip?token=123";
        for (name, expected) in [
            ("custom.zip", "custom.zip"),
            ("", "a b.zip"),
            (" ", "a b (2).zip"),
        ] {
            b.ask(Dialog::Download, vec![]);
            assert!(b.download_name.is_empty());
            b.input = url.into();
            b.download_name = name.into();
            b.submit(Dialog::Download, &mut s, &ctx)?;
            assert!(s.queue.picker.is_none());
            assert_eq!(s.queue.jobs.last().unwrap().path, f.0.join(expected));
        }
        fs::write(f.0.join("existing.zip"), b"old")?;
        b.ask(Dialog::Download, vec![]);
        b.input = url.into();
        b.download_name = "existing.zip".into();
        b.submit(Dialog::Download, &mut s, &ctx)?;
        assert!(matches!(b.dialog, Some(Dialog::NewConflict(true, Some(_)))));
        let d = b.dialog.take().unwrap();
        b.submit(d, &mut s, &ctx)?;
        assert_eq!(
            s.queue.jobs.last().unwrap().path,
            f.0.join("existing (2).zip")
        );
        assert!(requested_download(url, "../escape", &f.0).is_err());
        assert!(requested_download("bad", "custom.zip", &f.0).is_err());
        assert!(requested_download(url, "", Path::new("")).is_err());
        assert_eq!(s.queue.jobs.len(), 4);
        Ok(())
    }
    #[test]
    fn form_labels_in_all_views() {
        let f = Fixture::new();
        for view in 0..3 {
            let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 0, view);
            b.draft = s.prefs.clone();
            for (dialog, labels) in [
                (Dialog::Settings, vec!["Grid size", "List and tree size"]),
                (
                    Dialog::Download,
                    vec!["URL", "File name", "Destination path", "Download"],
                ),
            ] {
                b.ask(dialog, vec![]);
                for _ in 0..4 {
                    key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
                }
                let out = key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
                let texts = out
                    .shapes
                    .into_iter()
                    .filter_map(|x| match x.shape {
                        Shape::Text(t) => Some(t.galley.text().to_owned()),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                for label in labels {
                    assert!(
                        texts.iter().any(|t| t == label),
                        "{label} missing in {texts:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn rename_choices_and_stale_confirmation() -> Res {
        let f = Fixture::new();
        let src = f.0.join("draft.txt");
        let dst = f.0.join("final.txt");
        fs::write(&src, b"new")?;
        fs::write(&dst, b"previous")?;
        let (ctx, mut b, mut s) = keyboard_fixture(&f.0, 2, 1);
        b.ask(Dialog::Rename, vec![src.clone()]);
        b.input = "final.txt".into();
        b.submit(Dialog::Rename, &mut s, &ctx)?;
        let Some(Dialog::RenameCollision(Some(pair))) = b.dialog else {
            panic!("missing rename choice")
        };
        for _ in 0..3 {
            key_frame(&ctx, &mut b, &mut s, None, Modifiers::NONE);
        }
        let frame = key_frame(&ctx, &mut b, &mut s, Some(Key::Enter), Modifiers::NONE);
        for text in ["Rename", "Replace", "Cancel"] {
            assert!(
                frame
                    .shapes
                    .iter()
                    .any(|p| matches!(&p.shape,Shape::Text(t) if t.galley.text()==text)),
                "{text}"
            );
        }
        assert!(b.dialog.is_some());
        assert_eq!(fs::read(&dst)?, b"previous");
        fs::write(&dst, b"changed after prompt")?;
        assert!(b.replace_rename(&mut s, pair, false).is_err());
        assert_eq!(fs::read(&src)?, b"new");
        let dialog = b.dialog.take().unwrap();
        b.submit(dialog, &mut s, &ctx)?;
        assert_eq!(fs::read(f.0.join("final (2).txt"))?, b"new");
        assert_eq!(fs::read(&dst)?, b"changed after prompt");
        s.queue.reverse(false)?;
        assert_eq!(fs::read(&src)?, b"new");
        let folder = f.0.join("folder");
        fs::create_dir(&folder)?;
        b.ask(Dialog::Rename, vec![src.clone()]);
        b.input = "folder".into();
        b.submit(Dialog::Rename, &mut s, &ctx)?;
        assert!(matches!(b.dialog, Some(Dialog::RenameCollision(None))));
        key_frame(&ctx, &mut b, &mut s, Some(Key::Escape), Modifiers::NONE);
        assert!(b.dialog.is_none() && src.is_file() && folder.is_dir());
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn replace_and_recover() -> Res {
        if std::env::var_os("NOVA_REPLACE_TEST").is_none() {
            let home = Fixture::new();
            assert!(Command::new(std::env::current_exe()?)
                .args(["--exact", "tests::replace_and_recover"])
                .env("HOME", &home.0)
                .env("XDG_DATA_HOME", home.0.join("data"))
                .env("NOVA_REPLACE_TEST", "1")
                .status()?
                .success());
            return Ok(());
        }
        let f = Fixture::new();
        let a = f.0.join("original.txt");
        let b = f.0.join("target.txt");
        fs::write(&a, b"current")?;
        fs::write(&b, b"old")?;
        let backup = unique(&b);
        let (_, mut browser, mut shared) = keyboard_fixture(&f.0, 2, 1);
        browser.paths = vec![a.clone(), b.clone()];
        browser.replace_rename(&mut shared, regular_pair(&a, &b).unwrap(), false)?;
        assert!(!a.exists() && !backup.exists());
        assert_eq!(fs::read(&b)?, b"current");
        let item = trash::os_limited::list()?
            .into_iter()
            .find(|i| i.original_path() == backup)
            .ok_or("Previous file missing")?;
        trash::os_limited::restore_all([item])?;
        assert_eq!(fs::read(&backup)?, b"old");
        shared.queue.reverse(false)?;
        assert_eq!(fs::read(&a)?, b"current");
        Ok(())
    }
    #[test]
    fn drag_card_tracks_pointer() -> Res {
        let dir = Fixture::new();
        for n in 0..10 {
            fs::write(dir.0.join(format!("note{n}.txt")), b"test")?;
        }
        for view in 0..3 {
            for many in [false, true] {
                let (ctx, mut b, mut s) = keyboard_fixture(&dir.0, 10, view);
                if many {
                    b.selected = b.rows.iter().map(|e| e.path.clone()).collect();
                }
                let start = if view == 0 {
                    pos2(307., 160.)
                } else {
                    pos2(330., 125.)
                };
                let mut tick = |events, ctrl| {
                    let frame = ctx.run(
                        RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                            events,
                            modifiers: Modifiers {
                                ctrl,
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        |ctx| b.frame(ctx, &mut s),
                    );
                    frame
                        .shapes
                        .into_iter()
                        .filter_map(|s| {
                            if let Shape::Text(t) = s.shape {
                                Some((t.galley.text().to_owned(), t.pos))
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                };
                let button = |pos, pressed| Event::PointerButton {
                    pos,
                    pressed,
                    button: PointerButton::Primary,
                    modifiers: Modifiers::NONE,
                };
                tick(vec![Event::PointerMoved(start)], false);
                tick(vec![button(start, true)], false);
                let label = if many { "10 items" } else { "note0.txt" };
                for pt in [pos2(560., 480.), pos2(705., 510.), pos2(1097., 717.)] {
                    let labels = tick(vec![Event::PointerMoved(pt)], true);
                    assert!(
                        labels.iter().any(|(l, pos)| l == label
                            && pos.y > 450.
                            && pos.x < 1090.
                            && (pt.x > 1000. || pos.x > pt.x)),
                        "view {view} missing {label}"
                    );
                    assert!(labels.iter().any(|(l, _)| l == "Copy"));
                }
                let labels = tick(vec![button(pos2(1097., 717.), false)], false);
                assert!(!labels.iter().any(|(l, _)| l == "10 items" || l == "Copy"));
                assert!(b.drag_icon.is_none());
                assert!(s.queue.jobs.is_empty());
            }
        }
        Ok(())
    }
    #[test]
    fn search_activity_ends_while_index_continues() -> Res {
        let tmp = Fixture::new();
        let target = tmp.0.join("match");
        fs::create_dir(&target)?;
        let (ctx, mut b, mut s) = keyboard_fixture(&tmp.0, 1, 0);
        s.catalog = Catalog::default();
        s.catalog.building.store(true, Relaxed);
        b.query = "match".into();
        b.refresh(&s);
        assert!(b.searching);
        for _ in 0..150 {
            b.tick(&s);
            if !b.searching {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!b.searching && b.rows.iter().any(|e| e.path == target));
        let check = |b: &mut Browser, s: &mut Shared| {
            let out = key_frame(&ctx, b, s, None, Modifiers::NONE);
            assert!(!out.shapes.iter().any(|shape|matches!(&shape.shape,Shape::Text(t) if matches!(t.galley.text(),"Searching…"|"Indexing…"))));
        };
        check(&mut b, &mut s);
        b.refresh(&s);
        let stop = b.stop.clone();
        let stale = b.tx.clone();
        b.open(target.clone(), &s);
        assert!(stop.load(Relaxed) && !b.searching && b.query.is_empty() && b.pending.is_none());
        assert_eq!(b.dir, target);
        assert!(stale.send(Scan::Done).is_err());
        check(&mut b, &mut s);
        s.catalog.building.store(false, Relaxed);
        Ok(())
    }
    #[test]
    fn nova_theme_preserves_legacy_ids() {
        assert_eq!(Prefs::default().theme, NOVA_THEME);
        for id in 0..=NOVA_THEME {
            let prefs: Prefs = serde_json::from_value(serde_json::json!({"theme":id})).unwrap();
            assert_eq!(prefs.theme, id);
        }
    }
    #[test]
    fn destination_rules() -> Res {
        assert_eq!(
            suggested_dirs("https://example.org/a%2EPDF?key=x", "")[0].0,
            "Documents"
        );
        assert_eq!(
            suggested_dirs("https://example.org/a.pdf", "a.jpg")[0].0,
            "Photos"
        );
        assert!(check_capacity(Some(1), 2, Path::new(".")).is_err());
        check_capacity(Some(2), 2, Path::new("."))
    }
    #[test]
    fn rollback_and_refuse_changed_file() -> Res {
        let f = Fixture::new();
        let p = f.0.join("original");
        fs::write(&p, "original")?;
        let stamp = file_stamp(&p).unwrap();
        assert!(replace_file(&p, stamp, false, || Err("simulated failure".into())).is_err());
        assert_eq!(fs::read(&p)?, b"original");
        fs::write(&p, "changed")?;
        assert!(replace_file(&p, stamp, false, || panic!()).is_err());
        assert_eq!(fs::read(&p)?, b"changed");
        Ok(())
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn transfer_and_portable_profile() -> Res {
        let f = Fixture::new();
        if std::env::var_os("NOVA_TEST_PORTABLE").is_none() {
            assert!(Command::new(std::env::current_exe()?)
                .args(["--exact", "tests::transfer_and_portable_profile"])
                .env("HOME", &f.0)
                .env("XDG_DATA_HOME", f.0.join("data"))
                .env("NOVA_TEST_PORTABLE", "1")
                .status()?
                .success());
            return Ok(());
        }
        let root = f.0.join("NovaData");
        fs::create_dir(&root)?;
        PORTABLE.set(root.clone()).unwrap();
        let dst = f.0.join("dst");
        fs::create_dir(&dst)?;
        let paths = ["a", "b", "c"].map(|n| f.0.join(n));
        for p in &paths {
            fs::write(p, "new")?
        }
        for n in ["a", "b"] {
            fs::write(dst.join(n), "old")?
        }
        let mut r = Review::new(paths.to_vec(), dst.clone(), true);
        assert_eq!(r.conflicts.len(), 2);
        r.each = true;
        assert!(!r.choose(Decision::Replace));
        assert!(r.choose(Decision::Skip));
        let mut s = Shared::new();
        r.queue(&mut s);
        s.queue.changed("Test", dst.clone());
        fs::create_dir_all(data("thumbnails"))?;
        s.clear_cache()?;
        assert_eq!(s.queue.jobs.len(), 1);
        assert!(s.queue.past.is_empty());
        assert!(!root.join("thumbnails").exists());
        assert_eq!(fs::read_to_string(root.join("history.json"))?.trim(), "[]");
        let j = s.queue.jobs.remove(0);
        let (_, moves) = run(j.work, &j.path, &Meter::default(), &Rate::default(), 1)?;
        assert_eq!(moves.len(), 2);
        assert_eq!(fs::read(dst.join("a"))?, b"new");
        assert_eq!(fs::read(dst.join("b"))?, b"old");
        assert_eq!(fs::read(dst.join("c"))?, b"new");
        assert!(!paths[0].exists() && paths[1].exists() && !paths[2].exists());
        Ok(())
    }
    #[test]
    fn here_filters_without_waiting_for_index() -> Res {
        let f = Fixture::new();
        let root = f.0.join("album");
        fs::create_dir_all(root.join("nested"))?;
        for name in ["sun.JPG", "snow.heic", "notes.txt", "nested/other.png"] {
            fs::write(root.join(name), "test")?;
        }
        fs::write(f.0.join("outside.png"), "test")?;
        let cat = Catalog::default();
        cat.walk(&f.0);
        for (q, n) in [
            ("images", 4),
            ("images, here", 2),
            ("photos,here", 2),
            ("documents, HERE", 1),
            ("sun images, here", 1),
        ] {
            cat.building.store(q.contains(','), Relaxed);
            let (tx, rx) = mpsc::channel();
            cat.search(q.into(), root.clone(), tx, Arc::default(), false);
            let mut hits = 0;
            loop {
                match rx.recv_timeout(Duration::from_secs(2))? {
                    Scan::Results(rows) => hits += rows.len(),
                    Scan::Done => break,
                    _ => panic!("unexpected scan event"),
                }
            }
            assert_eq!(hits, n, "{q}");
        }
        assert_eq!(search_scope("here"), ("here", false));
        Ok(())
    }
    #[test]
    fn retired_theme_maps_to_nova() {
        for id in [0, 1, 2, 3, 5, 6] {
            assert_eq!(interface::saved_theme(id), id);
        }
        assert_eq!(interface::saved_theme(4), NOVA_THEME);
    }
    #[test]
    fn rename_other_preserves_versions() -> Res {
        for moving in [true, false] {
            let f = Fixture::new();
            let dst = f.0.join("target");
            fs::create_dir(&dst)?;
            let src = f.0.join("Report.pdf");
            let target = dst.join("Report.pdf");
            fs::write(&src, "incoming")?;
            fs::write(&target, "old")?;
            fs::write(dst.join("Report (2).pdf"), "older")?;
            let mut r = Review::new(vec![src.clone()], dst.clone(), moving);
            assert!(r.choose(Decision::RenameOther));
            reviewed(&r.items, moving, &Meter::default())?;
            assert_eq!(fs::read(&target)?, b"incoming");
            assert_eq!(fs::read(dst.join("Report (2).pdf"))?, b"older");
            assert_eq!(fs::read(dst.join("Report (3).pdf"))?, b"old");
            assert_eq!(src.exists(), !moving);
            assert_eq!(fs::read_dir(&dst)?.count(), 3);
        }
        Ok(())
    }
    #[test]
    fn rename_other_commit_and_rollback() -> Res {
        let f = Fixture::new();
        let p = f.0.join("notes.txt");
        fs::write(&p, "first")?;
        let stamp = file_stamp(&p).unwrap();
        assert!(replace_file(&p, stamp, true, || Err("failure".into())).is_err());
        assert_eq!(fs::read(&p)?, b"first");
        replace_file(&p, file_stamp(&p).unwrap(), true, || {
            File::create_new(&p)?;
            Ok(())
        })?;
        assert_eq!(fs::read(f.0.join("notes (2).txt"))?, b"first");
        assert_eq!(fs::metadata(p)?.len(), 0);
        Ok(())
    }
    #[test]
    fn photo_scope_excludes_nonimages_and_matches_uppercase() -> Res {
        let f = Fixture::new();
        for n in [
            "phone.HEIC",
            "one.JpG",
            "photo.png.bak",
            "file",
            "notes.dat",
            "notes.長い",
        ] {
            fs::write(f.0.join(n), "data")?;
        }
        fs::create_dir(f.0.join("album.jpg"))?;
        let (tx, rx) = mpsc::channel();
        Catalog::default().search("photos, here".into(), f.0.clone(), tx, Arc::default(), true);
        let mut hits = 0;
        while let Scan::Results(rows) = rx.recv_timeout(Duration::from_secs(3))? {
            hits += rows.len();
        }
        assert_eq!(hits, 2);
        Ok(())
    }
    #[test]
    fn bulk_rename_rejects_nested_in_either_order() -> Res {
        let f = Fixture::new();
        let dir = f.0.join("group");
        fs::create_dir(&dir)?;
        let file = dir.join("a.txt");
        fs::write(&file, "test")?;
        assert!(bulk_plan(&[dir.clone(), file.clone()], "batch").is_err());
        assert!(bulk_plan(&[file, dir], "batch").is_err());
        Ok(())
    }
    #[test]
    fn reject_incomplete_download_without_publishing() -> Res {
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0")?;
        let addr = server.local_addr()?;
        let f = Fixture::new();
        let dst = f.0.join("file.bin");
        thread::spawn(move || {
            if let Ok((mut stream, _)) = server.accept() {
                let mut buf = [0; 2048];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 300\r\nConnection: close\r\n\r\npartial",
                );
            }
        });
        assert!(download(
            &format!("http://{addr}/test"),
            &dst,
            &Meter::default(),
            &Rate::default(),
            1
        )
        .is_err());
        assert_eq!(fs::read_dir(&f.0)?.count(), 0);
        Ok(())
    }
    #[cfg(windows)]
    #[test]
    fn windows_origin_survives_copy() -> Res {
        let f = Fixture::new();
        let a = f.0.join("origin");
        let b = f.0.join("copy");
        fs::write(&a, "data")?;
        let zone = b"[ZoneTransfer]\r\nZoneId=3\r\n";
        windows_zone::write(&a, zone)?;
        copy_item(&a, &b, &Meter::default())?;
        assert_eq!(windows_zone::read(&b)?, zone);
        Ok(())
    }
}
