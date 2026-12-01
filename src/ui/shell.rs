//! App chrome: background, sidebar, top bar, player bar, queue drawer, toasts.

use egui::{Align2, Color32, Pos2, Rect, Sense, Ui, Vec2, pos2, vec2};

use super::widgets::{self, icon_at, icon_button, named, paint_cover, text_at};
use super::{Action, App, LibTab, NpTab, Page, Repeat, fmt_time, glyphs};
use crate::model::Target;
use crate::shader::Params;
use crate::theme::{self, icon};

// ------------------------------------------------------------------ background

/// Vertical gradient (top colour → bottom colour) over `rect`.
pub fn vgradient(painter: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    gradient(painter, rect, [top, top, bottom, bottom]);
}

/// Horizontal gradient (left colour → right colour) over `rect`.
pub fn hgradient(painter: &egui::Painter, rect: Rect, left: Color32, right: Color32) {
    gradient(painter, rect, [left, right, left, right]);
}

/// Corner colours: left top, right top, left bottom, right bottom.
fn gradient(painter: &egui::Painter, rect: Rect, c: [Color32; 4]) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), c[0]);
    mesh.colored_vertex(rect.right_top(), c[1]);
    mesh.colored_vertex(rect.left_bottom(), c[2]);
    mesh.colored_vertex(rect.right_bottom(), c[3]);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    painter.add(egui::Shape::mesh(mesh));
}

/// The background mode browse pages use: the theme's own choice, else whatever now
/// playing uses.
fn page_mode(look: &crate::preset::Preset) -> crate::preset::BgMode {
    use crate::preset::{BgMode, PageBg};
    match look.app.page_bg {
        PageBg::Same => look.background.mode,
        PageBg::Static => BgMode::CoverStatic,
        PageBg::Accent => BgMode::AccentGradient,
        PageBg::Solid => BgMode::Solid,
    }
}

/// Whether the pages' background moves while music plays (static themes need no frames).
pub fn pages_bg_moves(look: &crate::preset::Preset) -> bool {
    use crate::preset::BgMode;
    let b = &look.background;
    matches!(page_mode(look), BgMode::Kawarp | BgMode::CoverFullbleed)
        && b.speed > 0.0
        && b.intensity > 0.0
}

/// `only`: paint just this part (the rest is covered by now playing).
/// The background's flat colour, under its art and gradients.
pub fn base_color(app: &App) -> Color32 {
    app.look().solid()
}

pub fn background(app: &mut App, ui: &mut Ui, screen: Rect, now: f64, only: Option<Rect>) {
    use crate::preset::BgMode;
    let dt = (now - app.last_frame).clamp(0.0, 0.1);
    app.last_frame = now;
    let look = app.look();
    let b = &look.background;
    let mode = if app.live_blur {
        BgMode::Kawarp
    } else {
        page_mode(look)
    };
    // Light pages are the art at full strength under a white wash, a pale tint of the cover.
    let light = theme::light();
    let dim = if light {
        1.0
    } else {
        look.app.page_dim.unwrap_or(b.page_dim).clamp(0.02, 1.0)
    };
    // Now playing animates the shader itself, so keep the clock running for it too.
    let animated = matches!(b.mode, BgMode::Kawarp | BgMode::CoverFullbleed) && b.speed > 0.0;
    let moving = app.anim_bg && (animated || app.live_blur) && app.playing();

    if moving {
        let speed = if app.live_blur { 0.35 } else { b.speed as f64 };

        app.bg_time += dt * speed;

        if app.live_blur {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(
                    if app.efficiency_visuals { 66 } else { 33 },
                ));
        }
    }
    let painter = match only {
        Some(r) => ui.painter().with_clip_rect(r),
        None => ui.painter().clone(),
    };
    painter.rect_filled(screen, 0.0, base_color(app));
    let art = matches!(
        mode,
        BgMode::Kawarp | BgMode::CoverStatic | BgMode::CoverFullbleed
    );
    if let Some(bg) = app.bg.as_ref().filter(|_| art) {
        let blend = theme::ease_in_out(((now - app.art_changed) / 1.4) as f32);
        if blend < 1.0 {
            // The crossfade to new art finishes even while paused.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(33));
        }
        let level = if app.reactive_bg && app.playing() {
            app.audio.status.level() * b.reactive
        } else {
            0.0
        };
        let still = mode == BgMode::CoverStatic;
        bg.paint(
            &painter,
            screen,
            if app.live_blur {
                live_blur_params(app, blend, dim, level)
            } else {
                Params {
                    time: app.bg_time as f32,
                    blend,
                    intensity: if still { 0.0 } else { b.intensity * 0.9 },
                    saturation: b.saturation * 0.9,
                    dim,
                    scale: (b.scale - 0.08).max(1.0)
                        + if still { 0.0 } else { level.min(0.5) * 0.08 },
                }
            },
        );
    } else if mode == BgMode::Solid {
        // Plain colour: nothing over it.
    } else {
        vgradient(
            &painter,
            screen,
            theme::with_alpha(app.accent_color(), 0.18 * dim / 0.5),
            look.solid(),
        );
    }
    if light {
        painter.rect_filled(screen, 0.0, Color32::from_white_alpha(212));
    } else if mode != BgMode::Solid {
        // Keep text readable: darken toward the bottom and under the sidebar.
        vgradient(&painter, screen, theme::shade(0.12), theme::shade(0.55));
    }
}

// ------------------------------------------------------------------ sidebar

/// How the theme draws nav items.
#[derive(Clone, Copy)]
struct NavLook {
    style: crate::preset::NavStyle,
    radius: f32,
    accent: Color32,
}

impl NavLook {
    fn of(app: &App) -> Self {
        Self {
            style: crate::preset::NavStyle::Accent,
            radius: 21.0,
            accent: app.accent_color(),
        }
    }
}

/// A nav item's background in the theme's nav style; returns its icon colour.
/// `h` and `s` are the hover and selected animations (0..1).
fn nav_bg(ui: &Ui, look: NavLook, rect: Rect, h: f32, s: f32) -> Color32 {
    use crate::preset::NavStyle;
    let (nav_r, accent) = (look.radius, look.accent);
    let icon_fg = theme::lerp_color(theme::text_dim(), theme::text(), (h + s).min(1.0));
    match look.style {
        NavStyle::Pill => {
            ui.painter()
                .rect_filled(rect, nav_r, theme::glass(0.05 * h + 0.10 * s));
            icon_fg
        }
        NavStyle::Accent => {
            ui.painter()
                .rect_filled(rect, nav_r, theme::glass(0.05 * h));
            ui.painter()
                .rect_filled(rect, nav_r, theme::with_alpha(accent, 0.22 * s));
            theme::lerp_color(icon_fg, accent, s)
        }
        NavStyle::Bar => {
            ui.painter()
                .rect_filled(rect, nav_r, theme::glass(0.05 * h));
            let bar = Rect::from_center_size(
                pos2(rect.left() + 2.0, rect.center().y),
                vec2(3.0, 20.0 * s),
            );
            ui.painter().rect_filled(bar, 2.0, accent);
            icon_fg
        }
    }
}

/// Sidebar width expanded and collapsed to an icon rail (points).
pub const SIDEBAR_W: f32 = 236.0;
pub const RAIL_W: f32 = 76.0;

/// How collapsed the sidebar is, 0 (full) to 1 (icon rail), eased over the toggle.
pub fn sidebar_collapse(app: &App, ctx: &egui::Context) -> f32 {
    let t = ctx.animate_bool_with_time(
        egui::Id::unique("sidebar-collapse"),
        app.sidebar_collapsed,
        0.28 * theme::SPEED,
    );
    // Ease in-out: starts and lands gently in both directions.
    t * t * (3.0 - 2.0 * t)
}

/// One layout for both states, so collapsing animates: the panel narrows while icons
/// and covers keep their column (24 pt from the left) and the labels fade and clip.
pub fn sidebar(app: &mut App, ui: &mut Ui) {
    const ICON_X: f32 = 24.0;
    let t = sidebar_collapse(app, ui.ctx());
    let collapsed = app.sidebar_collapsed;
    // Labels fade out over the first two thirds of collapsing (and back in late).
    let a = ((1.0 - t) * 1.5 - 0.5).clamp(0.0, 1.0);
    // Content width when expanded: text keeps its truncation while the panel narrows.
    let full_w = ui.available_width() + (SIDEBAR_W - RAIL_W) * t;

    // Sidebar logo toggles collapse; page history lives in the top bar.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(8.0);
        let (r, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
        mark(
            ui,
            Rect::from_center_size(r.center(), vec2(30.0, 20.0)),
            theme::text(),
        );
        // COMMANDZTAIN_M3_PHASE1A4
        // Sidebar logo toggles the Material You navigation rail.
        let resp = named(resp, "Toggle sidebar")
            .on_hover_text(if collapsed {
                "Expand sidebar"
            } else {
                "Collapse sidebar"
            })
            .on_hover_cursor(egui::CursorIcon::PointingHand);

        if resp.clicked() {
            app.sidebar_collapsed = !app.sidebar_collapsed;
        }
    });
    ui.add_space(14.0);

    if t < 0.4 {
        ui.label(
            egui::RichText::new("EXPLORE")
                .font(theme::semibold(10.0))
                .color(theme::text_dim()),
        );
        ui.add_space(6.0);
    }

    let mut go_to: Option<Page> = None;
    let look = NavLook::of(app);
    let nav = |ui: &mut Ui,
               glyph: &'static [u8],
               size: f32,
               label: &str,
               page: Page,
               selected: bool,
               go_to: &mut Option<Page>| {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
        let mut resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
        if collapsed {
            resp = resp.on_hover_text(label);
        }
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
        let s = theme::anim_bool(ui.ctx(), resp.id.with("s"), selected, 0.2);
        let icon_fg = nav_bg(ui, look, rect, h, s);
        glyphs::draw(
            ui,
            pos2(rect.left() + ICON_X, rect.center().y),
            size,
            glyph,
            icon_fg,
        );
        if a > 0.0 {
            let fg = theme::lerp_color(theme::text_dim(), theme::text(), (h + s).min(1.0));
            let font = if selected {
                theme::semibold(15.0)
            } else {
                theme::regular(15.0)
            };
            ui.painter().text(
                pos2(rect.left() + 48.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                font,
                theme::with_alpha(fg, a),
            );
        }
        if resp.clicked() {
            *go_to = Some(page);
        }
    };
    let p = app.page.clone();
    const APPLE: f32 = glyphs::APPLE_GLYPH;
    const LUCIDE: f32 = glyphs::LUCIDE_GLYPH;
    nav(
        ui,
        glyphs::SEARCH,
        APPLE,
        "Search",
        Page::Search(String::new()),
        matches!(p, Page::Search(_)),
        &mut go_to,
    );
    nav(
        ui,
        glyphs::EXPLORE,
        APPLE,
        "Videos",
        Page::Videos,
        p == Page::Videos,
        &mut go_to,
    );
    nav(
        ui,
        glyphs::HOME,
        APPLE,
        "Home",
        Page::Home,
        p == Page::Home,
        &mut go_to,
    );
    nav(
        ui,
        glyphs::EXPLORE,
        APPLE,
        "New",
        Page::New,
        p == Page::New,
        &mut go_to,
    );
    nav(
        ui,
        glyphs::EXPLORE,
        APPLE,
        "Radio",
        Page::Radio,
        p == Page::Radio,
        &mut go_to,
    );
    nav(
        ui,
        glyphs::LIBRARY,
        APPLE,
        "Library",
        Page::Library(LibTab::Playlists),
        matches!(p, Page::Library(_)),
        &mut go_to,
    );
    nav(
        ui,
        glyphs::DOWNLOAD,
        APPLE,
        "Downloads",
        Page::Downloads,
        p == Page::Downloads,
        &mut go_to,
    );

    ui.add_space(14.0);
    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0.0, theme::glass(0.08));
    ui.add_space(14.0 - 4.0 * t);

    // Playlists that appeared since the order was last changed join it at the end, so a
    // drag can place any of them.
    if let Some(l) = &app.library {
        for c in &l.playlists {
            if let Target::Playlist(id) = &c.target
                && !app.playlist_order.contains(id)
            {
                app.playlist_order.push(id.clone());
            }
        }
    }
    // Drag-to-reorder and right-click-to-hide results, applied once the rows are done.
    let mut reorder: Option<(String, String)> = None;
    let mut hide: Option<String> = None;

    let transferring = super::transfer::sidebar_visible(app, ui.input(|i| i.time));
    // Room under the list: Settings, the app's sign-off, and the transfer card.
    let bottom_h = if transferring { 112.0 } else { 48.0 };
    let list_h = (ui.available_height() - bottom_h).max(0.0);
    ui.allocate_ui(vec2(ui.available_width(), list_h), |ui| {
        if !app.logged_in {
            // Too wide to squeeze: cross-fade the message and the rail's icon.
            if t < 0.5 {
                ui.multiply_opacity(1.0 - 2.0 * t);
                ui.label(egui::RichText::new("Sign in to see your playlists").color(theme::text_dim()));
                ui.add_space(8.0);
                if widgets::pill(ui, "Sign in", None, false).clicked() {
                    app.start_sign_in(ui.ctx());
                }
            } else {
                ui.multiply_opacity(2.0 * t - 1.0);
                nav(ui, glyphs::PERSON_CIRCLE, LUCIDE, "Sign in", Page::Settings, false, &mut go_to);
            }
            return;
        }
        // The heading folds away with the labels.
        let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0 * (1.0 - t)), Sense::hover());
        if a > 0.0 {
            ui.painter().text(head.left_top() + vec2(8.0, 0.0), Align2::LEFT_TOP, "PLAYLISTS", theme::semibold(11.0), theme::with_alpha(theme::text_faint(), a));
        }
        let bars = if t > 0.0 { egui::scroll_area::ScrollBarVisibility::AlwaysHidden } else { egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded };
        egui::ScrollArea::vertical().id_salt("sidebar-pl").auto_shrink(false).scroll_bar_visibility(bars).show(ui, |ui| {
            // Last launch's list until the library arrives.
            let Some(playlists) = app.library.as_ref().map(|l| &l.playlists).or(app.sidebar_cache.as_ref()) else {
                // The spinner animates every frame: give up on a request that never answered.
                if app.library_requested.elapsed() < std::time::Duration::from_secs(20) {
                    ui.horizontal(|ui| {
                        ui.add_space(ICON_X - 8.0);
                        ui.spinner();
                    });
                } else if t < 0.5 {
                    ui.multiply_opacity(1.0 - 2.0 * t);
                    ui.label(egui::RichText::new("Couldn't load your playlists").color(theme::text_dim()));
                    ui.add_space(8.0);
                    if widgets::pill(ui, "Try again", None, false).clicked() {
                        app.request_library();
                    }
                }
                return;
            };
            let mut visible: Vec<&crate::model::Card> = playlists
                .iter()
                .filter(|c| !matches!(&c.target, Target::Playlist(id) if app.hidden_playlists.contains(id)))
                .collect();
            visible.sort_by_key(|c| match &c.target {
                Target::Playlist(id) => app.playlist_order.iter().position(|x| x == id).unwrap_or(usize::MAX),
                _ => usize::MAX,
            });
            let drag_key = egui::Id::new("sidebar-pl-drag");
            let dragging: Option<String> = ui.data(|d| d.get_temp(drag_key));
            let down = ui.input(|i| i.pointer.any_down());
            let pointer = ui.input(|i| i.pointer.interact_pos());
            for c in &visible {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click_and_drag());
                let id = match &c.target {
                    Target::Playlist(id) => id.clone(),
                    _ => continue,
                };
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let is_dragged = dragging.as_deref() == Some(id.as_str());
                let mut resp = named(resp, &c.title).on_hover_cursor(if is_dragged { egui::CursorIcon::Grabbing } else { egui::CursorIcon::PointingHand });
                if collapsed {
                    resp = resp.on_hover_text(&c.title);
                }
                if resp.drag_started() {
                    ui.data_mut(|d| d.insert_temp(drag_key, id.clone()));
                }
                if let Some(did) = &dragging
                    && did != &id
                    && down
                    && pointer.is_some_and(|p| rect.contains(p))
                {
                    reorder = Some((did.clone(), id.clone()));
                }
                let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
                let selected = matches!(&c.target, Target::Playlist(id) if app.page == Page::Playlist(id.clone()));
                let lift = if is_dragged { 0.10 } else { 0.0 };
                ui.painter().rect_filled(rect, 8.0, theme::glass(0.05 * h + if selected { 0.08 } else { 0.0 } + lift));
                let img = Rect::from_center_size(pos2(rect.left() + ICON_X, rect.center().y), Vec2::splat(36.0));
                paint_cover(ui, img, &c.thumbs, theme::thumb_radius(), 1.0);
                if a > 0.0 {
                    let w = full_w - 58.0;
                    text_at(ui, pos2(img.right() + 10.0, rect.top() + 7.0), &c.title, theme::semibold(13.5), theme::with_alpha(theme::text(), a), w);
                    text_at(ui, pos2(img.right() + 10.0, rect.top() + 26.0), &c.subtitle, theme::regular(12.0), theme::with_alpha(theme::text_dim(), a), w);
                }
                egui::Popup::context_menu(&resp).show(|ui| {
                    ui.set_min_width(190.0);
                    if ui.button("Hide from sidebar").clicked() {
                        hide = Some(id.clone());
                        ui.close();
                    }
                });
                if resp.clicked() && !is_dragged {
                    app.actions.push(Action::Open(c.target.clone()));
                }
            }
            if ui.input(|i| i.pointer.any_released()) {
                ui.data_mut(|d| d.remove_temp::<String>(drag_key));
            }
        });
    });
    if let Some(id) = hide {
        app.hidden_playlists.insert(id);
    }
    if let Some((dragged, target)) = reorder {
        if let (Some(from), Some(to)) = (
            app.playlist_order.iter().position(|x| x == &dragged),
            app.playlist_order.iter().position(|x| x == &target),
        ) {
            let id = app.playlist_order.remove(from);
            app.playlist_order
                .insert(to.min(app.playlist_order.len()), id);
        }
    }
    let ready = app.updater.as_ref().and_then(|u| match u.state() {
        crate::update::State::Ready { version, .. } => Some(version),
        _ => None,
    });
    let mut restart = false;
    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
        nav(
            ui,
            glyphs::SETTINGS,
            LUCIDE,
            "Settings",
            Page::Settings,
            p == Page::Settings,
            &mut go_to,
        );
        if transferring {
            super::transfer::sidebar_card(app, ui, collapsed, a, ICON_X);
        }
        if let Some(v) = &ready {
            ui.add_space(6.0);
            let (rect, resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
            let mut resp =
                named(resp, "Restart to update").on_hover_cursor(egui::CursorIcon::PointingHand);
            if collapsed {
                resp = resp.on_hover_text(format!("Restart to update to BitChord {v}"));
            }
            let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
            ui.painter()
                .rect_filled(rect, 12.0, theme::with_alpha(look.accent, 0.22 + 0.12 * h));
            glyphs::draw(
                ui,
                pos2(rect.left() + ICON_X, rect.center().y),
                LUCIDE,
                glyphs::SPARKLES,
                theme::text(),
            );
            if a > 0.0 {
                ui.painter().text(
                    pos2(rect.left() + 46.0, rect.top() + 17.0),
                    Align2::LEFT_CENTER,
                    "Restart to update",
                    theme::semibold(13.5),
                    theme::with_alpha(theme::text(), a),
                );
                ui.painter().text(
                    pos2(rect.left() + 46.0, rect.top() + 35.0),
                    Align2::LEFT_CENTER,
                    format!("BitChord {v}"),
                    theme::regular(12.0),
                    theme::with_alpha(theme::text(), 0.75 * a),
                );
            }
            restart = resp.clicked();
        }
    });
    if restart {
        app.restart_to_update(ui.ctx());
    }
    if let Some(page) = go_to {
        if matches!(page, Page::Search(_)) {
            // Search lands on the search page with the caret in the box; already there,
            // it just brings the box back.
            app.search_refocus = true;
            if !matches!(app.page, Page::Search(_)) {
                app.actions.push(Action::Go(Page::Search(String::new())));
            }
        } else {
            app.actions.push(Action::Go(page));
        }
    }
}

// ------------------------------------------------------------------ top bar

pub fn top_bar(app: &mut App, ui: &mut Ui, floating: bool) -> f32 {
    // The search field lives on the Search page: nothing here to anchor suggestions to.
    // Its focus flag is left alone here: the page still has to see it before the box
    // is drawn, or it would keep overwriting what's being typed with the page's query.
    app.search_rect = None;
    // Painted over the panel's top-right rather than laid out: the page's heading can
    // then start on the title bar's line instead of under a row kept for the avatar.
    let panel = ui.max_rect();
    let row = Rect::from_min_size(panel.min, vec2(panel.width(), 44.0));
    let integrated_traffic = super::titlebar::integrated_traffic(ui.ctx());

    let integrated_windows = super::titlebar::integrated_windows(ui.ctx());

    let header_left = panel.left() + if integrated_traffic { 84.0 } else { 0.0 };

    let right = panel.right()
        - super::titlebar::right_gap(ui.ctx(), row, 20.0)
        - if integrated_windows { 112.0 } else { 0.0 };

    if integrated_traffic {
        let controls = Rect::from_min_size(panel.min, vec2(76.0, 36.0));

        super::titlebar::draw_header_controls(ui, controls, true);
    }

    if integrated_windows {
        let controls =
            Rect::from_min_size(pos2(panel.right() - 108.0, panel.top()), vec2(108.0, 36.0));

        if floating {
            // Keep minimize/maximize/close legible when covers pass behind
            // the lower half of the integrated titlebar.
            paint_liquid_surface(ui, app, controls, 18.0, 0.70);
        }
        super::titlebar::draw_header_controls(ui, controls, false);
    }
    let r = Rect::from_min_max(
        pos2(right - 36.0, panel.top()),
        pos2(right, panel.top() + 36.0),
    );
    // COMMANDZTAIN_M3_PHASE1_TOPBAR
    if floating {
        // A small glass backing keeps the navigation arrows legible over artwork.
        let nav_rect = Rect::from_min_size(pos2(header_left, panel.top()), vec2(74.0, 36.0));
        paint_liquid_surface(ui, app, nav_rect, 18.0, 0.65);
    }
    let navigation = [
        (header_left + 18.0, "Back", icon::CHEVRON_LEFT),
        (header_left + 56.0, "Forward", icon::CHEVRON_RIGHT),
    ];

    for (index, (x, name, glyph)) in navigation.into_iter().enumerate() {
        let button = Rect::from_center_size(pos2(x, panel.top() + 18.0), Vec2::splat(32.0));

        let response = named(
            ui.interact(
                button,
                ui.scope_id().with(("m3-header-navigation", index)),
                Sense::click(),
            ),
            name,
        )
        .on_hover_text(name)
        .on_hover_cursor(egui::CursorIcon::PointingHand);

        if response.hovered() {
            ui.painter()
                .circle_filled(button.center(), 16.0, theme::glass(0.12));
        }

        icon_at(ui, button.center(), glyph, 17.0, theme::text());

        if response.clicked() {
            if index == 0 {
                app.nav_back();
            } else {
                app.nav_forward();
            }
        }
    }

    // COMMANDZTAIN_M3_SEARCH_UNIFIED_V1
    // One search experience: editable in Search, shortcut elsewhere.
    let inline_search_left = header_left + 85.0;
    let inline_search_right = (r.left() - 32.0).min(inline_search_left + 470.0);
    // On narrow integrated windows, keep the controls in their normal row
    // and give search its own row rather than resurrecting a separate caption.
    let compact = (integrated_traffic || integrated_windows)
        && !matches!(&app.page, Page::Settings)
        && inline_search_right - inline_search_left <= 190.0;
    let (search_left, search_right, search_top) = if compact {
        (
            panel.left(),
            panel.right().min(panel.left() + 470.0),
            panel.top() + 46.0,
        )
    } else {
        (inline_search_left, inline_search_right, panel.top() - 2.0)
    };

    // Only empty header space is draggable.
    // Never cover search, navigation or account controls.
    if integrated_traffic || integrated_windows {
        let search_visible =
            !compact && !matches!(&app.page, Page::Settings) && search_right - search_left > 160.0;

        let drag_left = if search_visible {
            search_right + 8.0
        } else {
            inline_search_left
        };

        let drag_right = r.left() - 8.0;

        if drag_right - drag_left >= 20.0 {
            super::titlebar::drag_area(
                ui,
                Rect::from_min_max(
                    pos2(drag_left, panel.top()),
                    pos2(drag_right, panel.top() + 36.0),
                ),
                "integrated-header",
            );
        }

        // An additional safe drag region above the header.
        let drag_top = ui.ctx().content_rect().top();

        if panel.top() - drag_top >= 8.0 {
            super::titlebar::drag_area(
                ui,
                Rect::from_min_max(
                    pos2(panel.left(), drag_top + 5.0),
                    pos2(panel.right(), panel.top() - 2.0),
                ),
                "integrated-top-edge",
            );
        }
    }

    if search_right - search_left > 160.0 {
        let search_rect = Rect::from_min_size(
            pos2(search_left, search_top),
            vec2(search_right - search_left, 42.0),
        );

        if matches!(app.page, Page::Search(_)) {
            // Use the existing functional search input.
            // Suggestions and keyboard events are preserved.
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(search_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );

            search_field(app, &mut child, search_rect.width());
        } else if matches!(app.page, Page::Videos) {
            // COMMANDZTAIN_M3_VIDEO_SEARCH_HEADER_V1
            // COMMANDZTAIN_BUILD22_VIDEO_ALIGNMENT
            // The header owns video searching on Videos pages.
            let fill = if theme::light() {
                Color32::from_rgb(244, 241, 248)
            } else {
                Color32::from_rgb(22, 21, 25)
            };

            if app.liquid_glass {
                paint_liquid_surface(ui, app, search_rect, 21.0, 0.65);
            } else {
                ui.painter().rect_filled(
                    search_rect,
                    21.0,
                    theme::lerp_color(fill, app.accent_color(), 0.04),
                );
            }

            ui.painter().rect_stroke(
                search_rect,
                21.0,
                egui::Stroke::new(1.0, theme::glass(0.14)),
                egui::StrokeKind::Inside,
            );

            let input_rect = Rect::from_min_max(
                pos2(search_rect.left() + 18.0, search_rect.top() + 4.0),
                pos2(search_rect.right() - 42.0, search_rect.bottom() - 4.0),
            );

            let edit = ui.put(
                input_rect,
                egui::TextEdit::singleline(&mut app.video_query)
                    .hint_text("Search YouTube music videos...")
                    .font(theme::regular(14.0))
                    .frame(egui::Frame::NONE)
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(input_rect.width()),
            );

            let submit_rect = Rect::from_center_size(
                pos2(search_rect.right() - 19.0, search_rect.center().y),
                Vec2::splat(32.0),
            );

            let submit = named(
                ui.interact(
                    submit_rect,
                    ui.scope_id().with("m3-video-search-submit"),
                    Sense::click(),
                ),
                "Search videos",
            )
            .on_hover_text("Search YouTube Music videos")
            .on_hover_cursor(egui::CursorIcon::PointingHand);

            if submit.hovered() {
                ui.painter()
                    .circle_filled(submit_rect.center(), 16.0, theme::glass(0.12));
            }

            icon_at(ui, submit_rect.center(), icon::SEARCH, 16.0, theme::text());

            let enter_pressed = edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

            if submit.clicked() || enter_pressed {
                let query = app.video_query.trim().to_owned();

                if !query.is_empty() {
                    app.video_browse_started = true;
                    app.video_browse_mode = false;
                    app.video_pending_query = Some(query.clone());
                    app.video_search_error = None;

                    app.backend.request(crate::backend::Req::VideoSearch(query));
                }
            }
        } else if matches!(&app.page, Page::Downloads | Page::Library(_)) {
            // COMMANDZTAIN_BUILD51_DOWNLOAD_SEARCH
            // COMMANDZTAIN_BUILD7_LIBRARY_SEARCH_HEADER
            let library_search = matches!(&app.page, Page::Library(_));

            let query_id = egui::Id::new(if library_search {
                "commandztain-library-search"
            } else {
                "commandztain-download-search"
            });

            let search_hint = if library_search {
                "Search library..."
            } else {
                "Search downloads..."
            };

            let mut query = ui
                .ctx()
                .data(|d| d.get_temp::<String>(query_id).unwrap_or_default());

            let before = query.clone();

            let fill = if theme::light() {
                Color32::from_rgb(244, 241, 248)
            } else {
                Color32::from_rgb(22, 21, 25)
            };

            if app.liquid_glass {
                paint_liquid_surface(ui, app, search_rect, 21.0, 0.65);
            } else {
                ui.painter().rect_filled(search_rect, 21.0, fill);
            }

            ui.painter().rect_stroke(
                search_rect,
                21.0,
                egui::Stroke::new(1.0, theme::glass(0.14)),
                egui::StrokeKind::Inside,
            );

            icon_at(
                ui,
                pos2(search_rect.left() + 20.0, search_rect.center().y),
                icon::SEARCH,
                17.0,
                theme::text_dim(),
            );

            let input_rect = Rect::from_min_max(
                pos2(search_rect.left() + 40.0, search_rect.top() + 4.0),
                pos2(search_rect.right() - 40.0, search_rect.bottom() - 4.0),
            );

            ui.put(
                input_rect,
                egui::TextEdit::singleline(&mut query)
                    .hint_text(search_hint)
                    .font(theme::regular(14.0))
                    .frame(egui::Frame::NONE)
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(input_rect.width()),
            );

            if !query.is_empty() {
                let clear_rect = Rect::from_center_size(
                    pos2(search_rect.right() - 20.0, search_rect.center().y),
                    Vec2::splat(28.0),
                );

                let clear = ui
                    .interact(clear_rect, query_id.with("clear"), Sense::click())
                    .on_hover_text("Clear search")
                    .on_hover_cursor(egui::CursorIcon::PointingHand);

                icon_at(ui, clear_rect.center(), icon::X, 14.0, theme::text_dim());

                if clear.clicked() {
                    query.clear();
                }
            }

            if before != query {
                // Selection indices belong to the old list.
                app.selection.clear();

                ui.ctx().data_mut(|d| {
                    d.insert_temp(query_id, query);
                });

                ui.ctx().request_repaint();
            }
        } else if !matches!(&app.page, Page::Settings) {
            // COMMANDZTAIN_BUILD41_SETTINGS_HEADER
            // Hide global music search on Settings.
            let fill = if theme::light() {
                Color32::from_rgb(244, 241, 248)
            } else {
                Color32::from_rgb(22, 21, 25)
            };

            if app.liquid_glass {
                paint_liquid_surface(ui, app, search_rect, 21.0, 0.65);
            } else {
                ui.painter().rect_filled(search_rect, 21.0, fill);
            }

            icon_at(
                ui,
                pos2(search_rect.left() + 21.0, search_rect.center().y),
                icon::SEARCH,
                17.0,
                theme::text_dim(),
            );

            text_at(
                ui,
                pos2(search_rect.left() + 42.0, search_rect.top() + 13.0),
                "Search music, videos, playlists...",
                theme::regular(13.0),
                theme::text_dim(),
                (search_rect.width() - 55.0).max(10.0),
            );

            let response = named(
                ui.interact(
                    search_rect,
                    ui.scope_id().with("m3-top-search"),
                    Sense::click(),
                ),
                "Search",
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);

            if response.clicked() {
                app.search_refocus = true;
                app.actions.push(Action::Go(Page::Search(String::new())));
            }
        }
    }
    if floating {
        // Keep the account control above scrolling album/playlist hit targets.
        // Only this small area is raised, not the rest of the header or page.
        let hit = r.expand(4.0);
        let ctx = ui.ctx().clone();
        egui::Area::new(egui::Id::new("commandztain-sticky-account"))
            .order(egui::Order::Foreground)
            .fixed_pos(hit.min)
            .movable(false)
            .constrain(false)
            .show(&ctx, |ui| {
                ui.set_clip_rect(hit);
                ui.allocate_rect(hit, Sense::hover());
                account_button(app, ui, r, hit, true);
            });
    } else {
        account_button(app, ui, r, r, false);
    }
    if app.loading
        && (!(integrated_traffic || integrated_windows) || r.left() - 34.0 >= header_left + 76.0)
    {
        let spin = Rect::from_min_size(pos2(r.left() - 34.0, r.top() + 8.0), Vec2::splat(20.0));
        let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(spin));
        cui.spinner();
    }
    super::titlebar::HEIGHT + if compact { 48.0 } else { 0.0 }
}

// Draw the avatar exactly once. Its foreground hit target captures drag gestures
// so a press that turns into a drag does not activate Account or a cover below.
fn account_button(app: &mut App, ui: &mut Ui, r: Rect, hit: Rect, floating: bool) {
    let sense = if floating {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let resp = ui.interact(hit, ui.scope_id().with("account"), sense);
    let resp = named(resp, "Account").on_hover_cursor(egui::CursorIcon::PointingHand);
    if floating {
        // A stable, high-contrast backing separates the avatar from album art.
        // No extra framebuffer copy or shader pass is needed.
        let base = if theme::light() {
            Color32::from_rgb(247, 247, 250)
        } else {
            Color32::from_rgb(25, 24, 32)
        };
        let fill = theme::lerp_color(base, app.accent_color(), 0.14);
        ui.painter().circle_filled(r.center(), 21.5, fill);
        ui.painter().circle_stroke(
            r.center(),
            21.0,
            egui::Stroke::new(1.0, theme::glass(if resp.hovered() { 0.55 } else { 0.30 })),
        );
    }
    let initial = app
        .account_name
        .as_deref()
        .and_then(|n| n.chars().next())
        .unwrap_or('?');
    if app.logged_in {
        ui.painter().circle_filled(
            r.center(),
            18.0,
            theme::lerp_color(app.accent_color(), Color32::BLACK, 0.35),
        );
        if let Some(avatar) = &app.account_avatar {
            widgets::paint_remote(
                ui,
                avatar,
                r,
                18.0,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                initial,
                theme::bold(16.0),
                Color32::WHITE,
            );
        }
    } else {
        ui.painter()
            .circle_filled(r.center(), 18.0, theme::glass(0.12));
        icon_at(ui, r.center(), icon::USER, 18.0, theme::text_dim());
    }
    if resp.clicked() {
        app.actions.push(Action::Go(Page::Settings));
    }
}

/// The search pill: typeahead, suggestions and Enter to search. The Search page draws
/// it; `app.search_rect` anchors the suggestions under it.
pub fn search_field(app: &mut App, ui: &mut Ui, width: f32) {
    // The top navigation already owns this search field.
    // Keep the Search page's existing search results below.
    if matches!(app.page, Page::Search(_)) && app.search_rect.is_some() {
        return;
    }
    // Anywhere on the pill focuses the box, not just on the text area inside it.
    let (rect, field) = ui.allocate_exact_size(vec2(width, 42.0), Sense::click());
    let field = field.on_hover_cursor(egui::CursorIcon::Text);
    let focus = theme::anim_bool(ui.ctx(), "search-focus", app.search_focused, 0.2);
    let fill = if theme::light() {
        Color32::from_rgb(244, 241, 248)
    } else {
        Color32::from_rgb(22, 21, 25)
    };

    if app.liquid_glass {
        paint_liquid_surface(ui, app, rect, 21.0, 0.65);
    } else {
        ui.painter().rect_filled(
            rect,
            21.0,
            theme::lerp_color(fill, app.accent_color(), 0.04 + 0.04 * focus),
        );
    }

    if focus > 0.0 {
        ui.painter().rect_stroke(
            rect,
            21.0,
            egui::Stroke::new(1.0, theme::glass(0.25 * focus)),
            egui::StrokeKind::Inside,
        );
    }
    icon_at(
        ui,
        pos2(rect.left() + 22.0, rect.center().y),
        icon::SEARCH,
        17.0,
        theme::text_dim(),
    );
    let clearable = !app.search_text.is_empty();
    let inner = Rect::from_min_max(
        pos2(rect.left() + 42.0, rect.top() + 4.0),
        pos2(
            rect.right() - if clearable { 46.0 } else { 16.0 },
            rect.bottom() - 4.0,
        ),
    );
    // Up and Down walk the suggestions (past either end back to what was typed). Taken
    // before the box sees them, where they'd move the caret. Only bare arrows (Shift
    // selects text), and only suggestions for what's typed now, not ones still being replaced.
    let fresh = app.suggestions.0 == app.search_text.trim();
    let n = if fresh { app.suggestions.1.len() } else { 0 };
    if app.search_focused && n > 0 && ui.input(|i| i.modifiers.is_none()) {
        ui.input_mut(|i| {
            if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                app.suggest_sel = match app.suggest_sel {
                    None => Some(0),
                    Some(s) if s + 1 < n => Some(s + 1),
                    Some(_) => None,
                };
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                app.suggest_sel = match app.suggest_sel {
                    None => Some(n - 1),
                    Some(0) => None,
                    Some(s) => Some(s - 1),
                };
            }
        });
    }
    let edit = ui.put(
        inner,
        egui::TextEdit::singleline(&mut app.search_text)
            .hint_text(
                egui::RichText::new("Search songs, albums, artists, podcasts")
                    .color(theme::text_faint()),
            )
            .font(theme::regular(15.0))
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER)
            .desired_width(inner.width()),
    );
    app.search_rect = Some(rect);
    if std::mem::take(&mut app.search_refocus) {
        edit.request_focus();
    }
    app.search_focused = edit.has_focus();
    let mut cleared = false;
    if clearable {
        let x = Rect::from_center_size(
            pos2(rect.right() - 25.0, rect.center().y),
            Vec2::splat(30.0),
        );
        let resp = named(
            ui.interact(x, ui.scope_id().with("search-clear"), Sense::click()),
            "Clear search",
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
        if h > 0.0 {
            ui.painter()
                .circle_filled(x.center(), 15.0, theme::glass(0.10 * h));
        }
        icon_at(
            ui,
            x.center(),
            icon::X,
            16.0,
            theme::lerp_color(theme::text_dim(), theme::text(), h),
        );
        if resp.clicked() {
            // Back to the empty search page: the old results go with the text.
            app.search_text.clear();
            app.search_synced = String::new();
            app.suggestions = Default::default();
            app.suggest_sel = None;
            cleared = true;
            app.actions.push(Action::Go(Page::Search(String::new())));
            edit.request_focus();
        }
    }
    if field.clicked() || ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F)) {
        edit.request_focus();
    }
    if edit.changed() || edit.gained_focus() || cleared {
        app.suggest_sel = None;
        let now = ui.input(|i| i.time);
        // Show cached results immediately, then refresh after a short typing pause.
        let first = app.suggestions.1.is_empty();
        let query = app.search_text.trim();
        app.suggestions = app
            .suggest_cache
            .iter()
            .find(|(q, _)| q == query)
            .cloned()
            .unwrap_or_default();
        let delay = if first || cleared || edit.gained_focus() {
            0.0
        } else {
            0.06
        };
        app.suggest_due = Some(now + delay);
    }
    // The event loop can otherwise sleep past the debounce deadline.
    if let Some(due) = app.suggest_due {
        let now = ui.input(|i| i.time);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64((due - now).max(0.0)));
    }
    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        let picked = app
            .suggest_sel
            .filter(|_| fresh)
            .and_then(|s| app.suggestions.1.get(s))
            .map(|s| s.text.clone());
        let q = picked.unwrap_or_else(|| app.search_text.trim().to_owned());
        if !q.is_empty() {
            app.suggestions = Default::default();
            app.actions.push(Action::Go(Page::Search(q)));
        }
    }
}

/// Search suggestions dropdown under the search box.
pub fn suggestions(app: &mut App, ctx: &egui::Context) {
    let Some(rect) = app.search_rect else { return };
    // Through a press on a remove button too: its release briefly takes the box's focus.
    let show =
        (app.search_focused || app.forget_held) && !app.suggestions.1.is_empty() && !app.np_open;
    let t = theme::anim_bool(ctx, "suggest-open", show, 0.15);
    if t <= 0.0 {
        return;
    }
    egui::Area::new(egui::Id::unique("suggestions"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.left_bottom() + vec2(0.0, 6.0 - 6.0 * (1.0 - t)))
        .show(ctx, |ui| {
            ui.set_opacity(t);
            egui::Frame::new()
                .fill(theme::menu_fill())
                .corner_radius(14)
                .inner_margin(6)
                .shadow(egui::epaint::Shadow {
                    offset: [0, 10],
                    blur: 30,
                    spread: 0,
                    color: theme::shade(0.5),
                })
                .show(ui, |ui| {
                    ui.set_width(rect.width() - 12.0);
                    if !ui.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
                        app.forget_held = false;
                    }
                    // Releasing that press is a click outside the box, which takes its focus
                    // (and this list) away: give it back until the press is over.
                    if app.forget_held {
                        app.search_refocus = true;
                    }
                    let now = ui.input(|i| i.time);
                    for (i, s) in app.suggestions.1.clone().into_iter().enumerate() {
                        let term = s.text;
                        // The removed one folds away, and the rows below slide up into its place.
                        if let Some((_, at)) = app
                            .forgetting
                            .as_ref()
                            .filter(|(t, _)| s.forget.as_deref() == Some(t.as_str()))
                        {
                            let p = ((now - at) / 0.18).clamp(0.0, 1.0) as f32;
                            let e = 1.0 - (1.0 - p).powi(3);
                            let gap = ui.spacing().item_spacing.y;
                            // Its spacing folds away with it, so nothing jumps at the end.
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let (r, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), (40.0 + gap) * (1.0 - e)),
                                Sense::hover(),
                            );
                            ui.spacing_mut().item_spacing.y = gap;
                            ui.scope(|ui| {
                                ui.set_clip_rect(r.intersect(ui.clip_rect()));
                                ui.set_opacity(1.0 - e);
                                let cy = r.top() + 20.0;
                                icon_at(
                                    ui,
                                    pos2(r.left() + 20.0, cy),
                                    icon::HISTORY,
                                    15.0,
                                    theme::text_dim(),
                                );
                                suggestion_text(
                                    ui,
                                    pos2(r.left() + 42.0, cy - 9.0),
                                    &term,
                                    &app.suggestions.0,
                                    r.width() - 88.0,
                                );
                            });
                            ui.ctx().request_repaint();
                            continue;
                        }
                        let (r, resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
                        let resp =
                            named(resp, &term).on_hover_cursor(egui::CursorIcon::PointingHand);
                        let h = theme::anim_bool(
                            ui.ctx(),
                            resp.id.with("h"),
                            resp.contains_pointer() || app.suggest_sel == Some(i),
                            0.1,
                        );
                        ui.painter().rect_filled(r, 8.0, theme::glass(0.08 * h));
                        let glyph = if s.forget.is_some() {
                            icon::HISTORY
                        } else {
                            icon::SEARCH
                        };
                        icon_at(
                            ui,
                            pos2(r.left() + 20.0, r.center().y),
                            glyph,
                            15.0,
                            theme::text_dim(),
                        );
                        let room = if s.forget.is_some() { 88.0 } else { 52.0 };
                        suggestion_text(
                            ui,
                            pos2(r.left() + 42.0, r.center().y - 9.0),
                            &term,
                            &app.suggestions.0,
                            r.width() - room,
                        );
                        // A past search can be removed from the account's history.
                        if let Some(token) = s.forget {
                            let x = Rect::from_center_size(
                                pos2(r.right() - 22.0, r.center().y),
                                Vec2::splat(30.0),
                            );
                            let xr = named(
                                ui.interact(x, resp.id.with("forget"), Sense::click()),
                                "Remove from recent searches",
                            )
                            .on_hover_text("Remove")
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                            let xh = theme::anim_bool(ui.ctx(), xr.id.with("h"), xr.hovered(), 0.1);
                            if xh > 0.0 {
                                ui.painter().circle_filled(
                                    x.center(),
                                    15.0,
                                    theme::glass(0.12 * xh),
                                );
                            }
                            icon_at(
                                ui,
                                x.center(),
                                icon::TRASH_2,
                                15.0,
                                theme::lerp_color(theme::text_dim(), theme::text(), xh),
                            );
                            // On the press, and one per press: the next row's button slides
                            // under the held pointer.
                            if (xr.is_pointer_button_down_on() || xr.clicked()) && !app.forget_held
                            {
                                app.forget_held = true;
                                // One still folding away is done.
                                if let Some((t, _)) = app.forgetting.take() {
                                    app.suggestions
                                        .1
                                        .retain(|s| s.forget.as_deref() != Some(t.as_str()));
                                }
                                app.forgetting = Some((token.clone(), now));
                                app.suggest_sel = None;
                                app.suggest_round += 1;
                                app.suggest_cache.clear();
                                app.forgets_pending += 1;
                                app.search_refocus = true;
                                app.backend
                                    .request(crate::backend::Req::ForgetSearch(token));
                            }
                        }
                        // Pointer-down, not click: the text box loses focus (hiding this) first.
                        if resp.is_pointer_button_down_on() || resp.clicked() {
                            app.suggestions = Default::default();
                            app.search_focused = false;
                            app.actions.push(Action::Go(Page::Search(term)));
                            break;
                        }
                    }
                    if let Some((t, _)) = app.forgetting.take_if(|(_, at)| now - *at >= 0.18) {
                        app.suggestions
                            .1
                            .retain(|s| s.forget.as_deref() != Some(t.as_str()));
                    }
                });
        });
}

/// A suggestion with what's typed in bold and the rest dimmed, as on music.youtube.com.
fn suggestion_text(ui: &Ui, pos: Pos2, text: &str, typed: &str, width: f32) {
    let n = text
        .chars()
        .zip(typed.chars())
        .take_while(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
        .count();
    let split = if n == typed.chars().count() {
        text.char_indices().nth(n).map_or(text.len(), |(i, _)| i)
    } else {
        0
    };
    let (bold, rest) = text.split_at(split);
    let mut job = egui::text::LayoutJob::default();
    job.append(
        bold,
        0.0,
        egui::TextFormat {
            font_id: theme::semibold(15.0),
            color: theme::text(),
            ..Default::default()
        },
    );
    job.append(
        rest,
        0.0,
        egui::TextFormat {
            font_id: theme::regular(15.0),
            color: theme::text_dim(),
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    let g = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(pos, g, theme::text());
}

// ------------------------------------------------------------------ player bar

/// The player: one frosted capsule floating over the bottom of the window, as in the
/// BitChord desktop app. Transport on the left, the sleeve with its titles and seek
/// line in the middle, favourites / lyrics / queue / volume on the right.
pub fn player_bar(app: &mut App, ui: &mut Ui, now: f64, frosted: bool) {
    // COMMANDZTAIN_VIDEO_BAR_PRIORITY_V2: the bottom capsule follows video mode.
    #[cfg(windows)]
    if app.video_active && !app.np_open {
        video_player_bar(app, ui, frosted);
        return;
    }

    let full = ui.max_rect();
    if frosted {
        // The page scrolls on under this strip: fade it out rather than end it at the
        // player's edge. Clicks in the fade stay with the player, not the rows beneath.
        vgradient(ui.painter(), full, theme::panel(0.0), theme::panel(0.66));
        ui.interact(full, ui.id().with("player-strip"), Sense::hover());
    }
    let height = app.player_pill_height();
    let scale = height / 56.0;

    let artwork_size = match app.player_pill_size {
        1 => 30.0,
        2 => 26.0,
        _ => 34.0,
    };

    let radius = 22.0 * scale;
    let w = (full.width() - 24.0).max(1.0);
    let cap = Rect::from_min_size(
        pos2(full.center().x - w / 2.0, full.bottom() - 16.0 - height),
        vec2(w, height),
    );
    let ctx = ui.ctx().clone();

    if !app.efficiency_visuals {
        widgets::soft_shadow(ui, cap, radius, 12.0, 0.22);
    }

    if app.liquid_glass {
        paint_liquid_surface(ui, app, cap, radius, 0.48);
    } else {
        let dock_fill = if app.frosted_glass {
            frosted_fill(app, 0.56)
        } else {
            theme::panel(0.92)
        };

        ui.painter().rect_filled(cap, radius, dock_fill);

        let border_alpha = if app.frosted_glass { 0.27 } else { 0.14 };

        ui.painter().rect_stroke(
            cap,
            radius,
            egui::Stroke::new(1.0, theme::glass(border_alpha)),
            egui::StrokeKind::Inside,
        );
    }
    let status = app.audio.status.clone();
    // An Automix handoff keeps the outgoing song on this strip until the next one is
    // the louder of the two.
    let hold = app
        .mix_hold()
        .map(|h| (h.total, h.mix, app.mix_hold_pos(h)));
    let track = match &hold {
        Some(_) => app.shown().cloned(),
        None => app.current().cloned(),
    };
    let enabled = track.is_some();
    let playing = app.playing();
    let accent = app.accent_color();
    let cy = cap.center().y;
    let narrow = cap.width() < 550.0;
    let pad = 16.0;
    let run_w = if narrow { 112.0 } else { 184.0 };
    let right_w = 132.0;
    let run_l = cap.left() + pad;
    let right_l = cap.right() - pad - right_w;
    let lcd_l = run_l + run_w + 8.0;
    let cover = Rect::from_center_size(
        pos2(lcd_l + artwork_size / 2.0, cy),
        Vec2::splat(artwork_size),
    );
    let text_l = cover.right() + 8.0;
    let text_r = right_l - 6.0;
    let text_w = (text_r - text_l).max(20.0);
    let ink = |h: f32| {
        let c = theme::lerp_color(theme::text_dim(), theme::text(), h);
        if enabled { c } else { c.gamma_multiply(0.45) }
    };

    // Transport: shuffle | previous · play · next | repeat. The glyphs alone carry the
    // state; no button fills.
    let tbtn = |ui: &mut Ui, x: f32, key: &str, name: &str| -> egui::Response {
        let r = Rect::from_center_size(pos2(x, cy), Vec2::splat(28.0));
        let resp = ui.interact(r, ui.scope_id().with(("bar-t", key)), Sense::click());
        named(resp, name)
            .on_hover_text(name)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
    };
    let mid = run_l + (run_w - 8.0) / 2.0;
    if !narrow {
        let r = tbtn(ui, run_l + 14.0, "shuffle", "Shuffle up next");
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
        glyphs::draw(ui, r.rect.center(), 28.0, glyphs::SHUFFLE, ink(h));
        if r.clicked() {
            app.shuffle_upcoming();
        }
    }
    let r = tbtn(ui, mid - 33.0, "prev", "Previous");
    let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
    glyphs::draw(ui, r.rect.center(), 26.0, glyphs::PREVIOUS, ink(h));
    if r.clicked() && enabled {
        app.prev();
    }
    let r = tbtn(ui, mid, "play", if playing { "Pause" } else { "Play" });
    let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
    let c = r.rect.center();

    ui.painter()
        .circle_filled(c, 17.5 * scale.max(0.85), accent);

    let morph = theme::anim_bool(&ctx, "bar-play-morph", playing || app.buffering, 0.18);
    if app.buffering {
        let a = now as f32 * 6.0;
        let pts: Vec<Pos2> = (0..16)
            .map(|i| c + vec2((a + i as f32 * 0.24).cos(), (a + i as f32 * 0.24).sin()) * 8.0)
            .collect();
        ui.painter()
            .add(egui::Shape::Path(egui::epaint::PathShape::line(
                pts,
                egui::epaint::PathStroke::new(2.2, ink(0.6)),
            )));
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    } else {
        // The glyphs cross-fade rather than swap: the site keeps its pause mark up
        // through a buffer, and a hard cut between the two weights flickers.
        let brightness =
            0.299 * accent.r() as f32 + 0.587 * accent.g() as f32 + 0.114 * accent.b() as f32;

        let fg = if brightness > 135.0 {
            Color32::from_rgb(25, 22, 30)
        } else {
            Color32::WHITE
        };
        if morph < 1.0 {
            glyphs::draw(
                ui,
                c,
                28.0,
                glyphs::PLAY,
                theme::with_alpha(fg, 1.0 - morph),
            );
        }
        if morph > 0.0 {
            glyphs::draw(ui, c, 28.0, glyphs::PAUSE, theme::with_alpha(fg, morph));
        }
    }
    if r.clicked() && enabled {
        app.toggle();
    }
    let r = tbtn(ui, mid + 33.0, "next", "Next");
    let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
    glyphs::draw(ui, r.rect.center(), 26.0, glyphs::NEXT, ink(h));
    if r.clicked() && enabled {
        app.next();
    }
    if !narrow {
        let (glyph, on) = match app.queue.repeat {
            Repeat::Off => (glyphs::REPEAT, false),
            Repeat::All => (glyphs::REPEAT, true),
            Repeat::One => (glyphs::REPEAT_ONE, true),
        };
        let r = tbtn(ui, run_l + run_w - 8.0 - 14.0, "repeat", "Repeat");
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
        glyphs::draw(
            ui,
            r.rect.center(),
            28.0,
            glyph,
            if on { accent } else { ink(h) },
        );
        if r.clicked() {
            app.queue.repeat = match app.queue.repeat {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            };
        }
    }

    // Seek: a thin line under the sleeve and titles, thicker while it has the pointer.
    let held = hold.is_some();
    let (total, mix) = match &hold {
        Some((total, mix, _)) => (*total, *mix),
        None => {
            let total = status
                .duration()
                .map(|d| d.as_secs_f32())
                .or(track.as_ref().and_then(|t| t.duration).map(|d| d as f32))
                .unwrap_or(0.0);
            let next = app.queue.upcoming().is_some() || app.autoplay;
            let mix = match (total > 0.0, next, app.queue.repeat) {
                (true, true, repeat) if repeat != Repeat::One => status
                    .mix_secs(status.duration().or_else(|| {
                        track
                            .as_ref()
                            .and_then(|t| t.duration)
                            .map(|s| std::time::Duration::from_secs(s as u64))
                    }))
                    .min(total * 0.5),
                _ => 0.0,
            };
            (total, mix)
        }
    };
    let smooth = match &hold {
        Some((_, _, pos)) => *pos,
        None => status.position_smooth().as_secs_f32(),
    };
    let pos = app.seek_drag.unwrap_or(smooth).min(total.max(0.0));
    let seek_hit = Rect::from_min_max(
        pos2(text_l, cap.bottom() - 13.0),
        pos2(text_r, cap.bottom() - 2.0),
    );
    let sresp = ui.interact(
        seek_hit,
        ui.scope_id().with("bar-seek"),
        if held {
            Sense::hover()
        } else {
            Sense::click_and_drag()
        },
    );
    let sresp = if total > 0.0 && !held {
        sresp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        sresp
    };
    sresp.widget_info(|| egui::WidgetInfo::slider(total > 0.0 && !held, pos as f64, "Seek"));
    let focus = theme::anim_bool(
        &ctx,
        "bar-seek-h",
        total > 0.0 && !held && (sresp.hovered() || sresp.dragged()),
        0.15,
    );
    let (sx0, sx1) = (text_l, text_r);
    let sy = cap.bottom() - 7.0 * scale;
    let thick = 2.0 + 2.0 * focus;
    let line_r = Rect::from_min_max(pos2(sx0, sy - thick / 2.0), pos2(sx1, sy + thick / 2.0));
    ui.painter()
        .rect_filled(line_r, thick / 2.0, theme::glass(0.18));
    // Automix's handoff window, tinted on the part still to play.
    if mix > 0.5 {
        let edge = sx0 + (sx1 - sx0) * ((total - mix) / total);
        let band = Rect::from_min_max(pos2(edge, line_r.top()), line_r.max);
        ui.painter()
            .rect_filled(band, thick / 2.0, theme::with_alpha(accent, 0.30));
        let tick = Rect::from_min_size(pos2(edge - 0.75, line_r.top()), vec2(1.5, thick));
        ui.painter()
            .rect_filled(tick, 0.75, theme::with_alpha(accent, 0.9));
    }
    let frac = if total > 0.0 {
        (pos / total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if frac > 0.0 {
        ui.painter().rect_filled(
            Rect::from_min_size(line_r.min, vec2(line_r.width() * frac, thick)),
            thick / 2.0,
            accent,
        );
    }
    let at = |p: Pos2| (((p.x - sx0) / (sx1 - sx0)).clamp(0.0, 1.0) * total).max(0.0);

    // Sleeve: the mark when nothing is playing; a click goes up into the player.
    match &track {
        Some(t) => {
            widgets::paint_cover_xfade(
                ui,
                egui::Id::unique("player-bar-art"),
                cover,
                &t.thumbs,
                6.0,
                1.0,
            );
            let ar = ui.interact(cover, ui.scope_id().with("bar-art"), Sense::click());
            let ar = named(ar, "Open now playing").on_hover_cursor(egui::CursorIcon::PointingHand);
            let ah = theme::anim_bool(&ctx, ar.id.with("h"), ar.hovered(), 0.15);
            if ah > 0.0 {
                // egui has no blur of what's already drawn: frost the sleeve with a milky
                // pane and a scrim, so the art reads soft under the expand mark.
                ui.painter()
                    .rect_filled(cover, 6.0, theme::glass(0.16 * ah));
                ui.painter().rect_filled(cover, 6.0, theme::shade(0.3 * ah));
                glyphs::draw(
                    ui,
                    cover.center(),
                    14.0,
                    glyphs::MAXIMIZE_2,
                    theme::with_alpha(Color32::WHITE, ah),
                );
            }
            if ar.clicked() {
                app.actions.push(Action::OpenNowPlaying(true));
            }
        }
        None => {
            ui.painter().rect_filled(cover, 6.0, theme::glass(0.08));
            paint_mark(ui, cover.shrink(8.0));
        }
    }

    // Titles, dimmed while the seek line has the pointer; the artist line gives way to
    // the times, which take the same row so nothing overlaps.
    let (title, _) = match &track {
        Some(t) => (t.title.clone(), ()),
        None => ("BitChord".to_owned(), ()),
    };
    let fade = 1.0 - 0.7 * focus;
    let afade = 1.0 - focus;
    let tr = text_at(
        ui,
        pos2(text_l, cy - 15.0 * scale),
        &title,
        theme::semibold(13.0 * scale.max(0.90)),
        theme::with_alpha(theme::text(), fade),
        text_w,
    );
    if let Some(t) = &track {
        let tre = ui.interact(tr, ui.scope_id().with("bar-title"), Sense::click());
        if named(tre, &t.title)
            .on_hover_text(&t.title)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            app.actions.push(Action::OpenNowPlaying(true));
        }
    }
    let mut ax = text_l;
    if afade > 0.01
        && let Some(t) = &track
    {
        for (i, a) in t.artists.iter().enumerate() {
            let s = if i + 1 < t.artists.len() {
                format!("{}, ", a.name)
            } else {
                a.name.clone()
            };
            let r = text_at(
                ui,
                pos2(ax, cy + 2.0 * scale),
                &s,
                theme::regular(11.5 * scale.max(0.88)),
                theme::with_alpha(theme::text_dim(), afade),
                (text_l + text_w - ax).max(10.0),
            );
            if let Some(id) = &a.id {
                let resp = ui.interact(r, ui.scope_id().with(("bar-artist", i)), Sense::click());
                let resp = named(resp, &a.name).on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.hovered() {
                    ui.painter().hline(
                        r.x_range(),
                        r.bottom(),
                        egui::Stroke::new(1.0, theme::text_dim()),
                    );
                }
                if resp.clicked() {
                    app.actions.push(Action::Open(Target::Artist(id.clone())));
                }
            }
            ax = r.right();
            if ax > text_l + text_w {
                break;
            }
        }
    }
    if focus > 0.0 && total > 0.0 {
        let col = theme::with_alpha(theme::text(), focus);
        let g = widgets::galley(
            ui,
            &fmt_time(pos as u32),
            theme::semibold(11.5 * scale.max(0.88)),
            theme::text(),
            80.0,
        );
        ui.painter().galley(pos2(text_l, cy + 2.0 * scale), g, col);
        let left = fmt_time((total - pos).max(0.0) as u32);
        let g = widgets::galley(
            ui,
            &format!("-{left}"),
            theme::semibold(11.5 * scale.max(0.88)),
            theme::text(),
            80.0,
        );
        ui.painter()
            .galley(pos2(text_r - g.size().x, cy + 2.0 * scale), g, col);
    }

    // Right: favourite, lyrics, up next, volume. Hovering the volume slides a slider
    // over the other three, as in the reference.
    let vol = app.audio.volume();
    let rslot = |i: usize| right_l + 21.0 + i as f32 * 33.0;
    let vol_r = Rect::from_center_size(pos2(rslot(3), cy), Vec2::splat(28.0));
    let slider = Rect::from_min_size(
        pos2(cap.right() - pad - 33.0 - 96.0, cy - 10.0),
        vec2(96.0, 20.0),
    );
    let open_id = ui.scope_id().with("bar-vol");
    let was = ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));
    // Pointer position, not `rect_contains_pointer`: the window's own title-bar layers
    // sit above this bar, so egui would report the pointer as being over them.
    let hover = |r: Rect| {
        ui.input(|i| i.pointer.hover_pos())
            .is_some_and(|p| r.contains(p))
    };
    let band = Rect::from_min_max(
        pos2(slider.left() - 3.0, cy - 14.0),
        pos2(vol_r.right(), cy + 14.0),
    );
    let open = hover(vol_r) || (was && (hover(band) || ui.input(|i| i.pointer.any_down())));
    ui.data_mut(|d| d.insert_temp(open_id, open));
    let reveal = theme::anim_bool(&ctx, "bar-vol-reveal", open, 0.15);
    let rbtn = |ui: &mut Ui, i: usize, key: &str, name: &str| -> egui::Response {
        let r = Rect::from_center_size(pos2(rslot(i), cy), Vec2::splat(28.0));
        let resp = ui.interact(r, ui.scope_id().with(("bar-r", key)), Sense::click());
        named(resp, name)
            .on_hover_text(name)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
    };
    if reveal < 0.5 {
        // What's heard, like Now playing's menu: a song version standing in for the video.
        let heard = if held {
            track.clone()
        } else {
            app.playing_track().cloned().or_else(|| track.clone())
        };
        let liked = heard.as_ref().is_some_and(|t| app.liked.contains(&t.id));
        let r = rbtn(
            ui,
            0,
            "like",
            if liked {
                "Remove from favourites"
            } else {
                "Add to favourites"
            },
        );
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
        let pop = heard.as_ref().map_or(0.0, |t| {
            theme::anim_bool(&ctx, ("liked", &t.id), liked, 0.3)
        });
        let dim = if heard.is_some() { 1.0 } else { 0.4 };
        // The filled star grows in under the ring rather than replacing it, as the
        // reference's own two-weight mark does.
        let tint = theme::lerp_color(ink(h), accent, pop).gamma_multiply(dim);
        glyphs::draw(ui, r.rect.center(), 18.0, glyphs::STAR, tint);
        if pop > 0.0 {
            glyphs::draw(
                ui,
                r.rect.center(),
                18.0,
                glyphs::STAR_FILLED,
                theme::with_alpha(tint, tint.a() as f32 / 255.0 * pop),
            );
        }
        if r.clicked()
            && let Some(t) = heard
        {
            app.actions.push(Action::Like(t, !liked));
        }
        let lyrics_on = app.np_open && app.np_tab == NpTab::Lyrics && !app.no_lyrics();
        let r = rbtn(ui, 1, "lyrics", "Lyrics");
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
        glyphs::draw(
            ui,
            r.rect.center(),
            18.0,
            if lyrics_on {
                glyphs::LYRICS
            } else {
                glyphs::LYRICS_OFF
            },
            if lyrics_on { accent } else { ink(h) },
        );
        if r.clicked() {
            if lyrics_on {
                app.np_open = false;
            } else {
                app.np_tab = NpTab::Lyrics;
                app.actions.push(Action::OpenNowPlaying(true));
            }
        }
        let queue_open = if app.np_open {
            app.np_tab == NpTab::UpNext
        } else {
            app.queue_open
        };
        let r = rbtn(ui, 2, "queue", "Up next");
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
        glyphs::draw(
            ui,
            r.rect.center(),
            18.0,
            glyphs::QUEUE,
            if queue_open { accent } else { ink(h) },
        );
        if r.clicked() {
            if app.np_open {
                app.np_tab = if queue_open {
                    NpTab::Art
                } else {
                    NpTab::UpNext
                };
            } else {
                app.queue_open = !app.queue_open;
            }
        }
    } else {
        volume_slider(app, ui, slider, "bar");
    }
    let r = rbtn(ui, 3, "vol", "Mute");
    let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
    // Three arcs, not two: the desktop app lights them a third at a time.
    let step = glyphs::volume_step(vol);
    glyphs::draw(
        ui,
        r.rect.center(),
        18.0,
        glyphs::VOLUME[step],
        theme::lerp_color(theme::text_dim(), theme::text(), h),
    );
    if r.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            app.audio.set_volume((vol + scroll / 600.0).clamp(0.0, 1.0));
        }
    }
    if r.clicked() {
        let stash = unmute_id();
        if vol > 0.0 {
            ui.data_mut(|d| d.insert_temp(stash, vol));
            app.audio.set_volume(0.0);
        } else {
            app.audio
                .set_volume(ui.data(|d| d.get_temp::<f32>(stash)).unwrap_or(0.6));
        }
    }

    if total > 0.0
        && let Some(p) = sresp.interact_pointer_pos()
    {
        if sresp.dragged() {
            app.seek_drag = Some(at(p));
        }
        if sresp.drag_stopped() || sresp.clicked() {
            app.seek_drag = None;
            app.actions.push(Action::Seek(at(p)));
        }
    }
}

/// The BitChord mark, white, fitted inside `r` (the sleeve slot when nothing plays).
fn paint_mark(ui: &Ui, r: Rect) {
    mark(ui, r, Color32::from_white_alpha(170));
}

/// The BitChord mark, fitted inside `r`, tinted `tint`.
fn mark(ui: &Ui, r: Rect, tint: Color32) {
    const MARK: &[u8] = include_bytes!("../../assets/icon/mark.png");
    const W: f32 = 256.0;
    const H: f32 = 171.0;
    let key = egui::Id::unique("bitchord-mark");
    let tex = match ui.ctx().data(|d| d.get_temp::<egui::TextureHandle>(key)) {
        Some(t) => t,
        None => {
            let Ok(img) = image::load_from_memory(MARK) else {
                return;
            };
            let img = img.into_rgba8();
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                img.as_raw(),
            );
            let t = ui
                .ctx()
                .load_texture("bitchord-mark", color, egui::TextureOptions::LINEAR);
            ui.ctx().data_mut(|d| d.insert_temp(key, t.clone()));
            t
        }
    };
    let k = (r.width() / W).min(r.height() / H);
    let dst = Rect::from_center_size(r.center(), vec2(W * k, H * k));
    ui.painter().image(
        tex.id(),
        dst,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        tint,
    );
}

/// Where Mute keeps the volume to go back to (the player bar's and the mini player's).
pub fn unmute_id() -> egui::Id {
    egui::Id::unique("unmute")
}

/// The volume track: click or drag to set, scroll over it to nudge.
fn volume_slider(app: &mut App, ui: &mut Ui, slider: Rect, salt: &str) {
    let vol = app.audio.volume();
    let vresp = ui
        .interact(slider, ui.scope_id().with(salt), Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    vresp.widget_info(|| egui::WidgetInfo::slider(true, vol as f64, "Volume"));
    let vh = theme::anim_bool(
        ui.ctx(),
        ui.scope_id().with((salt, "h")),
        vresp.hovered() || vresp.dragged(),
        0.15,
    );
    let track_r = Rect::from_center_size(slider.center(), vec2(slider.width(), 4.0));
    ui.painter().rect_filled(track_r, 2.0, theme::glass(0.15));
    let fill = Rect::from_min_size(track_r.min, vec2(track_r.width() * vol, 4.0));
    ui.painter().rect_filled(
        fill,
        2.0,
        theme::lerp_color(theme::text_dim(), theme::text(), vh),
    );
    ui.painter().circle_filled(
        pos2(fill.right(), track_r.center().y),
        2.0 + 4.5 * vh,
        theme::text(),
    );
    if let Some(p) = vresp.interact_pointer_pos()
        && (vresp.dragged() || vresp.clicked())
    {
        app.audio
            .set_volume(((p.x - track_r.left()) / track_r.width()).clamp(0.0, 1.0));
    }
    if vresp.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            app.audio.set_volume((vol + scroll / 600.0).clamp(0.0, 1.0));
        }
    }
}

// ------------------------------------------------------------------ queue drawer

pub fn queue_drawer(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Up next").font(theme::bold(20.0)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Left of the window buttons, which sit over the drawer's top right.
            ui.add_space(super::titlebar::right_gap(ui.ctx(), ui.max_rect(), 0.0));
            if icon_button(ui, icon::X, 16.0, "Close queue", false).clicked() {
                app.queue_open = false;
            }
        });
    });
    ui.add_space(8.0);
    queue_list(app, ui, "drawer");
}

/// COMMANDZTAIN_PARITY_BUILD1_QUEUE_UI
#[derive(Default)]
pub(super) struct CmdQueueView {
    selecting: bool,
    selected: std::collections::BTreeMap<usize, String>,
    dragging: Option<CmdQueueDrag>,
    stamp: Option<(u64, Option<usize>)>,
}

struct CmdQueueDrag {
    panel: String,
    generation: u64,
    index: Option<usize>,
    from: usize,
    ids: Vec<String>,
}

/// Current track and upcoming songs.
pub fn queue_list(app: &mut App, ui: &mut Ui, salt: &str) {
    // Persistent App-owned state, not temporary egui storage.
    let mut state = std::mem::take(&mut app.queue_edit_view);

    let generation = app.generation;
    let queue_index = app.queue.index;
    let stamp = (generation, queue_index);

    if state.stamp != Some(stamp) {
        state.selected.clear();
        state.dragging = None;
        state.stamp = Some(stamp);
    }

    let editing = app.queue_edit_allowed();
    let first = app.queue.upcoming_start();

    if !editing {
        state.dragging = None;
        state.selected.clear();
        state.selecting = false;
    }

    state
        .selected
        .retain(|i, id| *i >= first && app.queue.tracks.get(*i).is_some_and(|t| t.id == *id));

    let radio_track = app.current().cloned();

    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                radio_track.is_some() && !app.jam.guest(),
                egui::Button::new("Radio"),
            )
            .clicked()
        {
            if let Some(track) = radio_track.as_ref() {
                app.actions.push(Action::Radio(track.clone()));
            }
        }

        if ui
            .add_enabled(
                editing && app.queue.tracks.len().saturating_sub(first) > 1,
                egui::Button::new("Shuffle"),
            )
            .clicked()
        {
            app.shuffle_upcoming();
            state.selected.clear();
            state.dragging = None;
        }

        if ui
            .add_enabled(
                editing && app.queue.can_undo_edit(),
                egui::Button::new("Undo"),
            )
            .on_hover_text("Restore the last queue edit")
            .clicked()
        {
            app.queue_undo_edit();
            state.selected.clear();
            state.dragging = None;
        }

        if ui
            .add_enabled(
                editing,
                egui::Button::new(if state.selecting { "Done" } else { "Select" }),
            )
            .clicked()
        {
            state.selecting = !state.selecting;
            state.selected.clear();
            state.dragging = None;
        }

        if state.selecting {
            if ui.button("All").clicked() {
                state.selected.clear();

                for i in app.queue.upcoming_start()..app.queue.tracks.len() {
                    state.selected.insert(i, app.queue.tracks[i].id.clone());
                }
            }

            let count = state.selected.len();

            if ui
                .add_enabled(
                    editing && count > 0,
                    egui::Button::new(format!("Remove ({count})")),
                )
                .clicked()
            {
                app.queue_remove_upcoming(state.selected.keys().copied().collect());
                state.selected.clear();
                state.selecting = false;
            }
        }
    });

    ui.add_space(6.0);

    let (pointer, pressed, released, down) = ui.input(|i| {
        (
            i.pointer.interact_pos(),
            i.pointer.primary_pressed(),
            i.pointer.button_released(egui::PointerButton::Primary),
            i.pointer.primary_down(),
        )
    });

    let rows = super::pages::Rows::new(app, ui.input(|i| i.time));

    let selecting = state.selecting;
    let accent = app.accent;
    let mut drop_target = None;

    egui::ScrollArea::vertical()
        .id_salt(("queue", salt))
        .auto_shrink(false)
        .show(ui, |ui| {
            if app.queue.tracks.is_empty() {
                ui.label(egui::RichText::new("Nothing queued yet").color(theme::text_dim()));
                return;
            }

            ui.checkbox(
                &mut app.autoplay,
                egui::RichText::new("Autoplay similar songs").color(theme::text_dim()),
            );

            ui.add_space(6.0);

            let start = app.queue.index.unwrap_or(0).min(app.queue.tracks.len());

            let (queue, liked, acts, has_current, by) = (
                &app.queue.tracks,
                &app.liked,
                &mut app.actions,
                app.queue.index.is_some(),
                &app.jam.by,
            );

            widgets::visible_rows(ui, queue.len() - start, |ui, k| {
                let i = start + k;
                let track = &queue[i];
                let current = k == 0 && has_current;

                let opts = widgets::RowOpts {
                    current,
                    added_by: by.get(&track.id).cloned(),
                    selected: if selecting && !current {
                        Some(state.selected.contains_key(&i))
                    } else {
                        None
                    },
                    ..rows.opts(liked, track, None, false)
                };

                // Dedicated handle occupies its own layout space.
                let row = ui.horizontal(|ui| {
                    if editing && !current && !selecting {
                        let (rect, handle) =
                            ui.allocate_exact_size(vec2(30.0, 48.0), Sense::drag());

                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            "::",
                            theme::regular(17.0),
                            theme::text_dim(),
                        );

                        let hit =
                            pointer.is_some_and(|p| rect.contains(p) && ui.clip_rect().contains(p));

                        let handle = handle
                            .on_hover_text("Drag to reorder")
                            .on_hover_cursor(egui::CursorIcon::Grab);

                        if (pressed && hit || handle.drag_started()) && state.dragging.is_none() {
                            state.dragging = Some(CmdQueueDrag {
                                panel: salt.to_owned(),
                                generation,
                                index: queue_index,
                                from: i,
                                ids: queue.iter().map(|t| t.id.clone()).collect(),
                            });
                        }
                    } else {
                        ui.add_space(30.0);
                    }

                    let remove_index =
                        (editing && !current && !selecting && state.dragging.is_none())
                            .then_some(i);

                    widgets::track_row_with_queue(ui, track, &opts, acts, remove_index)
                });

                let resp = row.inner;
                let row_rect = row.response.rect;

                let dragging_here = state.dragging.as_ref().is_some_and(|d| d.panel == salt);

                // Geometry-based drop detection works even if
                // egui does not report hover while dragging.
                let pointer_inside =
                    pointer.is_some_and(|p| row_rect.contains(p) && ui.clip_rect().contains(p));

                if dragging_here && !current && pointer_inside {
                    drop_target = Some(i);

                    ui.painter().rect_stroke(
                        row_rect.shrink(2.0),
                        8.0,
                        egui::Stroke::new(2.0, accent),
                        egui::StrokeKind::Inside,
                    );
                }

                if resp.clicked() && !dragging_here {
                    if selecting && !current {
                        if state.selected.remove(&i).is_none() {
                            state.selected.insert(i, track.id.clone());
                        }
                    } else if !selecting {
                        acts.push(if current {
                            Action::TogglePlay
                        } else {
                            Action::QueueJump(i)
                        });
                    }
                }
            });
        });

    let owns_drag = state.dragging.as_ref().is_some_and(|d| d.panel == salt);

    if owns_drag {
        if released {
            if let (Some(drag), Some(to)) = (state.dragging.take(), drop_target) {
                let unchanged = drag.ids.iter().map(String::as_str).eq(app
                    .queue
                    .tracks
                    .iter()
                    .map(|t| t.id.as_str()));

                if editing
                    && drag.generation == app.generation
                    && drag.index == app.queue.index
                    && unchanged
                {
                    app.queue_move_upcoming(drag.from, to);
                    state.selected.clear();
                }
            }
        } else if !down {
            state.dragging = None;
        } else {
            ui.ctx().request_repaint();
        }
    }

    app.queue_edit_view = state;
}

// ------------------------------------------------------------------ toast

pub fn toast(app: &mut App, ctx: &egui::Context, now: f64) {
    let Some((msg, shown)) = &app.toast else {
        return;
    };
    if *shown < 0.0 {
        return;
    }
    let age = (now - shown) as f32;
    let t = theme::ease_out(age / 0.25) * (1.0 - ((age - 4.1) / 0.4).clamp(0.0, 1.0));
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("toast"))
        .order(egui::Order::Tooltip)
        .pivot(Align2::CENTER_BOTTOM)
        // Above the player bar; in the mini player, over the strip's middle.
        .fixed_pos(Pos2::new(
            screen.center().x,
            if screen.height() < 200.0 {
                screen.center().y + 22.0
            } else {
                screen.bottom() - 104.0
            } + 14.0 * (1.0 - t),
        ))
        .show(ctx, |ui| {
            ui.set_opacity(t);
            egui::Frame::new()
                .fill(theme::menu_fill())
                .corner_radius(12)
                .inner_margin(egui::Margin::symmetric(18, 12))
                .shadow(egui::epaint::Shadow {
                    offset: [0, 8],
                    blur: 24,
                    spread: 0,
                    color: theme::shade(0.45),
                })
                .show(ui, |ui| {
                    ui.set_max_width(520.0);
                    ui.label(
                        egui::RichText::new(msg.as_str())
                            .font(theme::regular(14.0))
                            .color(theme::text()),
                    );
                });
        });
    // Frames only while it fades in or out; in between it just waits.
    if (0.25..4.1).contains(&age) {
        ctx.request_repaint_after(std::time::Duration::from_secs_f32(4.1 - age));
    } else {
        ctx.request_repaint();
    }
}

// COMMANDZTAIN_VIDEO_BAR_V1
// A dedicated video-aware bottom capsule. The embedded WebView2 remains on the
// Videos page. This bar controls that player, never the FLAC/audio engine.
#[cfg(windows)]
fn video_player_bar(app: &mut App, ui: &mut Ui, frosted: bool) {
    let full = ui.max_rect();
    if frosted {
        vgradient(ui.painter(), full, theme::panel(0.0), theme::panel(0.66));
        ui.interact(full, ui.id().with("video-player-strip"), Sense::hover());
    }
    const HEIGHT: f32 = 56.0;
    let width = (full.width() - 24.0).max(1.0);
    let cap = Rect::from_min_size(
        pos2(full.center().x - width / 2.0, full.bottom() - 16.0 - HEIGHT),
        vec2(width, HEIGHT),
    );
    if !app.efficiency_visuals {
        widgets::soft_shadow(ui, cap, HEIGHT / 2.0, 20.0, 0.45);
    }

    if app.liquid_glass {
        paint_liquid_surface(ui, app, cap, HEIGHT / 2.0, 0.48);
    } else {
        let dock_fill = if app.frosted_glass {
            frosted_fill(app, 0.56)
        } else {
            theme::panel(0.90)
        };

        ui.painter().rect_filled(cap, HEIGHT / 2.0, dock_fill);

        let border_alpha = if app.frosted_glass { 0.30 } else { 0.23 };

        ui.painter().rect_stroke(
            cap,
            HEIGHT / 2.0,
            egui::Stroke::new(1.0, theme::glass(border_alpha)),
            egui::StrokeKind::Inside,
        );
    }

    let video = app
        .video_queue_pos
        .and_then(|i| app.video_queue.get(i))
        .filter(|item| item.id == app.video_draft)
        .cloned();
    let state = app.video_panel.state();
    let playing = matches!(state, 1 | 3);
    let cy = cap.center().y;
    let muted = theme::text_dim();
    let ink = theme::text();

    // Transport: previous video, play/pause video, next video. Buttons are tied
    // to the actual WebView iframe, not to app.toggle()/app.next() for music.
    let controls = [
        (cap.left() + 36.0, "Previous video", glyphs::PREVIOUS),
        (
            cap.left() + 73.0,
            if playing { "Pause video" } else { "Play video" },
            if playing { glyphs::PAUSE } else { glyphs::PLAY },
        ),
        (cap.left() + 110.0, "Next video", glyphs::NEXT),
    ];
    let mut move_queue: Option<usize> = None;
    for (i, (x, name, glyph)) in controls.into_iter().enumerate() {
        let rect = Rect::from_center_size(pos2(x, cy), Vec2::splat(30.0));
        let response = ui.interact(
            rect,
            ui.scope_id().with(("video-bar-control", i)),
            Sense::click(),
        );
        let response = named(response, name).on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.hovered() {
            ui.painter()
                .circle_filled(rect.center(), 15.0, theme::glass(0.13));
        }
        let can_move = app.video_queue_pos.is_some_and(|idx| {
            if i == 0 {
                idx > 0
            } else if i == 2 {
                idx + 1 < app.video_queue.len()
            } else {
                true
            }
        });
        // COMMANDZTAIN_RESTRICTED_CAPSULE_V1
        // A failed embed is not playable; keep Next/Previous available.
        let enabled = if i == 1 { state != -2 } else { can_move };
        glyphs::draw(
            ui,
            rect.center(),
            24.0,
            glyph,
            if enabled { ink } else { muted },
        );
        if response.clicked() && enabled {
            match i {
                0 => move_queue = app.video_queue_pos.map(|idx| idx - 1),
                1 => app.video_panel.command(if playing {
                    "if (typeof player !== 'undefined' && player) player.pauseVideo();"
                } else {
                    "if (typeof player !== 'undefined' && player) player.playVideo();"
                }),
                2 => move_queue = app.video_queue_pos.map(|idx| idx + 1),
                _ => (),
            }
        }
    }
    if let Some(idx) = move_queue {
        if let Some(next) = app.video_queue.get(idx).cloned() {
            match app.video_panel.select(&next.id) {
                Ok(()) => {
                    app.video_queue_pos = Some(idx);
                    app.video_draft = next.id;
                    app.video_active = true;
                    app.video_search_error = None;
                }
                Err(e) => app.video_search_error = Some(e),
            }
        }
    }

    let cover = Rect::from_center_size(pos2(cap.left() + 160.0, cy), Vec2::splat(36.0));
    if let Some(v) = &video {
        widgets::paint_cover_xfade(
            ui,
            egui::Id::new("video-player-bar-cover"),
            cover,
            &v.thumbs,
            6.0,
            1.0,
        );
    } else {
        ui.painter().rect_filled(cover, 6.0, theme::glass(0.13));
        ui.painter().text(
            cover.center(),
            egui::Align2::CENTER_CENTER,
            "▶",
            theme::semibold(19.0),
            ink,
        );
    }

    let text_left = cover.right() + 9.0;
    let text_width = (cap.right() - 106.0 - text_left).max(70.0);
    let title = video.as_ref().map_or("YouTube video", |v| v.title.as_str());
    let subtitle = video
        .as_ref()
        .map(|v| v.artist_line())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Video ID: {}", app.video_draft));
    text_at(
        ui,
        pos2(text_left, cy - 15.0),
        title,
        theme::semibold(13.0),
        ink,
        text_width,
    );
    text_at(
        ui,
        pos2(text_left, cy + 3.0),
        &subtitle,
        theme::regular(11.5),
        muted,
        text_width,
    );

    let status = match state {
        -2 => "UNAVAILABLE",
        0 => "ENDED",
        1 => "PLAYING",
        2 => "PAUSED",
        3 => "BUFFERING",
        5 => "CUED",
        _ => "VIDEO",
    };
    ui.painter().text(
        pos2(cap.right() - 17.0, cy),
        egui::Align2::RIGHT_CENTER,
        status,
        theme::semibold(10.5),
        muted,
    );
}

/// COMMANDZTAIN_PARITY_BUILD2_RADIO
pub(super) fn radio_page(app: &mut App, ui: &mut Ui) {
    if app.liquid_glass {
        liquid_radio_page(app, ui);
        return;
    }

    ui.add_space(12.0);

    ui.label(egui::RichText::new("Radio").font(theme::bold(32.0)));

    ui.label(
        egui::RichText::new("Discover more music based on songs you enjoy.")
            .color(theme::text_dim()),
    );

    ui.add_space(20.0);

    let allowed = !app.jam.guest();

    if let Some(track) = app.current().cloned() {
        ui.label(egui::RichText::new("Based on your current song").font(theme::bold(19.0)));

        ui.add_space(8.0);

        ui.group(|ui| {
            ui.label(egui::RichText::new(&track.title).font(theme::bold(21.0)));

            ui.label(egui::RichText::new(track.artist_line()).color(theme::text_dim()));

            ui.add_space(8.0);

            if ui
                .add_enabled(allowed, egui::Button::new("Start Radio"))
                .clicked()
            {
                app.actions.push(Action::Radio(track.clone()));
            }
        });

        ui.add_space(20.0);
    }

    let mut seen = std::collections::HashSet::new();

    if let Some(track) = app.current() {
        seen.insert(track.id.clone());
    }

    let seeds: Vec<crate::model::Track> = app
        .history
        .iter()
        .flatten()
        .chain(app.queue.tracks.iter().skip(app.queue.upcoming_start()))
        .filter(|track| seen.insert(track.id.clone()))
        .take(30)
        .cloned()
        .collect();

    ui.label(egui::RichText::new("Suggested radio stations").font(theme::bold(19.0)));

    ui.add_space(8.0);

    if seeds.is_empty() {
        ui.label(
            egui::RichText::new("Play some music to discover radio stations.")
                .color(theme::text_dim()),
        );
    }

    for (index, track) in seeds.iter().enumerate() {
        ui.push_id(("radio-station", index), |ui| {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(allowed, egui::Button::new("Start Radio"))
                    .clicked()
                {
                    app.actions.push(Action::Radio(track.clone()));
                }

                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(&track.title).strong());

                    ui.label(egui::RichText::new(track.artist_line()).color(theme::text_dim()));
                });
            });
            ui.separator();
        });
    }

    ui.add_space(12.0);

    if ui.button("Find another song").clicked() {
        app.actions.push(Action::Go(Page::Search(String::new())));
    }
}

/// COMMANDZTAIN_PARITY_BUILD6_VISUALS

/// A gentler profile for the existing blurred-art shader.
/// Reuses the uploaded GPU texture; no per-frame image decoding.
pub(super) fn live_blur_params(app: &App, blend: f32, dim: f32, level: f32) -> Params {
    Params {
        time: app.bg_time as f32,
        blend,
        intensity: if app.anim_bg { 0.24 } else { 0.0 },
        saturation: 1.08,
        dim: dim.clamp(0.02, 1.0),
        scale: 1.10 + level.clamp(0.0, 0.5) * 0.05,
    }
}

/// Readable tinted glass over the existing artwork backdrop.
pub(super) fn frosted_fill(app: &App, opacity: f32) -> Color32 {
    let base = if theme::light() {
        Color32::from_rgb(246, 246, 249)
    } else {
        Color32::from_rgb(28, 26, 34)
    };

    let tint = theme::lerp_color(
        base,
        app.accent_color(),
        if app.liquid_glass { 0.18 } else { 0.12 },
    );

    let opacity = if app.liquid_glass {
        opacity * 0.72
    } else {
        opacity
    };

    theme::with_alpha(tint, opacity.clamp(0.0, 1.0))
}

/// COMMANDZTAIN_LG1_SURFACES
///
/// Standard tinted surface; optional Advanced uses a bounded GPU backdrop copy.
/// The existing fill and edges remain the safe fallback.
pub(super) fn paint_liquid_surface(ui: &Ui, app: &App, rect: Rect, radius: f32, opacity: f32) {
    if rect.width() <= 6.0 || rect.height() <= 6.0 || !ui.is_rect_visible(rect) {
        return;
    }

    let light = theme::light();

    let base = if light {
        Color32::from_rgb(247, 247, 250)
    } else {
        Color32::from_rgb(25, 24, 32)
    };

    let tint = theme::lerp_color(base, app.accent_color(), 0.14);

    let painter = ui.painter();
    let advanced =
        app.liquid_glass_advanced && !app.efficiency_visuals && app.advanced_glass.available();
    if advanced {
        app.advanced_glass.paint(painter, rect, radius);
    }
    // Slightly stronger tint in Advanced preserves control contrast over covers.
    let opacity = if advanced { opacity.max(0.59) } else { opacity };

    painter.rect_filled(
        rect,
        radius,
        theme::with_alpha(tint, opacity.clamp(0.0, 1.0)),
    );

    painter.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, theme::glass(0.30)),
        egui::StrokeKind::Inside,
    );

    // Efficiency profile uses just the fill
    // and primary edge.
    if !app.efficiency_visuals {
        painter.rect_stroke(
            rect.shrink(1.5),
            (radius - 1.5).max(0.0),
            egui::Stroke::new(1.0, theme::glass(0.08)),
            egui::StrokeKind::Inside,
        );

        // Static top-edge highlight.
        // No continuously animated reflection.
        let inset = radius.max(8.0);

        let x0 = rect.left() + inset;
        let x1 = rect.right() - inset;

        if x1 > x0 {
            painter.line_segment(
                [pos2(x0, rect.top() + 1.0), pos2(x1, rect.top() + 1.0)],
                egui::Stroke::new(1.0, Color32::from_white_alpha(if light { 160 } else { 65 })),
            );
        }
    }
}

/// COMMANDZTAIN_LG31_RADIO
///
/// Artwork-first radio presentation.
/// Existing radio actions and history are reused.
fn liquid_radio_page(app: &mut App, ui: &mut Ui) {
    ui.add_space(18.0);

    ui.label(egui::RichText::new("Radio").font(theme::bold(34.0)));

    ui.label(egui::RichText::new("Find your next favorite song.").color(theme::text_dim()));

    ui.add_space(24.0);

    let allowed = !app.jam.guest();

    let accent = app.accent_color();

    if let Some(track) = app.current().cloned() {
        ui.label(egui::RichText::new("Made for you").font(theme::bold(21.0)));

        ui.add_space(12.0);

        let width = ui.available_width().min(900.0);

        let (rect, response) = ui.allocate_exact_size(
            vec2(width, 164.0),
            if allowed {
                Sense::click()
            } else {
                Sense::hover()
            },
        );

        let response = response
            .on_hover_text("Start radio from this song")
            .on_hover_cursor(if allowed {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::Default
            });

        if ui.is_rect_visible(rect) {
            let painter = ui.painter();

            painter.rect_filled(rect, 20.0, theme::glass(0.07));

            painter.rect_filled(
                rect,
                20.0,
                theme::with_alpha(
                    accent,
                    if response.hovered() && allowed {
                        0.18
                    } else {
                        0.10
                    },
                ),
            );

            widgets::liquid_edge(ui, rect, 20.0, 0.28);

            let art_size = 124.0_f32.min(width * 0.32);

            let art = Rect::from_min_size(
                pos2(rect.left() + 20.0, rect.center().y - art_size / 2.0),
                vec2(art_size, art_size),
            );

            widgets::paint_cover(ui, art, &track.thumbs, 14.0, 1.0);

            let x = art.right() + 20.0;

            let text_width = (rect.right() - x - 18.0).max(1.0);

            widgets::text_at(
                ui,
                pos2(x, rect.top() + 18.0),
                "BASED ON YOUR CURRENT SONG",
                theme::semibold(11.0),
                theme::text_dim(),
                text_width,
            );

            widgets::text_at(
                ui,
                pos2(x, rect.top() + 40.0),
                &track.title,
                theme::bold(23.0),
                theme::text(),
                text_width,
            );

            widgets::text_at(
                ui,
                pos2(x, rect.top() + 76.0),
                &format!("{} Radio", track.artist_line()),
                theme::regular(14.0),
                theme::text_dim(),
                text_width,
            );

            let button = Rect::from_min_size(
                pos2(x, rect.bottom() - 46.0),
                vec2(126.0_f32.min(text_width), 32.0),
            );

            painter.rect_filled(button, 16.0, theme::text());

            painter.text(
                button.center(),
                egui::Align2::CENTER_CENTER,
                "Start Radio",
                theme::semibold(13.0),
                theme::on_text(),
            );
        }

        if response.clicked() && allowed {
            app.actions.push(Action::Radio(track));
        }

        ui.add_space(30.0);
    }

    // Retain the original history and queue-based
    // recommendations, including deduplication.

    let mut seen = std::collections::HashSet::new();

    if let Some(track) = app.current() {
        seen.insert(track.id.clone());
    }

    let seeds: Vec<crate::model::Track> = app
        .history
        .iter()
        .flatten()
        .chain(app.queue.tracks.iter().skip(app.queue.upcoming_start()))
        .filter(|track| seen.insert(track.id.clone()))
        .take(30)
        .cloned()
        .collect();

    ui.label(egui::RichText::new("Recommended stations").font(theme::bold(21.0)));

    ui.add_space(12.0);

    if seeds.is_empty() {
        ui.label(
            egui::RichText::new("Play some music to discover radio stations.")
                .color(theme::text_dim()),
        );
    }

    let gap = 12.0;
    let available = ui.available_width();

    let columns = ((available + gap) / 240.0).floor().clamp(1.0, 4.0) as usize;

    let width = (available - gap * (columns - 1) as f32) / columns as f32;

    for row in seeds.chunks(columns) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;

            for track in row {
                let (rect, response) = ui.allocate_exact_size(
                    vec2(width, 116.0),
                    if allowed {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                );

                let response = response.on_hover_text(format!("Start radio: {}", track.title));

                if ui.is_rect_visible(rect) {
                    ui.painter().rect_filled(
                        rect,
                        14.0,
                        theme::glass(if response.hovered() && allowed {
                            0.15
                        } else {
                            0.06
                        }),
                    );

                    widgets::liquid_edge(ui, rect, 14.0, 0.16);

                    let art_size = 72.0_f32.min(width * 0.32);

                    let art = Rect::from_min_size(
                        pos2(rect.left() + 12.0, rect.center().y - art_size / 2.0),
                        vec2(art_size, art_size),
                    );

                    widgets::paint_cover(ui, art, &track.thumbs, 10.0, 1.0);

                    let x = art.right() + 12.0;

                    let text_width = (rect.right() - x - 10.0).max(1.0);

                    widgets::text_at(
                        ui,
                        pos2(x, rect.top() + 24.0),
                        &track.title,
                        theme::semibold(14.0),
                        theme::text(),
                        text_width,
                    );

                    widgets::text_at(
                        ui,
                        pos2(x, rect.top() + 46.0),
                        &track.artist_line(),
                        theme::regular(12.0),
                        theme::text_dim(),
                        text_width,
                    );

                    widgets::text_at(
                        ui,
                        pos2(x, rect.top() + 71.0),
                        "Song Radio",
                        theme::semibold(11.0),
                        theme::text_dim(),
                        text_width,
                    );
                }

                if response.clicked() && allowed {
                    app.actions.push(Action::Radio(track.clone()));
                }
            }
        });

        ui.add_space(6.0);
    }

    ui.add_space(16.0);

    if widgets::pill(ui, "Find another song", Some(icon::SEARCH), false).clicked() {
        app.actions.push(Action::Go(Page::Search(String::new())));
    }
}
