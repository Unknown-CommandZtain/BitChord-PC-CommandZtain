//! The app's own title bar on Windows: no system frame, the window buttons drawn at the
//! top right, the empty top of the window to move it by (double-click maximizes), and
//! its edges to resize it by. winit keeps the window styles snapping needs, so dragging
//! to a screen edge and Win+arrows still work. Elsewhere the system's frame stays.

use egui::{
    Color32, CursorIcon, Id, Pos2, Rect, ResizeDirection, Sense, Stroke, Ui, ViewportCommand, pos2,
    vec2,
};

use crate::theme;

/// The top of the window, the search box's row included: the window buttons are this
/// tall, and its middle is the line they, the search box and the logo share.
pub const HEIGHT: f32 = 56.0;
/// The window buttons' width, as Windows draws them.
const BUTTON_W: f32 = 46.0;
/// How far in from the window's edge resizing starts, and along a corner.
const EDGE: f32 = 5.0;
const CORNER: f32 = 14.0;

/// Whether the app draws the title bar itself: on Windows, unless `YTM_NATIVE_TITLEBAR`
/// asks for the system's.
// COMMANDZTAIN_LG31_TRAFFIC_LIGHTS

const TRAFFIC_HEIGHT: f32 = 32.0;

fn preference_path() -> std::path::PathBuf {
    crate::data_dir().join("window-controls.txt")
}

// COMMANDZTAIN_LG32_INTEGRATED

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowStyle {
    Native,
    Traffic,
    IntegratedWindows,
    IntegratedTraffic,
}

impl WindowStyle {
    pub(super) const ALL: [Self; 4] = [
        Self::Native,
        Self::Traffic,
        Self::IntegratedWindows,
        Self::IntegratedTraffic,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Native => "Windows Native",
            Self::Traffic => "Traffic Lights",
            Self::IntegratedWindows => "Integrated Windows",
            Self::IntegratedTraffic => "Integrated Traffic Lights",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Traffic => "traffic",
            Self::IntegratedWindows => "integrated-windows",
            Self::IntegratedTraffic => "integrated-traffic",
        }
    }

    fn integrated(self) -> bool {
        matches!(self, Self::IntegratedWindows | Self::IntegratedTraffic)
    }
}

pub(super) fn window_style() -> WindowStyle {
    static STYLE: std::sync::OnceLock<WindowStyle> = std::sync::OnceLock::new();

    *STYLE.get_or_init(|| {
        match std::fs::read_to_string(preference_path())
            .unwrap_or_default()
            .trim()
        {
            "traffic" => WindowStyle::Traffic,
            "integrated-windows" => WindowStyle::IntegratedWindows,
            "integrated-traffic" => WindowStyle::IntegratedTraffic,
            _ => WindowStyle::Native,
        }
    })
}

pub(super) fn save_window_style(style: WindowStyle) -> std::io::Result<()> {
    std::fs::create_dir_all(crate::data_dir())?;

    std::fs::write(preference_path(), style.key())
}

pub fn custom() -> bool {
    cfg!(windows)
        && std::env::var_os("YTM_NATIVE_TITLEBAR").is_none()
        && window_style() != WindowStyle::Native
}

pub(super) fn set_integrated_frame(ctx: &egui::Context, enabled: bool) {
    ctx.data_mut(|d| {
        d.insert_temp(
            Id::new("commandztain-integrated-frame"),
            enabled && window_style().integrated(),
        );
    });
}

pub(super) fn integrated_frame(ctx: &egui::Context) -> bool {
    shown(ctx)
        && ctx.data(|d| {
            d.get_temp::<bool>(Id::new("commandztain-integrated-frame"))
                .unwrap_or(false)
        })
}

pub(super) fn integrated_traffic(ctx: &egui::Context) -> bool {
    integrated_frame(ctx) && window_style() == WindowStyle::IntegratedTraffic
}

pub(super) fn integrated_windows(ctx: &egui::Context) -> bool {
    integrated_frame(ctx) && window_style() == WindowStyle::IntegratedWindows
}

pub(super) fn content_screen(ctx: &egui::Context) -> Rect {
    let mut rect = ctx.content_rect();

    if shown(ctx) && !integrated_frame(ctx) {
        rect.min.y = (rect.min.y + TRAFFIC_HEIGHT).min(rect.max.y);
    }

    rect
}

pub(super) fn reserve_strip(ui: &mut Ui) {
    if shown(ui.ctx()) && !integrated_frame(ui.ctx()) {
        egui::Panel::top("commandztain-traffic-strip")
            .resizable(false)
            .exact_size(TRAFFIC_HEIGHT)
            .frame(egui::Frame::new())
            .show_separator_line(false)
            .show(ui, |_| {});
    }
}

/// Full screen has no title bar. The app's own full screen (`crate::fullscreen`) goes
/// around winit, so the app says when it's on, once a frame before drawing.
pub fn set_fullscreen(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(Id::unique("titlebar-fullscreen"), on));
}

/// Drawn now: not in full screen.
fn shown(ctx: &egui::Context) -> bool {
    custom()
        && !ctx.data(|d| {
            d.get_temp::<bool>(Id::unique("titlebar-fullscreen"))
                .unwrap_or(false)
        })
        && !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
}

fn maximized(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false))
}

/// The window buttons' corner, which what's drawn at the top right stays clear of.
pub fn buttons_rect(ctx: &egui::Context) -> Option<Rect> {
    shown(ctx).then(|| {
        let screen = ctx.content_rect();
        Rect::from_min_size(
            pos2(screen.right() - 3.0 * BUTTON_W, screen.top()),
            vec2(3.0 * BUTTON_W, HEIGHT),
        )
    })
}

/// The top margin above a row `row` tall at the top of the window: `normal`, or with the
/// app's title bar what centres it on the window buttons' line.
pub fn top_margin(normal: i8, _row: f32) -> i8 {
    normal
}

/// How much of `row` (a strip along the top) the window buttons cover from its right.
fn overlap(ctx: &egui::Context, row: Rect) -> f32 {
    buttons_rect(ctx).map_or(0.0, |b| (row.right() - b.left()).max(0.0))
}

/// The space to leave at the right of a row along the top: `normal`, or beside the
/// window buttons when they cover its end.
pub fn right_gap(_ctx: &egui::Context, _row: Rect, normal: f32) -> f32 {
    normal
}

/// Move the window by `rect` where nothing else on it takes the pointer; double-click
/// maximizes or restores it. Call it before what's drawn on that strip.
///
/// It only senses clicks: egui gives a drag to whatever senses drags under a button
/// that doesn't, so a press on Back that then moved would move the window. What moves
/// it is a press that landed here (nothing clickable on top), noted on the press
/// itself (egui forgets a press on something click-only once it moves too far for a
/// click), and then dragged. Not focusable: Tab skips it.
pub fn drag_area(ui: &Ui, rect: Rect, id: &str) {
    if !shown(ui.ctx()) {
        return;
    }
    if drag_strip(ui, rect, id).double_clicked() {
        let max = maximized(ui.ctx());
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!max));
    }
}

/// [`drag_area`] without the double-click, with or without the system's frame (the mini
/// player moves by its background everywhere): the response, for the caller's double-click.
pub fn drag_strip(ui: &Ui, rect: Rect, id: &str) -> egui::Response {
    let resp = ui.interact(rect, Id::unique(("titlebar-drag", id)), Sense::CLICK);
    let pressed_here = resp.id.with("pressed");
    let (pressed, down, dragging) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.is_decidedly_dragging(),
        )
    });
    if pressed {
        let here = resp.is_pointer_button_down_on();
        ui.ctx().data_mut(|d| d.insert_temp(pressed_here, here));
    } else if !down {
        ui.ctx().data_mut(|d| d.remove::<bool>(pressed_here));
    }
    if !resp.double_clicked()
        && down
        && dragging
        && ui
            .ctx()
            .data_mut(|d| d.remove_temp::<bool>(pressed_here))
            .unwrap_or(false)
    {
        // Once: the system moves the window until the button is let go.
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    resp
}

/// How far in from the window's right edge a scroll bar there sits, clear of the edge
/// that resizes the window.
pub fn edge_inset() -> f32 {
    if custom() { EDGE } else { 0.0 }
}

/// Minimize, maximize or restore, and close, at the window's top right.
// COMMANDZTAIN_LG31C_CAPTION
pub fn window_buttons(ctx: &egui::Context, accent: Color32, themed: bool) {
    if !shown(ctx) || integrated_frame(ctx) {
        return;
    }

    let screen = ctx.content_rect();
    let max = maximized(ctx);

    egui::Area::new(Id::unique("window-buttons"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .movable(false)
        .show(ctx, |ui| {
            let (rect, _) =
                ui.allocate_exact_size(vec2(screen.width(), TRAFFIC_HEIGHT), Sense::hover());

            let light = theme::light();

            let caption_fill = if themed {
                let base = if light {
                    Color32::from_rgb(244, 244, 247)
                } else {
                    Color32::from_rgb(23, 22, 28)
                };

                theme::lerp_color(base, accent, if light { 0.16 } else { 0.25 })
            } else {
                theme::panel(0.94)
            };

            let caption_text = if themed {
                if light {
                    Color32::from_rgb(38, 38, 43)
                } else {
                    Color32::from_rgb(231, 231, 238)
                }
            } else {
                theme::text_dim()
            };

            ui.painter().rect_filled(rect, 0.0, caption_fill);

            if themed {
                ui.painter().line_segment(
                    [
                        pos2(rect.left(), rect.bottom() - 0.5),
                        pos2(rect.right(), rect.bottom() - 0.5),
                    ],
                    Stroke::new(1.0, theme::glass(0.12)),
                );
            }

            let drag = Rect::from_min_max(
                pos2(rect.left() + 88.0, rect.top() + 5.0),
                pos2(
                    rect.right()
                        - if window_style() == WindowStyle::IntegratedWindows {
                            120.0
                        } else {
                            6.0
                        },
                    rect.bottom(),
                ),
            );

            drag_area(ui, drag, "traffic-titlebar");

            if rect.width() >= 360.0 {
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    concat!("BitChord PC CommandZtain v", env!("CARGO_PKG_VERSION")),
                    theme::regular(12.0),
                    caption_text,
                );
            }

            if window_style() == WindowStyle::IntegratedWindows {
                let controls = Rect::from_min_size(
                    pos2(rect.right() - 114.0, rect.top()),
                    vec2(108.0, TRAFFIC_HEIGHT),
                );

                draw_header_controls(ui, controls, false);

                return;
            }

            let kinds = [
                (Kind::Close, "Close", Color32::from_rgb(255, 95, 87)),
                (Kind::Minimize, "Minimize", Color32::from_rgb(254, 188, 46)),
                (
                    if max { Kind::Restore } else { Kind::Maximize },
                    if max { "Restore" } else { "Maximize" },
                    Color32::from_rgb(40, 200, 64),
                ),
            ];

            let group = Rect::from_min_size(rect.min, vec2(88.0, TRAFFIC_HEIGHT));

            let group_hovered =
                ui.input(|i| i.pointer.hover_pos().is_some_and(|p| group.contains(p)));

            for (i, (kind, name, color)) in kinds.into_iter().enumerate() {
                let center = pos2(rect.left() + 19.0 + i as f32 * 24.0, rect.center().y);

                let hit = Rect::from_center_size(center, vec2(22.0, 22.0));

                let response = super::widgets::named(
                    ui.interact(hit, Id::unique(("traffic-button", i)), Sense::click()),
                    name,
                )
                .on_hover_text(name)
                .on_hover_cursor(CursorIcon::PointingHand);

                let color = if response.is_pointer_button_down_on() {
                    color.gamma_multiply(0.80)
                } else {
                    color
                };

                let painter = ui.painter();

                painter.circle_filled(center, 6.8, color);

                painter.circle_stroke(center, 6.8, Stroke::new(0.6, Color32::from_black_alpha(65)));

                if group_hovered || response.has_focus() {
                    let stroke = Stroke::new(1.2, Color32::from_black_alpha(175));

                    match kind {
                        Kind::Close => {
                            painter.line_segment(
                                [center + vec2(-3.0, -3.0), center + vec2(3.0, 3.0)],
                                stroke,
                            );

                            painter.line_segment(
                                [center + vec2(-3.0, 3.0), center + vec2(3.0, -3.0)],
                                stroke,
                            );
                        }

                        Kind::Minimize => {
                            painter.line_segment(
                                [center + vec2(-3.5, 0.0), center + vec2(3.5, 0.0)],
                                stroke,
                            );
                        }

                        Kind::Maximize | Kind::Restore => {
                            painter.line_segment(
                                [center + vec2(-3.0, 0.0), center + vec2(3.0, 0.0)],
                                stroke,
                            );

                            painter.line_segment(
                                [center + vec2(0.0, -3.0), center + vec2(0.0, 3.0)],
                                stroke,
                            );
                        }
                    }
                }

                if response.has_focus() {
                    painter.circle_stroke(center, 9.5, Stroke::new(1.0, theme::text()));
                }

                if response.clicked() {
                    ctx.send_viewport_cmd(match kind {
                        Kind::Close => ViewportCommand::Close,
                        Kind::Minimize => ViewportCommand::Minimized(true),
                        Kind::Maximize => ViewportCommand::Maximized(true),
                        Kind::Restore => ViewportCommand::Maximized(false),
                    });
                }
            }
        });
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn paint_button(ui: &Ui, r: Rect, kind: Kind, resp: &egui::Response) {
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.1);
    let down = resp.is_pointer_button_down_on();
    let p = ui.painter();
    let fg = if kind == Kind::Close {
        // Windows' own close red, and a darker one while held.
        let red = if down {
            Color32::from_rgb(0x94, 0x1F, 0x15)
        } else {
            Color32::from_rgb(0xC4, 0x2B, 0x1C)
        };
        if h > 0.0 {
            p.rect_filled(r, 0.0, red.gamma_multiply(h));
        }
        theme::lerp_color(theme::text_dim(), Color32::WHITE, h)
    } else {
        if h > 0.0 {
            p.rect_filled(r, 0.0, theme::glass(if down { 0.16 } else { 0.10 } * h));
        }
        theme::lerp_color(theme::text_dim(), theme::text(), h)
    };
    // Thin glyphs, ten points across, on whole pixels so they stay sharp.
    let px = 1.0 / ui.ctx().pixels_per_point();
    let snap = |p: Pos2| {
        pos2(
            (p.x / px).round() * px + px / 2.0,
            (p.y / px).round() * px + px / 2.0,
        )
    };
    let c = snap(r.center());
    let s = Stroke::new(1.0, fg);
    match kind {
        Kind::Minimize => {
            p.line_segment([c + vec2(-5.0, 0.0), c + vec2(5.0, 0.0)], s);
        }
        Kind::Maximize => {
            p.rect_stroke(
                Rect::from_center_size(c, vec2(10.0, 10.0)),
                1.0,
                s,
                egui::StrokeKind::Middle,
            );
        }
        Kind::Restore => {
            p.rect_stroke(
                Rect::from_center_size(c + vec2(-1.0, 1.0), vec2(8.0, 8.0)),
                1.0,
                s,
                egui::StrokeKind::Middle,
            );
            // The window behind: its top and right edges, showing past the front one.
            let b = Rect::from_center_size(c + vec2(1.0, -1.0), vec2(8.0, 8.0));
            p.line_segment([pos2(b.left() + 2.0, b.top()), b.right_top()], s);
            p.line_segment([b.right_top(), pos2(b.right(), b.bottom() - 2.0)], s);
        }
        Kind::Close => {
            p.line_segment([c + vec2(-5.0, -5.0), c + vec2(5.0, 5.0)], s);
            p.line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], s);
        }
    }
}

/// Resize by the window's edges and corners (not while maximized). Drawn last, above
/// everything, but only a few points deep.
pub fn resize_edges(ctx: &egui::Context) {
    edges(ctx, false);
}

/// Resize by the left and right edges only: the mini player is as tall as its contents.
pub fn resize_sides(ctx: &egui::Context) {
    edges(ctx, true);
}

fn edges(ctx: &egui::Context, sides_only: bool) {
    if !shown(ctx) || maximized(ctx) {
        return;
    }
    let s = ctx.content_rect();
    let (l, r, t, b) = (s.left(), s.right(), s.top(), s.bottom());
    let edges = [
        (
            Rect::from_min_max(pos2(l + CORNER, t), pos2(r - CORNER, t + EDGE)),
            ResizeDirection::North,
            CursorIcon::ResizeNorth,
        ),
        (
            Rect::from_min_max(pos2(l + CORNER, b - EDGE), pos2(r - CORNER, b)),
            ResizeDirection::South,
            CursorIcon::ResizeSouth,
        ),
        (
            Rect::from_min_max(pos2(l, t + CORNER), pos2(l + EDGE, b - CORNER)),
            ResizeDirection::West,
            CursorIcon::ResizeWest,
        ),
        (
            Rect::from_min_max(pos2(r - EDGE, t + CORNER), pos2(r, b - CORNER)),
            ResizeDirection::East,
            CursorIcon::ResizeEast,
        ),
        (
            Rect::from_min_max(pos2(l, t), pos2(l + CORNER, t + EDGE)),
            ResizeDirection::NorthWest,
            CursorIcon::ResizeNorthWest,
        ),
        (
            Rect::from_min_max(pos2(l, t), pos2(l + EDGE, t + CORNER)),
            ResizeDirection::NorthWest,
            CursorIcon::ResizeNorthWest,
        ),
        (
            Rect::from_min_max(pos2(r - CORNER, t), pos2(r, t + EDGE)),
            ResizeDirection::NorthEast,
            CursorIcon::ResizeNorthEast,
        ),
        (
            Rect::from_min_max(pos2(r - EDGE, t), pos2(r, t + CORNER)),
            ResizeDirection::NorthEast,
            CursorIcon::ResizeNorthEast,
        ),
        (
            Rect::from_min_max(pos2(l, b - EDGE), pos2(l + CORNER, b)),
            ResizeDirection::SouthWest,
            CursorIcon::ResizeSouthWest,
        ),
        (
            Rect::from_min_max(pos2(l, b - CORNER), pos2(l + EDGE, b)),
            ResizeDirection::SouthWest,
            CursorIcon::ResizeSouthWest,
        ),
        (
            Rect::from_min_max(pos2(r - CORNER, b - EDGE), pos2(r, b)),
            ResizeDirection::SouthEast,
            CursorIcon::ResizeSouthEast,
        ),
        (
            Rect::from_min_max(pos2(r - EDGE, b - CORNER), pos2(r, b)),
            ResizeDirection::SouthEast,
            CursorIcon::ResizeSouthEast,
        ),
    ];
    egui::Area::new(Id::unique("resize-edges"))
        .order(egui::Order::Foreground)
        .fixed_pos(s.min)
        .show(ctx, |ui| {
            ui.set_clip_rect(s);
            for (i, (rect, dir, cursor)) in edges.into_iter().enumerate() {
                let side = matches!(dir, ResizeDirection::East | ResizeDirection::West);
                if sides_only && !side {
                    continue;
                }
                // The sides run the full height when they're all there is.
                let rect = if sides_only {
                    Rect::from_x_y_ranges(rect.x_range(), s.y_range())
                } else {
                    rect
                };
                // Not focusable: twelve unnamed stops for Tab otherwise.
                let resp = ui
                    .interact(rect, Id::unique(("resize-edge", i)), Sense::DRAG)
                    .on_hover_cursor(cursor);
                // On the press itself, so the edge doesn't lag behind the pointer.
                if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
                }
            }
        });
}

/// The main window, from `main`: its whole area is the app's to draw on.
///
/// winit's frameless window keeps a one-pixel system frame along the top (it moves the
/// window's drawable area down a pixel so Windows still draws the drop shadow), and that
/// shows as a darker line above the app. Here that shift is undone, so the drawable area
/// is the whole window, and the shadow comes from a one-pixel frame along the bottom
/// instead. That frame sits under the app's bottom row, which the app always paints
/// opaque, so it never shows. Anything else winit decides (the work area when maximized)
/// stays as it is.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_hwnd(hwnd: *mut std::ffi::c_void) {
    #[cfg(windows)]
    native_caption::set_hwnd(hwnd);

    #[cfg(windows)]
    if custom() {
        frame::init(hwnd);
    }
}

#[cfg(windows)]
mod frame {
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::UI::Controls::MARGINS;
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsZoomed, NCCALCSIZE_PARAMS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowPos, WM_CHAR, WM_NCCALCSIZE, WM_SYSCHAR,
    };

    pub fn init(hwnd: *mut std::ffi::c_void) {
        let hwnd = HWND(hwnd);
        // SAFETY: the app's own window, on the thread that made it (still hidden: eframe
        // shows it after the first frame); the subclass lives as long as the window.
        unsafe {
            if !SetWindowSubclass(hwnd, Some(proc), 1, 0).as_bool() {
                log::warn!("title bar: couldn't subclass the window");
                return;
            }
            let _ = DwmExtendFrameIntoClientArea(
                hwnd,
                &MARGINS {
                    cxLeftWidth: 0,
                    cxRightWidth: 0,
                    cyTopHeight: 0,
                    cyBottomHeight: 1,
                },
            );
            // Have Windows ask for the window's areas again.
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        // SAFETY: called by Windows with the window's own message; for WM_NCCALCSIZE with
        // wparam set, lparam points at an NCCALCSIZE_PARAMS.
        unsafe {
            // A character with no key press for winit to pair it with (an IME commit
            // sends these) is left to Windows' default handling, which answers with the
            // system beep. The text itself already reached the app either way.
            if msg == WM_CHAR || msg == WM_SYSCHAR {
                let _ = DefSubclassProc(hwnd, msg, wparam, lparam);
                return LRESULT(0);
            }
            if msg != WM_NCCALCSIZE || wparam.0 == 0 {
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
            let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
            let proposed = params.rgrc[0];
            let result = DefSubclassProc(hwnd, msg, wparam, lparam);
            // winit's shift: the same rectangle a pixel lower. Anything else is its own
            // sizing (maximized), kept.
            let r = params.rgrc[0];
            if (r.left, r.right, r.top, r.bottom)
                == (
                    proposed.left,
                    proposed.right,
                    proposed.top + 1,
                    proposed.bottom + 1,
                )
            {
                params.rgrc[0] = proposed;
            }
            // COMMANDZTAIN_TASKBAR_WORKAREA_V4
            // An undecorated maximized window can use monitor bounds and cover the
            // Windows taskbar. Clamp only maximized client space to rcWork.
            // The video's explicit fullscreen mode is NOT affected by this path.
            if IsZoomed(hwnd).as_bool() {
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut info).as_bool() {
                    let work = info.rcWork;
                    let client = &mut params.rgrc[0];
                    if client.left < work.right
                        && client.right > work.left
                        && client.top < work.bottom
                        && client.bottom > work.top
                    {
                        client.left = client.left.max(work.left);
                        client.top = client.top.max(work.top);
                        client.right = client.right.min(work.right);
                        client.bottom = client.bottom.min(work.bottom);
                    }
                }
            }
            result
        }
    }
}

/// COMMANDZTAIN_PARITY_BUILD5_TITLEBAR
/// Change native caption colors without changing window styles.

pub(super) fn update_caption(enabled: bool, accent: egui::Color32, light: bool) {
    #[cfg(windows)]
    native_caption::update(enabled, accent, light);

    #[cfg(not(windows))]
    let _ = (enabled, accent, light);
}

#[cfg(windows)]
mod native_caption {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use std::sync::Mutex;

    use windows::Win32::Foundation::HWND;

    use windows::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DwmSetWindowAttribute,
    };

    static WINDOW: AtomicUsize = AtomicUsize::new(0);

    static LAST: Mutex<Option<(usize, u32, u32)>> = Mutex::new(None);

    pub fn set_hwnd(hwnd: *mut std::ffi::c_void) {
        WINDOW.store(hwnd as usize, Ordering::Relaxed);

        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn colorref(c: egui::Color32) -> u32 {
        c.r() as u32 | ((c.g() as u32) << 8) | ((c.b() as u32) << 16)
    }

    pub fn update(enabled: bool, accent: egui::Color32, light: bool) {
        let handle = WINDOW.load(Ordering::Relaxed);

        if handle == 0 {
            return;
        }

        let (caption, text) = if enabled {
            let tint = if light {
                crate::theme::lerp_color(egui::Color32::from_rgb(245, 245, 248), accent, 0.18)
            } else {
                crate::theme::lerp_color(egui::Color32::from_rgb(12, 12, 16), accent, 0.28)
            };

            let ink = if light {
                egui::Color32::BLACK
            } else {
                egui::Color32::WHITE
            };

            (colorref(tint), colorref(ink))
        } else {
            // DWMWA_COLOR_DEFAULT restores Windows behavior.
            (0xFFFFFFFF, 0xFFFFFFFF)
        };

        let next = (handle, caption, text);

        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());

        if last.as_ref() == Some(&next) {
            return;
        }

        // Cache attempted values as well, so unsupported
        // Windows versions do not retry on every frame.
        *last = Some(next);

        let hwnd = HWND(handle as *mut std::ffi::c_void);

        // The application's existing native HWND.
        // No window style or frame geometry is changed.
        unsafe {
            let result = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                (&caption as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );

            if result.is_ok() {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TEXT_COLOR,
                    (&text as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
}

pub(super) fn draw_header_controls(ui: &Ui, rect: Rect, traffic: bool) {
    let max = maximized(ui.ctx());

    let kinds = if traffic {
        [
            (Kind::Close, "Close"),
            (Kind::Minimize, "Minimize"),
            (
                if max { Kind::Restore } else { Kind::Maximize },
                if max { "Restore" } else { "Maximize" },
            ),
        ]
    } else {
        [
            (Kind::Minimize, "Minimize"),
            (
                if max { Kind::Restore } else { Kind::Maximize },
                if max { "Restore" } else { "Maximize" },
            ),
            (Kind::Close, "Close"),
        ]
    };

    let width = rect.width() / 3.0;

    let colors = [
        Color32::from_rgb(255, 95, 87),
        Color32::from_rgb(254, 188, 46),
        Color32::from_rgb(40, 200, 64),
    ];

    let group_hovered = ui.input(|i| i.pointer.hover_pos().is_some_and(|p| rect.contains(p)));

    for (i, (kind, name)) in kinds.into_iter().enumerate() {
        let hit = Rect::from_min_size(
            rect.min + vec2(width * i as f32, 0.0),
            vec2(width, rect.height()),
        );

        let response = super::widgets::named(
            ui.interact(
                hit,
                ui.scope_id().with(("cz-integrated-window", i)),
                Sense::click(),
            ),
            name,
        )
        .on_hover_text(name)
        .on_hover_cursor(CursorIcon::PointingHand);

        if traffic {
            let center = hit.center();

            let color = if response.is_pointer_button_down_on() {
                colors[i].gamma_multiply(0.80)
            } else {
                colors[i]
            };

            ui.painter().circle_filled(center, 6.8, color);

            ui.painter().circle_stroke(
                center,
                6.8,
                Stroke::new(0.6, Color32::from_black_alpha(65)),
            );

            if group_hovered || response.has_focus() {
                let stroke = Stroke::new(1.2, Color32::from_black_alpha(175));

                match kind {
                    Kind::Close => {
                        ui.painter().line_segment(
                            [center + vec2(-3.0, -3.0), center + vec2(3.0, 3.0)],
                            stroke,
                        );

                        ui.painter().line_segment(
                            [center + vec2(-3.0, 3.0), center + vec2(3.0, -3.0)],
                            stroke,
                        );
                    }

                    Kind::Minimize => {
                        ui.painter().line_segment(
                            [center + vec2(-3.5, 0.0), center + vec2(3.5, 0.0)],
                            stroke,
                        );
                    }

                    Kind::Maximize | Kind::Restore => {
                        ui.painter().line_segment(
                            [center + vec2(-3.0, 0.0), center + vec2(3.0, 0.0)],
                            stroke,
                        );

                        ui.painter().line_segment(
                            [center + vec2(0.0, -3.0), center + vec2(0.0, 3.0)],
                            stroke,
                        );
                    }
                }
            }
        } else {
            paint_button(ui, hit, kind, &response);
        }

        if response.has_focus() {
            ui.painter().rect_stroke(
                hit.shrink(2.0),
                5.0,
                Stroke::new(1.0, theme::text()),
                egui::StrokeKind::Inside,
            );
        }

        if response.clicked() {
            ui.ctx().send_viewport_cmd(match kind {
                Kind::Close => ViewportCommand::Close,
                Kind::Minimize => ViewportCommand::Minimized(true),
                Kind::Maximize => ViewportCommand::Maximized(true),
                Kind::Restore => ViewportCommand::Maximized(false),
            });
        }
    }
}

// COMMANDZTAIN_V251_BUILD2_FULLSCREEN_TRAFFIC

/// COMMANDZTAIN_V251_BUILD5A_FULLSCREEN_HEADER: a restrained in-player caption,
/// not a native draggable titlebar. At narrow widths only the controls are shown.
pub(super) fn paint_fullscreen_player_header(ui: &Ui, rect: Rect) {
    let p = ui.painter();
    p.rect_filled(rect, 12.0, theme::glass(0.045));
    p.rect_stroke(
        rect,
        12.0,
        Stroke::new(1.0, theme::glass(0.09)),
        egui::StrokeKind::Inside,
    );
    if rect.width() >= 500.0 {
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Now Playing",
            theme::semibold(13.0),
            theme::text_dim(),
        );
    }
}

/// Dedicated controls for the fullscreen music player.
/// Do not enable the regular caption or window resizing.
pub(super) fn fullscreen_traffic(app: &mut super::App, ui: &mut Ui) -> bool {
    if !app.fullscreen
        || !custom()
        || !matches!(
            window_style(),
            WindowStyle::Traffic | WindowStyle::IntegratedTraffic
        )
    {
        return false;
    }

    let (group, _) = ui.allocate_exact_size(vec2(84.0, 32.0), Sense::hover());

    let controls = [
        (
            Kind::Close,
            "Close CommandZtain",
            Color32::from_rgb(255, 95, 87),
        ),
        (
            Kind::Minimize,
            "Exit fullscreen and minimize",
            Color32::from_rgb(254, 188, 46),
        ),
        (
            Kind::Restore,
            "Exit fullscreen",
            Color32::from_rgb(40, 200, 64),
        ),
    ];

    let hovered = ui.input(|i| i.pointer.hover_pos().is_some_and(|p| group.contains(p)));

    let mut clicked = None;

    for (index, (kind, name, color)) in controls.into_iter().enumerate() {
        let center = pos2(group.left() + 14.0 + index as f32 * 26.0, group.center().y);

        let hit = Rect::from_center_size(center, vec2(24.0, 28.0));

        let response = super::widgets::named(
            ui.interact(
                hit,
                ui.scope_id().with(("fullscreen-traffic", index)),
                Sense::click(),
            ),
            name,
        )
        .on_hover_text(name)
        .on_hover_cursor(CursorIcon::PointingHand);

        let color = if response.is_pointer_button_down_on() {
            color.gamma_multiply(0.80)
        } else {
            color
        };

        let painter = ui.painter();

        painter.circle_filled(center, 6.8, color);

        painter.circle_stroke(center, 6.8, Stroke::new(0.6, Color32::from_black_alpha(65)));

        if hovered || response.has_focus() {
            let stroke = Stroke::new(1.2, Color32::from_black_alpha(175));

            match kind {
                Kind::Close => {
                    painter
                        .line_segment([center + vec2(-3.0, -3.0), center + vec2(3.0, 3.0)], stroke);

                    painter
                        .line_segment([center + vec2(-3.0, 3.0), center + vec2(3.0, -3.0)], stroke);
                }

                Kind::Minimize => {
                    painter
                        .line_segment([center + vec2(-3.5, 0.0), center + vec2(3.5, 0.0)], stroke);
                }

                Kind::Restore | Kind::Maximize => {
                    // Inward-facing corners indicate
                    // restoration from fullscreen.
                    for sign in [-1.0_f32, 1.0] {
                        let corner = center + vec2(sign, sign);

                        painter.line_segment([corner + vec2(sign * 3.0, 0.0), corner], stroke);

                        painter.line_segment([corner, corner + vec2(0.0, sign * 3.0)], stroke);
                    }
                }
            }
        }

        if response.has_focus() {
            painter.circle_stroke(center, 9.5, Stroke::new(1.0, theme::text()));
        }

        if response.clicked() {
            clicked = Some(kind);
        }
    }

    ui.add_space(8.0);

    if let Some(kind) = clicked {
        let ctx = ui.ctx().clone();

        // Restore through the application's existing
        // fullscreen recovery path before issuing
        // any native window command.
        app.set_fullscreen(&ctx, false);

        match kind {
            Kind::Close => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }

            Kind::Minimize => {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
            }

            Kind::Restore | Kind::Maximize => {
                // The saved window placement is
                // restored by app.set_fullscreen().
            }
        }

        ctx.request_repaint();

        return true;
    }

    false
}

// COMMANDZTAIN_V251_BUILD21_INTEGRATED_PLAYER

/// Windowed and maximized Now Playing:
/// integrate Traffic Lights into the left header.
pub(super) fn player_integrated_traffic(ui: &mut Ui) {
    if !integrated_traffic(ui.ctx()) {
        return;
    }

    let (rect, _) = ui.allocate_exact_size(vec2(84.0, 32.0), Sense::hover());

    draw_header_controls(ui, rect, true);

    ui.add_space(8.0);
}

/// Integrated Windows controls on the right side
/// of the Now Playing header.
///
/// Fullscreen commands restore the saved window
/// placement before minimizing or closing.
pub(super) fn player_integrated_windows(app: &mut super::App, ui: &mut Ui) {
    let fullscreen = app.fullscreen;

    if fullscreen {
        // Windows native captions disappear in fullscreen too. Keep a visible
        // restore/close/minimize route there, unless the traffic lights own it.
        if !cfg!(windows)
            || (custom()
                && matches!(
                    window_style(),
                    WindowStyle::Traffic | WindowStyle::IntegratedTraffic
                ))
        {
            return;
        }
    } else if !integrated_windows(ui.ctx()) {
        return;
    }

    let (rect, _) = ui.allocate_exact_size(vec2(108.0, 36.0), Sense::hover());

    if !fullscreen {
        draw_header_controls(ui, rect, false);
        ui.add_space(8.0);
        return;
    }

    let controls = [
        (Kind::Minimize, "Exit fullscreen and minimize"),
        (Kind::Restore, "Exit fullscreen"),
        (Kind::Close, "Close CommandZtain"),
    ];

    let mut clicked = None;

    for (index, (kind, name)) in controls.into_iter().enumerate() {
        let hit = Rect::from_min_size(rect.min + vec2(index as f32 * 36.0, 0.0), vec2(36.0, 36.0));

        let response = super::widgets::named(
            ui.interact(
                hit,
                ui.scope_id().with(("fullscreen-integrated-windows", index)),
                Sense::click(),
            ),
            name,
        )
        .on_hover_text(name)
        .on_hover_cursor(CursorIcon::PointingHand);

        paint_button(ui, hit, kind, &response);

        if response.has_focus() {
            ui.painter().rect_stroke(
                hit.shrink(2.0),
                5.0,
                Stroke::new(1.0, theme::text()),
                egui::StrokeKind::Inside,
            );
        }

        if response.clicked() {
            clicked = Some(kind);
        }
    }

    ui.add_space(8.0);

    if let Some(kind) = clicked {
        let ctx = ui.ctx().clone();

        app.set_fullscreen(&ctx, false);

        match kind {
            Kind::Close => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }

            Kind::Minimize => {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
            }

            Kind::Restore | Kind::Maximize => {
                // Existing fullscreen restoration
                // already restored window placement.
            }
        }

        ctx.request_repaint();
    }
}
