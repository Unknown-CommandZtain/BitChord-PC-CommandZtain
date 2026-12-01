//! Page bodies. Every page fades and slides in when navigated to.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use egui::{Align2, Color32, Rect, RichText, Sense, Ui, Vec2, pos2, vec2};

use super::widgets::{
    self, RowOpts, card, chip, h_scroll, named, paint_cover, pill, shelf_header, track_row,
};
use super::{Action, App, LibTab, Page, Selection};
use crate::backend::compact;
use crate::model::{Card, ShelfKind, Target, Track};
use crate::theme::{self, icon};

const CARD: f32 = 180.0;

/// How many tiles Apple fits across a feed row at this content width. The site
/// measures from its own viewport, which includes the navigation column this page
/// already sits past.
fn feed_columns(width: f32, square: bool) -> usize {
    let viewport = width + 260.0;
    match square {
        true if viewport < 1260.0 => 4,
        true if viewport < 1580.0 => 5,
        true => 6,
        false if viewport < 1260.0 => 2,
        false if viewport < 1580.0 => 3,
        false => 4,
    }
}

/// One tile of an Apple feed row: a share of the content on wide windows, the site's
/// own narrow width below its breakpoint.
fn feed_tile(ui: &Ui, square: bool) -> f32 {
    let width = ui.available_width();
    let min = if square { 144.0 } else { 270.0 };
    if width < 1024.0 {
        return min;
    }
    let cols = feed_columns(width, square);
    ((width - 20.0 * (cols - 1) as f32) / cols as f32).max(min)
}

pub fn page(app: &mut App, ui: &mut Ui, now: f64, floating_header_space: f32) {
    widgets::liquid_native_controls(ui);

    let t = theme::ease_out(((now - app.page_changed) / 0.32) as f32);
    if t < 1.0 {
        // The fade-in finishes even when nothing else is drawing frames.
        ui.ctx().request_repaint();
    }
    ui.set_opacity(0.15 + 0.85 * t);
    let page = app.page.clone();
    if page == Page::Videos {
        video_page(app, ui);
        return;
    }
    if page == Page::Settings {
        settings_search(ui);
    }
    // Each page (each album, each search) keeps its own scroll position.
    let mut area = egui::ScrollArea::vertical()
        .id_salt(("page", &page))
        .auto_shrink(false);
    // At the window's right edge: clear of where it resizes the window.
    ui.spacing_mut().scroll.bar_outer_margin += super::titlebar::edge_inset();
    // Dev hook: YTM_SCROLL=<px> pins the page scroll, for screenshots of lower sections.
    if let Some(y) = super::dev_var("YTM_SCROLL").and_then(|v| v.parse::<f32>().ok()) {
        area = area.vertical_scroll_offset(y);
    }
    let out = area.show(ui, |ui| {
        ui.set_max_width((ui.available_width() - 20.0).max(0.0));
        // Start below the floating header at scroll offset zero, but allow
        // the content to pass behind it as the page scrolls.
        if floating_header_space > 0.0 {
            ui.add_space(floating_header_space);
        }
        ui.add_space(18.0 * (1.0 - t));
        match &page {
            Page::Home => home(app, ui, now),
            Page::New => new(app, ui, now),
            Page::Radio => super::shell::radio_page(app, ui),
            Page::Search(q) => search(app, ui, q, now),
            Page::Album(id) | Page::Playlist(id) => collection(app, ui, id, now),
            Page::Artist(id) => artist(app, ui, id, now),
            Page::Library(tab) => library(app, ui, *tab, now),
            Page::Downloads => downloads(app, ui, now),
            Page::Settings => settings(app, ui),
            Page::Transfer => super::transfer::page(app, ui, now),
            Page::Jam => super::jam::page(app, ui),
            Page::Replay => super::replay::page(app, ui),
            Page::Videos => unreachable!("Video page handled above"),
        }
        // Room to scroll the last rows clear of the player's frosted strip.
        ui.add_space(96.0);
    });
    selection_bar(app, ui.ctx(), &page, out.inner_rect);
    // Infinite scroll on home: fetch the next shelves when nearing the bottom.
    if page == Page::Home {
        let remaining =
            out.content_size.y - (out.state.clamped_offset().y + out.inner_rect.height());
        if let Some(h) = &mut app.home {
            // A failed fetch reports nothing (it's a quiet request): allow a retry later.
            if h.loading_more.is_some_and(|t| now - t > 20.0) {
                h.loading_more = None;
            }
            if remaining < 700.0
                && h.loading_more.is_none()
                && let Some(token) = h.continuation.clone()
            {
                h.loading_more = Some(now);
                app.backend.request(crate::backend::Req::HomeMore(token));
            }
        }
    }
}

/// What every song row needs from the app, gathered once per frame.
pub(super) struct Rows {
    current: Option<String>,
    playing: bool,
    accent: Color32,
    now: f64,
}

impl Rows {
    pub(super) fn new(app: &App, now: f64) -> Self {
        Self {
            current: app.current_id().map(str::to_owned),
            playing: app.audio.status.playing.load(Ordering::Relaxed),
            accent: app.accent_color(),
            now,
        }
    }

    pub(super) fn opts(
        &self,
        liked: &HashSet<String>,
        t: &Track,
        number: Option<usize>,
        show_album: bool,
    ) -> RowOpts {
        RowOpts {
            number,
            show_album,
            current: self.current.as_deref() == Some(t.id.as_str()),
            playing: self.playing,
            accent: self.accent,
            time: self.now,
            liked: liked.contains(&t.id),
            added_by: None,
            pick: false,
            selected: None,
            remove: None,
        }
    }
}

/// A page's data hasn't arrived: shimmering placeholders while it loads, a retry if the
/// request failed.
fn placeholder(app: &mut App, ui: &mut Ui, now: f64, rows: usize, card: f32) {
    if app.load_failed {
        ui.add_space(40.0);
        ui.label(RichText::new("Couldn't load this page").color(theme::text_dim()));
        ui.add_space(12.0);
        if pill(ui, "Try again", None, false).clicked() {
            app.refresh();
        }
    } else {
        widgets::skeleton(ui, now, rows, card);
    }
}

/// What a collection header's round buttons draw: a font glyph, or the three dots.
enum CircleGlyph {
    Char(char),
    More,
}

/// A round glass action on a collection header (shuffle, search, more).
fn circle_action(ui: &mut Ui, glyph: CircleGlyph, name: &str, active: bool) -> egui::Response {
    // Same 38 px height as the Play pill beside it, so the row shares one centre line.
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::click());
    let resp = named(resp, name)
        .on_hover_text(name)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.15);
    let press = if resp.is_pointer_button_down_on() {
        18.3
    } else {
        19.0
    };
    ui.painter()
        .circle_filled(rect.center(), press, theme::glass(0.10 + 0.09 * h));
    let color = theme::lerp_color(theme::text_dim(), theme::text(), h.max(active as u8 as f32));
    match glyph {
        CircleGlyph::Char(g) => widgets::icon_at(ui, rect.center(), g, 16.0, color),
        CircleGlyph::More => {
            for i in -1..=1 {
                ui.painter()
                    .circle_filled(rect.center() + vec2(i as f32 * 5.2, 0.0), 1.8, color);
            }
        }
    }
    resp
}

/// A page's main Play button. Shows Pause while this page's album / playlist / artist
/// is playing, and toggles instead of restarting when it's already loaded.
fn play_pill(ui: &mut Ui, acts: &mut Vec<Action>, target: &Target, tracks: &[Track]) {
    let active = widgets::active_state(ui, target);
    let (label, glyph) = if active == Some(true) {
        ("Pause", icon::PAUSE)
    } else {
        ("Play", icon::PLAY)
    };
    if pill(ui, label, Some(glyph), true).clicked() {
        if active.is_some() {
            acts.push(Action::TogglePlay);
        } else if !tracks.is_empty() {
            acts.push(Action::Play(tracks.to_vec(), 0));
        }
    }
}

fn card_row(ui: &mut Ui, id: &str, title: &str, cards: &[Card], acts: &mut Vec<Action>) {
    if cards.is_empty() {
        return;
    }
    let (l, r) = shelf_header(ui, title, None, None, true);
    let nudge = r as i32 - l as i32;
    let tile = feed_tile(ui, true);
    h_scroll(ui, id, nudge, cards.len(), tile, 20.0, |ui| {
        ui.spacing_mut().item_spacing.x = 20.0;
        for c in cards {
            card(ui, c, tile, false, acts);
        }
    });
}

/// Songs laid out in columns of `rows`, scrolling sideways (Quick picks). Clicking a
/// song starts its radio. Returns whether the arrows reached the end.
#[allow(clippy::too_many_arguments)]
fn song_grid(
    ui: &mut Ui,
    rows_ctx: &Rows,
    liked: &HashSet<String>,
    acts: &mut Vec<Action>,
    id: &str,
    title: &str,
    strap: Option<&str>,
    tracks: &[Track],
    rows: usize,
) -> bool {
    let (l, r) = shelf_header(ui, title, strap, None, true);
    let nudge = r as i32 - l as i32;
    let col_w = feed_tile(ui, false);
    let mut picked = None;
    let (_, reached_end) = h_scroll(
        ui,
        id,
        nudge,
        tracks.len().div_ceil(rows.max(1)),
        col_w,
        20.0,
        |ui| {
            ui.spacing_mut().item_spacing.x = 20.0;
            for (c, col) in tracks.chunks(rows.max(1)).enumerate() {
                ui.allocate_ui(vec2(col_w, rows as f32 * 60.0), |ui| {
                    ui.set_width(col_w);
                    ui.vertical(|ui| {
                        for (i, t) in col.iter().enumerate() {
                            let o = rows_ctx.opts(liked, t, None, false);
                            if track_row(ui, t, &o, acts).clicked() {
                                picked = Some(c * rows + i);
                            }
                        }
                    });
                });
            }
        },
    );
    if let Some(i) = picked {
        acts.push(Action::Radio(tracks[i].clone()));
    }
    reached_end
}

/// Where a song list lives: the page its selection belongs to, and whether it's your own
/// playlist (so songs can be taken out of it).
struct ListCtx<'a> {
    sel: &'a mut Selection,
    page: &'a Page,
    own: bool,
}

/// A long song list; only the rows on screen are built. Clicking one plays `tracks` from it,
/// or picks it while selecting: Ctrl-click picks one song, Shift-click a run of them.
#[allow(clippy::too_many_arguments)]
fn list(
    ui: &mut Ui,
    rows: &Rows,
    liked: &HashSet<String>,
    tracks: &[Track],
    show_album: bool,
    number: impl Fn(usize, &Track) -> Option<usize>,
    cx: ListCtx,
    acts: &mut Vec<Action>,
) {
    let ListCtx { sel, page, own } = cx;
    let selecting = sel.on(page);
    let mods = ui.input(|i| i.modifiers);
    widgets::visible_rows(ui, tracks.len(), |ui, i| {
        let t = &tracks[i];
        let o = RowOpts {
            selected: selecting.then(|| sel.rows.contains(&i)),
            remove: own.then_some(i),
            ..rows.opts(liked, t, number(i, t), show_album)
        };
        if track_row(ui, t, &o, acts).clicked() {
            if selecting || mods.command || mods.shift {
                sel.pick(page, i, mods.shift);
            } else {
                acts.push(Action::Play(tracks.to_vec(), i));
            }
        }
    });
}

/// A list page's "Select" button: turns select mode on and off.
fn select_pill(ui: &mut Ui, sel: &mut Selection, page: &Page) {
    let on = sel.on(page);
    if pill(
        ui,
        if on { "Done" } else { "Select" },
        Some(icon::LIST_CHECKS),
        false,
    )
    .clicked()
    {
        if on { sel.clear() } else { sel.start(page) }
    }
}

/// The songs a page lists, and whether they're your own playlist's.
fn selectable<'a>(app: &'a App, page: &Page) -> Option<(&'a [Track], bool)> {
    match page {
        Page::Album(id) | Page::Playlist(id) => app
            .opened(id)
            .map(|o| &o.c)
            .map(|c| (c.tracks.as_slice(), app.logged_in && c.owned && !c.is_album)),
        Page::Library(LibTab::Songs) => app
            .opened(super::LIKED_MUSIC)
            .map(|o| (o.c.tracks.as_slice(), false)),
        Page::Library(LibTab::History) => app.history.as_deref().map(|h| (h, false)),
        Page::Library(LibTab::Uploads) => app.uploads.as_deref().map(|u| (u, false)),
        _ => None,
    }
}

/// While selecting: a bar floating over the bottom of the page with what to do with the picks.
fn selection_bar(app: &mut App, ctx: &egui::Context, page: &Page, area: Rect) {
    if !app.selection.on(page) {
        return;
    }
    let Some((tracks, own)) = selectable(app, page) else {
        return;
    };
    let n = tracks.len();
    let picked: Vec<Track> = app
        .selection
        .rows
        .iter()
        .filter_map(|&i| tracks.get(i).cloned())
        .collect();
    let all = !picked.is_empty() && picked.len() == n;
    let all_liked = !picked.is_empty() && picked.iter().all(|t| app.liked.contains(&t.id));
    // Labelled buttons when there's room, icons with tooltips when the window is narrow.
    let wide = area.width() > 820.0;
    let button = |ui: &mut Ui, label: &str, glyph: char, primary: bool| {
        if wide {
            pill(ui, label, Some(glyph), primary)
        } else {
            widgets::icon_button(ui, glyph, 18.0, label, false)
        }
    };
    let mut acts = Vec::new();
    let mut toggle_all = false;
    let mut done = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    egui::Area::new(egui::Id::unique("selection-bar"))
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(pos2(area.center().x, area.bottom() - 18.0))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(theme::menu_fill())
                .corner_radius(14)
                .inner_margin(egui::Margin {
                    left: 20,
                    right: 10,
                    top: 8,
                    bottom: 8,
                })
                .shadow(egui::epaint::Shadow {
                    offset: [0, 8],
                    blur: 24,
                    spread: 0,
                    color: theme::shade(0.45),
                })
                .show(ui, |ui| {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let count = if picked.is_empty() {
                            "Select songs".to_owned()
                        } else {
                            format!("{} selected", picked.len())
                        };
                        ui.label(
                            RichText::new(count)
                                .font(theme::semibold(14.0))
                                .color(theme::text()),
                        );
                        ui.add_space(10.0);
                        if !picked.is_empty() {
                            if button(ui, "Add to playlist", icon::LIST_PLUS, true).clicked() {
                                acts.push(Action::AddToPlaylist(picked.clone()));
                            }
                            if own
                                && button(ui, "Remove from playlist", icon::LIST_MINUS, false)
                                    .clicked()
                            {
                                acts.push(Action::RemoveFromPlaylist(
                                    app.selection.rows.iter().copied().collect(),
                                ));
                            }
                            if button(
                                ui,
                                if all_liked { "Remove like" } else { "Like" },
                                icon::HEART,
                                false,
                            )
                            .clicked()
                            {
                                acts.push(Action::LikeMany(picked.clone(), !all_liked));
                            }
                            if button(ui, "Add to queue", icon::LIST_MUSIC, false).clicked() {
                                acts.extend(picked.iter().cloned().map(Action::Enqueue));
                            }
                        }
                        toggle_all = button(
                            ui,
                            if all { "Select none" } else { "Select all" },
                            icon::LIST_CHECKS,
                            false,
                        )
                        .clicked();
                        done |= widgets::icon_button(ui, icon::X, 18.0, "Done selecting", false)
                            .clicked();
                    });
                });
        });
    if toggle_all {
        let page = page.clone();
        app.selection.start(&page);
        if !all {
            app.selection.rows = (0..n).collect();
        }
    }
    if done || !acts.is_empty() {
        app.selection.clear();
    }
    app.actions.extend(acts);
}

// ------------------------------------------------------------------ home

fn home(app: &mut App, ui: &mut Ui, now: f64) {
    page_title(ui, "Home");
    // A refresh keeps showing the current feed; the skeleton is only for an empty one.
    if app
        .home
        .as_ref()
        .is_none_or(|h| app.home_loading && h.shelves.is_empty())
    {
        placeholder(app, ui, now, 3, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    let Some(h) = &app.home else { return };
    if h.shelves.is_empty() {
        ui.add_space(40.0);
        ui.label(RichText::new("Nothing here yet").color(theme::text_dim()));
    }
    let mut more_picks = None;
    for (i, s) in h.shelves.iter().enumerate() {
        let id = format!("home-{i}-{}", s.title);
        match &s.kind {
            ShelfKind::Cards(cards) => {
                let (strap, thumb) = if s.title == "Listen again" {
                    (None, None)
                } else {
                    (s.strapline.as_deref(), s.strap_thumb.as_deref())
                };
                let (l, r) = shelf_header(ui, &s.title, strap, thumb, true);
                let nudge = r as i32 - l as i32;
                let tile = feed_tile(ui, true);
                let acts = &mut app.actions;
                let liked = &app.liked;
                h_scroll(ui, &id, nudge, cards.len(), tile, 20.0, |ui| {
                    ui.spacing_mut().item_spacing.x = 20.0;
                    for c in cards {
                        let is_liked =
                            matches!(&c.target, Target::Song(t) if liked.contains(&t.id));
                        card(ui, c, tile, is_liked, acts);
                    }
                });
            }
            ShelfKind::Songs { tracks, rows: n } => {
                let reached_end = song_grid(
                    ui,
                    &rows,
                    &app.liked,
                    &mut app.actions,
                    &id,
                    &s.title,
                    s.strapline.as_deref(),
                    tracks,
                    *n,
                );
                if s.title == "Quick picks" && reached_end && !h.picks_loading && !h.picks_expanded
                {
                    more_picks = tracks.last().map(|t| t.id.clone());
                }
            }
        }
    }
    let loading_more = h.loading_more.is_some();
    if let Some(seed) = more_picks
        && let Some(h) = &mut app.home
    {
        h.picks_loading = true;
        app.backend
            .request(crate::backend::Req::MoreQuickPicks(seed));
    }
    if loading_more {
        widgets::skeleton(ui, now, 1, CARD);
    }
}

// ------------------------------------------------------------------ new

fn new(app: &mut App, ui: &mut Ui, now: f64) {
    page_title(ui, "New");
    if app.explore.is_none() {
        placeholder(app, ui, now, 2, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    let Some(e) = &app.explore else { return };
    card_row(
        ui,
        "ex-new",
        if app.logged_in {
            "New releases for you"
        } else {
            "Popular new releases"
        },
        &e.new_albums,
        &mut app.actions,
    );
    if !e.top.is_empty() {
        song_grid(
            ui,
            &rows,
            &app.liked,
            &mut app.actions,
            "ex-top",
            "Top songs",
            None,
            &e.top,
            4,
        );
    }
    card_row(ui, "ex-charts", "Charts", &e.charts, &mut app.actions);
}

pub(super) fn page_title(ui: &mut Ui, title: &str) {
    // Left-aligned with the page's content, a little below the top edge.
    let liquid = widgets::liquid_enabled(ui);

    ui.add_space(if liquid { 22.0 } else { 18.0 });

    let (rect, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), if liquid { 48.0 } else { 42.0 }),
        Sense::hover(),
    );
    ui.painter().text(
        pos2(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        title,
        theme::bold(34.0),
        theme::text(),
    );
}

// ------------------------------------------------------------------ search

fn video_page(app: &mut App, ui: &mut Ui) {
    #[cfg(windows)]
    {
        // Show video discovery immediately, without requiring a typed search.
        if !app.video_browse_started {
            app.video_browse_started = true;
            let query = "official music video".to_owned();
            app.video_pending_query = Some(query.clone());
            app.video_search_error = None;
            app.backend.request(crate::backend::Req::VideoSearch(query));
        }

        // These are broad YouTube Music searches, not personalized YouTube recommendations.
        const TOPICS: [(&str, &str); 6] = [
            ("Discover", "official music video"),
            ("Live", "live music performance"),
            ("Electronic", "electronic music video"),
            ("Rock", "rock music video"),
            ("Pop", "pop music video"),
            ("Hip-hop", "hip hop music video"),
        ];
        let show_player = app.video_active;
        ui.columns(if show_player { 2 } else { 1 }, |columns| {
            let (left_side, right_side) = columns.split_at_mut(1);
            let left = &mut left_side[0];

            // COMMANDZTAIN_BUILD22_VIDEO_COLUMNS
            // Both headings now begin at the same vertical position.

            left.heading("YouTube Videos");
            left.label("Search music videos, then select a result to play it here.");
            left.add_space(8.0);

            left.horizontal_wrapped(|ui| {
                for (index, (label, query)) in TOPICS.iter().enumerate() {
                    if ui
                        .selectable_label(
                            app.video_browse_mode && app.video_browse_topic == index,
                            *label,
                        )
                        .clicked()
                    {
                        app.video_browse_mode = true;
                        app.video_browse_topic = index;
                        app.video_query.clear();
                        app.video_pending_query = Some((*query).to_owned());
                        app.video_search_error = None;
                        app.backend
                            .request(crate::backend::Req::VideoSearch((*query).to_owned()));
                    }
                }
            });
            left.add_space(8.0);

            // COMMANDZTAIN_M3_VIDEO_SEARCH_PAGE_V1: Search moved to top bar.

            // COMMANDZTAIN_RESTRICTED_SEARCH_UX_V1
            // YouTube Music search does not certify that a result is embeddable.
            // Only hide IDs previously rejected by YouTube with error 101/150.
            let blocked: Vec<_> = app
                .video_results
                .iter()
                .filter(|video| app.video_panel.is_restricted(&video.id))
                .cloned()
                .collect();
            let results: Vec<_> = app
                .video_results
                .iter()
                .filter(|video| !app.video_panel.is_restricted(&video.id))
                .cloned()
                .collect();
            let loading = app.video_pending_query.is_some();
            let last_query = app.video_results_query.clone();
            let error = app.video_search_error.clone();
            // COMMANDZTAIN_BUILD31_VIDEO_LIST
            // The bottom dock already reserves its space.
            let content_height = (left.available_height() - 12.0).max(0.0);
            if !blocked.is_empty() {
                left.colored_label(
                    egui::Color32::from_rgb(255, 190, 110),
                    format!(
                        "{} video(s) hidden after YouTube rejected embedding. Try YouTube instead.",
                        blocked.len()
                    ),
                );
                egui::CollapsingHeader::new("View restricted videos on YouTube")
                    .id_salt("commandztain-restricted-links-v1")
                    .show(left, |ui| {
                        for video in &blocked {
                            ui.hyperlink_to(
                                format!("{} (open on YouTube)", video.title),
                                format!("https://www.youtube.com/watch?v={}", video.id),
                            );
                        }
                    });
            }
            if loading {
                left.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Searching videos...");
                });
            } else if let Some(error) = &error {
                left.colored_label(egui::Color32::LIGHT_RED, format!("Search failed: {error}"));
            } else if results.is_empty() {
                if last_query.is_some() {
                    left.label("No videos found for this search.");
                } else {
                    left.label("Enter a title, artist, or keyword to find music videos.");
                }
            } else {
                if app.video_browse_mode {
                    let title = [
                        "Discover music videos",
                        "Live performances",
                        "Electronic",
                        "Rock",
                        "Pop",
                        "Hip-hop",
                    ]
                    .get(app.video_browse_topic)
                    .copied()
                    .unwrap_or("Discover music videos");
                    left.heading(title);
                    left.small("Browse YouTube Music videos. Choose a thumbnail to play.");
                } else {
                    left.label(format!(
                        "Results for {}",
                        last_query.as_deref().unwrap_or_default()
                    ));
                }
            }

            let results_height = (left.available_height() - 8.0).max(0.0);

            let active_video_id = if app.video_active {
                app.video_queue_pos
                    .and_then(|i| app.video_queue.get(i))
                    .map(|track| track.id.clone())
            } else {
                None
            };

            egui::ScrollArea::vertical()
                .id_salt("commandztain-video-search-results")
                .auto_shrink(false)
                .max_height(results_height)
                .show(left, |ui| {
                    if app.video_browse_mode {
                        let grid_columns = if ui.available_width() > 1050.0 {
                            4usize
                        } else if ui.available_width() > 670.0 {
                            3
                        } else {
                            2
                        };
                        let tile_width = ((ui.available_width()
                            - 16.0 * (grid_columns - 1) as f32)
                            / grid_columns as f32)
                            .max(120.0);
                        egui::Grid::new("commandztain-video-discover-grid")
                            .num_columns(grid_columns)
                            .spacing(egui::vec2(16.0, 18.0))
                            .show(ui, |ui| {
                                for (index, video) in results.iter().enumerate() {
                                    // COMMANDZTAIN_VIDEO_LABELS_LEFT_V1
                                    // Left-align the video title and channel under the thumbnail.
                                    let selected = ui
                                        .with_layout(
                                            egui::Layout::top_down(egui::Align::Min),
                                            |ui| {
                                                ui.set_width(tile_width);
                                                let thumb_clicked = if let Some(url) =
                                                    crate::model::pick(&video.thumbs, 320)
                                                {
                                                    if app.liquid_glass {
                                                        let duration = video
                                                            .duration
                                                            .map(|d| {
                                                                format!("{}:{:02}", d / 60, d % 60)
                                                            })
                                                            .unwrap_or_default();

                                                        liquid_video_thumbnail(
                                                            ui,
                                                            url,
                                                            egui::vec2(
                                                                tile_width,
                                                                tile_width * 9.0 / 16.0,
                                                            ),
                                                            &duration,
                                                        )
                                                    } else {
                                                        ui.add(
                                                            egui::Image::new(url)
                                                                .fit_to_exact_size(egui::vec2(
                                                                    tile_width,
                                                                    tile_width * 9.0 / 16.0,
                                                                ))
                                                                .sense(egui::Sense::click()),
                                                        )
                                                        .on_hover_cursor(
                                                            egui::CursorIcon::PointingHand,
                                                        )
                                                        .clicked()
                                                    }
                                                } else {
                                                    ui.add_sized(
                                                        [tile_width, tile_width * 9.0 / 16.0],
                                                        egui::Button::new("Play video"),
                                                    )
                                                    .clicked()
                                                };
                                                ui.add_space(5.0);
                                                let title_clicked = if app.liquid_glass {
                                                    let (rect, response) = ui.allocate_exact_size(
                                                        egui::vec2(tile_width, 43.0),
                                                        egui::Sense::click(),
                                                    );

                                                    widgets::text_at(
                                                        ui,
                                                        rect.left_top() + egui::vec2(0.0, 5.0),
                                                        &video.title,
                                                        theme::semibold(14.0),
                                                        theme::text(),
                                                        tile_width,
                                                    );

                                                    response
                                                        .on_hover_text(video.title.clone())
                                                        .on_hover_cursor(
                                                            egui::CursorIcon::PointingHand,
                                                        )
                                                        .clicked()
                                                } else {
                                                    ui.add_sized(
                                                        [tile_width, 43.0],
                                                        egui::Label::new(
                                                            egui::RichText::new(
                                                                video.title.as_str(),
                                                            )
                                                            .strong(),
                                                        )
                                                        .wrap()
                                                        .sense(egui::Sense::click()),
                                                    )
                                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                    .clicked()
                                                };
                                                let duration = video
                                                    .duration
                                                    .map(|d| format!("{}:{:02}", d / 60, d % 60))
                                                    .unwrap_or_default();
                                                ui.add_sized(
                                                    [tile_width, 20.0],
                                                    egui::Label::new(
                                                        egui::RichText::new(format!(
                                                            "{}   {}",
                                                            video.artist_line(),
                                                            duration
                                                        ))
                                                        .small()
                                                        .weak(),
                                                    ),
                                                );
                                                thumb_clicked || title_clicked
                                            },
                                        )
                                        .inner;

                                    if selected {
                                        app.video_queue = results.clone();
                                        app.video_queue_pos = Some(index);
                                        if app.video_shuffle && index + 1 < app.video_queue.len() {
                                            super::shuffle(&mut app.video_queue[index + 1..]);
                                        }
                                        app.video_draft = video.id.clone();
                                        match app.video_panel.select(&video.id) {
                                            Ok(()) => {
                                                app.video_active = true;
                                                app.video_search_error = None;
                                                ui.ctx().request_repaint();
                                            }
                                            Err(e) => app.video_search_error = Some(e),
                                        }
                                    }
                                    if (index + 1) % grid_columns == 0 {
                                        ui.end_row();
                                    }
                                }
                            });
                    } else {
                        for (result_index, video) in results.iter().enumerate() {
                            let is_current = active_video_id.as_deref() == Some(video.id.as_str());

                            let clicked = ui
                                .horizontal(|ui| {
                                    let image_clicked =
                                        if let Some(url) = crate::model::pick(&video.thumbs, 180) {
                                            if app.liquid_glass {
                                                let duration = video
                                                    .duration
                                                    .map(|d| format!("{}:{:02}", d / 60, d % 60))
                                                    .unwrap_or_default();

                                                liquid_video_thumbnail(
                                                    ui,
                                                    url,
                                                    egui::vec2(108.0, 61.0),
                                                    &duration,
                                                )
                                            } else {
                                                ui.add(
                                                    egui::Image::new(url)
                                                        .fit_to_exact_size(egui::vec2(108.0, 61.0))
                                                        .sense(egui::Sense::click()),
                                                )
                                                .clicked()
                                            }
                                        } else {
                                            false
                                        };
                                    let channel = video.artist_line();
                                    let duration = video
                                        .duration
                                        .map(|seconds| {
                                            format!("{}:{:02}", seconds / 60, seconds % 60)
                                        })
                                        .unwrap_or_default();
                                    let subtitle = match (channel.is_empty(), duration.is_empty()) {
                                        (true, true) => "Video".to_owned(),
                                        (true, false) => duration,
                                        (false, true) => channel,
                                        (false, false) => format!("{channel} · {duration}"),
                                    };
                                    let width = ui.available_width().max(100.0);
                                    let (label_rect, label_click) = ui.allocate_exact_size(
                                        egui::vec2(width, 64.0),
                                        egui::Sense::click(),
                                    );
                                    if is_current {
                                        ui.painter().rect_filled(
                                            label_rect,
                                            8.0,
                                            theme::with_alpha(app.accent_color(), 0.14),
                                        );
                                    }

                                    if app.liquid_glass && (is_current || label_click.hovered()) {
                                        if !is_current {
                                            ui.painter().rect_filled(
                                                label_rect,
                                                12.0,
                                                theme::glass(0.07),
                                            );
                                        }

                                        widgets::liquid_edge(
                                            ui,
                                            label_rect,
                                            if is_current { 8.0 } else { 12.0 },
                                            0.24,
                                        );
                                    }

                                    let text_width = (label_rect.width() - 12.0).max(20.0);

                                    let title = if is_current {
                                        format!("Now Playing: {}", video.title)
                                    } else {
                                        video.title.clone()
                                    };

                                    let title_color = if is_current && !app.liquid_glass {
                                        app.accent_color()
                                    } else {
                                        theme::text()
                                    };
                                    widgets::text_at(
                                        ui,
                                        egui::pos2(
                                            label_rect.left() + 6.0,
                                            label_rect.top() + 11.0,
                                        ),
                                        &title,
                                        theme::semibold(14.0),
                                        title_color,
                                        text_width,
                                    );
                                    widgets::text_at(
                                        ui,
                                        egui::pos2(
                                            label_rect.left() + 6.0,
                                            label_rect.top() + 37.0,
                                        ),
                                        &subtitle,
                                        theme::regular(12.0),
                                        theme::text_dim(),
                                        text_width,
                                    );
                                    image_clicked || label_click.clicked()
                                })
                                .inner;
                            if clicked {
                                app.video_queue = results.clone();
                                app.video_queue_pos = Some(result_index);

                                if app.video_shuffle && result_index + 1 < app.video_queue.len() {
                                    super::shuffle(&mut app.video_queue[result_index + 1..]);
                                }

                                app.video_draft = video.id.clone();
                                match app.video_panel.select(&video.id) {
                                    Ok(()) => {
                                        app.video_active = true;
                                        app.video_search_error = None;
                                        ui.ctx().request_repaint();
                                    }
                                    Err(e) => app.video_search_error = Some(e),
                                }
                            }
                            ui.separator();
                        }
                    }
                });

            if show_player {
                let right = &mut right_side[0];
                right.heading("Now Playing");

                right.horizontal(|ui| {
                    let state = match app.video_panel.state() {
                        0 => "Ended",
                        1 => "Playing",
                        2 => "Paused",
                        3 => "Buffering",
                        5 => "Cued",
                        _ => "Ready",
                    };
                    ui.label(state);
                    if ui.button("Play").clicked() {
                        app.video_panel.command(
                            "if (typeof player !== 'undefined' && player) player.playVideo();",
                        );
                    }
                    if ui.button("Pause").clicked() {
                        app.video_panel.command(
                            "if (typeof player !== 'undefined' && player) player.pauseVideo();",
                        );
                    }
                });

                right.horizontal(|ui| {
                    if ui.button("Previous").clicked() {
                        app.video_previous();
                    }

                    if ui.button("Next").clicked() {
                        app.video_next();
                    }

                    if ui.selectable_label(app.video_shuffle, "Shuffle").clicked() {
                        app.video_toggle_shuffle();
                    }

                    ui.checkbox(&mut app.video_autoplay, "Autoplay");
                });

                if let Some(index) = app.video_queue_pos {
                    let total = app.video_queue.len();

                    right.small(format!("Video {} of {} in queue", index + 1, total));

                    if let Some(next) = app.video_queue.get(index + 1) {
                        right.small(format!("Up next: {}", next.title));
                    }
                }

                // COMMANDZTAIN_VIDEO_PANEL_TIGHTEN_V2
                right.add_space(0.0);

                let width = right.available_width().max(120.0);
                let height = (width * 9.0 / 16.0).min((content_height - 85.0).max(110.0));
                let (rect, _) =
                    right.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
                if !app.window_hidden && !app.np_open && !app.mini.active() {
                    if let Err(error) = app.video_panel.show(rect) {
                        right.colored_label(egui::Color32::LIGHT_RED, error);
                    }
                }
                right.add_space(10.0);
                right.horizontal(|ui| {
                    ui.label("Video ID:");
                    ui.add(egui::TextEdit::singleline(&mut app.video_draft).desired_width(140.0));
                    if ui.button("Load ID").clicked() {
                        let id = app.video_draft.trim().to_owned();
                        if let Err(error) = app.video_panel.select(&id) {
                            app.video_search_error = Some(error);
                        } else {
                            app.video_queue.clear();
                            app.video_queue_pos = None;
                            app.video_active = true;
                            ui.ctx().request_repaint();
                        }
                    }
                });
                if app.video_panel.is_restricted(app.video_draft.trim()) {
                    right.colored_label(
                        egui::Color32::from_rgb(255, 190, 110),
                        "Embedding was blocked for this video. Try watching on YouTube instead.",
                    );
                    right.hyperlink_to(
                        "Open on YouTube",
                        format!("https://www.youtube.com/watch?v={}", app.video_draft.trim()),
                    );
                }
                right.small(
                    "YouTube Music videos only in this build. General YouTube search comes later.",
                );
            }
        });
    }

    #[cfg(not(windows))]
    {
        ui.heading("YouTube Videos");
        ui.label("Embedded YouTube playback is currently Windows-only.");
    }
}

fn search(app: &mut App, ui: &mut Ui, q: &str, now: f64) {
    let pick = super::transfer::pick_banner(app, ui);
    page_title(ui, "Search");
    ui.add_space(10.0);
    // Coming from a suggestion, the sidebar or a link, the field says what's shown.
    // Only when the route changed: clearing the box leaves the route alone until Enter.
    if app.search_synced != q {
        app.search_synced = q.to_owned();
        app.search_text = q.trim().to_owned();
    }
    super::shell::search_field(app, ui, ui.available_width().min(560.0));
    if q.trim().is_empty() {
        ui.add_space(26.0);
        recent_searches(ui, app);
        return;
    }
    if app.search.as_ref().is_none_or(|r| r.query != q) {
        ui.add_space(14.0);
        placeholder(app, ui, now, 2, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    let Some(r) = &app.search else { return };
    let acts = &mut app.actions;
    let liked = &app.liked;
    if r.tracks.is_empty() && r.artists.is_empty() && r.albums.is_empty() && r.playlists.is_empty()
    {
        ui.add_space(18.0);
        ui.label(
            RichText::new("No results")
                .font(theme::bold(20.0))
                .color(theme::text()),
        );
        return;
    }
    ui.add_space(14.0);
    // Top result: the first artist when the query names one, otherwise the first song.
    ui.horizontal_top(|ui| {
        if let Some(top) = r
            .artists
            .first()
            .filter(|a| a.title.eq_ignore_ascii_case(q.trim()))
        {
            top_result(ui, top, false, acts);
        } else if let Some(t) = r.tracks.first() {
            let c = Card {
                title: t.title.clone(),
                subtitle: format!("Song • {}", t.artist_line()),
                thumbs: t.thumbs.clone(),
                target: Target::Song(t.clone()),
                round: false,
                links: t.artists.clone(),
            };
            top_result(ui, &c, pick, acts);
        }
        ui.add_space(24.0);
        ui.vertical(|ui| {
            ui.label(RichText::new("Songs").font(theme::bold(24.0)));
            ui.add_space(8.0);
            for (i, t) in r.tracks.iter().take(4).enumerate() {
                let o = RowOpts {
                    pick,
                    ..rows.opts(liked, t, None, false)
                };
                if track_row(ui, t, &o, acts).clicked() {
                    acts.push(if pick {
                        Action::TransferPick(t.clone())
                    } else {
                        Action::Play(r.tracks.clone(), i)
                    });
                }
            }
        });
    });
    card_row(ui, "s-artists", "Artists", &r.artists, acts);
    card_row(ui, "s-albums", "Albums", &r.albums, acts);
    if r.tracks.len() > 4 {
        ui.add_space(26.0);
        ui.label(RichText::new("More songs").font(theme::bold(24.0)));
        ui.add_space(10.0);
        for (i, t) in r.tracks.iter().enumerate().skip(4) {
            let o = RowOpts {
                pick,
                ..rows.opts(liked, t, None, true)
            };
            if track_row(ui, t, &o, acts).clicked() {
                acts.push(if pick {
                    Action::TransferPick(t.clone())
                } else {
                    Action::Play(r.tracks.clone(), i)
                });
            }
        }
    }
    card_row(ui, "s-pl", "Playlists", &r.playlists, acts);
}

/// Apple's search landing: what was opened from the last few searches, with its artwork.
fn recent_searches(ui: &mut Ui, app: &mut App) {
    if app.recent_searches.is_empty() {
        ui.label(
            RichText::new("Search for artists, songs, albums and playlists.")
                .font(theme::regular(15.0))
                .color(theme::text_dim()),
        );
        return;
    }
    ui.label(
        RichText::new("Recently Searched")
            .font(theme::bold(22.0))
            .color(theme::text()),
    );
    ui.add_space(12.0);
    let w = ui.available_width().min(620.0);
    // The rows are cloned so a removal can be applied after the list is drawn.
    let recents = app.recent_searches.clone();
    let mut remove = None;
    for (i, r) in recents.iter().enumerate() {
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 64.0), Sense::click());
        let resp = named(resp, &r.title).on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.contains_pointer(), 0.12);
        ui.painter()
            .rect_filled(rect, 10.0, theme::glass(0.05 + 0.06 * h));
        let art = Rect::from_min_size(rect.left_top() + vec2(8.0, 8.0), Vec2::splat(48.0));
        let radius = if r.round { 24.0 } else { 6.0 };
        match r.thumb.as_deref().filter(|u| !u.is_empty()) {
            Some(url) => {
                let thumbs = [crate::model::Thumb {
                    url: url.to_owned(),
                    width: 300,
                    height: 300,
                }];
                paint_cover(ui, art, &thumbs, radius, 1.0);
            }
            None => {
                ui.painter().rect_filled(art, radius, theme::glass(0.1));
            }
        }
        let x = art.right() + 14.0;
        widgets::text_at(
            ui,
            pos2(x, rect.center().y - 17.0),
            &r.title,
            theme::semibold(15.0),
            theme::text(),
            rect.right() - x - 12.0,
        );
        widgets::text_at(
            ui,
            pos2(x, rect.center().y + 4.0),
            &r.subtitle,
            theme::regular(13.0),
            theme::text_dim(),
            rect.right() - x - 12.0,
        );
        egui::Popup::context_menu(&resp).show(|ui| {
            ui.set_min_width(200.0);
            if ui.button("Remove from Recently Searched").clicked() {
                remove = Some(i);
                ui.close();
            }
        });
        if resp.clicked() {
            app.actions.push(match &r.target {
                Some(t) => Action::Open(t.clone()),
                // An entry from an earlier version kept only the search.
                None => Action::Go(Page::Search(r.query.clone())),
            });
        }
        ui.add_space(6.0);
    }
    if let Some(i) = remove {
        app.recent_searches.remove(i);
    }
}

/// `pick`: choosing a transfer match, so clicking a song picks it.
fn top_result(ui: &mut Ui, c: &Card, pick: bool, acts: &mut Vec<Action>) {
    ui.vertical(|ui| {
        ui.label(RichText::new("Top result").font(theme::bold(24.0)));
        ui.add_space(8.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(420.0, 236.0), Sense::click());
        let resp = named(resp, &c.title).on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.contains_pointer(), 0.2);
        ui.painter()
            .rect_filled(rect, 14.0, theme::glass(0.07 + 0.05 * h));
        let img = Rect::from_min_size(rect.min + vec2(20.0, 20.0), Vec2::splat(110.0));
        paint_cover(
            ui,
            img,
            &c.thumbs,
            if c.round { 55.0 } else { theme::card_radius() },
            1.0,
        );
        let x = rect.left() + 20.0;
        widgets::text_at(
            ui,
            pos2(x, img.bottom() + 16.0),
            &c.title,
            theme::bold(26.0),
            theme::text(),
            rect.width() - 40.0,
        );
        widgets::linked_text(
            ui,
            pos2(x, img.bottom() + 52.0),
            &c.subtitle,
            &c.links,
            theme::regular(14.0),
            theme::text_dim(),
            rect.width() - 40.0,
            acts,
        );
        // Floating play button
        let pc = rect.right_bottom() + vec2(-44.0, -44.0 + 6.0 * (1.0 - h));
        let pr = Rect::from_center_size(pc, Vec2::splat(52.0));
        let active = widgets::active_state(ui, &c.target);
        let playing = active == Some(true);
        let label = format!("{} {}", if playing { "Pause" } else { "Play" }, c.title);
        let p = named(
            ui.interact(pr, resp.id.with("play"), Sense::click()),
            &label,
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter()
            .circle_filled(pc, 26.0, theme::with_alpha(Color32::WHITE, 0.4 + 0.6 * h));
        let nudge = if playing { 0.0 } else { 1.5 };
        widgets::play_pause_glyph(
            ui,
            pc + vec2(nudge, 0.0),
            10.0,
            Color32::from_gray(15),
            playing,
        );
        if p.clicked() {
            acts.push(match &c.target {
                _ if active.is_some() => Action::TogglePlay,
                Target::Song(t) => Action::Radio(t.clone()),
                t => Action::PlayCollection(t.clone(), false),
            });
        } else if resp.clicked() {
            acts.push(match &c.target {
                Target::Song(t) if pick => Action::TransferPick(t.clone()),
                t => Action::Open(t.clone()),
            });
        }
    });
}

// ------------------------------------------------------------------ album / playlist

fn collection(app: &mut App, ui: &mut Ui, id: &str, now: f64) {
    if id == super::LIKED_MUSIC && app.logged_in {
        liked_cache_controls(app, ui);
    }

    if app.opened(id).is_none() {
        placeholder(app, ui, now, 1, 232.0);
        return;
    }
    let rows = Rows::new(app, now);
    // The header's motion sleeve, asked for before the release is borrowed below.
    let (release, artist) = match app.opened(id) {
        Some(o) => (
            o.c.title.clone(),
            o.c.artists
                .first()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| o.c.byline()),
        ),
        None => (String::new(), String::new()),
    };
    app.apple_cover(&release, &artist, None);
    let px = (232.0 * ui.ctx().pixels_per_point()).round().max(256.0) as u32;
    let sprite = app.apple_sprite(ui.ctx(), &release, &artist, px);
    let Some(o) = app.lists.get(id) else { return };
    let (c, more) = (&o.c, app.receiving(id));
    let acts = &mut app.actions;
    let tracks = &c.tracks;
    let is_album = c.is_album;
    let filter_on = app.coll_search.as_ref().is_some_and(|(fid, _)| fid == id);
    let selecting = app.selection.on(&app.page);
    let mut toggle_search = false;
    let mut start_select = false;
    let mut stop_select = false;
    ui.add_space(18.0);
    ui.horizontal_top(|ui| {
        let (img, _) = ui.allocate_exact_size(Vec2::splat(232.0), Sense::hover());
        widgets::soft_shadow(ui, img, 10.0, 40.0, 0.5);
        paint_cover(ui, img, &c.thumbs, theme::card_radius() + 2.0, 1.0);
        if let Some(s) = &sprite {
            widgets::paint_motion(ui, img, theme::card_radius() + 2.0, s);
        }
        ui.add_space(26.0);
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width().min(760.0));
            ui.add_space(24.0);
            ui.label(
                RichText::new(if is_album { "ALBUM" } else { "PLAYLIST" })
                    .font(theme::semibold(12.0))
                    .color(theme::text_dim()),
            );
            ui.label(
                RichText::new(&c.title)
                    .font(theme::bold(40.0))
                    .color(theme::text()),
            );
            ui.add_space(2.0);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
            widgets::linked_text(
                ui,
                r.min,
                &c.byline(),
                &c.artists,
                theme::regular(15.0),
                theme::text_dim(),
                r.width(),
                acts,
            );
            let total: u32 = tracks.iter().filter_map(|t| t.duration).sum();
            if total > 0 {
                ui.label(
                    RichText::new(format!("{} songs • {} min", tracks.len(), total / 60))
                        .font(theme::regular(13.5))
                        .color(theme::text_faint()),
                );
            }
            if let Some(d) = c.description.as_deref().filter(|d| !d.trim().is_empty()) {
                ui.add_space(6.0);
                let g = widgets::galley_wrapped(
                    ui,
                    d.trim(),
                    theme::regular(13.5),
                    theme::text_dim(),
                    ui.available_width(),
                    2,
                );
                ui.label(g);
            }
            ui.add_space(16.0);
            let target = if is_album {
                Target::Album(id.to_owned())
            } else {
                Target::Playlist(id.to_owned())
            };
            // Liked Music and Episodes for later are the account's own lists: they can't be
            // saved, removed, edited or deleted.
            let auto = matches!(id, "LM" | "SE");
            let saved = app.library.as_ref().is_some_and(|l| {
                let cards = if is_album { &l.albums } else { &l.playlists };
                cards.iter().any(|card| card.target == target)
            });
            // Saving only applies to someone else's playlist or an album.
            let save_id = if is_album {
                c.save_id.clone()
            } else {
                (!c.owned).then(|| id.to_owned())
            };
            let owned = !is_album && c.owned;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(10.0, 0.0);
                play_pill(ui, acts, &target, tracks);
                if circle_action(ui, CircleGlyph::Char(icon::SHUFFLE), "Shuffle", false).clicked()
                    && !tracks.is_empty()
                {
                    let mut t = tracks.clone();
                    super::shuffle(&mut t);
                    acts.push(Action::Play(t, 0));
                }
                if circle_action(
                    ui,
                    CircleGlyph::Char(icon::SEARCH),
                    "Search in this list",
                    filter_on,
                )
                .clicked()
                {
                    toggle_search = true;
                }
                let more = circle_action(ui, CircleGlyph::More, "More", false);
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_width(226.0);
                    ui.add_space(3.0);
                    if let Some(first) = tracks.first()
                        && widgets::menu_action(ui, Some(icon::RADIO), "Start radio")
                    {
                        acts.push(Action::Radio(first.clone()));
                    }
                    if let Some(save_id) = save_id.clone()
                        && widgets::menu_action(
                            ui,
                            Some(icon::LIBRARY),
                            if saved {
                                "Remove from library"
                            } else {
                                "Save to library"
                            },
                        )
                    {
                        acts.push(Action::SaveCollection(save_id, !saved));
                    }
                    if app.logged_in && !auto && !tracks.is_empty() {
                        if widgets::menu_action(
                            ui,
                            Some(icon::LIST_CHECKS),
                            if selecting {
                                "Done selecting"
                            } else {
                                "Select"
                            },
                        ) {
                            if selecting {
                                stop_select = true
                            } else {
                                start_select = true
                            }
                        }
                    }
                    if app.logged_in && !auto && (save_id.is_some() || owned) {
                        ui.separator();
                    }
                    if owned {
                        if widgets::menu_action(ui, Some(icon::MUSIC), "Edit playlist") {
                            acts.push(Action::EditPlaylist);
                        }
                        if widgets::menu_action(ui, Some(icon::USERS), "Collaborate") {
                            acts.push(Action::Collaborate);
                        }
                        if widgets::menu_action(ui, Some(icon::TRASH_2), "Delete playlist") {
                            acts.push(Action::DeletePlaylist);
                        }
                    }
                    if app.logged_in && !auto && !owned && save_id.is_none() {
                        ui.separator();
                    }
                    if widgets::menu_action(ui, Some(icon::LINK), "Share") {
                        acts.push(Action::Share(target.clone()));
                    }
                    ui.add_space(3.0);
                });
            });
            if toggle_search {
                let closing = app.coll_search.as_ref().is_some_and(|(fid, _)| fid == id);
                app.coll_search = (!closing).then(|| (id.to_owned(), String::new()));
            }
            if start_select {
                app.selection.start(&app.page);
            }
            if stop_select {
                app.selection.clear();
            }
        });
    });
    let mut dismiss_search = false;
    if let Some((fid, query)) = &mut app.coll_search
        && fid == id
    {
        ui.add_space(14.0);
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width().min(420.0), 40.0), Sense::hover());
        ui.painter().rect_filled(rect, 20.0, theme::glass(0.09));
        widgets::icon_at(
            ui,
            pos2(rect.left() + 20.0, rect.center().y),
            icon::SEARCH,
            16.0,
            theme::text_dim(),
        );
        let clearable = !query.is_empty();
        let inner = Rect::from_min_max(
            pos2(rect.left() + 40.0, rect.top() + 4.0),
            pos2(
                rect.right() - if clearable { 40.0 } else { 16.0 },
                rect.bottom() - 4.0,
            ),
        );
        let edit = ui.put(
            inner,
            egui::TextEdit::singleline(query)
                .hint_text(egui::RichText::new("Search in this list").color(theme::text_faint()))
                .font(theme::regular(14.0))
                .vertical_align(egui::Align::Center)
                .frame(egui::Frame::NONE)
                .desired_width(inner.width()),
        );
        if toggle_search {
            edit.request_focus();
        } else if !edit.has_focus() && query.is_empty() {
            // Left alone empty, the field goes away instead of sitting over the list.
            dismiss_search = true;
        }
        if clearable {
            let x = Rect::from_center_size(
                pos2(rect.right() - 20.0, rect.center().y),
                Vec2::splat(26.0),
            );
            let resp = named(
                ui.interact(x, ui.scope_id().with("coll-clear"), Sense::click()),
                "Clear search",
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
            widgets::icon_at(ui, x.center(), icon::X, 14.0, theme::text_dim());
            if resp.clicked() {
                query.clear();
            }
        }
        ui.add_space(18.0);
    } else {
        ui.add_space(26.0);
    }
    if dismiss_search {
        app.coll_search = None;
    }
    let needle = app
        .coll_search
        .as_ref()
        .filter(|(fid, _)| fid == id)
        .map(|(_, q)| q.trim().to_lowercase())
        .unwrap_or_default();
    let filtered: Vec<Track> = if needle.is_empty() {
        Vec::new()
    } else {
        c.tracks
            .iter()
            .filter(|t| {
                t.title.to_lowercase().contains(&needle)
                    || t.artist_line().to_lowercase().contains(&needle)
                    || t.album
                        .as_ref()
                        .is_some_and(|a| a.name.to_lowercase().contains(&needle))
            })
            .cloned()
            .collect()
    };
    let shown: &[Track] = if needle.is_empty() { tracks } else { &filtered };
    let number = |i: usize, t: &Track| is_album.then(|| t.track_nr.map_or(i + 1, |n| n as usize));
    let own = app.logged_in && c.owned && !is_album;
    list(
        ui,
        &rows,
        &app.liked,
        shown,
        !is_album,
        number,
        ListCtx {
            sel: &mut app.selection,
            page: &app.page,
            own,
        },
        acts,
    );
    if more {
        widgets::skeleton_rows(ui, now, 3);
    }
}

// ------------------------------------------------------------------ artist

/// Apple's wordmark for the artist, bottom-left at `base`, no wider than `max_w`.
/// False until the image is ready, so the caller can draw the name instead.
fn wordmark(ui: &Ui, base: egui::Pos2, logo: &crate::apple::LogoSrc, max_w: f32) -> bool {
    let aspect = logo.w.max(1) as f32 / logo.h.max(1) as f32;
    let mut size = vec2(72.0 * aspect, 72.0);
    if size.x > max_w {
        size = vec2(max_w, max_w / aspect);
    }
    let url = logo.at_height((size.y * 2.0) as u32);
    let ready = matches!(
        egui::Image::new(url.as_str()).load_for_size(ui.ctx(), size),
        Ok(egui::load::TexturePoll::Ready { .. })
    );
    if ready {
        let rect = Rect::from_min_size(pos2(base.x, base.y - 40.0 - size.y), size);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        widgets::paint_remote(ui, &url, rect, 0.0, uv, Color32::WHITE);
    }
    ready
}

fn artist(app: &mut App, ui: &mut Ui, id: &str, now: f64) {
    if app.artist.as_ref().is_none_or(|a| a.id != id) {
        placeholder(app, ui, now, 2, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    let accent = app.accent_color();
    // Apple's own page for this artist: their display name and the hero clip. Artists
    // Apple has no clip for (Charli xcx) keep the still banner.
    let apple = app.apple_artists.get(id).and_then(|o| o.clone());
    let name = apple.as_ref().map(|x| x.name.clone()).unwrap_or_else(|| {
        app.artist
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_default()
    });
    // Apple's search misses once now and then. While the page is open, ask again after
    // the cooldown rather than waiting for the listener to come back to it.
    if apple.is_none() {
        let key = format!("artist:{id}");
        let cooling = app
            .apple_missed
            .get(&key)
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(120));
        if !cooling && app.apple_waiting.insert(key) {
            app.backend.request(crate::backend::Req::AppleArtist {
                id: id.to_owned(),
                name: name.clone(),
            });
        }
    }
    // Apple's wordmark wins the hero; failing one, the listener's signature service;
    // failing that, the name in type. A lettered artist still has their signature
    // asked for, because it signs the About section below instead of the hero.
    let signature = app.signature_texture(ui.ctx(), &name);
    let Some(a) = &app.artist else { return };
    let acts = &mut app.actions;
    let top = &a.top;
    // Hero banner fading into the page.
    let w = ui.available_width();
    let hero_h = (w * 0.34).clamp(240.0, 380.0);
    let (hero, _) = ui.allocate_exact_size(vec2(w, hero_h), Sense::hover());
    if let Some(t) = a.banner.iter().max_by_key(|t| t.width) {
        let img_ratio = if t.height > 0 {
            t.width as f32 / t.height as f32
        } else {
            16.0 / 9.0
        };
        // Cover-fit: crop the image's top band to the hero's aspect.
        let vis_h = (img_ratio / (w / hero_h)).min(1.0);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, vis_h));
        ui.painter().rect_filled(hero, 14.0, theme::glass(0.07));
        widgets::paint_remote(ui, &t.url, hero, 14.0, uv, Color32::WHITE);
    } else {
        ui.painter()
            .rect_filled(hero, 14.0, theme::with_alpha(accent, 0.25));
    }
    super::shell::vgradient(
        ui.painter(),
        Rect::from_min_max(pos2(hero.left(), hero.center().y - 40.0), hero.max),
        Color32::TRANSPARENT,
        theme::shade(0.85),
    );
    let base = hero.left_bottom() + vec2(28.0, -30.0);
    // Apple letters some artists a wordmark image instead of setting their name in type.
    // Until it downloads (or when there's none) the typed name stands in.
    let drawn = apple
        .as_ref()
        .and_then(|x| x.logo.as_ref())
        .is_some_and(|logo| wordmark(ui, base, logo, w * 0.62));
    if !drawn {
        match &signature {
            // The artist's own hand, credited above it the way a page signs itself off.
            Some(tex) => {
                let tex_size = tex.size_vec2();
                let aspect = tex_size.x / tex_size.y.max(1.0);
                let mut size = vec2(96.0 * aspect, 96.0);
                let max_w = (w * 0.42).min(340.0);
                if size.x > max_w {
                    size = vec2(max_w, max_w / aspect);
                }
                let rect = Rect::from_min_size(pos2(base.x, base.y - 40.0 - size.y), size);
                ui.painter().text(
                    pos2(base.x, rect.top() - 8.0),
                    Align2::LEFT_BOTTOM,
                    format!("Signed by {name}"),
                    theme::regular(12.0),
                    Color32::from_white_alpha(199),
                );
                let tex = egui::load::SizedTexture::from_handle(tex);
                egui::Image::from_texture(tex)
                    .uv(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)))
                    .paint_at(ui, rect);
            }
            None => {
                ui.painter().text(
                    base - vec2(0.0, 44.0),
                    Align2::LEFT_BOTTOM,
                    &name,
                    theme::bold(58.0),
                    Color32::WHITE,
                );
            }
        }
    }
    if let Some(s) = a.subscribers {
        ui.painter().text(
            base - vec2(0.0, 18.0),
            Align2::LEFT_BOTTOM,
            format!("{} subscribers", compact(s)),
            theme::regular(14.0),
            theme::text_dim(),
        );
    }
    ui.add_space(18.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        play_pill(ui, acts, &Target::Artist(id.to_owned()), top);
        if pill(ui, "Shuffle", Some(icon::SHUFFLE), false).clicked() && !top.is_empty() {
            let mut t = top.clone();
            super::shuffle(&mut t);
            acts.push(Action::Play(t, 0));
        }
        if let Some(first) = top.first()
            && pill(ui, "Radio", Some(icon::RADIO), false).clicked()
        {
            acts.push(Action::Radio(first.clone()));
        }
    });
    if !top.is_empty() {
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Top songs")
                    .font(theme::bold(24.0))
                    .color(theme::text()),
            );
            if let Some(pl) = &a.top_playlist {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if pill(ui, "Show all", None, false).clicked() {
                        acts.push(Action::Open(Target::Playlist(pl.clone())));
                    }
                });
            }
        });
        ui.add_space(12.0);
        for (i, t) in top.iter().enumerate().take(5) {
            let o = rows.opts(&app.liked, t, None, true);
            if track_row(ui, t, &o, acts).clicked() {
                acts.push(Action::Play(top.clone(), i));
            }
        }
    }
    card_row(ui, "a-albums", "Albums & singles", &a.albums, acts);
    card_row(ui, "a-pl", "Featured on", &a.playlists, acts);
    card_row(ui, "a-sim", "Fans might also like", &a.similar, acts);
    if let Some(d) = a.description.as_deref().filter(|d| !d.trim().is_empty()) {
        shelf_header(ui, "About", None, None, false);
        let full = ui.available_width().min(820.0);
        // A lettered artist's signature can't be the hero, so it signs the About
        // section beside the prose the way a page signs itself off.
        let beside = drawn.then_some(signature.as_ref()).flatten();
        if let Some(tex) = beside {
            ui.horizontal_top(|ui| {
                let sig_w = (full * 0.28).clamp(120.0, 210.0);
                let text_w = (full - sig_w - 32.0).max(220.0);
                let g = widgets::galley_wrapped(
                    ui,
                    d.trim(),
                    theme::regular(14.5),
                    theme::text_dim(),
                    text_w,
                    8,
                );
                ui.label(g);
                ui.add_space(32.0);
                let tex_size = tex.size_vec2();
                let aspect = tex_size.x / tex_size.y.max(1.0);
                let mut size = vec2(sig_w, sig_w / aspect);
                if size.y > 140.0 {
                    size = vec2(140.0 * aspect, 140.0);
                }
                let (rect, _) = ui.allocate_exact_size(vec2(size.x, size.y + 22.0), Sense::hover());
                ui.painter().text(
                    rect.left_top(),
                    Align2::LEFT_TOP,
                    format!("Signed by {name}"),
                    theme::regular(12.0),
                    Color32::from_white_alpha(199),
                );
                let img = Rect::from_min_size(pos2(rect.left(), rect.top() + 22.0), size);
                let tex = egui::load::SizedTexture::from_handle(tex);
                egui::Image::from_texture(tex)
                    .uv(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)))
                    .paint_at(ui, img);
            });
        } else {
            let g = widgets::galley_wrapped(
                ui,
                d.trim(),
                theme::regular(14.5),
                theme::text_dim(),
                full,
                8,
            );
            ui.label(g);
        }
    }
}

// ------------------------------------------------------------------ library

fn library(app: &mut App, ui: &mut Ui, tab: LibTab, now: f64) {
    page_title(ui, "Library");

    super::replay::replay_button(app, ui);

    if !app.logged_in {
        ui.add_space(10.0);
        ui.label(
            RichText::new("Sign in to see your playlists, liked songs and history.")
                .color(theme::text_dim()),
        );
        ui.add_space(12.0);
        if pill(ui, "Sign in with Google", Some(icon::CIRCLE_USER), true).clicked() {
            app.start_sign_in(ui.ctx());
        }
        return;
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        for (t, label) in [
            (LibTab::Playlists, "Playlists"),
            (LibTab::Songs, "Liked songs"),
            (LibTab::Albums, "Albums"),
            (LibTab::History, "History"),
            (LibTab::Uploads, "Uploads"),
        ] {
            if chip(ui, label, tab == t).clicked() {
                // Tabs swap in place (no history entry); the current one refreshes.
                if tab == t {
                    app.refresh();
                } else {
                    app.page = Page::Library(t);
                    app.page_loaded();
                }
            }
        }
    });
    ui.add_space(12.0);
    if tab == LibTab::Songs {
        liked_cache_controls(app, ui);
    }

    // COMMANDZTAIN_BUILD7_LIBRARY_SEARCH
    let library_query = ui.ctx().data(|d| {
        d.get_temp::<String>(egui::Id::new("commandztain-library-search"))
            .unwrap_or_default()
    });

    if !library_query.trim().is_empty() {
        // Bulk selection indices refer to the original
        // collection, not the filtered result list.
        app.selection.clear();

        library_search_results(app, ui, tab, now, &library_query);

        return;
    }

    let grid = |ui: &mut Ui, cards: &[Card], acts: &mut Vec<Action>| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(20.0, 22.0);
            for c in cards {
                card(ui, c, CARD, false, acts);
            }
        });
    };
    let rows = Rows::new(app, now);
    let plain = |_: usize, _: &Track| None;
    match tab {
        LibTab::History => {
            if app.history.is_none() {
                placeholder(app, ui, now, 1, 48.0);
                return;
            }
            let Some(h) = &app.history else { return };
            list(
                ui,
                &rows,
                &app.liked,
                h,
                true,
                plain,
                ListCtx {
                    sel: &mut app.selection,
                    page: &app.page,
                    own: false,
                },
                &mut app.actions,
            );
        }
        LibTab::Uploads => {
            ui.horizontal(|ui| {
                if pill(ui, "Upload music", Some(icon::UPLOAD), true).clicked() {
                    app.pick_uploads(ui.ctx());
                }
                if app.uploads.as_ref().is_some_and(|u| !u.is_empty())
                    && pill(ui, "Shuffle", Some(icon::SHUFFLE), false).clicked()
                {
                    let mut t = app.uploads.clone().unwrap_or_default();
                    super::shuffle(&mut t);
                    app.actions.push(Action::Play(t, 0));
                }
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Or drop audio files anywhere on the window. MP3, M4A, FLAC, OGG and WMA.",
                )
                .font(theme::regular(13.0))
                .color(theme::text_dim()),
            );
            ui.add_space(12.0);
            if app.uploads.is_none() {
                placeholder(app, ui, now, 1, 48.0);
                return;
            }
            let Some(up) = &app.uploads else { return };
            if up.is_empty() {
                ui.add_space(20.0);
                ui.label(RichText::new("No uploads yet").color(theme::text_dim()));
            }
            list(
                ui,
                &rows,
                &app.liked,
                up,
                true,
                plain,
                ListCtx {
                    sel: &mut app.selection,
                    page: &app.page,
                    own: false,
                },
                &mut app.actions,
            );
        }
        // Liked Music, kept like any playlist.
        LibTab::Songs => {
            if app.opened(super::LIKED_MUSIC).is_none() {
                placeholder(app, ui, now, 1, 48.0);
                return;
            }
            let more = app.receiving(super::LIKED_MUSIC);
            let Some(o) = app.lists.get(super::LIKED_MUSIC) else {
                return;
            };
            let liked = &o.c.tracks;
            if !liked.is_empty() {
                ui.horizontal(|ui| {
                    if pill(ui, "Play", Some(icon::PLAY), true).clicked() {
                        app.actions.push(Action::Play(liked.clone(), 0));
                    }
                    if pill(ui, "Shuffle", Some(icon::SHUFFLE), false).clicked() {
                        let mut t = liked.clone();
                        super::shuffle(&mut t);
                        app.actions.push(Action::Play(t, 0));
                    }
                    select_pill(ui, &mut app.selection, &app.page);
                });
                ui.add_space(10.0);
            }
            list(
                ui,
                &rows,
                &app.liked,
                liked,
                true,
                plain,
                ListCtx {
                    sel: &mut app.selection,
                    page: &app.page,
                    own: false,
                },
                &mut app.actions,
            );
            if more {
                widgets::skeleton_rows(ui, now, 3);
            }
        }
        _ => {
            if app.library.is_none() {
                placeholder(app, ui, now, 2, CARD);
                return;
            }
            let Some(lib) = &app.library else { return };
            match tab {
                LibTab::Playlists => {
                    if pill(ui, "New playlist", None, false).clicked() {
                        app.actions.push(Action::NewPlaylist(Vec::new()));
                    }
                    ui.add_space(14.0);
                    grid(ui, &lib.playlists, &mut app.actions)
                }
                LibTab::Albums => grid(ui, &lib.albums, &mut app.actions),
                LibTab::Songs | LibTab::History | LibTab::Uploads => unreachable!(),
            }
        }
    }
}

// ------------------------------------------------------------------ downloads

fn downloads(app: &mut App, ui: &mut Ui, now: f64) {
    page_title(ui, "Downloads");

    let all_songs = crate::downloads::list();
    let total_downloads = all_songs.len();

    let query = ui.ctx().data(|d| {
        d.get_temp::<String>(egui::Id::new("commandztain-download-search"))
            .unwrap_or_default()
    });

    let query = query.trim().to_lowercase();

    let songs: Vec<Track> = all_songs
        .into_iter()
        .filter(|track| {
            if query.is_empty() {
                return true;
            }

            let album = track.album.as_ref().map(|a| a.name.as_str()).unwrap_or("");

            let searchable =
                format!("{} {} {}", track.title, track.artist_line(), album,).to_lowercase();

            query
                .split_whitespace()
                .all(|word| searchable.contains(word))
        })
        .collect();

    if !query.is_empty() {
        ui.label(
            RichText::new(format!(
                "{} of {} downloaded songs",
                songs.len(),
                total_downloads,
            ))
            .color(theme::text_dim()),
        );

        if songs.is_empty() && total_downloads > 0 {
            ui.add_space(12.0);

            ui.label("No matching downloads");

            if ui.button("Clear search").clicked() {
                ui.ctx().data_mut(|d| {
                    d.insert_temp(egui::Id::new("commandztain-download-search"), String::new());
                });

                app.selection.clear();
                ui.ctx().request_repaint();
            }

            return;
        }
    }
    ui.add_space(4.0);
    ui.label(
        RichText::new(format!(
            "{} songs \u{2022} {}",
            total_downloads,
            crate::downloads::folder().display()
        ))
        .font(theme::regular(13.0))
        .color(theme::text_dim()),
    );
    ui.add_space(12.0);
    if songs.is_empty() {
        ui.label(
            RichText::new("No downloads yet")
                .font(theme::semibold(16.0))
                .color(theme::text()),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new("Right-click a song and choose Download to keep it on this computer, playable offline.")
                .font(theme::regular(13.0))
                .color(theme::text_dim()),
        );
        ui.add_space(10.0);
        if pill(ui, "Open folder", Some(icon::FOLDER_OPEN), false).clicked() {
            crate::downloads::open_folder();
        }
        return;
    }
    ui.horizontal(|ui| {
        if pill(ui, "Play", Some(icon::PLAY), true).clicked() {
            app.actions.push(Action::Play(songs.clone(), 0));
        }
        if pill(ui, "Shuffle", Some(icon::SHUFFLE), false).clicked() {
            let mut t = songs.clone();
            super::shuffle(&mut t);
            app.actions.push(Action::Play(t, 0));
        }
        if pill(ui, "Open folder", Some(icon::FOLDER_OPEN), false).clicked() {
            crate::downloads::open_folder();
        }
    });
    ui.add_space(12.0);
    let rows = Rows::new(app, now);
    list(
        ui,
        &rows,
        &app.liked,
        &songs,
        true,
        |_, _| None,
        ListCtx {
            sel: &mut app.selection,
            page: &app.page,
            own: false,
        },
        &mut app.actions,
    );
}

// ------------------------------------------------------------------ settings

fn settings(app: &mut App, ui: &mut Ui) {
    // One centred column; every section shares its width.
    let avail = ui.available_width();
    let w = avail.min(920.0);
    ui.horizontal(|ui| {
        ui.add_space(((avail - w) / 2.0).max(0.0));
        ui.vertical(|ui| {
            ui.set_width(w);
            settings_body(app, ui);
            ui.add_space(40.0);
        });
    });
}

// COMMANDZTAIN_BUILD7A: index the real settings rows as they are rendered.
// Search results jump to live controls instead of duplicating settings widgets.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SettingsSearchEntry {
    section: String,
    title: String,
    details: String,
    key: String,
}

#[derive(Default)]
struct SettingsSearchState {
    query: String,
    entries: Vec<SettingsSearchEntry>,
    building: bool,
    section: String,
    pending: Option<String>,
}

thread_local! {
    static SETTINGS_SEARCH: std::cell::RefCell<SettingsSearchState> =
        std::cell::RefCell::new(SettingsSearchState::default());
}

fn settings_search_matches(query: &str, entry: &SettingsSearchEntry) -> bool {
    let haystack = format!("{} {} {}", entry.section, entry.title, entry.details).to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| haystack.contains(word))
}

fn settings_search(ui: &mut Ui) {
    let (mut query, entries) = SETTINGS_SEARCH.with(|state| {
        let state = state.borrow();
        (state.query.clone(), state.entries.clone())
    });
    let avail = ui.available_width();
    let width = avail.min(920.0);
    let mut pick = None;
    ui.horizontal(|ui| {
        ui.add_space(((avail - width) / 2.0).max(0.0));
        ui.vertical(|ui| {
            ui.set_width(width);
            let frame = egui::Frame::new()
                .fill(theme::glass(0.08))
                .stroke(egui::Stroke::new(1.0, theme::glass(0.25)))
                .corner_radius(theme::panel_radius())
                .inner_margin(egui::Margin::symmetric(12, 6));
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    let edit_width = (ui.available_width() - 78.0).max(40.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut query)
                            .hint_text("Search settings…")
                            .desired_width(edit_width)
                            .char_limit(120),
                    );
                    if ui.button("Clear").clicked() {
                        query.clear();
                    }
                });
                if !query.trim().is_empty() {
                    let mut matches: Vec<_> = entries
                        .iter()
                        .filter(|entry| settings_search_matches(&query, entry))
                        .collect();
                    let lower = query.trim().to_lowercase();
                    matches.sort_by_key(|entry| !entry.title.to_lowercase().contains(&lower));
                    if matches.is_empty() {
                        ui.small("No matching visible settings. Try another keyword.");
                    } else {
                        ui.small(format!("{} matching settings", matches.len()));
                        egui::ScrollArea::vertical()
                            .id_salt("build7a-settings-results")
                            .max_height(168.0)
                            .show(ui, |ui| {
                                for entry in matches {
                                    let label = if entry.title == entry.section {
                                        entry.title.clone()
                                    } else {
                                        format!("{}  ·  {}", entry.title, entry.section)
                                    };
                                    if ui.button(label).on_hover_text(&entry.details).clicked() {
                                        pick = Some(entry.key.clone());
                                    }
                                }
                            });
                    }
                }
            });
        });
    });
    SETTINGS_SEARCH.with(|state| {
        let mut state = state.borrow_mut();
        state.query = query;
        if let Some(key) = pick {
            state.pending = Some(key);
            // Collapse results so the jumped-to control has the full viewport.
            state.query.clear();
            ui.ctx().request_repaint();
        }
    });
}

pub(super) fn settings_search_register(
    ui: &Ui,
    response: &egui::Response,
    title: &str,
    details: &str,
    section: bool,
) {
    let jump = SETTINGS_SEARCH.with(|state| {
        let mut state = state.borrow_mut();
        if !state.building {
            return false;
        }
        if section {
            state.section = title.to_owned();
        }
        let section_name = state.section.clone();
        let key = format!(
            "{}:{}:{}",
            section_name,
            if section { "section" } else { "row" },
            title
        );
        if !state.entries.iter().any(|entry| entry.key == key) {
            state.entries.push(SettingsSearchEntry {
                section: section_name,
                title: title.to_owned(),
                details: details.to_owned(),
                key: key.clone(),
            });
        }
        if state.pending.as_deref() == Some(key.as_str()) {
            state.pending = None;
            true
        } else {
            false
        }
    });
    if jump {
        response.scroll_to_me(Some(egui::Align::Center));
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod build7a_settings_tests {
    use super::*;
    #[test]
    fn settings_search_uses_titles_sections_and_descriptions() {
        let entry = SettingsSearchEntry {
            section: "Playback".into(),
            title: "Output device".into(),
            details: "Windows speakers".into(),
            key: "test".into(),
        };
        assert!(settings_search_matches("OUTPUT speakers", &entry));
        assert!(settings_search_matches("playback device", &entry));
        assert!(!settings_search_matches("lyrics", &entry));
    }
}

fn settings_body(app: &mut App, ui: &mut Ui) {
    SETTINGS_SEARCH.with(|state| {
        let mut state = state.borrow_mut();
        state.entries.clear();
        state.section.clear();
        state.building = true;
    });
    page_title(ui, "Settings");
    settings_account(app, ui);
    // COMMANDZTAIN_RC1_LISTEN_TOGETHER_ENTRY: mouse-accessible navigation.
    section_label(ui, "Listen Together", None);
    let mut open_listen_together = false;
    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Sessions",
            Some(
                "Start, join or manage a listening session with friends. No keyboard shortcut required.",
            ),
            |ui| {
                open_listen_together = pill(ui, "Open Listen Together", None, false).clicked();
            },
        );
    });
    if open_listen_together {
        app.go(Page::Jam);
        ui.ctx().request_repaint();
    }
    settings_playback(app, ui);
    settings_commandztain(app, ui);
    settings_downloads(ui);
    settings_lyrics(app, ui);
    settings_artists(app, ui);
    settings_appearance(app, ui);
    settings_now_playing_customization(app, ui);
    settings_canvas(app, ui);
    settings_window(app, ui);
    settings_connections(app, ui);
    section_label(ui, "Network", None);
    settings_card(ui, |ui| network(app, ui));
    super::transfer::settings_section(app, ui);
    settings_shortcuts(ui);

    section_label(ui, "Backup & Restore", None);

    settings_card(ui, |ui| {
        super::replay::backup_ui(app, ui);
    });
    SETTINGS_SEARCH.with(|state| {
        let mut state = state.borrow_mut();
        state.building = false;
        state.pending = None;
    });
}

/// Optional diagnostics stay closed until explicitly opened from Settings.
fn settings_commandztain(app: &mut App, ui: &mut Ui) {
    section_label(ui, "Playback tools", None);
    let helper_id = egui::Id::unique("commandztain-helper-status");
    if ui.button("Check FFmpeg / FFprobe").clicked() {
        let status = crate::manifest_audio::helper_status();
        ui.ctx().data_mut(|d| d.insert_temp(helper_id, status));
    }
    if let Some(status) = ui.ctx().data(|d| d.get_temp::<String>(helper_id)) {
        ui.label(status);
    }
    ui.label(format!(
        "Manifest tasks (includes prefetch): {}",
        crate::manifest_audio::progress()
    ));

    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Stats for Nerds",
            Some("Inspect audio metadata and live playback details."),
            |ui| {
                if pill(ui, "Open", None, false).clicked() {
                    app.nerd_stats_open = true;
                }
            },
        );
    });
}

/// Settings › Account: signing in and out, and which channel to use.
fn settings_account(app: &mut App, ui: &mut Ui) {
    section_label(ui, "Account", None);
    let busy = app.signing_in.load(Ordering::Relaxed);
    let (mut sign_in, mut sign_out) = (false, false);
    // Asked again now and then while Settings shows: a failed ask, or a channel made since.
    let now = ui.input(|i| i.time);
    if app.logged_in && app.channels_asked.is_none_or(|at| now - at > 60.0) {
        app.channels_asked = Some(now);
        app.backend.request(crate::backend::Req::Channels);
    }
    settings_card(ui, |ui| {
        if app.logged_in {
            let name = app
                .account_name
                .clone()
                .unwrap_or_else(|| "YouTube Music".to_owned());
            setting_row(
                ui,
                &name,
                Some(
                    "Signed in with Google. Your home feed, library and likes come from this account. Saved encrypted in Windows Credential Manager.",
                ),
                |ui| {
                    sign_out = pill(ui, "Sign out", Some(icon::LOG_OUT), false).clicked();
                },
            );
            divider(ui);
            setting_row(
                ui,
                "YouTube Premium audio",
                Some(
                    "Prefer higher-quality YouTube Music audio (up to 256 kbps AAC) when your account is eligible. Standard audio is used when unavailable. Applies to newly resolved streams; addons and saved downloads keep their existing priority.",
                ),
                |ui| {
                    if toggle(ui, &mut app.high_quality, "YouTube Premium audio").changed() {
                        app.backend.set_high_quality(app.high_quality);
                        if app.high_quality {
                            app.backend.warm_signed_in();
                        }
                        if app.playing() {
                            app.prefetch_next();
                        }
                    }
                },
            );
            // Also with one, when the one in use isn't it (a brand channel since deleted).
            if app
                .channels
                .as_ref()
                .is_some_and(|c| c.list.len() > 1 || !c.list.iter().any(|l| l.page_id == c.current))
            {
                divider(ui);
                setting_row(
                    ui,
                    "Channel",
                    Some(
                        "Your Google account and each YouTube channel it manages have their own library, likes, history and recommendations.",
                    ),
                    |ui| {
                        channel_picker(app, ui);
                    },
                );
            }
        } else {
            setting_row(
                ui,
                "Not signed in",
                Some("Sign in to get your home feed, library and likes."),
                |ui| {
                    if busy {
                        ui.spinner();
                    } else {
                        sign_in = pill(ui, "Sign in with Google", Some(icon::CIRCLE_USER), true)
                            .clicked();
                    }
                },
            );
        }
    });
    if busy {
        ui.add_space(6.0);
        ui.label(
            RichText::new("Finish signing in in the window that opened.")
                .font(theme::regular(12.5))
                .color(theme::text_dim()),
        );
    }
    if sign_in {
        app.start_sign_in(ui.ctx());
    }
    if sign_out {
        app.backend.request(crate::backend::Req::Logout);
    }
}

fn channel_picker(app: &mut App, ui: &mut Ui) {
    let Some(crate::backend::Channels {
        list,
        current,
        epoch,
    }) = &app.channels
    else {
        return;
    };
    // A brand channel often has the account's name: the handle, or "No channel" (as
    // YouTube's switcher says), tells them apart.
    let label = |c: &crate::ytm::Channel| match (&c.handle, c.has_channel) {
        (Some(h), _) => format!("{} ({h})", c.name),
        (None, false) => format!("{} (No channel)", c.name),
        (None, true) => c.name.clone(),
    };
    // The button is narrower: a handle alone is enough there.
    let shown = match list.iter().find(|c| c.page_id == *current) {
        Some(c) => c.handle.clone().unwrap_or_else(|| label(c)),
        None => "Another channel".to_owned(),
    };
    // A transfer would go on as the new channel.
    if app.transfer.running() {
        ui.label(
            RichText::new("Not while a transfer runs")
                .font(theme::regular(13.0))
                .color(theme::text_dim()),
        );
        return;
    }
    let switching = app.switching_to.is_some();
    let btn = dropdown_button(
        ui,
        if switching { "Switching…" } else { &shown },
        220.0,
        "Channel",
    );
    let mut pick = None;
    egui::Popup::menu(&btn).show(|ui| {
        ui.set_width(300.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                for c in list {
                    if option_row(ui, &label(c), c.page_id == *current).clicked() {
                        pick = Some(c.clone());
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
    });
    if let Some(c) = pick.filter(|c| c.page_id != *current && !switching) {
        app.switching_to = Some(label(&c));
        app.backend.request(crate::backend::Req::SwitchChannel {
            page_id: c.page_id,
            epoch: *epoch,
        });
    }
}

/// Settings › Playback.
fn settings_playback(app: &mut App, ui: &mut Ui) {
    section_label(ui, "Playback", None);
    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Autoplay",
            Some("Keep playing similar songs when the queue ends."),
            |ui| {
                toggle(ui, &mut app.autoplay, "Autoplay");
            },
        );
        divider(ui);
        #[cfg(windows)]
        {
            setting_row(
                ui,
                "Continue playback when screen is off",
                Some(
                    "Prevent automatic system sleep while music is playing, without keeping the display on. Pausing or stopping releases the request. Manual sleep still works. May use more battery.",
                ),
                |ui| {
                    if toggle(
                        ui,
                        &mut app.screen_off_playback,
                        "Continue playback when screen is off",
                    )
                    .changed()
                    {
                        app.audio
                            .send(crate::audio::AudioCmd::KeepAwakeDuringPlayback(
                                app.screen_off_playback,
                            ));
                    }
                },
            );
            divider(ui);
        }
        setting_row(
            ui,
            "Volume normalization",
            Some("Turn loud songs down to the same level, like YouTube Music does."),
            |ui| {
                if toggle(ui, &mut app.normalize, "Volume normalization").changed() {
                    app.audio.set_normalize(app.normalize);
                }
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Logarithmic volume",
            Some(
                "Space the volume slider out the way ears hear loudness, so quiet levels aren't squeezed into its first few pixels.",
            ),
            |ui| {
                if toggle(ui, &mut app.log_volume, "Logarithmic volume").changed() {
                    app.audio.set_log_volume(app.log_volume);
                }
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Play songs, not music videos",
            Some(
                "An official music video plays as its song, the album recording, when YouTube Music has one: no intros, skits or video-only edits. Lists still show what they hold.",
            ),
            |ui| {
                toggle(ui, &mut app.play_songs, "Play songs, not music videos");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Output device",
            Some(
                "Where the music plays. A picked device that isn't connected leaves it to Windows' default until it's back.",
            ),
            |ui| {
                output_device_picker(app, ui);
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Automix",
            Some(
                "Slide from one song into the next the way a DJ would: both hold their level for a moment, then swap in one smooth move, instead of a straight fade. The mix picks its own length, in phrases of 8 or 16 bars (16 on long songs), following the beat it hears.",
            ),
            |ui| {
                if toggle(ui, &mut app.automix, "Automix").changed() {
                    app.set_crossfade();
                }
            },
        );
        if !app.automix {
            divider(ui);
            setting_row(
                ui,
                "Crossfade songs",
                Some("Blend the end of each song into the start of the next."),
                |ui| {
                    if toggle(ui, &mut app.crossfade, "Crossfade songs").changed() {
                        app.set_crossfade();
                    }
                },
            );
            if app.crossfade {
                divider(ui);
                setting_row(ui, "Crossfade length", None, |ui| {
                    if seconds_slider(
                        ui,
                        &mut app.crossfade_secs,
                        1..=super::CROSSFADE_MAX,
                        "Crossfade length",
                    )
                    .changed()
                    {
                        app.set_crossfade();
                    }
                });
            }
        }
        divider(ui);
        setting_row(
            ui,
            "Skip non-music parts",
            Some(
                "Jump over talking, skits and sponsor breaks in music videos, as marked by the SponsorBlock community. Album songs don't have any.",
            ),
            |ui| {
                if toggle(ui, &mut app.sponsorblock, "Skip non-music parts").changed() {
                    app.request_segments();
                }
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Hi-Res audio",
            Some(
                "Addon servers that serve hi-res copies of songs. When one has the song, its copy plays instead of YouTube's, and its quality shows in the player.",
            ),
            |_| {},
        );
        divider(ui);
        ui.add_space(12.0);
        hires_sources_editor(app, ui);
        ui.add_space(10.0);
        divider(ui);
        setting_row(
            ui,
            "Prefer Dolby Atmos",
            Some(
                "Ask the hi-res sources for a Dolby Atmos copy when they offer one. Falls back to the best stereo copy when the stream's codec can't be decoded.",
            ),
            |ui| {
                if toggle(ui, &mut app.prefer_atmos, "Prefer Dolby Atmos").changed() {
                    app.backend.set_prefer_atmos(app.prefer_atmos);
                }
            },
        );
    });
}

/// Manage saved sources without discarding disabled URLs.
fn hires_sources_editor(app: &mut App, ui: &mut Ui) {
    ui.label(
        RichText::new("Enabled addons are queried concurrently. The first playable response wins.")
            .font(theme::regular(12.0))
            .color(theme::text_dim()),
    );
    ui.add_space(8.0);

    let mut changed = false;
    let mut reorder = None;
    let mut edit = None;

    for i in 0..app.hires_sources.len() {
        let name = url::Url::parse(&app.hires_sources[i])
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| format!("Source {}", i + 1));

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("{}", i + 1)).color(theme::text_dim()));
            ui.label(RichText::new(name).font(theme::regular(13.0)));

            let mut enabled = app.hires_enabled.get(i).copied().unwrap_or(true);
            if toggle(ui, &mut enabled, "Enable source").changed() {
                app.hires_enabled[i] = enabled;
                changed = true;
            }

            if ui.small_button("Edit / quality").clicked() {
                edit = Some(i);
            }
            if i > 0 && ui.small_button("↑").clicked() {
                reorder = Some((i, i - 1));
            }
            if i + 1 < app.hires_sources.len() && ui.small_button("↓").clicked() {
                reorder = Some((i, i + 1));
            }
        });
        ui.small(format!(
            "Requested audio quality: {}",
            app.hires_qualities[i]
                .as_ref()
                .map_or("Automatic (PC default)", |q| q.label.as_str())
        ));
        divider(ui);
    }

    if let Some((from, to)) = reorder {
        app.hires_sources.swap(from, to);
        app.hires_enabled.swap(from, to);
        app.hires_qualities.swap(from, to);
        if let Some(i) = app.hires_editing {
            if i == from {
                app.hires_editing = Some(to);
            } else if i == to {
                app.hires_editing = Some(from);
            }
        }
        changed = true;
    }

    if let Some(i) = edit {
        app.hires_editing = Some(i);
        app.hires_adding = false;
        app.hires_draft = app.hires_sources[i].clone();
        app.hires_quality_draft = app.hires_qualities[i].clone();
        app.hires_quality_options = None;
        app.hires_focus = true;
        app.hires_test = None;
        app.hires_confirm_remove = false;
    }

    if !app.hires_adding
        && app.hires_editing.is_none()
        && pill(ui, "+  Add a source", None, false).clicked()
    {
        app.hires_adding = true;
        app.hires_draft.clear();
        app.hires_quality_draft = None;
        app.hires_quality_options = None;
        app.hires_focus = true;
        app.hires_test = None;
        app.hires_confirm_remove = false;
    }

    let mut close = false;

    if app.hires_adding || app.hires_editing.is_some() {
        ui.group(|ui| {
            ui.label(if app.hires_adding {
                "Add Hi-Res source"
            } else {
                "Edit Hi-Res source"
            });

            let response = super::text_field(
                ui,
                "URL",
                &mut app.hires_draft,
                false,
                "https://your-addon.example/manifest.json",
            );

            if response.changed() {
                app.hires_test = None;
                app.hires_quality_draft = None;
                app.hires_quality_options = None;
                app.hires_confirm_remove = false;
            }

            if app.hires_focus {
                response.request_focus();
                app.hires_focus = false;
            }

            if let Some(test) = &app.hires_test {
                let outcome = test.lock().unwrap().clone();
                match outcome {
                    None => {
                        ui.label("Testing manifest and search endpoint...");
                    }
                    Some(Ok(name)) => {
                        ui.label(format!(
                            "Connected: {name}. Manifest/search OK; playback not tested."
                        ));
                    }
                    Some(Err(error)) => {
                        ui.colored_label(egui::Color32::LIGHT_RED, format!("Test failed: {error}"));
                    }
                }
            }

            // Fetch the current manifest only on request, not every settings frame.
            let quality_outcome = app.hires_quality_options.as_ref()
                .and_then(|state| state.lock().unwrap().clone());
            ui.label("Audio quality");
            let quality_loading = app.hires_quality_options.is_some() && quality_outcome.is_none();
            if ui.add_enabled(!quality_loading, egui::Button::new("Load quality options")).clicked() {
                let link = app.hires_draft.trim().to_owned();
                let state = std::sync::Arc::new(std::sync::Mutex::new(None));
                app.hires_quality_options = Some(state.clone());
                let backend = app.backend.clone();
                app.backend.spawn(async move {
                    let result = match crate::hires::Client::new(&link) {
                        Some(client) => client.quality_options(&backend.http()).await
                            .map_err(|_| "Could not read addon quality options.".to_owned()),
                        None => Err("Enter a valid HTTP(S) addon URL.".to_owned()),
                    };
                    *state.lock().unwrap() = Some(result);
                    backend.wake();
                });
            }
            if quality_loading { ui.small("Loading quality options..."); }
            if let Some(Err(error)) = &quality_outcome { ui.small(error.as_str()); }
            if let Some(Ok(options)) = &quality_outcome {
                if options.is_empty() { ui.small("This addon advertises no selectable qualities."); }
                if let Some(saved) = app.hires_quality_draft.as_ref() {
                    if !options.iter().any(|q| q.value == saved.value) {
                        ui.small("Saved quality is no longer advertised; playback uses Automatic.");
                    }
                }
            }
            let selected_text = app.hires_quality_draft.as_ref()
                .map_or("Automatic (PC default)", |q| q.label.as_str()).to_owned();
            egui::ComboBox::from_id_salt("commandztain-source-quality")
                .selected_text(selected_text).show_ui(ui, |ui| {
                    ui.selectable_value(&mut app.hires_quality_draft, None, "Automatic (PC default)");
                    if let Some(Ok(options)) = &quality_outcome {
                        for option in options {
                            ui.selectable_value(&mut app.hires_quality_draft, Some(option.clone()), option.label.as_str());
                        }
                    }
                });
            ui.small("Explicit quality takes priority over global Prefer Dolby Atmos for this source. A source may return a different playable format; check Now Playing for actual quality.");

            if app.hires_confirm_remove {
                ui.colored_label(
                    egui::Color32::LIGHT_RED,
                    "Click Confirm remove to delete this source.",
                );
            }

            let mut test_clicked = false;
            let mut save_clicked = false;
            let mut remove_clicked = false;
            let mut cancel_clicked = false;

            ui.horizontal_wrapped(|ui| {
                if ui.button("Test").clicked() {
                    test_clicked = true;
                }
                if ui.button("Save").clicked() {
                    save_clicked = true;
                }
                if app.hires_editing.is_some()
                    && ui
                        .button(if app.hires_confirm_remove {
                            "Confirm remove"
                        } else {
                            "Remove"
                        })
                        .clicked()
                {
                    remove_clicked = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel_clicked = true;
                }
            });

            if test_clicked {
                let link = app.hires_draft.trim().to_owned();
                let requested = app.hires_quality_draft.as_ref().map(|q| q.value.clone());
                let result = std::sync::Arc::new(std::sync::Mutex::new(None));
                app.hires_test = Some(result.clone());
                let backend = app.backend.clone();

                app.backend.spawn(async move {
                    let outcome = match crate::hires::Client::with_quality(&link, requested) {
                        None => Err("Enter a valid HTTP(S) addon URL".to_owned()),
                        Some(client) => match client.test_connection(&backend.http()).await {
                            Ok(name) => Ok(name),
                            Err(error) => {
                                let msg = error.to_string();
                                let safe = if msg.contains("429") {
                                    "HTTP 429: rate limited"
                                } else if msg == "not found" {
                                    "Manifest or search endpoint not found"
                                } else if msg.contains("addon manifest") {
                                    "Invalid addon manifest"
                                } else if msg.contains("offer search") {
                                    "Addon does not advertise search"
                                } else {
                                    "Network error or unsupported API response"
                                };
                                Err(safe.to_owned())
                            }
                        },
                    };

                    *result.lock().unwrap() = Some(outcome);
                    backend.wake();
                });
            }

            if save_clicked {
                let link = app.hires_draft.trim().to_owned();
                let valid = crate::hires::Client::new(&link).is_some();
                let duplicate = app.hires_sources.iter().enumerate().any(|(i, source)| {
                    Some(i) != app.hires_editing
                        && crate::hires::normalize_base(source)
                            == crate::hires::normalize_base(&link)
                });

                if !valid {
                    app.toast("Invalid addon URL. Use HTTP or HTTPS.");
                } else if duplicate {
                    app.toast("That addon is already configured.");
                } else {
                    if let Some(i) = app.hires_editing {
                        app.hires_sources[i] = link;
                        app.hires_qualities[i] = app.hires_quality_draft.clone();
                    } else {
                        app.hires_sources.push(link);
                        app.hires_enabled.push(true);
                        app.hires_qualities.push(app.hires_quality_draft.clone());
                    }
                    changed = true;
                    close = true;
                    app.toast("Source saved.");
                }
            }

            if remove_clicked {
                if app.hires_confirm_remove {
                    if let Some(i) = app.hires_editing {
                        app.hires_sources.remove(i);
                        app.hires_enabled.remove(i);
                        app.hires_qualities.remove(i);
                        changed = true;
                        close = true;
                        app.toast("Source removed.");
                    }
                } else {
                    app.hires_confirm_remove = true;
                }
            }

            if cancel_clicked {
                close = true;
            }
        });
    }

    if close {
        app.hires_adding = false;
        app.hires_editing = None;
        app.hires_draft.clear();
        app.hires_test = None;
        app.hires_quality_draft = None;
        app.hires_quality_options = None;
        app.hires_confirm_remove = false;
    }

    if changed {
        app.backend.set_hires_source(&live_sources(app));
        if app.playing() {
            app.prefetch_next();
        }
    }
}

/// Only enabled sources and their requested qualities are sent to the backend.
pub(super) fn live_sources(app: &App) -> Vec<(String, Option<String>)> {
    app.hires_sources
        .iter()
        .zip(&app.hires_enabled)
        .zip(&app.hires_qualities)
        .filter_map(|((url, enabled), quality)| {
            if *enabled && !url.trim().is_empty() {
                Some((
                    url.trim().to_owned(),
                    quality.as_ref().map(|q| q.value.clone()),
                ))
            } else {
                None
            }
        })
        .collect()
}

/// Settings › Downloads.
fn settings_downloads(ui: &mut Ui) {
    section_label(ui, "Downloads", None);
    ui.label(
        RichText::new("Download songs from their menu. They're saved at the best quality your account gets, tagged with their cover art, and play from the file, even offline.")
            .font(theme::regular(13.0))
            .color(theme::text_dim()),
    );
    ui.add_space(12.0);
    settings_card(ui, |ui| {
        let folder = crate::downloads::folder().display().to_string();
        setting_row(ui, "Download folder", Some(&folder), |ui| {
            if pill(ui, "Change", None, false).clicked() {
                crate::downloads::pick_folder(ui.ctx());
            }
            ui.add_space(6.0);
            if pill(ui, "Open", Some(icon::FOLDER_OPEN), false).clicked() {
                crate::downloads::open_folder();
            }
        });
    });
}

/// Settings › Lyrics: the better-lyrics extension's options.
fn settings_lyrics(app: &mut App, ui: &mut Ui) {
    section_label(ui, "Lyrics", None);
    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Romanization",
            Some(
                "Japanese, Korean, Chinese, Cyrillic and other scripts in Latin letters. Timed with the lyrics when the source has it.",
            ),
            |ui| {
                toggle(ui, &mut app.show_roman, "Romanization");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Translation",
            Some(
                "Translated by Unison, or Google when it can't. Lyrics that ship their own translation use it.",
            ),
            |ui| {
                toggle(ui, &mut app.show_trans, "Translation");
            },
        );
        divider(ui);
        setting_row(ui, "Translate into", None, |ui| {
            let current = super::lyric_prefs::LANGUAGES
                .iter()
                .find(|(c, _)| *c == app.lyric_prefs.target)
                .map_or(app.lyric_prefs.target.as_str(), |(_, n)| n);
            let btn = dropdown_button(ui, current, 200.0, "Translate into");
            let just_opened = btn.clicked();
            egui::Popup::menu(&btn).show(|ui| {
                ui.set_width(200.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        for (code, name) in super::lyric_prefs::LANGUAGES {
                            let on = app.lyric_prefs.target == *code;
                            let row = option_row(ui, name, on);
                            if on && just_opened {
                                row.scroll_to_me(Some(egui::Align::Center));
                            }
                            if row.clicked() {
                                app.lyric_prefs.target = (*code).to_owned();
                                ui.close();
                            }
                        }
                        ui.add_space(4.0);
                    });
            });
        });
        divider(ui);
        setting_row(
            ui,
            "Text size",
            Some("Make the lyrics larger or smaller. Works on top of the theme's own size."),
            |ui| {
                let (min, max, step) = super::lyric_prefs::TEXT_SCALE;
                let v = &mut app.lyric_prefs.text_scale;
                if ui
                    .add_enabled(
                        *v < max - 0.01,
                        egui::Button::new("+").min_size(vec2(28.0, 26.0)),
                    )
                    .on_hover_text("Larger")
                    .clicked()
                {
                    *v = ((*v + step) * 10.0).round() / 10.0;
                }
                ui.label(
                    egui::RichText::new(format!("{:.0}%", *v * 100.0)).font(theme::semibold(13.0)),
                );
                if ui
                    .add_enabled(
                        *v > min + 0.01,
                        egui::Button::new("−").min_size(vec2(28.0, 26.0)),
                    )
                    .on_hover_text("Smaller")
                    .clicked()
                {
                    *v = ((*v - step) * 10.0).round() / 10.0;
                }
            },
        );
        divider(ui);
        // Offsets: seconds taken off the lyrics clock, as the extension's dock sets them.
        for (title, desc, which) in [
            (
                "Timing offset",
                "Shift all lyrics later (+) or earlier (−).",
                0,
            ),
            (
                "Word-synced trim",
                "Extra shift for syllable and word-synced lyrics.",
                1,
            ),
            ("Line-synced trim", "Extra shift for line-synced lyrics.", 2),
        ] {
            setting_row(ui, title, Some(desc), |ui| {
                let v = match which {
                    0 => &mut app.lyric_prefs.global_offset,
                    1 => &mut app.lyric_prefs.word_trim,
                    _ => &mut app.lyric_prefs.line_trim,
                };
                if ui
                    .add(egui::Button::new("+").min_size(vec2(28.0, 26.0)))
                    .on_hover_text("Later")
                    .clicked()
                {
                    *v = ((*v + 0.1) * 10.0).round() / 10.0;
                }
                ui.label(
                    egui::RichText::new(format!("{:+.1} s", *v).replace("+0.0", "0.0"))
                        .font(theme::semibold(13.0)),
                );
                if ui
                    .add(egui::Button::new("−").min_size(vec2(28.0, 26.0)))
                    .on_hover_text("Earlier")
                    .clicked()
                {
                    *v = ((*v - 0.1) * 10.0).round() / 10.0;
                }
            });
            divider(ui);
        }
        // Source order: the first enabled source with lyrics for a song is shown; the
        // lyrics toolbar can pick another for that song.
        setting_row(
            ui,
            "Lyrics sources",
            Some(
                "Tried in this order. Switch one off to skip it; the toolbar under the lyrics picks a different one for a single song.",
            ),
            |_| {},
        );
        let n = app.lyric_prefs.order.len();
        let mut swap: Option<(usize, usize)> = None;
        for i in 0..n {
            let (p, on) = app.lyric_prefs.order[i];
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
            let mut row = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            let mut enabled = on;
            if toggle(&mut row, &mut enabled, p.name()).changed() {
                app.lyric_prefs.order[i].1 = enabled;
            }
            row.add_space(10.0);
            let kind = match p.sync() {
                crate::lyrics::SyncKind::Syllable => "syllable",
                crate::lyrics::SyncKind::Word => "word",
                crate::lyrics::SyncKind::Line => "line",
                crate::lyrics::SyncKind::Unsynced => "plain",
            };
            row.label(
                egui::RichText::new(p.name())
                    .font(theme::semibold(13.5))
                    .color(if on { theme::text() } else { theme::text_dim() }),
            );
            row.label(
                egui::RichText::new(kind)
                    .font(theme::regular(12.0))
                    .color(theme::text_dim()),
            );
            row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(i + 1 < n, egui::Button::new("↓").min_size(vec2(28.0, 24.0)))
                    .on_hover_text("Lower")
                    .clicked()
                {
                    swap = Some((i, i + 1));
                }
                if ui
                    .add_enabled(i > 0, egui::Button::new("↑").min_size(vec2(28.0, 24.0)))
                    .on_hover_text("Higher")
                    .clicked()
                {
                    swap = Some((i, i - 1));
                }
            });
        }
        if let Some((a, b)) = swap {
            app.lyric_prefs.order.swap(a, b);
        }
        ui.add_space(6.0);
    });
}

/// Settings › Artist pages: the listener's own signature service.
fn settings_artists(app: &mut App, ui: &mut Ui) {
    section_label(ui, "Artist pages", None);
    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Signature service",
            Some(
                "A link to your own signature API. Artists get their handwritten signature, with “Signed by …” above it — beside About when Apple also letters them a wordmark; without a signature, their name is set in type.",
            ),
            |_| {},
        );
        divider(ui);
        ui.add_space(12.0);
        if super::text_field(
            ui,
            "Link",
            &mut app.signature_api,
            false,
            "https://your-signature-service.example",
        )
        .changed()
        {
            app.signature_reset();
        }
        ui.add_space(12.0);
    });
}

/// Settings › Appearance.
fn settings_appearance(app: &mut App, ui: &mut Ui) {
    section_label(ui, "Appearance", None);
    settings_card(ui, |ui| {
        let desc = if cfg!(windows) {
            "Light or dark pages. System follows Windows' app mode. Now playing stays dark, over the album art."
        } else {
            "Light or dark pages. System follows your system's setting. Now playing stays dark, over the album art."
        };
        let mut pick = None;
        setting_row(ui, "Mode", Some(desc), |ui| {
            let btn = dropdown_button(ui, app.appearance.label(), 160.0, "Mode");
            egui::Popup::menu(&btn).show(|ui| {
                ui.set_width(160.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for a in theme::Appearance::ALL {
                    if option_row(ui, a.label(), a == app.appearance).clicked() {
                        pick = Some(a);
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
        });
        if let Some(a) = pick {
            app.appearance = a;
        }

        divider(ui);

        setting_row(
            ui,
            "Background effect",
            Some("Keep the existing theme or use softly moving blurred artwork."),
            |ui| {
                let before = app.live_blur;

                let label = if app.live_blur {
                    "Live Blur"
                } else {
                    "Aurora / Theme"
                };

                egui::ComboBox::from_id_salt("commandztain-background-effect")
                    .selected_text(label)
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.live_blur, false, "Aurora / Theme");

                        ui.selectable_value(&mut app.live_blur, true, "Live Blur");
                    });

                if before != app.live_blur {
                    ui.ctx().request_repaint();
                }
            },
        );

        divider(ui);

        // COMMANDZTAIN_LG11_SURFACE_SELECTOR
        setting_row(
            ui,
            "Surface style",
            Some(
                "Choose Classic, Frosted Glass, Liquid Glass Standard or experimental Advanced (OpenGL).",
            ),
            |ui| {
                let before = if app.liquid_glass && app.liquid_glass_advanced {
                    3_u8
                } else if app.liquid_glass {
                    2_u8
                } else if app.frosted_glass {
                    1_u8
                } else {
                    0_u8
                };

                let mut mode = before;

                let label = match mode {
                    1 => "Frosted Glass",
                    2 => "Liquid Glass Standard",
                    3 => "Liquid Glass Advanced",
                    _ => "Classic",
                };

                egui::ComboBox::from_id_salt("commandztain-surface-style")
                    .selected_text(label)
                    .width(195.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut mode, 0, "Classic");

                        ui.selectable_value(&mut mode, 1, "Frosted Glass");

                        ui.selectable_value(&mut mode, 2, "Liquid Glass Standard");
                        ui.selectable_value(&mut mode, 3, "Liquid Glass Advanced (experimental)");
                    });

                app.frosted_glass = mode == 1;
                app.liquid_glass = mode >= 2;
                app.liquid_glass_advanced = mode == 3;
                if mode == 3 && (app.efficiency_visuals || !app.advanced_glass.available()) {
                    ui.small("Using Standard fallback (renderer or efficiency mode).");
                }

                if before != mode {
                    ui.ctx().request_repaint();
                }
            },
        );

        divider(ui);
        setting_row(
            ui,
            "Animated background",
            Some("The album art slowly drifts behind everything."),
            |ui| {
                toggle(ui, &mut app.anim_bg, "Animated background");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Pulse with the music",
            Some("The background swells with the beat."),
            |ui| {
                toggle(ui, &mut app.reactive_bg, "Pulse with the music");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Font",
            Some(
                "For the whole app and the lyrics. Any font installed on this PC works, e.g. one made for your language.",
            ),
            |ui| {
                if let Some(name) = font_picker(ui) {
                    theme::set_font_choice(&name);
                    app.chrome_applied = None;
                }
            },
        );
        divider(ui);
        let hidden = app.hidden_playlists.len();
        let desc = match hidden {
            0 => "Nothing hidden. Right-click a playlist in the sidebar to hide it from there.".to_owned(),
            1 => "1 playlist is hidden from the sidebar. Right-click a playlist there to hide or show it.".to_owned(),
            n => format!("{} playlists are hidden from the sidebar. Right-click a playlist there to hide or show it.", thousands(n as u64)),
        };
        setting_row(ui, "Hidden playlists", Some(&desc), |ui| {
            if hidden > 0 && pill(ui, "Show all", None, false).clicked() {
                app.hidden_playlists.clear();
            }
        });
    });
}

fn settings_canvas(app: &mut App, ui: &mut Ui) {
    section_label(ui, "Canvas & Visuals", None);
    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Canvas-style background",
            Some("Animated ambient gradients around the Now Playing artwork and controls."),
            |ui| {
                toggle(ui, &mut app.canvas_visuals, "Canvas visuals");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Reduce Canvas motion",
            Some("Keep Canvas colors static to reduce visual movement."),
            |ui| {
                toggle(ui, &mut app.canvas_reduce_motion, "Reduce Canvas motion");
            },
        );
        divider(ui);
        ui.label(
            egui::RichText::new(
                "Uses local ambient effects and existing artwork. Actual Spotify Canvas videos require supported access; no Spotify session cookie is needed."
            )
            .font(theme::regular(12.0))
            .color(theme::text_dim()),
        );
    });
}

/// Settings › Window.
fn settings_window(app: &mut App, ui: &mut Ui) {
    section_label(ui, "Window", None);
    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Theme-matched title bar",
            Some(
                "Tint the native Windows title bar using the current theme. Custom caption colors require Windows 11.",
            ),
            |ui| {
                toggle(ui, &mut app.themed_titlebar, "Theme-matched title bar");
            },
        );

        divider(ui);

        setting_row(
            ui,
            "Close to tray",
            Some(
                "Clicking × hides the window and keeps the music playing. Click the tray icon to bring it back, or right-click it to quit.",
            ),
            |ui| {
                toggle(ui, &mut app.close_to_tray, "Close to tray");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Collapse sidebar",
            Some(
                "Show only icons in the sidebar, for narrow windows. The menu button at its top does the same.",
            ),
            |ui| {
                toggle(ui, &mut app.sidebar_collapsed, "Collapse sidebar");
            },
        );
        divider(ui);
        let api = crate::renderer::api_name();
        let title = format!("Draw with {api}");
        let desc = format!(
            "Use {api} (wgpu) instead of OpenGL. It isn't faster for this app and takes about three times the memory; try it if OpenGL draws wrong on this PC. If {api} won't start, the app goes back to OpenGL."
        );
        setting_row(ui, &title, Some(&desc), |ui| {
            if toggle(ui, &mut app.wgpu_renderer, &title).changed() {
                use crate::renderer::Renderer;
                let r = if app.wgpu_renderer {
                    Renderer::Wgpu
                } else {
                    Renderer::OpenGl
                };
                if let Err(e) = crate::renderer::save(app.backend.data_dir(), r) {
                    log::warn!("renderer: couldn't save the setting: {e}");
                }
            }
        });
        if app.wgpu_renderer != (crate::renderer::active() == crate::renderer::Renderer::Wgpu) {
            divider(ui);
            let mut restart = false;
            setting_row(
                ui,
                "Restart to apply",
                Some("The app draws with the new renderer from the next start."),
                |ui| {
                    restart = pill(ui, "Restart now", None, true).clicked();
                },
            );
            if restart {
                app.restart(ui.ctx());
            }
        }
    });
}

/// Settings › Connections.
fn settings_connections(app: &mut App, ui: &mut Ui) {
    let mut discord_enabled = app.discord_enabled;
    section_label(ui, "Connections", None);
    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Discord",
            Some("Show what you're playing on your Discord profile."),
            |ui| {
                toggle(ui, &mut discord_enabled, "Discord");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Discord audio quality",
            Some("Include reported audio quality in your listening activity."),
            |ui| {
                toggle(ui, &mut app.discord_quality, "Discord audio quality");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Show paused activity",
            Some(
                "Keep the current track or video visible in Discord while paused. Off clears activity.",
            ),
            |ui| {
                toggle(
                    ui,
                    &mut app.discord_card.show_paused,
                    "Show paused activity",
                );
            },
        );
        divider(ui);
        // COMMANDZTAIN_DISCORD_SETTINGS_V1
        setting_row(
            ui,
            "Lead with the song",
            Some("Put the song or video title on the first line of the Discord card."),
            |ui| {
                toggle(ui, &mut app.discord_card.lead_song, "Lead with the song");
            },
        );
        divider(ui);
        setting_row(
            ui,
            "Customize the card",
            Some("Adjust the activity name and links. Music is Listening; video is Watching."),
            |ui| {
                toggle(ui, &mut app.discord_card.customize, "Customize the card");
            },
        );
        if app.discord_card.customize {
            divider(ui);
            setting_row(
                ui,
                "Activity name",
                Some("Shown after Listening to / Watching on in Discord."),
                |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut app.discord_card.name)
                            .desired_width(190.0)
                            .char_limit(64),
                    );
                },
            );
            divider(ui);
            setting_row(
                ui,
                "First button",
                Some("Listen on YouTube Music / Watch on YouTube."),
                |ui| {
                    toggle(ui, &mut app.discord_card.first_button, "First button");
                },
            );
            divider(ui);
            setting_row(
                ui,
                "Second button",
                Some(
                    "Get CommandZtain with the official releases URL, or Visit CommandZtain with a custom HTTPS link.",
                ),
                |ui| {
                    toggle(ui, &mut app.discord_card.second_button, "Second button");
                },
            );
            if app.discord_card.second_button {
                divider(ui);
                setting_row(
                    ui,
                    "CommandZtain link",
                    Some("Only HTTPS links are sent to Discord."),
                    |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut app.discord_card.second_url)
                                .desired_width(200.0),
                        );
                    },
                );
            }
        }
        divider(ui);
        setting_row(
            ui,
            "Discord status",
            Some("Online, Idle and Invisible are managed by Discord itself."),
            |ui| {
                ui.small("Discord-managed");
            },
        );
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!(
                "Card preview: {} on {}",
                if app.video_active {
                    "Watching"
                } else {
                    "Listening"
                },
                if app.discord_card.customize && !app.discord_card.name.trim().is_empty() {
                    app.discord_card.name.trim()
                } else {
                    "BitChord PC CommandZtain"
                }
            ))
            .weak(),
        );
        ui.add_space(6.0);
        let busy = app.lastfm_busy.load(Ordering::Relaxed);
        let desc = match &app.lastfm_user {
            Some(name) => format!("Scrobbling what you play to {name}'s profile."),
            None if busy => {
                "Allow BitChord on the Last.fm page that opened in your browser.".to_owned()
            }
            None => "Scrobble what you play to your Last.fm profile.".to_owned(),
        };
        let (mut connect, mut disconnect) = (false, false);
        setting_row(ui, "Last.fm", Some(&desc), |ui| {
            if app.lastfm_user.is_some() {
                disconnect = pill(ui, "Disconnect", None, false).clicked();
            } else if busy {
                ui.spinner();
            } else {
                connect = pill(ui, "Connect", None, false).clicked();
            }
        });
        if connect {
            app.lastfm_sign_in();
        }
        if disconnect {
            app.lastfm_sign_out();
        }
    });
    if discord_enabled != app.discord_enabled {
        app.set_discord_enabled(discord_enabled);
    }
}

/// Settings › Keyboard shortcuts.
// COMMANDZTAIN_V2_SHORTCUTS_SETTINGS: list only functional app-local bindings.
fn settings_shortcuts(ui: &mut Ui) {
    section_label(ui, "Keyboard shortcuts", None);
    settings_card(ui, |ui| {
        let keys: &[(&str, &[&str])] = &[
            ("Open Listen Together", &["Ctrl", "Shift", "J"]),
            ("Play / pause music", &["Space"]),
            ("Next / previous song", &["Ctrl", "→ / ←"]),
            ("Volume up / down", &["Ctrl", "↑ / ↓"]),
            ("Search", &["Ctrl", "F"]),
            ("Lyrics", &["L"]),
            ("Queue", &["Q"]),
            ("Full-screen lyrics (Now Playing)", &["F"]),
            ("Back / forward", &["Alt", "← / →"]),
            ("Close Now Playing", &["Esc"]),
            ("Mini player", &["Ctrl", "M"]),
            ("Go to Home / Videos / New", &["Ctrl", "1 / 2 / 3"]),
            (
                "Go to Library / Downloads / Settings",
                &["Ctrl", "4 / 5 / 6"],
            ),
            ("Open Radio", &["Ctrl", "7"]),
            ("Open Replay", &["Ctrl", "Shift", "R"]),
            ("Classic player layout", &["Ctrl", "Shift", "1"]),
            ("CommandZtain player layout", &["Ctrl", "Shift", "2"]),
            ("Immersive Blend layout", &["Ctrl", "Shift", "3"]),
            ("Minimal player layout", &["Ctrl", "Shift", "4"]),
            (
                "Cycle progress style (waveform enabled)",
                &["Ctrl", "Shift", "W"],
            ),
            ("Retry / upgrade music quality", &["Ctrl", "Shift", "U"]),
            ("Play / pause active video", &["Ctrl", "Shift", "Space"]),
            ("Next / previous video", &["Ctrl", "Shift", "→ / ←"]),
            ("Shuffle video queue", &["Ctrl", "Shift", "S"]),
            ("Toggle video autoplay", &["Ctrl", "Shift", "A"]),
            ("Song Info", &["Ctrl", "Shift", "I"]),
            ("Sleep timer: 30 min / cancel", &["Ctrl", "Shift", "T"]),
        ];
        for (i, (what, combo)) in keys.iter().enumerate() {
            if i > 0 {
                divider(ui);
            }
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
            settings_search_register(ui, &response, what, &combo.join(" + "), false);
            ui.painter().text(
                pos2(rect.left(), rect.center().y),
                Align2::LEFT_CENTER,
                *what,
                theme::regular(14.0),
                theme::text(),
            );
            let mut x = rect.right();
            for (j, k) in combo.iter().enumerate().rev() {
                x = keycap(ui, pos2(x, rect.center().y), k) - 6.0;
                if j > 0 {
                    let plus = ui.painter().text(
                        pos2(x, rect.center().y),
                        Align2::RIGHT_CENTER,
                        "+",
                        theme::regular(13.0),
                        theme::text_dim(),
                    );
                    x = plus.left() - 6.0;
                }
            }
        }
    });
}

/// Settings › Network: the proxy everything goes through, a connection test, and a
/// restart when the setting changed.
fn network(app: &mut App, ui: &mut Ui) {
    use crate::proxy::{self, Setting};
    let same = |a: &Setting, b: &Setting| std::mem::discriminant(a) == std::mem::discriminant(b);
    let mut pick = None;
    setting_row(
        ui,
        "Proxy",
        Some(
            "Send everything BitChord fetches through a proxy: songs, lyrics, sign-in and Listen together.",
        ),
        |ui| {
            let btn = dropdown_button(ui, app.proxy_mode.label(), 220.0, "Proxy");
            egui::Popup::menu(&btn).show(|ui| {
                ui.set_width(220.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for s in [
                    Setting::System,
                    Setting::Off,
                    Setting::Custom(String::new()),
                ] {
                    if option_row(ui, s.label(), same(&s, &app.proxy_mode)).clicked() {
                        pick = Some(s);
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
        },
    );
    if let Some(s) = pick {
        app.proxy_error = None;
        *app.proxy_test.lock().unwrap() = None;
        app.proxy_mode = s.clone();
        // System and Off take effect as picked; a custom address once it's saved.
        if !matches!(s, Setting::Custom(_)) {
            match proxy::save(app.backend.data_dir(), &s) {
                Ok(()) => app.proxy_saved = s,
                Err(e) => app.proxy_error = Some(format!("{e:#}")),
            }
        }
    }
    match &app.proxy_mode {
        Setting::System => {
            divider(ui);
            let desc = match proxy::system() {
                Some(p) => format!("Windows is set to use {}.", proxy::redact(&p)),
                None => {
                    "Windows isn't set to use a proxy, so BitChord connects directly.".to_owned()
                }
            };
            setting_row(ui, "Windows proxy", Some(&desc), |_| {});
        }
        Setting::Custom(_) => {
            divider(ui);
            ui.add_space(12.0);
            super::text_field(
                ui,
                "Address",
                &mut app.proxy_url,
                false,
                "http://127.0.0.1:8080 or socks5://user:pass@host:1080",
            );
            ui.add_space(10.0);
            let custom = Setting::Custom(app.proxy_url.trim().to_owned());
            let saved = app.proxy_saved == custom;
            let mut save = false;
            ui.horizontal(|ui| {
                save = pill(ui, if saved { "Saved" } else { "Save" }, None, !saved).clicked()
                    && !saved;
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "A password in the address is kept in Windows Credential Manager.",
                    )
                    .font(theme::regular(12.5))
                    .color(theme::text_dim()),
                );
            });
            if save {
                match proxy::save(app.backend.data_dir(), &custom) {
                    Ok(()) => {
                        app.proxy_saved = custom;
                        app.proxy_error = None;
                    }
                    Err(e) => app.proxy_error = Some(format!("{e:#}")),
                }
            }
            ui.add_space(12.0);
        }
        Setting::Off => {}
    }
    if let Some(e) = &app.proxy_error {
        ui.label(
            RichText::new(e)
                .font(theme::regular(12.5))
                .color(theme::RED),
        );
        ui.add_space(8.0);
    }
    divider(ui);
    let result = app.proxy_test.lock().unwrap().clone();
    let desc = match &result {
        Some(Some((_, msg))) => msg.clone(),
        Some(None) => "Checking…".to_owned(),
        None => "Checks that YouTube Music answers through this setting.".to_owned(),
    };
    setting_row(ui, "Test connection", Some(&desc), |ui| {
        if matches!(result, Some(None)) {
            ui.spinner();
        } else if pill(ui, "Test", None, false).clicked() {
            let s = match &app.proxy_mode {
                Setting::Custom(_) => Setting::Custom(app.proxy_url.trim().to_owned()),
                other => other.clone(),
            };
            let (slot, b) = (app.proxy_test.clone(), app.backend.clone());
            *slot.lock().unwrap() = Some(None);
            app.backend.spawn(async move {
                let out = match proxy::test(&s).await {
                    Ok(t) => (
                        true,
                        format!("Working: YouTube Music answered in {} ms.", t.as_millis()),
                    ),
                    Err(e) => (false, format!("Didn't connect: {e:#}")),
                };
                *slot.lock().unwrap() = Some(Some(out));
                b.wake();
            });
        }
    });
    if app.proxy_saved != *proxy::active() {
        divider(ui);
        let mut restart = false;
        setting_row(
            ui,
            "Restart to apply",
            Some("The new proxy setting is used from the next start."),
            |ui| {
                restart = pill(ui, "Restart now", None, true).clicked();
            },
        );
        if restart {
            app.restart(ui.ctx());
        }
    }
}

/// Paint `v` into `rect`, from the ICO entry that fits its size in physical pixels.
pub(super) fn paint_app_icon(ui: &Ui, v: &crate::appicon::Variant, rect: Rect) {
    let px = (rect.width() * ui.ctx().pixels_per_point()).ceil() as u32;
    let png = v.png(px);
    egui::Image::from_bytes(format!("bytes://app-icon/{}-{}.png", v.id, png.len()), png)
        .paint_at(ui, rect);
}

/// The font setting: the theme's own, a bundled face, or one installed on this PC.
/// Returns the new choice ("" for the theme's).
fn font_picker(ui: &mut Ui) -> Option<String> {
    let current = theme::font_choice();
    let btn = dropdown_button(
        ui,
        if current.is_empty() {
            "Theme's font"
        } else {
            &current
        },
        220.0,
        "Font",
    );
    let just_opened = btn.clicked();
    let mut picked = None;
    egui::Popup::menu(&btn).show(|ui| {
        ui.set_width(220.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::vertical()
            .max_height(360.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                let mut row = |ui: &mut Ui, label: &str, value: &str| {
                    let on = current.eq_ignore_ascii_case(value);
                    let r = option_row(ui, label, on);
                    if on && just_opened {
                        r.scroll_to_me(Some(egui::Align::Center));
                    }
                    if r.clicked() {
                        picked = Some(value.to_owned());
                        ui.close();
                    }
                };
                row(ui, "Theme's font", "");
                for name in theme::BUNDLED_FONTS {
                    row(ui, name, name);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("Installed on this PC")
                            .font(theme::semibold(12.0))
                            .color(theme::text_faint()),
                    );
                });
                ui.add_space(4.0);
                let ctx = ui.ctx().clone();
                match theme::installed_fonts(move || ctx.request_repaint()) {
                    Some(fonts) => {
                        for f in fonts {
                            row(ui, &f.name, &f.name);
                        }
                    }
                    None => {
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new("Looking for fonts…")
                                    .font(theme::regular(13.0))
                                    .color(theme::text_dim()),
                            );
                        });
                    }
                }
                ui.add_space(4.0);
            });
    });
    picked.filter(|p| *p != current)
}

const SYSTEM_DEFAULT: &str = "Windows default";

fn output_device_picker(app: &mut App, ui: &mut Ui) {
    let current = match &app.output_device {
        None => SYSTEM_DEFAULT.to_owned(),
        Some((id, name)) => match app.output_devices.iter().find(|d| d.id == *id) {
            Some(d) => d.name.clone(),
            None if app.output_devices.is_empty() => name.clone(),
            None => format!("{name} (not connected)"),
        },
    };
    let btn = dropdown_button(ui, &current, 210.0, "Output device");
    // Listed when opened, so a device that just connected shows up.
    if btn.clicked() || app.output_devices.is_empty() {
        app.output_devices = crate::audio::output_devices();
    }
    let mut pick: Option<Option<(String, String)>> = None;
    egui::Popup::menu(&btn).show(|ui| {
        ui.set_width(340.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                if option_row(ui, SYSTEM_DEFAULT, app.output_device.is_none()).clicked() {
                    pick = Some(None);
                    ui.close();
                }
                for d in &app.output_devices {
                    if option_row(
                        ui,
                        &d.name,
                        app.output_device
                            .as_ref()
                            .is_some_and(|(id, _)| *id == d.id),
                    )
                    .clicked()
                    {
                        pick = Some(Some((d.id.clone(), d.name.clone())));
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
    });
    if let Some(pick) = pick {
        app.audio.send(crate::audio::AudioCmd::SetDevice(
            pick.as_ref().map(|(id, _)| id.clone()),
        ));
        app.output_device = pick;
    }
}

/// A dropdown's closed state: the chosen value and a chevron on a glass pill.
fn dropdown_button(ui: &mut Ui, value: &str, width: f32, name: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
    let resp = widgets::named(resp, name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.12);
    ui.painter()
        .rect_filled(rect, 10.0, theme::glass(0.08 + 0.05 * h));
    widgets::text_at(
        ui,
        pos2(rect.left() + 14.0, rect.center().y - 9.0),
        value,
        theme::regular(14.0),
        theme::text(),
        rect.width() - 44.0,
    );
    let glyph = if open {
        theme::icon::CHEVRON_UP
    } else {
        theme::icon::CHEVRON_DOWN
    };
    widgets::icon_at(
        ui,
        pos2(rect.right() - 18.0, rect.center().y),
        glyph,
        15.0,
        theme::lerp_color(theme::text_dim(), theme::text(), h),
    );
    resp
}

/// A dropdown option: hover glass, and a check on the chosen one.
fn option_row(ui: &mut Ui, label: &str, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    let resp = widgets::named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 || selected {
        ui.painter().rect_filled(
            rect,
            8.0,
            theme::glass(0.05 * selected as u8 as f32 + 0.08 * h),
        );
    }
    let font = if selected {
        theme::semibold(14.0)
    } else {
        theme::regular(14.0)
    };
    widgets::text_at(
        ui,
        pos2(rect.left() + 12.0, rect.center().y - 9.0),
        label,
        font,
        theme::text(),
        rect.width() - 44.0,
    );
    if selected {
        widgets::icon_at(
            ui,
            pos2(rect.right() - 16.0, rect.center().y),
            theme::icon::CHECK,
            15.0,
            theme::text(),
        );
    }
    resp
}

/// 12345 -> "12,345".
pub(super) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Small heading above a settings card, with an optional value on the right.
pub(super) fn section_label(ui: &mut Ui, title: &str, value: Option<&str>) {
    ui.add_space(30.0);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    let keywords = match title {
        "Backup & Restore" => {
            "backup restore export import migrate migration preferences BitChord PC"
        }
        "Import" => "transfer Spotify playlist library",
        _ => "",
    };
    settings_search_register(ui, &response, title, keywords, true);
    ui.painter().text(
        pos2(rect.left() + 2.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        theme::bold(17.0),
        theme::text(),
    );
    if let Some(v) = value {
        ui.painter().text(
            pos2(rect.right() - 2.0, rect.center().y),
            Align2::RIGHT_CENTER,
            v,
            theme::semibold(13.0),
            theme::text_dim(),
        );
    }
    ui.add_space(10.0);
}

pub(super) fn settings_card(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let frosted = ui.ctx().data(|d| {
        d.get_temp::<bool>(egui::Id::new("commandztain-frosted-glass"))
            .unwrap_or(false)
    });

    let liquid = ui.ctx().data(|d| {
        d.get_temp::<bool>(egui::Id::new("commandztain-liquid-glass"))
            .unwrap_or(false)
    });

    let fill = if liquid {
        theme::glass(0.065)
    } else if frosted {
        theme::glass(0.14)
    } else {
        theme::glass(0.06)
    };

    let border = if liquid {
        theme::glass(0.30)
    } else if frosted {
        theme::glass(0.14)
    } else {
        theme::glass(0.05)
    };

    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, border))
        .corner_radius(theme::panel_radius())
        .inner_margin(egui::Margin::symmetric(20, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

/// A settings row: title and description on the left, the control on the right.
pub(super) fn setting_row(
    ui: &mut Ui,
    title: &str,
    desc: Option<&str>,
    control: impl FnOnce(&mut Ui),
) {
    let w = ui.available_width();
    let text_w = (w - 230.0).max(200.0);
    let title_g = widgets::galley(ui, title, theme::semibold(14.5), theme::text(), text_w);
    let desc_g = desc.map(|d| {
        widgets::galley_wrapped(ui, d, theme::regular(12.5), theme::text_dim(), text_w, 3)
    });
    let text_h = title_g.size().y + desc_g.as_ref().map_or(0.0, |g| g.size().y + 3.0);
    let h = (text_h + 26.0).max(58.0);
    let (rect, response) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let details = if title == "Hi-Res audio" {
        "Audio sources addons manifest quality Lossless FLAC Dolby Atmos"
    } else {
        desc.unwrap_or("")
    };
    settings_search_register(ui, &response, title, details, false);
    let fade = if ui.is_enabled() { 1.0 } else { 0.45 };
    let top = rect.center().y - text_h / 2.0;
    ui.painter().galley(
        pos2(rect.left(), top),
        title_g.clone(),
        theme::with_alpha(theme::text(), fade),
    );
    if let Some(g) = desc_g {
        ui.painter().galley(
            pos2(rect.left(), top + title_g.size().y + 3.0),
            g,
            theme::with_alpha(theme::text_dim(), fade),
        );
    }
    let ctl = Rect::from_min_max(pos2(rect.left() + text_w + 20.0, rect.top()), rect.max);
    let mut cui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(ctl)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    control(&mut cui);
}

pub(super) fn divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, theme::glass(0.07));
}

/// On/off switch tinted with the accent.
pub(super) fn toggle(ui: &mut Ui, on: &mut bool, name: &str) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(44.0, 26.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let value = *on;
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), value, name)
    });
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let t = theme::anim_bool(ui.ctx(), resp.id.with("t"), value, 0.16);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    let accent = ui
        .ctx()
        .data(|d| d.get_temp::<Color32>(egui::Id::unique("accent")))
        .unwrap_or(theme::RED);
    let fade = if ui.is_enabled() { 1.0 } else { 0.4 };
    let off = theme::glass(0.16 + 0.06 * h);
    ui.painter().rect_filled(
        rect,
        13.0,
        theme::with_alpha(theme::lerp_color(off, accent, t), fade),
    );
    let knob = pos2(
        egui::lerp(rect.left() + 13.0..=rect.right() - 13.0, t),
        rect.center().y,
    );
    ui.painter()
        .circle_filled(knob + vec2(0.0, 1.0), 10.0, theme::shade(0.25 * fade));
    ui.painter()
        .circle_filled(knob, 10.0, theme::with_alpha(Color32::WHITE, fade));
    resp
}

/// Whole seconds on a track like the volume slider's, with the ends labelled and the
/// value beside it: click or drag to set (scrolling over it scrolls the page).
fn seconds_slider(
    ui: &mut Ui,
    v: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    name: &str,
) -> egui::Response {
    let (lo, hi) = (*range.start(), *range.end());
    let label = |ui: &mut Ui, text: String, w: f32, font: egui::FontId, color: Color32| {
        let (rect, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
        let g = widgets::galley(ui, &text, font, color, w);
        ui.painter().galley(
            pos2(
                rect.right() - g.size().x,
                rect.center().y - g.size().y / 2.0,
            ),
            g,
            color,
        );
    };
    label(
        ui,
        format!("{v} s"),
        34.0,
        theme::semibold(13.0),
        theme::text(),
    );
    ui.add_space(6.0);
    label(
        ui,
        format!("{hi} s"),
        26.0,
        theme::regular(12.0),
        theme::text_dim(),
    );
    let (rect, mut resp) = ui.allocate_exact_size(vec2(170.0, 26.0), Sense::click_and_drag());
    label(
        ui,
        format!("{lo} s"),
        22.0,
        theme::regular(12.0),
        theme::text_dim(),
    );
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 16.0, 4.0));
    let old = *v;
    if let Some(p) = resp.interact_pointer_pos()
        && (resp.dragged() || resp.clicked())
    {
        let t = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
        *v = (lo as f32 + t * (hi - lo) as f32).round() as u32;
    }
    if *v != old {
        resp.mark_changed();
    }
    let value = *v;
    resp.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), value as f64, name));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(
        ui.ctx(),
        resp.id.with("h"),
        resp.hovered() || resp.dragged(),
        0.12,
    );
    let accent = ui
        .ctx()
        .data(|d| d.get_temp::<Color32>(egui::Id::unique("accent")))
        .unwrap_or(theme::RED);
    let t = (value - lo) as f32 / (hi - lo) as f32;
    let knob = pos2(
        egui::lerp(track.left()..=track.right(), t),
        track.center().y,
    );
    ui.painter().rect_filled(track, 2.0, theme::glass(0.15));
    ui.painter().rect_filled(
        Rect::from_min_max(track.min, pos2(knob.x, track.max.y)),
        2.0,
        accent,
    );
    ui.painter()
        .circle_filled(knob + vec2(0.0, 1.0), 7.0 + h, theme::shade(0.25));
    ui.painter().circle_filled(knob, 7.0 + h, Color32::WHITE);
    resp
}

/// Draw a key cap whose right edge is at `right`; returns its left edge.
fn keycap(ui: &Ui, right: egui::Pos2, key: &str) -> f32 {
    let g = widgets::galley(ui, key, theme::semibold(12.5), theme::text(), 200.0);
    let size = vec2((g.size().x + 18.0).max(30.0), 26.0);
    let rect = Rect::from_min_size(pos2(right.x - size.x, right.y - size.y / 2.0), size);
    ui.painter().rect_filled(rect, 7.0, theme::glass(0.08));
    ui.painter().rect_stroke(
        rect,
        7.0,
        egui::Stroke::new(1.0, theme::glass(0.12)),
        egui::StrokeKind::Inside,
    );
    ui.painter().rect_filled(
        Rect::from_min_max(
            pos2(rect.left() + 2.0, rect.bottom() - 2.0),
            pos2(rect.right() - 2.0, rect.bottom()),
        ),
        2.0,
        theme::shade(0.25),
    );
    ui.painter()
        .galley(rect.center() - g.size() / 2.0, g, theme::text());
    rect.left()
}

/// COMMANDZTAIN_PARITY_BUILD4_SETTINGS
fn settings_now_playing_customization(app: &mut App, ui: &mut Ui) {
    use super::nowplaying::WaveMode;

    #[cfg(windows)]
    {
        section_label(ui, "Window customization", None);

        settings_card(ui, |ui| {
            let configured = super::titlebar::window_style();

            let id = egui::Id::new("commandztain-window-controls-choice");

            let mut style = ui.ctx().data(|d| {
                d.get_temp::<super::titlebar::WindowStyle>(id)
                    .unwrap_or(configured)
            });

            setting_row(
                ui,
                "Window controls style",
                Some("Choose native, separate or integrated window controls. Requires restart."),
                |ui| {
                    egui::ComboBox::from_id_salt(id)
                        .selected_text(style.label())
                        .width(195.0)
                        .show_ui(ui, |ui| {
                            for option in super::titlebar::WindowStyle::ALL {
                                ui.selectable_value(&mut style, option, option.label());
                            }
                        });
                },
            );

            ui.ctx().data_mut(|d| {
                d.insert_temp(id, style);
            });

            if style != configured {
                divider(ui);

                if ui.button("Apply & Restart").clicked() {
                    match super::titlebar::save_window_style(style) {
                        Ok(()) => app.restart(ui.ctx()),

                        Err(error) => {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Could not save window style: {error}"
                                ))
                                .color(egui::Color32::LIGHT_RED),
                            );
                        }
                    }
                }
            }

            if std::env::var_os("YTM_NATIVE_TITLEBAR").is_some() {
                ui.label("Native title bar recovery override is active.");
            }
        });
    }

    section_label(ui, "Performance", None);

    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Performance profile",
            Some("Efficiency reduces decorative rendering. Audio quality remains unchanged."),
            |ui| {
                let label = if app.efficiency_visuals {
                    "Efficiency"
                } else {
                    "Balanced"
                };

                egui::ComboBox::from_id_salt("commandztain-performance-profile")
                    .selected_text(label)
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.efficiency_visuals, false, "Balanced");

                        ui.selectable_value(&mut app.efficiency_visuals, true, "Efficiency");
                    });
            },
        );
    });

    section_label(ui, "Now Playing", None);

    settings_card(ui, |ui| {
        setting_row(
            ui,
            "Playback controls size",
            Some("Compact transport controls with usable mouse targets."),
            |ui| {
                let label = if app.compact_controls {
                    "Compact"
                } else {
                    "Standard"
                };

                egui::ComboBox::from_id_salt("commandztain-controls-size")
                    .selected_text(label)
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.compact_controls, false, "Standard");

                        ui.selectable_value(&mut app.compact_controls, true, "Compact");
                    });
            },
        );

        divider(ui);
        // COMMANDZTAIN_V251_BUILD1_PILL_SETTINGS
        setting_row(
            ui,
            "Playback pill size",
            Some(
                "Adjust the height of the bottom music player. \
                 Video controls retain their standard size.",
            ),
            |ui| {
                let label = match app.player_pill_size {
                    1 => "Compact",
                    2 => "Ultra Compact",
                    _ => "Standard",
                };

                egui::ComboBox::from_id_salt("commandztain-player-pill-size")
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.player_pill_size, 0, "Standard");

                        ui.selectable_value(&mut app.player_pill_size, 1, "Compact");

                        ui.selectable_value(&mut app.player_pill_size, 2, "Ultra Compact");
                    });
            },
        );

        divider(ui);

        // COMMANDZTAIN_LG32C_UNIFIED_LAYOUT
        setting_row(
            ui,
            "Player layout",
            Some("Choose Classic, CommandZtain, Immersive Blend or a minimal card-free player."),
            |ui| {
                // Preserve existing saved preferences.
                let before = if app.np_immersive_blend {
                    2_u8
                } else if app.np_classic_layout {
                    0_u8
                } else if app.np_minimal_card {
                    3_u8
                } else {
                    1_u8
                };

                let mut layout = before;

                let label = match layout {
                    0 => "Classic",
                    2 => "Immersive Blend",
                    3 => "Minimal",
                    _ => "CommandZtain",
                };

                egui::ComboBox::from_id_salt("commandztain-player-layout")
                    .selected_text(label)
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut layout, 0, "Classic");

                        ui.selectable_value(&mut layout, 1, "CommandZtain");

                        ui.selectable_value(&mut layout, 2, "Immersive Blend");

                        ui.selectable_value(&mut layout, 3, "Minimal");
                    });

                if before != layout {
                    app.np_classic_layout = layout == 0;
                    app.np_immersive_blend = layout == 2;
                    app.np_minimal_card = layout == 3;

                    ui.ctx().request_repaint();
                }
            },
        );

        divider(ui);

        setting_row(
            ui,
            "Show waveform mode controls",
            Some(
                "Show BAR, LIVE and SEEK in Now Playing. Turn off to use the normal seek bar; your previous waveform choice is remembered.",
            ),
            |ui| {
                if toggle(ui, &mut app.np_wave_controls, "Show waveform mode controls").changed() {
                    app.seek_drag = None;
                    ui.ctx().request_repaint();
                }
            },
        );
        divider(ui);

        setting_row(
            ui,
            "Progress indicator",
            Some("Choose a traditional seek bar, live audio visualization or seekable waveform."),
            |ui| {
                let before = app.wave_mode;

                let label = match before {
                    WaveMode::Standard => "Standard bar",
                    WaveMode::Live => "LIVE waveform",
                    WaveMode::Seekable => "SEEK waveform",
                };

                egui::ComboBox::from_id_salt("commandztain-progress-style")
                    .selected_text(label)
                    .width(155.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.wave_mode, WaveMode::Standard, "Standard bar");

                        ui.selectable_value(&mut app.wave_mode, WaveMode::Live, "LIVE waveform");

                        ui.selectable_value(
                            &mut app.wave_mode,
                            WaveMode::Seekable,
                            "SEEK waveform",
                        );
                    });

                if before != app.wave_mode {
                    app.seek_drag = None;
                    ui.ctx().request_repaint();
                }
            },
        );

        divider(ui);

        setting_row(
            ui,
            "Reset player appearance",
            Some("Restore CommandZtain's default player preferences."),
            |ui| {
                if ui.button("Reset").clicked() {
                    app.np_classic_layout = false;
                    app.np_immersive_blend = false;
                    app.np_minimal_card = false;
                    app.player_pill_size = 0;
                    app.compact_controls = false;
                    app.wave_mode = WaveMode::Live;
                    app.np_wave_controls = true;
                    app.seek_drag = None;

                    ui.ctx().request_repaint();
                }
            },
        );
    });
}

/// Match every search token, regardless of capitalization.
fn library_query_matches(query: &str, searchable: &str) -> bool {
    let query = query.to_lowercase();
    let searchable = searchable.to_lowercase();

    query
        .split_whitespace()
        .all(|word| searchable.contains(word))
}

/// Search title, artists and album.
fn library_track_matches(track: &Track, query: &str) -> bool {
    let album = track.album.as_ref().map(|a| a.name.as_str()).unwrap_or("");

    let text = format!("{} {} {}", track.title, track.artist_line(), album,);

    library_query_matches(query, &text)
}

/// Search a library card's title, subtitle and artist links.
fn library_card_matches(card: &Card, query: &str) -> bool {
    let artists = card
        .links
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    library_query_matches(
        query,
        &format!("{} {} {}", card.title, card.subtitle, artists,),
    )
}

/// Filter local Library data without sending a search request.
fn library_search_results(app: &mut App, ui: &mut Ui, tab: LibTab, now: f64, query: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Library results for: {}", query.trim(),))
                .font(theme::regular(13.0))
                .color(theme::text_dim()),
        );

        if ui.button("Clear search").clicked() {
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new("commandztain-library-search"), String::new());
            });

            app.selection.clear();
            ui.ctx().request_repaint();
        }
    });

    ui.add_space(10.0);

    // Playlist and album cards.
    if matches!(tab, LibTab::Playlists | LibTab::Albums) {
        let cards: Option<&[Card]> = match tab {
            LibTab::Playlists => app
                .library
                .as_ref()
                .map(|l| l.playlists.as_slice())
                .or(app.sidebar_cache.as_deref()),

            LibTab::Albums => app.library.as_ref().map(|l| l.albums.as_slice()),

            _ => None,
        };

        let Some(cards) = cards else {
            placeholder(app, ui, now, 2, CARD);
            return;
        };

        let total = cards.len();

        let filtered: Vec<Card> = cards
            .iter()
            .filter(|c| library_card_matches(c, query))
            .cloned()
            .collect();

        ui.label(
            RichText::new(format!("{} of {} results", filtered.len(), total,))
                .color(theme::text_dim()),
        );

        ui.add_space(10.0);

        if filtered.is_empty() {
            ui.label("No matching library items");
            return;
        }

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(20.0, 22.0);

            for item in &filtered {
                card(ui, item, CARD, false, &mut app.actions);
            }
        });

        return;
    }

    // Liked songs, history and uploads.
    let tracks: Option<&[Track]> = match tab {
        LibTab::Songs => app
            .opened(super::LIKED_MUSIC)
            .map(|o| o.c.tracks.as_slice()),

        LibTab::History => app.history.as_deref(),

        LibTab::Uploads => app.uploads.as_deref(),

        _ => None,
    };

    let Some(tracks) = tracks else {
        placeholder(app, ui, now, 1, 48.0);
        return;
    };

    let total = tracks.len();

    let filtered: Vec<Track> = tracks
        .iter()
        .filter(|t| library_track_matches(t, query))
        .cloned()
        .collect();

    ui.label(
        RichText::new(format!("{} of {} songs", filtered.len(), total,)).color(theme::text_dim()),
    );

    ui.add_space(10.0);

    if filtered.is_empty() {
        ui.label("No matching songs");
        return;
    }

    ui.horizontal(|ui| {
        if pill(ui, "Play", Some(icon::PLAY), true).clicked() {
            app.actions.push(Action::Play(filtered.clone(), 0));
        }

        if pill(ui, "Shuffle", Some(icon::SHUFFLE), false).clicked() {
            let mut shuffled = filtered.clone();

            super::shuffle(&mut shuffled);

            app.actions.push(Action::Play(shuffled, 0));
        }
    });

    ui.add_space(12.0);

    let rows = Rows::new(app, now);

    // Use the existing virtualized rows, without
    // the original collection's index-based selection.
    widgets::visible_rows(ui, filtered.len(), |ui, i| {
        let track = &filtered[i];

        let options = rows.opts(&app.liked, track, None, true);

        if track_row(ui, track, &options, &mut app.actions).clicked() {
            app.actions.push(Action::Play(filtered.clone(), i));
        }
    });

    // Results expand as the existing liked-song
    // loader receives additional pages.
    if tab == LibTab::Songs && app.receiving(super::LIKED_MUSIC) {
        widgets::skeleton_rows(ui, now, 3);
    }
}

#[cfg(test)]
mod commandztain_build7_search_tests {
    use super::*;

    #[test]
    fn search_is_case_insensitive() {
        assert!(library_query_matches("DNANDA", "Bola Mata Sayu dnanda",));
    }

    #[test]
    fn search_matches_multiple_words() {
        assert!(library_query_matches(
            "mata dnanda",
            "Bola Mata Sayu DNANDA",
        ));
    }

    #[test]
    fn search_rejects_nonmatching_words() {
        assert!(!library_query_matches(
            "mata clarx",
            "Bola Mata Sayu DNANDA",
        ));
    }

    #[test]
    fn search_supports_unicode() {
        assert!(library_query_matches("初音ミク", "Hatsune Miku 初音ミク",));
    }

    #[test]
    fn empty_query_matches_everything() {
        assert!(library_query_matches("   ", "Any song",));
    }
}

/// COMMANDZTAIN_BUILD71_OFFLINE_UI
fn liked_cache_controls(app: &mut App, ui: &mut Ui) {
    let loading = app.lists.loading(super::LIKED_MUSIC);

    let available = app.opened(super::LIKED_MUSIC).is_some();

    let total = app
        .opened(super::LIKED_MUSIC)
        .map_or(0, |o| o.c.tracks.len());

    // Avoid rescanning files on every rendered frame.
    let count_id = egui::Id::new("commandztain-liked-local-count");

    let now = std::time::Instant::now();
    let epoch = app.backend.api().epoch();

    let previous = ui
        .ctx()
        .data(|d| d.get_temp::<(u64, usize, std::time::Instant, usize)>(count_id));

    let downloaded = match previous {
        Some((e, n, at, count))
            if e == epoch
                && n == total
                && now.saturating_duration_since(at) < std::time::Duration::from_secs(3) =>
        {
            count
        }

        _ => {
            let count = app.opened(super::LIKED_MUSIC).map_or(0, |o| {
                o.c.tracks
                    .iter()
                    .filter(|track| crate::downloads::local_liked_track(track).is_some())
                    .count()
            });

            ui.ctx().data_mut(|d| {
                d.insert_temp(count_id, (epoch, total, now, count));
            });

            count
        }
    };

    ui.ctx()
        .request_repaint_after(std::time::Duration::from_secs(3));

    let (status, color) = if loading {
        ("Synchronizing liked songs...", theme::text_dim())
    } else if app.liked_cache_restored {
        (
            "Showing saved liked songs",
            egui::Color32::from_rgb(220, 170, 90),
        )
    } else if available {
        (
            "Library synchronized",
            egui::Color32::from_rgb(90, 185, 135),
        )
    } else {
        ("Liked songs not synchronized yet", theme::text_dim())
    };

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(status)
                .font(theme::regular(13.0))
                .color(color),
        );

        if loading {
            ui.spinner();
        } else if ui.button("Refresh").clicked() {
            app.request_liked(false);
        }
    });

    if let Some(saved_at) = app.liked_cache_saved_at {
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let age = wall.saturating_sub(saved_at);

        let last_sync = if age < 60 {
            "just now".to_owned()
        } else if age < 3600 {
            format!("{} min ago", age / 60)
        } else if age < 86400 {
            format!("{} hr ago", age / 3600)
        } else {
            format!("{} day(s) ago", age / 86400)
        };

        ui.label(
            RichText::new(format!("Last saved: {last_sync}"))
                .font(theme::regular(12.5))
                .color(theme::text_dim()),
        );
    }

    if available {
        ui.label(
            RichText::new(format!("{total} songs | {downloaded} downloaded"))
                .font(theme::regular(13.0))
                .color(theme::text_dim()),
        );

        if app.liked_cache_restored {
            ui.label(
                RichText::new("Online refresh pending. Downloaded songs can play locally.")
                    .font(theme::regular(12.5))
                    .color(theme::text_dim()),
            );
        }

        ui.add_space(6.0);

        if pill(ui, "Play downloaded likes", Some(icon::DOWNLOAD), false).clicked() {
            // Check the real files again when pressed.
            let tracks: Vec<Track> = app
                .opened(super::LIKED_MUSIC)
                .map(|o| {
                    o.c.tracks
                        .iter()
                        .filter_map(crate::downloads::local_liked_track)
                        .collect()
                })
                .unwrap_or_default();

            if tracks.is_empty() {
                app.toast("No downloaded liked songs available");
            } else {
                app.actions.push(Action::Play(tracks, 0));
            }
        }
    }

    ui.add_space(12.0);
}

/// COMMANDZTAIN_LG31_VIDEO_THUMB
fn liquid_video_thumbnail(ui: &mut Ui, url: &str, size: egui::Vec2, duration: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());

    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);

    if ui.is_rect_visible(rect) {
        let radius = 12.0_f32.min(rect.height() / 2.0);

        ui.painter().rect_filled(rect, radius, theme::glass(0.08));

        widgets::paint_remote(
            ui,
            url,
            rect,
            radius,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );

        widgets::liquid_edge(ui, rect, radius, 0.20);

        if !duration.is_empty() {
            let badge = egui::Rect::from_min_size(
                egui::pos2(rect.right() - 51.0, rect.bottom() - 25.0),
                egui::vec2(45.0, 19.0),
            );

            ui.painter()
                .rect_filled(badge, 7.0, egui::Color32::from_black_alpha(190));

            ui.painter().text(
                badge.center(),
                egui::Align2::CENTER_CENTER,
                duration,
                theme::semibold(11.0),
                egui::Color32::WHITE,
            );
        }
    }

    response.clicked()
}
