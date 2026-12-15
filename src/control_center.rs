//! GlassShell Control Center — original Windows 11/12 Liquid Glass configuration window.
//!
//! Pure Win32 + `tiny-skia` layered window (no macOS traffic lights, no MacDock UI).
//! Every setting applies live to the Dock, Genie, and Dynamic Island and persists to `config.json`.

use std::cell::Cell;
use std::mem::size_of;

use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LinearGradient, Paint, PathBuilder, PixmapPaint,
    Point, RadialGradient, SpreadMode, Stroke, Transform,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CHOOSECOLORW, CC_ANYCOLOR, CC_FULLOPEN, CC_RGBINIT,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, Config};
use crate::gfx::{self, Font, Surface};
use crate::{push, Ev};

const WIN_W: f32 = 860.0;
const WIN_H: f32 = 580.0;
const HEADER_H: f32 = 52.0;
const RAIL_W: f32 = 196.0;
const OUTER_R: f32 = 16.0;
const CARD_R: f32 = 12.0;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// RGB → premultiplied-BGRA `tiny_skia::Color` matching `gfx::Surface`.
fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::from_rgba8(b, g, r, a)
}

const CYAN: (u8, u8, u8) = (46, 196, 246);
const CYAN_HI: (u8, u8, u8) = (96, 218, 255);
const DANGER: (u8, u8, u8) = (232, 68, 78);
const DANGER_HI: (u8, u8, u8) = (255, 86, 96);
const OK_GREEN: (u8, u8, u8) = (52, 211, 153);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Home = 0,
    Dock = 1,
    Island = 2,
    Appearance = 3,
    Animations = 4,
    Safety = 5,
}

const PAGES: [(Page, &str, &str); 6] = [
    (Page::Home, "Overview", "\u{E80F}"),
    (Page::Dock, "Dock", "\u{E75B}"),
    (Page::Island, "Dynamic Island", "\u{E7F4}"),
    (Page::Appearance, "Appearance", "\u{E790}"),
    (Page::Animations, "Animations", "\u{E945}"),
    (Page::Safety, "Safety & System", "\u{E72E}"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ControlId {
    Close,
    Minimize,
    Tab(usize),
    // Switches
    DockEnabled,
    IslandEnabled,
    Genie,
    HideTaskbar,
    AutoHide,
    ShowHoverLabels,
    WindowFan,
    ShowRecents,
    DownloadsStack,
    DockBatteries,
    Badges,
    SecondaryDocks,
    IslandMedia,
    IslandWeather,
    IslandHud,
    LiveGlass,
    IconTiles,
    LaunchBounce,
    ReduceMotion,
    StartAtLogin,
    // Sliders
    IconSize,
    Magnify,
    DockGap,
    HideDelay,
    HideSpeed,
    IslandTopGap,
    DockTintStrength,
    GenieMs,
    GenieRestoreMs,
    MagnifySpeed,
    // Segmented choices & presets
    IslandStyle(usize),
    DockTint(usize),
    TintSwatch(usize),
    TintCustom,
    GeniePreset(usize), // 0 = Slow 800, 1 = Classic 500, 2 = Fast 300
    // Buttons
    InstallToDrive,
    RestoreTaskbarNow,
    OpenConfig,
    ResetAnimations,
    ResetAll,
}

/// Event sent from the Control Center window to `App` in `main.rs`.
#[derive(Clone, Debug)]
pub enum UiEvent {
    MouseMove(f32, f32),
    MouseLeave,
    MouseDown(f32, f32),
    MouseUp(f32, f32),
    Wheel(i32),
    KeyDown(u32),
    DpiChanged,
    Closed,
}

/// Command returned by `ControlCenter::handle` for `App` to apply live.
pub enum UiAction {
    ConfigChanged { relayout: bool },
    RestoreAndQuit,
    Closed,
}

#[derive(Clone, Copy)]
struct Hit {
    id: ControlId,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

struct DragWindow {
    start_cursor: POINT,
    start_pos: (i32, i32),
}

thread_local! {
    static TRACKING: Cell<bool> = const { Cell::new(false) };
}

pub struct ControlCenter {
    pub hwnd: HWND,
    cfg: Config,
    page: Page,
    dpi: f32,
    pos: (i32, i32),
    surface: Option<Surface>,
    hits: Vec<Hit>,
    hovered: Option<ControlId>,
    dragging_slider: Option<(ControlId, f32, f32)>, // id, track_x, track_w
    dragging_win: Option<DragWindow>,
    scroll: f32,
    max_scroll: f32,
    confirm_reset: bool,
    visible: bool,
}

impl ControlCenter {
    pub fn create(cfg: &Config) -> Self {
        let hwnd = create_window();
        let dpi = dpi_of(hwnd);
        let pos = centered_pos(WIN_W, WIN_H, dpi);
        let mut cc = ControlCenter {
            hwnd,
            cfg: cfg.clone(),
            page: Page::Home,
            dpi,
            pos,
            surface: None,
            hits: Vec::new(),
            hovered: None,
            dragging_slider: None,
            dragging_win: None,
            scroll: 0.0,
            max_scroll: 0.0,
            confirm_reset: false,
            visible: false,
        };
        cc.render();
        cc
    }

    pub fn sync_config(&mut self, cfg: &Config) {
        self.cfg = cfg.clone();
        if self.visible {
            self.render();
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn show(&mut self) {
        self.dpi = dpi_of(self.hwnd);
        self.visible = true;
        self.render();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn hide(&mut self) {
        self.visible = false;
        self.dragging_slider = None;
        self.dragging_win = None;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn destroy(&mut self) {
        self.visible = false;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    pub fn handle(&mut self, ev: UiEvent) -> Option<UiAction> {
        match ev {
            UiEvent::DpiChanged => {
                self.dpi = dpi_of(self.hwnd);
                self.surface = None;
                self.render();
                None
            }
            UiEvent::Closed => {
                self.hide();
                Some(UiAction::Closed)
            }
            UiEvent::KeyDown(vk) => {
                if vk == 0x1B {
                    self.hide();
                    return Some(UiAction::Closed);
                }
                None
            }
            UiEvent::Wheel(delta) => {
                if self.max_scroll > 0.0 {
                    self.scroll = (self.scroll - (delta as f32 / 120.0) * 42.0).clamp(0.0, self.max_scroll);
                    self.render();
                }
                None
            }
            UiEvent::MouseLeave => {
                if self.hovered.take().is_some() && self.dragging_slider.is_none() {
                    self.render();
                }
                None
            }
            UiEvent::MouseMove(px, py) => {
                if let Some(dw) = &self.dragging_win {
                    let mut cur = POINT::default();
                    unsafe { let _ = GetCursorPos(&mut cur); }
                    let nx = dw.start_pos.0 + (cur.x - dw.start_cursor.x);
                    let ny = dw.start_pos.1 + (cur.y - dw.start_cursor.y);
                    self.pos = (nx, ny);
                    unsafe {
                        let _ = SetWindowPos(self.hwnd, HWND::default(), nx, ny, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                    return None;
                }
                let x = px / self.dpi;
                let y = py / self.dpi;
                if let Some((id, tx, tw)) = self.dragging_slider {
                    let frac = ((x - tx) / tw).clamp(0.0, 1.0) as f64;
                    if apply_slider(&mut self.cfg, id, frac) {
                        self.render();
                        return Some(UiAction::ConfigChanged { relayout: false });
                    }
                    return None;
                }
                let new_hov = self.hit_test(x, y);
                if new_hov != self.hovered {
                    self.hovered = new_hov;
                    self.render();
                }
                None
            }
            UiEvent::MouseDown(px, py) => {
                let x = px / self.dpi;
                let y = py / self.dpi;
                if let Some(hit) = self.hit_entry(x, y) {
                    if is_slider(hit.id) {
                        self.dragging_slider = Some((hit.id, hit.x, hit.w));
                        unsafe { SetCapture(self.hwnd); }
                        let frac = ((x - hit.x) / hit.w).clamp(0.0, 1.0) as f64;
                        if apply_slider(&mut self.cfg, hit.id, frac) {
                            self.render();
                            return Some(UiAction::ConfigChanged { relayout: false });
                        }
                        return None;
                    }
                    return self.activate(hit.id);
                }
                // Drag the window when grabbing the header bar outside buttons
                if y <= HEADER_H {
                    let mut cur = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut cur);
                        SetCapture(self.hwnd);
                    }
                    self.dragging_win = Some(DragWindow { start_cursor: cur, start_pos: self.pos });
                }
                None
            }
            UiEvent::MouseUp(_, _) => {
                let was_slider = self.dragging_slider.take().is_some();
                let was_drag = self.dragging_win.take().is_some();
                if was_slider || was_drag {
                    unsafe { let _ = ReleaseCapture(); }
                }
                if was_slider {
                    self.render();
                    return Some(UiAction::ConfigChanged { relayout: true });
                }
                None
            }
        }
    }

    fn hit_entry(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits
            .iter()
            .rev()
            .find(|h| x >= h.x && x <= h.x + h.w && y >= h.y && y <= h.y + h.h)
            .copied()
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<ControlId> {
        self.hit_entry(x, y).map(|h| h.id)
    }

    fn activate(&mut self, id: ControlId) -> Option<UiAction> {
        let prev_confirm = std::mem::take(&mut self.confirm_reset);
        match id {
            ControlId::Close => {
                self.hide();
                return Some(UiAction::Closed);
            }
            ControlId::Minimize => {
                unsafe { let _ = ShowWindow(self.hwnd, SW_MINIMIZE); }
                return None;
            }
            ControlId::Tab(i) => {
                if let Some(&(p, _, _)) = PAGES.get(i) {
                    if self.page != p {
                        self.page = p;
                        self.scroll = 0.0;
                    }
                    self.render();
                }
                return None;
            }
            ControlId::InstallToDrive => {
                crate::installer::interactive_install(self.hwnd);
                self.render();
                return None;
            }
            ControlId::RestoreTaskbarNow => {
                return Some(UiAction::RestoreAndQuit);
            }
            ControlId::OpenConfig => {
                let p = config::path();
                if !std::path::Path::new(&p).exists() {
                    self.cfg.save();
                }
                crate::shell::launch(&p);
                return None;
            }
            ControlId::StartAtLogin => {
                let next = !crate::guard::at_login();
                crate::guard::set_login(next);
                self.render();
                return None;
            }
            ControlId::TintCustom => {
                let start = config::tint_rgb(&self.cfg.dock_tint_color).unwrap_or(CYAN);
                if let Some((r, g, b)) = pick_color(self.hwnd, start) {
                    self.cfg.dock_tint = "color".into();
                    self.cfg.dock_tint_color = format!("#{r:02X}{g:02X}{b:02X}");
                    self.render();
                    return Some(UiAction::ConfigChanged { relayout: true });
                }
                return None;
            }
            ControlId::ResetAll => {
                if !prev_confirm {
                    self.confirm_reset = true;
                    self.render();
                    return None;
                }
                let pinned = self.cfg.pinned.clone();
                let overrides = self.cfg.icon_overrides.clone();
                self.cfg = Config::default();
                self.cfg.pinned = pinned;
                self.cfg.icon_overrides = overrides;
                self.render();
                return Some(UiAction::ConfigChanged { relayout: true });
            }
            other => {
                if apply_click(&mut self.cfg, other) {
                    self.render();
                    return Some(UiAction::ConfigChanged { relayout: true });
                }
                None
            }
        }
    }

    // -------------------------------------------------------------- rendering

    fn render(&mut self) {
        let dpi = self.dpi;
        let wpx = (WIN_W * dpi).round() as u32;
        let hpx = (WIN_H * dpi).round() as u32;
        if self.surface.as_ref().is_none_or(|s| s.w != wpx || s.h != hpx) {
            self.surface = Surface::new(wpx, hpx);
        }
        let Some(mut surf) = self.surface.take() else { return };
        self.hits.clear();

        {
            let mut pm = surf.pixmap();
            pm.data_mut().fill(0);
            let scale = Transform::from_scale(dpi, dpi);

            // 1. Main frosted obsidian-glass rounded frame
            if let Some(frame) = gfx::rrect(0.5, 0.5, WIN_W - 1.0, WIN_H - 1.0, OUTER_R) {
                let mut bg = Paint::default();
                bg.anti_alias = true;
                if let Some(sh) = LinearGradient::new(
                    Point::from_xy(0.0, 0.0),
                    Point::from_xy(WIN_W * 0.4, WIN_H),
                    vec![
                        GradientStop::new(0.0, rgba(16, 24, 38, 244)),
                        GradientStop::new(0.5, rgba(13, 18, 28, 242)),
                        GradientStop::new(1.0, rgba(10, 14, 22, 246)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    bg.shader = sh;
                }
                pm.fill_path(&frame, &bg, FillRule::Winding, scale, None);

                // Subtle Liquid Glass cyan aurora glow top-left
                if let Some(sh) = RadialGradient::new(
                    Point::from_xy(110.0, 42.0),
                    Point::from_xy(110.0, 42.0),
                    340.0,
                    vec![
                        GradientStop::new(0.0, rgba(46, 196, 246, 44)),
                        GradientStop::new(0.55, rgba(24, 120, 210, 16)),
                        GradientStop::new(1.0, rgba(0, 0, 0, 0)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let mut glow = Paint::default();
                    glow.anti_alias = true;
                    glow.shader = sh;
                    pm.fill_path(&frame, &glow, FillRule::Winding, scale, None);
                }

                // Luminous 1px top-lit Liquid Glass border rim
                if let Some(sh) = LinearGradient::new(
                    Point::from_xy(0.0, 0.0),
                    Point::from_xy(0.0, WIN_H),
                    vec![
                        GradientStop::new(0.0, rgba(165, 232, 255, 86)),
                        GradientStop::new(0.25, rgba(255, 255, 255, 34)),
                        GradientStop::new(1.0, rgba(255, 255, 255, 16)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let mut rim = Paint::default();
                    rim.anti_alias = true;
                    rim.shader = sh;
                    pm.stroke_path(&frame, &rim, &Stroke { width: 1.1, ..Default::default() }, scale, None);
                }
            }

            // 2. Left sidebar glass surface & divider
            if let Some(side) = gfx::rrect(1.0, HEADER_H, RAIL_W - 1.0, WIN_H - HEADER_H - 1.0, 0.0) {
                let mut p = Paint::default();
                p.set_color(rgba(255, 255, 255, 6));
                pm.fill_path(&side, &p, FillRule::Winding, scale, None);
            }
            fill_rect(&mut pm, scale, 1.0, HEADER_H, WIN_W - 2.0, 1.0, rgba(255, 255, 255, 18));
            fill_rect(&mut pm, scale, RAIL_W, HEADER_H, 1.0, WIN_H - HEADER_H - 1.0, rgba(255, 255, 255, 18));

            // 3. Header bar: GlassShell Liquid Glass badge + title + Windows Minimize/Close buttons
            draw_brand_badge(&mut pm, scale, 18.0, 12.0, 28.0);
            draw_text(&mut pm, dpi, "GlassShell", 56.0, 14.0, 16.0, 700, (244, 248, 255));
            let badge_x = 56.0 + text_width("GlassShell", 16.0, 700) + 10.0;
            fill_rrect(&mut pm, scale, badge_x, 16.0, 50.0, 20.0, 10.0, rgba(CYAN.0, CYAN.1, CYAN.2, 34));
            stroke_rrect(&mut pm, scale, badge_x, 16.0, 50.0, 20.0, 10.0, 0.9, rgba(CYAN.0, CYAN.1, CYAN.2, 110));
            let ver = format!("v{}", crate::update::CURRENT);
            let vw = text_width(&ver, 11.0, 600);
            draw_text(&mut pm, dpi, &ver, badge_x + (50.0 - vw) / 2.0, 19.0, 11.0, 600, CYAN_HI);

            // Top-right native Windows-style Minimize & Close buttons (NO macOS traffic lights!)
            let close_x = WIN_W - 44.0;
            let min_x = WIN_W - 84.0;
            self.hits.push(Hit { id: ControlId::Minimize, x: min_x, y: 8.0, w: 34.0, h: 34.0 });
            self.hits.push(Hit { id: ControlId::Close, x: close_x, y: 8.0, w: 34.0, h: 34.0 });
            if self.hovered == Some(ControlId::Minimize) {
                fill_rrect(&mut pm, scale, min_x, 10.0, 34.0, 30.0, 8.0, rgba(255, 255, 255, 24));
            }
            fill_rect(&mut pm, scale, min_x + 11.0, 25.0, 12.0, 1.6, rgba(230, 236, 245, 220));
            let close_hov = self.hovered == Some(ControlId::Close);
            if close_hov {
                fill_rrect(&mut pm, scale, close_x, 10.0, 34.0, 30.0, 8.0, rgba(DANGER.0, DANGER.1, DANGER.2, 230));
            }
            draw_x_mark(&mut pm, scale, close_x + 17.0, 25.0, 5.0, if close_hov { rgba(255, 255, 255, 255) } else { rgba(230, 236, 245, 220) });

            // 4. Left navigation rail
            let mut ry = HEADER_H + 16.0;
            for (i, &(pg, label, glyph)) in PAGES.iter().enumerate() {
                let id = ControlId::Tab(i);
                let active = self.page == pg;
                let hov = self.hovered == Some(id);
                self.hits.push(Hit { id, x: 12.0, y: ry, w: RAIL_W - 24.0, h: 38.0 });
                if active {
                    fill_rrect(&mut pm, scale, 12.0, ry, RAIL_W - 24.0, 38.0, 10.0, rgba(CYAN.0, CYAN.1, CYAN.2, 34));
                    stroke_rrect(&mut pm, scale, 12.0, ry, RAIL_W - 24.0, 38.0, 10.0, 1.0, rgba(CYAN.0, CYAN.1, CYAN.2, 95));
                    fill_rrect(&mut pm, scale, 14.0, ry + 9.0, 3.5, 20.0, 2.0, rgba(CYAN_HI.0, CYAN_HI.1, CYAN_HI.2, 255));
                } else if hov {
                    fill_rrect(&mut pm, scale, 12.0, ry, RAIL_W - 24.0, 38.0, 10.0, rgba(255, 255, 255, 16));
                }
                let col = if active { (255, 255, 255) } else { (195, 206, 222) };
                draw_glyph(&mut pm, dpi, glyph, 26.0, ry + 11.0, 14.0, if active { CYAN_HI } else { (150, 165, 188) });
                draw_text(&mut pm, dpi, label, 50.0, ry + 10.5, 13.0, if active { 600 } else { 400 }, col);
                ry += 44.0;
            }

            // Bottom quick-safety note on rail
            draw_text(&mut pm, dpi, "Kill Switch", 22.0, WIN_H - 46.0, 11.0, 600, (140, 156, 178));
            draw_text(&mut pm, dpi, "Ctrl + Alt + Shift + R", 22.0, WIN_H - 29.0, 11.5, 500, CYAN_HI);

            // 5. Content pane (clipped below header)
            let cx = RAIL_W + 24.0;
            let cw = WIN_W - cx - 24.0;
            let content_top = HEADER_H + 18.0;
            let content_bottom = WIN_H - 18.0;
            let mut y = content_top - self.scroll;

            let cfg = self.cfg.clone();
            let hov = self.hovered;
            let confirm_reset = self.confirm_reset;

            // Collect hits inside content region only when visible
            let mut content_hits = Vec::new();
            let mut ctx = DrawCtx {
                pm: &mut pm,
                dpi,
                scale,
                hovered: hov,
                hits: &mut content_hits,
                clip_top: HEADER_H + 2.0,
                clip_bottom: WIN_H - 6.0,
            };

            match self.page {
                Page::Home => {
                    y = draw_page_home(&mut ctx, &cfg, cx, y, cw);
                }
                Page::Dock => {
                    y = draw_page_dock(&mut ctx, &cfg, cx, y, cw);
                }
                Page::Island => {
                    y = draw_page_island(&mut ctx, &cfg, cx, y, cw);
                }
                Page::Appearance => {
                    y = draw_page_appearance(&mut ctx, &cfg, cx, y, cw);
                }
                Page::Animations => {
                    y = draw_page_animations(&mut ctx, &cfg, cx, y, cw);
                }
                Page::Safety => {
                    y = draw_page_safety(&mut ctx, cx, y, cw, confirm_reset);
                }
            }

            let total_h = (y + self.scroll) - content_top;
            let view_h = content_bottom - content_top;
            self.max_scroll = (total_h - view_h).max(0.0);
            if self.scroll > self.max_scroll {
                self.scroll = self.max_scroll;
            }
            for h in content_hits {
                if h.y + h.h >= HEADER_H + 2.0 && h.y <= WIN_H - 6.0 {
                    self.hits.push(h);
                }
            }
        }

        surf.present(self.hwnd, self.pos.0, self.pos.1);
        self.surface = Some(surf);
    }
}

// ------------------------------------------------------------------ pages

struct DrawCtx<'a, 'b> {
    pm: &'a mut tiny_skia::PixmapMut<'b>,
    dpi: f32,
    scale: Transform,
    hovered: Option<ControlId>,
    hits: &'a mut Vec<Hit>,
    clip_top: f32,
    clip_bottom: f32,
}

impl<'a, 'b> DrawCtx<'a, 'b> {
    fn visible(&self, y: f32, h: f32) -> bool {
        y + h >= self.clip_top && y <= self.clip_bottom
    }

    fn heading(&mut self, x: f32, y: f32, title: &str, subtitle: &str) -> f32 {
        if self.visible(y, 46.0) {
            draw_text(self.pm, self.dpi, title, x, y, 21.0, 700, (246, 250, 255));
            draw_text(self.pm, self.dpi, subtitle, x, y + 27.0, 12.0, 400, (148, 164, 186));
        }
        y + 54.0
    }

    fn section_label(&mut self, x: f32, y: f32, label: &str) -> f32 {
        if self.visible(y, 20.0) {
            draw_text(self.pm, self.dpi, label, x + 2.0, y, 11.5, 600, (138, 174, 205));
        }
        y + 22.0
    }

    fn card_bg(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if self.visible(y, h) {
            fill_rrect(self.pm, self.scale, x, y, w, h, CARD_R, rgba(255, 255, 255, 13));
            stroke_rrect(self.pm, self.scale, x, y, w, h, CARD_R, 1.0, rgba(255, 255, 255, 24));
        }
    }

    fn switch_row(&mut self, id: ControlId, x: f32, y: f32, w: f32, title: &str, desc: &str, on: bool) -> f32 {
        let h = if desc.is_empty() { 42.0 } else { 52.0 };
        if self.visible(y, h) {
            let hov = self.hovered == Some(id);
            if hov {
                fill_rrect(self.pm, self.scale, x + 4.0, y + 2.0, w - 8.0, h - 4.0, 8.0, rgba(255, 255, 255, 10));
            }
            self.hits.push(Hit { id, x, y, w, h });
            if desc.is_empty() {
                draw_text(self.pm, self.dpi, title, x + 14.0, y + 12.5, 13.0, 500, (238, 244, 252));
            } else {
                draw_text(self.pm, self.dpi, title, x + 14.0, y + 9.0, 13.0, 500, (238, 244, 252));
                draw_text(self.pm, self.dpi, desc, x + 14.0, y + 28.0, 11.0, 400, (140, 156, 178));
            }
            // Toggle pill
            let sx = x + w - 54.0;
            let sy = y + (h - 22.0) / 2.0;
            let track = if on { rgba(CYAN.0, CYAN.1, CYAN.2, 235) } else { rgba(255, 255, 255, 36) };
            fill_rrect(self.pm, self.scale, sx, sy, 40.0, 22.0, 11.0, track);
            let kx = if on { sx + 29.0 } else { sx + 11.0 };
            fill_circle(self.pm, self.scale, kx, sy + 11.0, 8.0, rgba(255, 255, 255, 250));
        }
        y + h
    }

    fn slider_row(&mut self, id: ControlId, x: f32, y: f32, w: f32, title: &str, value_text: &str, frac: f32) -> f32 {
        let h = 58.0;
        if self.visible(y, h) {
            draw_text(self.pm, self.dpi, title, x + 14.0, y + 9.0, 13.0, 500, (238, 244, 252));
            let vw = text_width(value_text, 12.0, 600);
            draw_text(self.pm, self.dpi, value_text, x + w - 14.0 - vw, y + 10.0, 12.0, 600, CYAN_HI);
            let tx = x + 14.0;
            let tw = w - 28.0;
            let ty = y + 36.0;
            self.hits.push(Hit { id, x: tx, y: ty - 10.0, w: tw, h: 24.0 });
            fill_rrect(self.pm, self.scale, tx, ty, tw, 5.0, 2.5, rgba(255, 255, 255, 32));
            let fw = (tw * frac.clamp(0.0, 1.0)).max(6.0);
            fill_rrect(self.pm, self.scale, tx, ty, fw, 5.0, 2.5, rgba(CYAN.0, CYAN.1, CYAN.2, 240));
            let kx = (tx + tw * frac.clamp(0.0, 1.0)).clamp(tx + 8.0, tx + tw - 8.0);
            fill_circle(self.pm, self.scale, kx, ty + 2.5, 8.5, rgba(255, 255, 255, 255));
            fill_circle(self.pm, self.scale, kx, ty + 2.5, 4.0, rgba(CYAN.0, CYAN.1, CYAN.2, 255));
        }
        y + h
    }

    fn divider(&mut self, x: f32, y: f32, w: f32) {
        if self.visible(y, 1.0) {
            fill_rect(self.pm, self.scale, x + 14.0, y, w - 28.0, 1.0, rgba(255, 255, 255, 16));
        }
    }

    fn button(&mut self, id: ControlId, x: f32, y: f32, w: f32, h: f32, label: &str, style: BtnStyle) {
        if !self.visible(y, h) {
            return;
        }
        let hov = self.hovered == Some(id);
        self.hits.push(Hit { id, x, y, w, h });
        let (bg, border, fg) = match style {
            BtnStyle::Danger => (
                if hov { rgba(DANGER_HI.0, DANGER_HI.1, DANGER_HI.2, 245) } else { rgba(DANGER.0, DANGER.1, DANGER.2, 220) },
                rgba(255, 160, 165, 80),
                (255, 255, 255),
            ),
            BtnStyle::Glass => (
                if hov { rgba(255, 255, 255, 32) } else { rgba(255, 255, 255, 18) },
                rgba(255, 255, 255, 34),
                (238, 244, 252),
            ),
        };
        fill_rrect(self.pm, self.scale, x, y, w, h, 9.0, bg);
        stroke_rrect(self.pm, self.scale, x, y, w, h, 9.0, 1.0, border);
        let tw = text_width(label, 12.5, 600);
        draw_text(self.pm, self.dpi, label, x + (w - tw) / 2.0, y + (h - 16.0) / 2.0, 12.5, 600, fg);
    }

    fn segmented(&mut self, x: f32, y: f32, w: f32, title: &str, labels: &[&str], active: usize, make_id: impl Fn(usize) -> ControlId) -> f32 {
        let h = 46.0;
        if self.visible(y, h) {
            draw_text(self.pm, self.dpi, title, x + 14.0, y + 14.0, 13.0, 500, (238, 244, 252));
            let seg_total = (w * 0.56).min(340.0);
            let sx = x + w - 14.0 - seg_total;
            let sy = y + 9.0;
            let sh = 28.0;
            fill_rrect(self.pm, self.scale, sx, sy, seg_total, sh, 8.0, rgba(255, 255, 255, 16));
            let sw = seg_total / labels.len() as f32;
            for (i, &lbl) in labels.iter().enumerate() {
                let bx = sx + i as f32 * sw;
                let id = make_id(i);
                let hov = self.hovered == Some(id);
                self.hits.push(Hit { id, x: bx, y: sy, w: sw, h: sh });
                if i == active {
                    fill_rrect(self.pm, self.scale, bx + 2.0, sy + 2.0, sw - 4.0, sh - 4.0, 6.0, rgba(CYAN.0, CYAN.1, CYAN.2, 225));
                } else if hov {
                    fill_rrect(self.pm, self.scale, bx + 2.0, sy + 2.0, sw - 4.0, sh - 4.0, 6.0, rgba(255, 255, 255, 20));
                }
                let tw = text_width(lbl, 11.5, 600);
                let col = if i == active { (10, 18, 28) } else { (205, 216, 232) };
                draw_text(self.pm, self.dpi, lbl, bx + (sw - tw) / 2.0, sy + 6.5, 11.5, 600, col);
            }
        }
        y + h
    }
}

#[derive(Clone, Copy)]
enum BtnStyle {
    Danger,
    Glass,
}

fn draw_page_home(ctx: &mut DrawCtx, cfg: &Config, x: f32, mut y: f32, w: f32) -> f32 {
    y = ctx.heading(x, y, "GlassShell Control Center", "Your Liquid Glass desktop shell for Windows 11");

    // 2x2 Quick Toggle Hero Grid
    let gap = 12.0;
    let cw = (w - gap) / 2.0;
    let ch = 84.0;
    let cards: [(ControlId, &str, &str, bool); 4] = [
        (ControlId::DockEnabled, "Liquid Glass Dock", "Floating dock with live backdrop & magnification", cfg.dock_enabled),
        (ControlId::IslandEnabled, "Dynamic Island", "Top-center morphing pill (media, weather, HUD)", cfg.island_enabled),
        (ControlId::Genie, "Genie Minimize & Restore", "GPU-accelerated DirectComposition warp", cfg.genie),
        (ControlId::HideTaskbar, "Hide Windows Taskbar", "Replaces stock taskbar (restored on exit/crash)", cfg.hide_taskbar),
    ];
    for (idx, (id, title, sub, on)) in cards.iter().enumerate() {
        let col = (idx % 2) as f32;
        let row = (idx / 2) as f32;
        let bx = x + col * (cw + gap);
        let by = y + row * (ch + gap);
        if ctx.visible(by, ch) {
            let hov = ctx.hovered == Some(*id);
            ctx.hits.push(Hit { id: *id, x: bx, y: by, w: cw, h: ch });
            let fill = if *on {
                rgba(CYAN.0, CYAN.1, CYAN.2, if hov { 34 } else { 22 })
            } else {
                rgba(255, 255, 255, if hov { 20 } else { 12 })
            };
            let stroke = if *on { rgba(CYAN.0, CYAN.1, CYAN.2, 95) } else { rgba(255, 255, 255, 24) };
            fill_rrect(ctx.pm, ctx.scale, bx, by, cw, ch, CARD_R, fill);
            stroke_rrect(ctx.pm, ctx.scale, bx, by, cw, ch, CARD_R, 1.0, stroke);
            draw_text(ctx.pm, ctx.dpi, title, bx + 16.0, by + 16.0, 14.0, 600, (246, 250, 255));
            draw_text(ctx.pm, ctx.dpi, sub, bx + 16.0, by + 40.0, 11.0, 400, (152, 168, 190));
            // Status badge
            let status = if *on { "ON" } else { "OFF" };
            let st_col = if *on { OK_GREEN } else { (130, 142, 160) };
            fill_circle(ctx.pm, ctx.scale, bx + cw - 42.0, by + 23.0, 4.0, rgba(st_col.0, st_col.1, st_col.2, 255));
            draw_text(ctx.pm, ctx.dpi, status, bx + cw - 33.0, by + 16.5, 11.0, 700, st_col);
        }
    }
    y += 2.0 * ch + gap + 18.0;

    // Active status card
    ctx.card_bg(x, y, w, 86.0);
    if ctx.visible(y, 86.0) {
        draw_text(ctx.pm, ctx.dpi, "Live Shell Status", x + 16.0, y + 14.0, 13.5, 600, (240, 246, 255));
        let cfg_p = format!("Config: {}", config::path());
        draw_text(ctx.pm, ctx.dpi, &cfg_p, x + 16.0, y + 38.0, 11.5, 400, (155, 172, 196));
        draw_text(ctx.pm, ctx.dpi, "Crash Watchdog (--guard) active • Emergency restore: Ctrl + Alt + Shift + R", x + 16.0, y + 58.0, 11.5, 500, OK_GREEN);
    }
    y += 104.0;

    // Prominent emergency restore button + install + open config
    ctx.button(ControlId::RestoreTaskbarNow, x, y, 240.0, 38.0, "Restore Windows Taskbar & Quit", BtnStyle::Danger);
    ctx.button(ControlId::InstallToDrive, x + 252.0, y, 185.0, 38.0, "Install to Drive…", BtnStyle::Glass);
    ctx.button(ControlId::OpenConfig, x + 449.0, y, 145.0, 38.0, "Open config.json", BtnStyle::Glass);
    y + 52.0
}

fn draw_page_dock(ctx: &mut DrawCtx, cfg: &Config, x: f32, mut y: f32, w: f32) -> f32 {
    y = ctx.heading(x, y, "Dock Customization", "Adjust size, magnification, spacing, and behavior live");

    y = ctx.section_label(x, y, "GEOMETRY & MOTION");
    let card1_h = 58.0 * 3.0;
    ctx.card_bg(x, y, w, card1_h);
    let sz_f = ((cfg.icon_size - 32.0) / (96.0 - 32.0)) as f32;
    y = ctx.slider_row(ControlId::IconSize, x, y, w, "Icon size", &format!("{:.0} px", cfg.icon_size), sz_f);
    ctx.divider(x, y, w);
    let mag_f = ((cfg.magnify - 1.0) / 2.0) as f32;
    let mag_lbl = if cfg.magnify <= 1.01 { "Off".into() } else { format!("{:.2}×", cfg.magnify) };
    y = ctx.slider_row(ControlId::Magnify, x, y, w, "Magnification", &mag_lbl, mag_f);
    ctx.divider(x, y, w);
    let gap_f = ((cfg.dock_gap - config::DOCK_GAP.0) / (config::DOCK_GAP.1 - config::DOCK_GAP.0)) as f32;
    y = ctx.slider_row(ControlId::DockGap, x, y, w, "Floating gap from screen edge", &format!("{:.0} px", cfg.dock_gap), gap_f);
    y += 16.0;

    y = ctx.section_label(x, y, "AUTO-HIDE & VISIBILITY");
    let card2_h = 52.0 + 58.0 * 2.0 + 42.0 * 7.0;
    ctx.card_bg(x, y, w, card2_h);
    y = ctx.switch_row(ControlId::AutoHide, x, y, w, "Auto-hide dock", "Slide away until your cursor reaches the bottom edge", cfg.auto_hide);
    ctx.divider(x, y, w);
    let hd_f = (cfg.hide_delay_ms / 1500.0) as f32;
    y = ctx.slider_row(ControlId::HideDelay, x, y, w, "Auto-hide delay", &format!("{:.0} ms", cfg.hide_delay_ms), hd_f);
    ctx.divider(x, y, w);
    let hs_f = ((cfg.hide_speed - 0.5) / 2.5) as f32;
    y = ctx.slider_row(ControlId::HideSpeed, x, y, w, "Show / hide speed", &format!("{:.2}×", cfg.hide_speed), hs_f);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::ShowHoverLabels, x, y, w, "Show text labels on hover", "", cfg.show_hover_labels);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::WindowFan, x, y, w, "Fan out window previews on hover", "", cfg.window_fan);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::ShowRecents, x, y, w, "Show recent apps", "", cfg.show_recents);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::DownloadsStack, x, y, w, "Show Downloads stack", "", cfg.downloads_stack);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::DockBatteries, x, y, w, "Show wireless device batteries", "", cfg.dock_batteries);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::Badges, x, y, w, "Show notification badges", "", cfg.badges);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::SecondaryDocks, x, y, w, "Show docks on secondary monitors", "", cfg.secondary_docks);
    y + 18.0
}

fn draw_page_island(ctx: &mut DrawCtx, cfg: &Config, x: f32, mut y: f32, w: f32) -> f32 {
    y = ctx.heading(x, y, "Dynamic Island", "Top-center morphing Liquid Glass pill for media, weather & live HUDs");

    let card1_h = 52.0 + 58.0 + 46.0;
    ctx.card_bg(x, y, w, card1_h);
    y = ctx.switch_row(ControlId::IslandEnabled, x, y, w, "Enable Dynamic Island", "Floating top-center pill that auto-hides in fullscreen", cfg.island_enabled);
    ctx.divider(x, y, w);
    let top_f = ((cfg.island_top_gap - config::ISLAND_TOP_GAP.0) / (config::ISLAND_TOP_GAP.1 - config::ISLAND_TOP_GAP.0)) as f32;
    y = ctx.slider_row(ControlId::IslandTopGap, x, y, w, "Distance from top edge", &format!("{:.0} px", cfg.island_top_gap), top_f);
    ctx.divider(x, y, w);
    let style_idx = config::ISLAND_STYLES.iter().position(|&s| s == cfg.island_idle_style).unwrap_or(1);
    y = ctx.segmented(x, y, w, "Idle appearance", &["Minimal", "Clock", "Weather"], style_idx, ControlId::IslandStyle);
    y += 16.0;

    y = ctx.section_label(x, y, "MODULES");
    let card2_h = 52.0 * 3.0;
    ctx.card_bg(x, y, w, card2_h);
    y = ctx.switch_row(ControlId::IslandMedia, x, y, w, "Live Media Player (SMTC)", "Album art, track info, waveform, play/pause/next for Chrome & Spotify", cfg.island_media);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::IslandWeather, x, y, w, "Weather & Forecast", "Live temperature & conditions via Open-Meteo", cfg.island_weather);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::IslandHud, x, y, w, "Volume, Battery & Timer HUDs", "Compact transient notifications inside the pill", cfg.island_hud);
    y += 14.0;

    if ctx.visible(y, 26.0) {
        draw_text(ctx.pm, ctx.dpi, "Tip: All Dynamic Island settings save live to config.json and drive the pill renderer.", x + 4.0, y, 11.5, 400, (142, 160, 184));
    }
    y + 28.0
}

fn draw_page_appearance(ctx: &mut DrawCtx, cfg: &Config, x: f32, mut y: f32, w: f32) -> f32 {
    y = ctx.heading(x, y, "Liquid Glass & Appearance", "Customize glass refraction, tint colour, and icon style");

    let has_swatches = cfg.dock_tint == "color";
    let has_strength = cfg.dock_tint != "none";
    let card1_h = 46.0 + if has_swatches { 48.0 } else { 0.0 } + if has_strength { 58.0 } else { 0.0 };
    ctx.card_bg(x, y, w, card1_h);

    let tint_idx = config::TINTS.iter().position(|&t| t == cfg.dock_tint).unwrap_or(0);
    y = ctx.segmented(x, y, w, "Glass tint", &["Clear", "Auto", "Dark", "Light", "Color"], tint_idx, ControlId::DockTint);

    if has_swatches {
        ctx.divider(x, y, w);
        let sh = 48.0;
        if ctx.visible(y, sh) {
            draw_text(ctx.pm, ctx.dpi, "Tint colour", x + 14.0, y + 15.0, 13.0, 500, (238, 244, 252));
            let n = config::TINT_COLORS.len() + 1;
            let step = 30.0;
            let x0 = x + w - 24.0 - (n - 1) as f32 * step;
            let cy = y + sh / 2.0;
            for (i, &(name, (r, g, b))) in config::TINT_COLORS.iter().enumerate() {
                let cx_dot = x0 + i as f32 * step;
                let id = ControlId::TintSwatch(i);
                let sel = cfg.dock_tint_color.eq_ignore_ascii_case(name);
                let hov = ctx.hovered == Some(id);
                ctx.hits.push(Hit { id, x: cx_dot - 12.0, y: cy - 12.0, w: 24.0, h: 24.0 });
                if sel || hov {
                    fill_circle(ctx.pm, ctx.scale, cx_dot, cy, 11.5, rgba(255, 255, 255, if sel { 215 } else { 80 }));
                }
                fill_circle(ctx.pm, ctx.scale, cx_dot, cy, 8.5, rgba(r, g, b, 255));
                if sel {
                    fill_circle(ctx.pm, ctx.scale, cx_dot, cy, 3.0, rgba(255, 255, 255, 255));
                }
            }
            // Custom color picker dot
            let cx_custom = x0 + config::TINT_COLORS.len() as f32 * step;
            let is_custom = !config::TINT_COLORS.iter().any(|(n, _)| cfg.dock_tint_color.eq_ignore_ascii_case(n));
            let hov = ctx.hovered == Some(ControlId::TintCustom);
            ctx.hits.push(Hit { id: ControlId::TintCustom, x: cx_custom - 12.0, y: cy - 12.0, w: 24.0, h: 24.0 });
            if is_custom || hov {
                fill_circle(ctx.pm, ctx.scale, cx_custom, cy, 11.5, rgba(255, 255, 255, if is_custom { 215 } else { 80 }));
            }
            let (cr, cg, cb) = config::tint_rgb(&cfg.dock_tint_color).unwrap_or(CYAN);
            fill_circle(ctx.pm, ctx.scale, cx_custom, cy, 8.5, if is_custom { rgba(cr, cg, cb, 255) } else { rgba(255, 255, 255, 45) });
            draw_text(ctx.pm, ctx.dpi, "+", cx_custom - 4.0, cy - 8.5, 13.0, 700, (255, 255, 255));
        }
        y += sh;
    }

    if has_strength {
        ctx.divider(x, y, w);
        y = ctx.slider_row(
            ControlId::DockTintStrength,
            x,
            y,
            w,
            "Tint strength",
            &format!("{:.0}%", cfg.dock_tint_strength * 100.0),
            cfg.dock_tint_strength as f32,
        );
    }

    y += 16.0;
    y = ctx.section_label(x, y, "SURFACE & ICONS");
    ctx.card_bg(x, y, w, 52.0 * 3.0);
    y = ctx.switch_row(ControlId::LiveGlass, x, y, w, "Live glass refraction", "Show real windows blurred through the dock glass", cfg.live_glass);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::IconTiles, x, y, w, "Rounded icon tiles", "Place icons on uniform squircle glass tiles (off = original icons)", cfg.icon_tiles);
    ctx.divider(x, y, w);
    y = ctx.switch_row(ControlId::LaunchBounce, x, y, w, "Launch bounce", "Bounce app icons gently while launching", cfg.launch_bounce);
    y + 18.0
}

fn draw_page_animations(ctx: &mut DrawCtx, cfg: &Config, x: f32, mut y: f32, w: f32) -> f32 {
    y = ctx.heading(x, y, "Animations & Genie", "Fine-tune minimize/restore durations and responsiveness");

    let card1_h = 52.0 + 46.0 + 58.0 * 3.0 + 52.0;
    ctx.card_bg(x, y, w, card1_h);
    y = ctx.switch_row(ControlId::Genie, x, y, w, "Genie minimize & restore effect", "GPU mesh-warp into each app's own dock icon", cfg.genie);
    ctx.divider(x, y, w);

    let preset_idx = if (cfg.genie_ms - 800.0).abs() < 15.0 {
        0
    } else if (cfg.genie_ms - 500.0).abs() < 15.0 {
        1
    } else if (cfg.genie_ms - 300.0).abs() < 15.0 {
        2
    } else {
        usize::MAX
    };
    y = ctx.segmented(x, y, w, "Duration preset", &["Slow (800 ms)", "Classic (500 ms)", "Fast (300 ms)"], preset_idx, ControlId::GeniePreset);
    ctx.divider(x, y, w);

    let min_f = ((cfg.genie_ms - config::GENIE_MS.0) / (config::GENIE_MS.1 - config::GENIE_MS.0)) as f32;
    y = ctx.slider_row(ControlId::GenieMs, x, y, w, "Minimize duration", &format!("{:.0} ms", cfg.genie_ms), min_f);
    ctx.divider(x, y, w);

    let res_f = ((cfg.genie_restore_ms - config::GENIE_MS.0) / (config::GENIE_MS.1 - config::GENIE_MS.0)) as f32;
    y = ctx.slider_row(ControlId::GenieRestoreMs, x, y, w, "Restore duration", &format!("{:.0} ms", cfg.genie_restore_ms), res_f);
    ctx.divider(x, y, w);

    let ms_f = ((cfg.magnify_speed - 0.5) / 2.5) as f32;
    y = ctx.slider_row(ControlId::MagnifySpeed, x, y, w, "Dock magnification speed", &format!("{:.2}×", cfg.magnify_speed), ms_f);
    ctx.divider(x, y, w);

    y = ctx.switch_row(ControlId::ReduceMotion, x, y, w, "Reduce motion", "Snap transitions immediately and shorten animations", cfg.reduce_motion);
    y += 16.0;

    ctx.button(ControlId::ResetAnimations, x, y, 170.0, 36.0, "Reset Animations", BtnStyle::Glass);
    y + 48.0
}

fn draw_page_safety(ctx: &mut DrawCtx, x: f32, mut y: f32, w: f32, confirm_reset: bool) -> f32 {
    y = ctx.heading(x, y, "Safety, Recovery & About", "Runtime-only shell — never touches Windows system files");

    // Emergency recovery card
    ctx.card_bg(x, y, w, 108.0);
    if ctx.visible(y, 108.0) {
        draw_text(ctx.pm, ctx.dpi, "Emergency Taskbar & Desktop Recovery", x + 16.0, y + 14.0, 14.0, 600, (246, 250, 255));
        draw_text(ctx.pm, ctx.dpi, "Press Ctrl + Alt + Shift + R anytime, or click below, to restore the taskbar,", x + 16.0, y + 38.0, 11.5, 400, (158, 174, 196));
        draw_text(ctx.pm, ctx.dpi, "work area, and stock Windows minimize animations immediately.", x + 16.0, y + 54.0, 11.5, 400, (158, 174, 196));
    }
    ctx.button(ControlId::RestoreTaskbarNow, x + 16.0, y + 66.0, 240.0, 32.0, "Restore Windows Taskbar Now", BtnStyle::Danger);
    y += 124.0;

    // System startup, drive install & config
    ctx.card_bg(x, y, w, 52.0);
    y = ctx.switch_row(ControlId::StartAtLogin, x, y, w, "Start GlassShell with Windows", "Launches quietly in the background (--minimized)", crate::guard::at_login());
    y += 14.0;

    let inst_label = match crate::installer::installed_dir() {
        Some(_) => "Reinstall / Move Drive…",
        None => "Install to Drive…",
    };
    ctx.button(ControlId::InstallToDrive, x, y, 185.0, 36.0, inst_label, BtnStyle::Glass);
    ctx.button(ControlId::OpenConfig, x + 198.0, y, 155.0, 36.0, "Open config.json", BtnStyle::Glass);
    if confirm_reset {
        ctx.button(ControlId::ResetAll, x + 366.0, y, 195.0, 36.0, "Click again to confirm reset", BtnStyle::Danger);
    } else {
        ctx.button(ControlId::ResetAll, x + 366.0, y, 175.0, 36.0, "Reset All Settings", BtnStyle::Glass);
    }
    y += 54.0;

    // About & MIT Attribution card
    ctx.card_bg(x, y, w, 98.0);
    if ctx.visible(y, 98.0) {
        draw_text(ctx.pm, ctx.dpi, &format!("GlassShell v{}", crate::update::CURRENT), x + 16.0, y + 14.0, 14.0, 700, (246, 250, 255));
        draw_text(ctx.pm, ctx.dpi, "MIT License • https://github.com/Salman89007/GlassShell", x + 16.0, y + 38.0, 11.5, 500, CYAN_HI);
        draw_text(ctx.pm, ctx.dpi, "Dock & GPU Genie engine adapted from MacDock by GodrezJr2 (Jayson Christopher Lim), MIT.", x + 16.0, y + 60.0, 11.0, 400, (148, 164, 186));
    }
    y + 112.0
}

// ------------------------------------------------------------------ logic helpers (unit-tested)

fn is_slider(id: ControlId) -> bool {
    matches!(
        id,
        ControlId::IconSize
            | ControlId::Magnify
            | ControlId::DockGap
            | ControlId::HideDelay
            | ControlId::HideSpeed
            | ControlId::IslandTopGap
            | ControlId::DockTintStrength
            | ControlId::GenieMs
            | ControlId::GenieRestoreMs
            | ControlId::MagnifySpeed
    )
}

pub fn apply_slider(cfg: &mut Config, id: ControlId, frac: f64) -> bool {
    let f = frac.clamp(0.0, 1.0);
    match id {
        ControlId::IconSize => {
            let v = (32.0 + 64.0 * f).round().clamp(32.0, 96.0);
            let ch = cfg.icon_size != v;
            cfg.icon_size = v;
            ch
        }
        ControlId::Magnify => {
            let v = (((1.0 + 2.0 * f) * 20.0).round() / 20.0).clamp(1.0, 3.0);
            let ch = cfg.magnify != v;
            cfg.magnify = v;
            ch
        }
        ControlId::DockGap => {
            let v = (config::DOCK_GAP.0 + (config::DOCK_GAP.1 - config::DOCK_GAP.0) * f).round();
            let ch = cfg.dock_gap != v;
            cfg.dock_gap = v;
            ch
        }
        ControlId::HideDelay => {
            let v = ((1500.0 * f / 10.0).round() * 10.0).clamp(0.0, 1500.0);
            let ch = cfg.hide_delay_ms != v;
            cfg.hide_delay_ms = v;
            ch
        }
        ControlId::HideSpeed => {
            let v = (((0.5 + 2.5 * f) * 20.0).round() / 20.0).clamp(0.5, 3.0);
            let ch = cfg.hide_speed != v;
            cfg.hide_speed = v;
            ch
        }
        ControlId::IslandTopGap => {
            let v = (config::ISLAND_TOP_GAP.0 + (config::ISLAND_TOP_GAP.1 - config::ISLAND_TOP_GAP.0) * f).round();
            let ch = cfg.island_top_gap != v;
            cfg.island_top_gap = v;
            ch
        }
        ControlId::DockTintStrength => {
            let v = ((f * 20.0).round() / 20.0).clamp(0.0, 1.0);
            let ch = cfg.dock_tint_strength != v;
            cfg.dock_tint_strength = v;
            ch
        }
        ControlId::GenieMs => {
            let v = (((config::GENIE_MS.0 + (config::GENIE_MS.1 - config::GENIE_MS.0) * f) / 10.0).round() * 10.0)
                .clamp(config::GENIE_MS.0, config::GENIE_MS.1);
            let ch = cfg.genie_ms != v;
            cfg.genie_ms = v;
            ch
        }
        ControlId::GenieRestoreMs => {
            let v = (((config::GENIE_MS.0 + (config::GENIE_MS.1 - config::GENIE_MS.0) * f) / 10.0).round() * 10.0)
                .clamp(config::GENIE_MS.0, config::GENIE_MS.1);
            let ch = cfg.genie_restore_ms != v;
            cfg.genie_restore_ms = v;
            ch
        }
        ControlId::MagnifySpeed => {
            let v = (((0.5 + 2.5 * f) * 20.0).round() / 20.0).clamp(0.5, 3.0);
            let ch = cfg.magnify_speed != v;
            cfg.magnify_speed = v;
            ch
        }
        _ => false,
    }
}

pub fn apply_click(cfg: &mut Config, id: ControlId) -> bool {
    match id {
        ControlId::DockEnabled => { cfg.dock_enabled = !cfg.dock_enabled; true }
        ControlId::IslandEnabled => { cfg.island_enabled = !cfg.island_enabled; true }
        ControlId::Genie => { cfg.genie = !cfg.genie; true }
        ControlId::HideTaskbar => { cfg.hide_taskbar = !cfg.hide_taskbar; true }
        ControlId::AutoHide => { cfg.auto_hide = !cfg.auto_hide; true }
        ControlId::ShowHoverLabels => { cfg.show_hover_labels = !cfg.show_hover_labels; true }
        ControlId::WindowFan => { cfg.window_fan = !cfg.window_fan; true }
        ControlId::ShowRecents => { cfg.show_recents = !cfg.show_recents; true }
        ControlId::DownloadsStack => { cfg.downloads_stack = !cfg.downloads_stack; true }
        ControlId::DockBatteries => { cfg.dock_batteries = !cfg.dock_batteries; true }
        ControlId::Badges => { cfg.badges = !cfg.badges; true }
        ControlId::SecondaryDocks => { cfg.secondary_docks = !cfg.secondary_docks; true }
        ControlId::IslandMedia => { cfg.island_media = !cfg.island_media; true }
        ControlId::IslandWeather => { cfg.island_weather = !cfg.island_weather; true }
        ControlId::IslandHud => { cfg.island_hud = !cfg.island_hud; true }
        ControlId::LiveGlass => { cfg.live_glass = !cfg.live_glass; true }
        ControlId::IconTiles => { cfg.icon_tiles = !cfg.icon_tiles; true }
        ControlId::LaunchBounce => { cfg.launch_bounce = !cfg.launch_bounce; true }
        ControlId::ReduceMotion => { cfg.reduce_motion = !cfg.reduce_motion; true }
        ControlId::IslandStyle(i) => {
            if let Some(&s) = config::ISLAND_STYLES.get(i) {
                if cfg.island_idle_style != s {
                    cfg.island_idle_style = s.into();
                    return true;
                }
            }
            false
        }
        ControlId::DockTint(i) => {
            if let Some(&t) = config::TINTS.get(i) {
                if cfg.dock_tint != t {
                    cfg.dock_tint = t.into();
                    return true;
                }
            }
            false
        }
        ControlId::TintSwatch(i) => {
            if let Some(&(name, _)) = config::TINT_COLORS.get(i) {
                cfg.dock_tint = "color".into();
                cfg.dock_tint_color = name.into();
                return true;
            }
            false
        }
        ControlId::GeniePreset(i) => {
            let (min_ms, res_ms) = match i {
                0 => (800.0, 720.0), // Slow
                1 => (500.0, 450.0), // Classic
                _ => (300.0, 270.0), // Fast
            };
            cfg.genie_ms = min_ms;
            cfg.genie_restore_ms = res_ms;
            true
        }
        ControlId::ResetAnimations => {
            let d = Config::default();
            cfg.genie = d.genie;
            cfg.genie_ms = d.genie_ms;
            cfg.genie_restore_ms = d.genie_restore_ms;
            cfg.magnify_speed = d.magnify_speed;
            cfg.hide_delay_ms = d.hide_delay_ms;
            cfg.hide_speed = d.hide_speed;
            cfg.launch_bounce = d.launch_bounce;
            cfg.reduce_motion = d.reduce_motion;
            true
        }
        _ => false,
    }
}

// ------------------------------------------------------------------ low-level drawing primitives

fn fill_rrect(pm: &mut tiny_skia::PixmapMut, scale: Transform, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
    if let Some(p) = gfx::rrect(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(color);
        pm.fill_path(&p, &paint, FillRule::Winding, scale, None);
    }
}

fn stroke_rrect(pm: &mut tiny_skia::PixmapMut, scale: Transform, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, color: Color) {
    if let Some(p) = gfx::rrect(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(color);
        pm.stroke_path(&p, &paint, &Stroke { width, ..Default::default() }, scale, None);
    }
}

fn fill_rect(pm: &mut tiny_skia::PixmapMut, scale: Transform, x: f32, y: f32, w: f32, h: f32, color: Color) {
    if let Some(r) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color(color);
        pm.fill_rect(r, &paint, scale, None);
    }
}

fn fill_circle(pm: &mut tiny_skia::PixmapMut, scale: Transform, cx: f32, cy: f32, r: f32, color: Color) {
    if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(color);
        pm.fill_path(&p, &paint, FillRule::Winding, scale, None);
    }
}

fn draw_x_mark(pm: &mut tiny_skia::PixmapMut, scale: Transform, cx: f32, cy: f32, d: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - d, cy - d);
    pb.line_to(cx + d, cy + d);
    pb.move_to(cx + d, cy - d);
    pb.line_to(cx - d, cy + d);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(color);
        pm.stroke_path(&path, &paint, &Stroke { width: 1.5, ..Default::default() }, scale, None);
    }
}

/// GlassShell's own Liquid Glass squircle icon badge drawn crisp at any DPI.
fn draw_brand_badge(pm: &mut tiny_skia::PixmapMut, scale: Transform, x: f32, y: f32, s: f32) {
    if let Some(path) = gfx::rrect(x, y, s, s, s * 0.28) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        if let Some(sh) = LinearGradient::new(
            Point::from_xy(x, y),
            Point::from_xy(x + s, y + s),
            vec![
                GradientStop::new(0.0, rgba(78, 210, 255, 255)),
                GradientStop::new(1.0, rgba(22, 118, 232, 255)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            paint.shader = sh;
        }
        pm.fill_path(&path, &paint, FillRule::Winding, scale, None);
        // Specular top gloss
        if let Some(gloss) = gfx::rrect(x + 2.5, y + 2.5, s - 5.0, s * 0.42, s * 0.18) {
            let mut gp = Paint::default();
            gp.anti_alias = true;
            gp.set_color(rgba(255, 255, 255, 92));
            pm.fill_path(&gloss, &gp, FillRule::Winding, scale, None);
        }
        stroke_rrect(pm, scale, x + 0.5, y + 0.5, s - 1.0, s - 1.0, s * 0.28, 1.1, rgba(220, 246, 255, 175));
    }
}

fn draw_text(pm: &mut tiny_skia::PixmapMut, dpi: f32, s: &str, x: f32, y: f32, size: f32, weight: i32, rgb: (u8, u8, u8)) {
    let font = Font { face: gfx::ui_face(), px: (size * dpi).round() as i32, weight };
    let Some(txt) = gfx::text_ex(s, font, rgb) else { return };
    let tf = Transform::from_translate((x * dpi).round(), (y * dpi).round());
    pm.draw_pixmap(0, 0, txt.as_ref(), &PixmapPaint { quality: FilterQuality::Nearest, ..Default::default() }, tf, None);
}

fn draw_glyph(pm: &mut tiny_skia::PixmapMut, dpi: f32, g: &str, x: f32, y: f32, size: f32, rgb: (u8, u8, u8)) {
    let font = Font { face: "Segoe Fluent Icons", px: (size * dpi).round() as i32, weight: 400 };
    let Some(txt) = gfx::text_ex(g, font, rgb) else { return };
    let tf = Transform::from_translate((x * dpi).round(), (y * dpi).round());
    pm.draw_pixmap(0, 0, txt.as_ref(), &PixmapPaint { quality: FilterQuality::Nearest, ..Default::default() }, tf, None);
}

fn text_width(s: &str, size: f32, weight: i32) -> f32 {
    let font = Font { face: gfx::ui_face(), px: size.round() as i32, weight };
    gfx::measure(s, font).0 as f32
}

// ------------------------------------------------------------------ Win32 window plumbing

fn dpi_of(hwnd: HWND) -> f32 {
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d == 0 { 1.0 } else { d as f32 / 96.0 }
}

fn centered_pos(w_dip: f32, h_dip: f32, dpi: f32) -> (i32, i32) {
    let mut pt = POINT::default();
    unsafe { let _ = GetCursorPos(&mut pt); }
    let mon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let r = if unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        mi.rcWork
    } else {
        RECT { left: 0, top: 0, right: 1280, bottom: 720 }
    };
    let wpx = (w_dip * dpi).round() as i32;
    let hpx = (h_dip * dpi).round() as i32;
    (r.left + (r.right - r.left - wpx) / 2, r.top + (r.bottom - r.top - hpx) / 2)
}

fn pick_color(owner: HWND, start: (u8, u8, u8)) -> Option<(u8, u8, u8)> {
    let mut slots = [COLORREF(0xFFFFFF); 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: COLORREF(start.0 as u32 | (start.1 as u32) << 8 | (start.2 as u32) << 16),
        lpCustColors: slots.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN | CC_ANYCOLOR,
        ..Default::default()
    };
    unsafe { ChooseColorW(&mut cc) }.as_bool().then(|| {
        let c = cc.rgbResult.0;
        ((c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8)
    })
}

fn create_window() -> HWND {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let icon = LoadIconW(hinst, PCWSTR(1 as *const u16)).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hIcon: icon,
            lpszClassName: w!("GlassShellControlCenter"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_APPWINDOW,
            w!("GlassShellControlCenter"),
            w!("GlassShell Control Center"),
            WS_POPUP | WS_MINIMIZEBOX,
            0,
            0,
            1,
            1,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        )
        .unwrap();
        let _ = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        hwnd
    }
}

fn xy(l: LPARAM) -> (f32, f32) {
    ((l.0 & 0xFFFF) as i16 as f32, ((l.0 >> 16) & 0xFFFF) as i16 as f32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            if !TRACKING.replace(true) {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
            }
            let (x, y) = xy(l);
            push(Ev::Ui(UiEvent::MouseMove(x, y)));
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            TRACKING.set(false);
            push(Ev::Ui(UiEvent::MouseLeave));
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let (x, y) = xy(l);
            push(Ev::Ui(UiEvent::MouseDown(x, y)));
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let (x, y) = xy(l);
            push(Ev::Ui(UiEvent::MouseUp(x, y)));
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            let delta = ((w.0 >> 16) as u16) as i16 as i32;
            push(Ev::Ui(UiEvent::Wheel(delta)));
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            push(Ev::Ui(UiEvent::KeyDown(w.0 as u32)));
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            push(Ev::Ui(UiEvent::DpiChanged));
            return LRESULT(0);
        }
        WM_CLOSE => {
            push(Ev::Ui(UiEvent::Closed));
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_sliders_update_config_live() {
        let mut c = Config::default();
        assert!(apply_click(&mut c, ControlId::GeniePreset(0)));
        assert_eq!((c.genie_ms, c.genie_restore_ms), (800.0, 720.0));
        assert!(apply_click(&mut c, ControlId::GeniePreset(2)));
        assert_eq!((c.genie_ms, c.genie_restore_ms), (300.0, 270.0));
        assert!(apply_click(&mut c, ControlId::GeniePreset(1)));
        assert_eq!((c.genie_ms, c.genie_restore_ms), (500.0, 450.0));

        assert!(apply_slider(&mut c, ControlId::GenieMs, 0.0));
        assert_eq!(c.genie_ms, 150.0);
        assert!(apply_slider(&mut c, ControlId::GenieMs, 1.0));
        assert_eq!(c.genie_ms, 1500.0);

        assert!(apply_click(&mut c, ControlId::ShowHoverLabels));
        assert!(c.show_hover_labels);
        assert!(apply_click(&mut c, ControlId::IslandEnabled));
        assert!(!c.island_enabled);
        assert!(apply_click(&mut c, ControlId::IslandStyle(2)));
        assert_eq!(c.island_idle_style, "weather");
    }
}
