//! Now-playing overlay: big art + synced lyrics / up next, over the full-strength
//! animated background. The lyrics themselves are drawn by `karaoke` (a port of the
//! better-lyrics renderer); this adds their toolbar and the plain-text fallback.

use egui::{Color32, Rect, Sense, Ui, Vec2, pos2, vec2};

use super::widgets::{self, icon_button, named, text_at};
use super::{Action, App, NpTab, Repeat, karaoke};
use crate::lyrics::{Lyrics, Provider, Sync, SyncKind};
use crate::shader::Params;
use crate::theme::{self, icon};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// COMMANDZTAIN_PARITY_BUILD4_APPEARANCE
pub(super) enum WaveMode {
    Live,
    Seekable,
    Standard,
}

#[derive(Clone, Default)]
struct ObservedWave {
    generation: u64,
    peaks: Vec<f32>,
}
/// CZ_VIDEO_ART_SYNC_V1
/// A music video uses the thumbnail of its own YouTube video ID.
/// Ordinary music continues using its existing album artwork.
fn np_video_thumbnail_id(track: &crate::model::Track) -> Option<&str> {
    let id = track.id.trim();

    let valid_id = id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');

    if !valid_id {
        return None;
    }

    let title = track.title.to_ascii_lowercase();

    let is_video =
        track.music_video || title.contains("lyric video") || title.contains("music video");

    is_video.then_some(id)
}

fn np_visual_thumbs(track: &crate::model::Track) -> std::borrow::Cow<'_, [crate::model::Thumb]> {
    if let Some(id) = np_video_thumbnail_id(track) {
        let thumb = crate::model::Thumb {
            url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
            width: 480,
            height: 360,
        };

        std::borrow::Cow::Owned(vec![thumb])
    } else {
        std::borrow::Cow::Borrowed(track.thumbs.as_slice())
    }
}
// COMMANDZTAIN_V251_BUILD5A_PLAYER_TRANSITION
const SLIDE_OPEN_SECS: f64 = 0.32;
const SLIDE_CLOSE_SECS: f64 = 0.28;

#[derive(Clone, Copy)]
struct PlayerSlide {
    from: f32,
    target: f32,
    started: f64,
}

impl PlayerSlide {
    fn at(self, now: f64) -> f32 {
        let duration = if self.target >= self.from {
            SLIDE_OPEN_SECS
        } else {
            SLIDE_CLOSE_SECS
        };
        let x = ((now - self.started) / duration).clamp(0.0, 1.0) as f32;
        if x >= 1.0 {
            return self.target;
        }
        // Smoothstep gives the opening, closing and cancelled swipe a soft landing.
        let eased = x * x * (3.0 - 2.0 * x);
        self.from + (self.target - self.from) * eased
    }

    fn retarget(&mut self, target: f32, now: f64) {
        if self.target != target {
            *self = Self {
                from: self.at(now),
                target,
                started: now,
            };
        }
    }
}

fn slide_id() -> egui::Id {
    egui::Id::unique("cz-build5a-player-slide")
}

fn swipe_position_id() -> egui::Id {
    egui::Id::unique("cz-build5a-swipe-position")
}

// COMMANDZTAIN_BUILD5A1: the chevron and player surface share one drag owner.
#[derive(Clone, Copy)]
struct DismissGesture {
    owner: egui::Id,
    origin: egui::Pos2,
    start: f32,
}

fn dismiss_gesture_id() -> egui::Id {
    egui::Id::unique("cz-build5a1-dismiss-gesture")
}

/// Sample once per UI pass, before layout decides whether the pages are covered.
pub(super) fn transition_progress(app: &App, ctx: &egui::Context, now: f64) -> f32 {
    let open = app.np_open && app.current().is_some();
    let target = if open { 1.0 } else { 0.0 };
    let pointer_active = ctx.input(|i| {
        i.pointer.primary_down() || i.pointer.button_released(egui::PointerButton::Primary)
    });
    let value = ctx.data_mut(|d| {
        let mut slide = d
            .get_temp::<PlayerSlide>(slide_id())
            .unwrap_or(PlayerSlide {
                from: target,
                target,
                started: now,
            });
        if !open || !pointer_active {
            d.remove::<f32>(swipe_position_id());
            d.remove::<DismissGesture>(dismiss_gesture_id());
        }
        if let Some(position) = d.get_temp::<f32>(swipe_position_id()) {
            // The active gesture owns the drag; release animates from here.
            slide = PlayerSlide {
                from: position,
                target: position,
                started: now,
            };
        } else {
            slide.retarget(target, now);
        }
        let value = slide.at(now).clamp(0.0, 1.0);
        d.insert_temp(slide_id(), slide);
        value
    });
    if value != target {
        ctx.request_repaint();
    }
    value
}

fn swipe_position(start: f32, delta: Vec2, height: f32) -> f32 {
    // Horizontal or upward movement never pulls the player off the screen.
    if delta.y <= 0.0 || delta.y < delta.x.abs() * 1.5 {
        return start;
    }
    // Keep the handle reachable during long drags. Release completes the slide.
    (start - delta.y / height.max(1.0)).max(start.min(0.35))
}

pub fn overlay(app: &mut App, ctx: &egui::Context, now: f64, t: f32) {
    use crate::preset::BgMode;
    if t <= 0.001 {
        return;
    }
    let screen = super::titlebar::content_screen(ctx);
    // The player brings its own transport, so it takes the whole window: the capsule
    // under it belongs to the pages it covers.
    let full = screen;
    let rect = full.translate(vec2(0.0, full.height() * (1.0 - t)));
    let look = app.look();
    let b = &look.background;
    egui::Area::new(egui::Id::unique("now-playing"))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .movable(false)
        .constrain(false)
        .show(ctx, |ui| {
            // Only paint/interact inside the visible viewport, not the part sliding
            // below it. Disable area constraints so the slide is not pinned in place.
            ui.set_clip_rect(ui.clip_rect().intersect(screen));
            // Register the background before its child widgets, so seek bars,
            // sliders and other drag targets above it keep their own interactions.
            // This also swallows input from the page underneath.
            let surface = ui.allocate_rect(rect, Sense::click_and_drag());
            // The player owns background gestures, including its blank header.
            let painter = ui.painter_at(rect);
            let art = matches!(b.mode, BgMode::Kawarp | BgMode::CoverStatic);
            if let Some(bg) = app.bg.as_ref().filter(|_| app.live_blur) {
                painter.rect_filled(rect, 0.0, look.solid());

                let blend = theme::ease_in_out(((now - app.art_changed) / 1.4) as f32);

                let level = if app.reactive_bg && app.playing() {
                    app.audio.status.level() * b.reactive
                } else {
                    0.0
                };

                bg.paint(
                    &painter,
                    rect,
                    super::shell::live_blur_params(app, blend, b.np_dim, level),
                );

                if blend < 1.0 || (app.anim_bg && app.playing()) {
                    ctx.request_repaint_after(std::time::Duration::from_millis(33));
                }
            } else if b.mode == BgMode::CoverFullbleed {
                // The cover itself fills the screen behind a scrim. With the lyrics-only
                // layout on a wide window it fills the height on the left instead and
                // fades out toward the lyrics (reCover).
                let solid = look.solid();
                painter.rect_filled(rect, 0.0, solid);
                if let Some(track) = app.shown() {
                    let side_by_side = look.cover.layout == crate::preset::Layout::LyricsOnly
                        && rect.width() >= 900.0;
                    let area = if side_by_side {
                        Rect::from_min_size(rect.min, Vec2::splat(rect.height()))
                    } else {
                        rect
                    };
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
                    child.set_clip_rect(area);
                    widgets::paint_cover_fill(
                        &child,
                        area,
                        np_visual_thumbs(&track).as_ref(),
                        Color32::from_gray((b.np_dim.clamp(0.0, 1.0) * 255.0) as u8),
                    );
                    if side_by_side {
                        let fade = Rect::from_min_max(
                            pos2(area.center().x - area.width() * 0.1, area.top()),
                            area.max,
                        );
                        super::shell::hgradient(&painter, fade, Color32::TRANSPARENT, solid);
                    }
                }
            } else if let Some(bg) = app.bg.as_ref().filter(|_| art) {
                let blend = theme::ease_in_out(((now - app.art_changed) / 1.4) as f32);
                let level = if app.reactive_bg && app.playing() {
                    app.audio.status.level() * b.reactive
                } else {
                    0.0
                };
                bg.paint(
                    &painter,
                    rect,
                    Params {
                        time: app.bg_time as f32,
                        blend,
                        intensity: if b.mode == BgMode::CoverStatic {
                            0.0
                        } else {
                            b.intensity
                        },
                        saturation: b.saturation,
                        dim: b.np_dim,
                        scale: b.scale + level.min(0.5) * 0.12,
                    },
                );
            } else if b.mode == BgMode::Solid {
                painter.rect_filled(rect, 0.0, look.solid());
            } else {
                painter.rect_filled(
                    rect,
                    0.0,
                    theme::lerp_color(theme::bg(), app.accent_color(), 0.25),
                );
            }
            let k = b.scrim / 0.3;
            super::shell::vgradient(
                ui.painter(),
                rect,
                theme::shade((0.18 * k).min(0.95)),
                theme::shade((0.42 * k).min(0.95)),
            );
            let mut child =
                ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(32.0, 20.0))));
            let header_drag = body(app, &mut child, now, t);
            // Start only on the fully opened player. The blank header is now
            // part of the gesture surface; the header controls remain excluded.
            // Once captured, a drag follows the pointer outside its start area.
            let start_here = t >= 0.999
                && ctx.input(|i| {
                    i.pointer
                        .press_origin()
                        .is_some_and(|p| surface_swipe_origin(rect, screen, header_drag, p))
                });
            if track_dismiss_drag(ctx, &surface, t, app.np_open, start_here) {
                close_player(app, ctx);
            }
        });
}

fn body(app: &mut App, ui: &mut Ui, now: f64, progress: f32) -> Option<Rect> {
    use crate::preset::{Layout, Side};
    // An Automix handoff keeps the outgoing song here until the next one is the louder
    // of the two (see `MixFrom`): its track, seek line and lyrics lag the queue's switch.
    let hold = app
        .mix_hold()
        .map(|h| (h.total, h.mix, app.mix_hold_pos(h)));
    let Some(track) = app.current().cloned() else {
        return None;
    };
    let track = match &hold {
        Some(_) => app.shown().cloned().unwrap_or(track),
        None => track,
    };
    let heard = if hold.is_some() {
        track.clone()
    } else {
        app.playing_track()
            .cloned()
            .unwrap_or_else(|| track.clone())
    };
    let look = app.look();
    let cs = &look.cover;
    let area = ui.max_rect();
    let no_lyrics = app.no_lyrics();
    // The content is this area less its margins: a cover column beside the panel needs
    // 860 points, and below that the cover gives way to the panel.
    let narrow = area.width() - 64.0 < 860.0;
    // Header: on the window buttons' line, when the app draws them.
    let lift = 20.0 - f32::from(super::titlebar::top_margin(20, 44.0));
    let header = Rect::from_min_size(
        area.min - vec2(0.0, if app.fullscreen { 0.0 } else { lift }),
        vec2(area.width(), 44.0),
    );
    let mut hui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(header)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    // COMMANDZTAIN_V251_BUILD21_PLAYER_HEADER
    // The fullscreen music header stays inside the overlay, using its own glass
    // surface. The selected window-control style is preserved.
    if app.fullscreen {
        super::titlebar::paint_fullscreen_player_header(&hui, header);
    }

    // COMMANDZTAIN_BUILD5A2: no native window drag in the player header.
    // Windows would restore a maximized window instead of dismissing the player.

    super::titlebar::player_integrated_traffic(&mut hui);

    // COMMANDZTAIN_V251_BUILD2_PLAYER_HEADER
    // Fullscreen Traffic Lights share the player's
    // existing header, without native window dragging.
    if super::titlebar::fullscreen_traffic(app, &mut hui) {
        return None;
    }

    // The player's own close, top left; the window buttons keep the top right.
    if swipe_dismiss_button(&mut hui, progress, app.np_open) && app.np_open {
        close_player(app, ui.ctx());
    }
    let left_clear = hui.available_rect_before_wrap().left();
    let right_clear = hui
        .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(super::titlebar::right_gap(ui.ctx(), ui.max_rect(), 0.0));

            // Windows controls occupy the rightmost
            // part of the existing Now Playing header.
            super::titlebar::player_integrated_windows(app, ui);
            // Its actions (like, download, share…) are for what's heard: a song version
            // standing in for the music video. It lives beside the star under the cover;
            // only when the cover column is hidden (a narrow window showing lyrics) does
            // it stay up here.
            let cover_hidden = (narrow || cs.layout == Layout::LyricsOnly)
                && app.np_tab != NpTab::Art
                && !no_lyrics;
            if cover_hidden {
                let (alarm_rect, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
                sleep_alarm_button(app, ui, alarm_rect);
                let (r, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
                options_menu(
                    app,
                    ui,
                    r,
                    &heard,
                    app.np_tab == NpTab::Lyrics && !no_lyrics,
                );
            }
            ui.available_rect_before_wrap().right()
        })
        .inner;
    // Use the remaining space between the actual left and right control groups,
    // rather than hard-coded widths that fail with different control styles.
    let header_drag = blank_header_drag_rect(header, left_clear, right_clear, area.top() - 20.0);

    let content = Rect::from_min_max(pos2(area.left(), header.bottom() + 12.0), area.max);
    // The side panel (lyrics / up next) slides in and out when its chip is toggled.
    // A song without lyrics shows just the artwork, with no transition.
    let last_id = egui::Id::unique("np-last-panel");
    let panel_tab = if app.np_tab == NpTab::Art {
        ui.ctx()
            .data(|d| d.get_temp(last_id))
            .unwrap_or(NpTab::Lyrics)
    } else {
        ui.ctx().data_mut(|d| d.insert_temp(last_id, app.np_tab));
        app.np_tab
    };
    // Linear 0..1 over the transition; each part eases its own slice of it.
    let shown = ui.ctx().animate_bool_with_time(
        egui::Id::unique("np-panel"),
        app.np_tab != NpTab::Art,
        0.6 * theme::SPEED,
    );
    if shown > 0.0 && shown < 1.0 {
        // Every frame while sliding, not the now-playing view's usual 30 fps.
        ui.ctx().request_repaint();
    }
    let ppp = ui.ctx().pixels_per_point();
    let p = if panel_tab == NpTab::Lyrics && no_lyrics {
        0.0
    } else {
        shown
    };
    // Whichever is leaving slides and fades out over the first 45%, then the other
    // comes in over the last 70%, both easing out, in either direction.
    let (panel_vis, art_vis) = if app.np_tab != NpTab::Art {
        (
            theme::ease_out((p - 0.3) / 0.7),
            1.0 - theme::ease_out(p / 0.45),
        )
    } else {
        let q = 1.0 - p;
        (
            1.0 - theme::ease_out(q / 0.45),
            theme::ease_out((q - 0.3) / 0.7),
        )
    };
    // The cover gliding between its two places (wide layouts): a gentle S-curve.
    let glide = p * p * (3.0 - 2.0 * p);
    let lyrics_only = narrow || cs.layout == Layout::LyricsOnly;
    // reCover: the backdrop cover sits on the left, so the lyrics take the right side.
    let beside_cover = !narrow
        && cs.layout == Layout::LyricsOnly
        && look.background.mode == crate::preset::BgMode::CoverFullbleed;
    let centered = lyrics_only && !beside_cover;
    // Artwork alone: centered.
    let col_art = Rect::from_center_size(
        content.center(),
        vec2(
            content.width().min(content.height() * 0.9),
            content.height(),
        ),
    );
    let slide = 72.0;
    let right = if lyrics_only {
        // No cover column next to the panel: the artwork fades in from the left as the panel leaves.
        let px = (art_side(cs, col_art) * ppp) as u32;
        if art_vis > 0.001 {
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(content));
            cui.multiply_opacity(art_vis);
            cover_column(
                app,
                &mut cui,
                col_art.translate(vec2(-slide * (1.0 - art_vis), 0.0)),
                &track,
                no_lyrics,
                now,
                px,
            );
        } else {
            // Hidden behind the lyrics: have it loaded for when they're turned off.
            widgets::preload_cover(ui.ctx(), np_visual_thumbs(&track).as_ref(), px);
        }
        if beside_cover {
            Rect::from_min_max(
                pos2(content.left() + content.width() * 0.46, content.top()),
                content.max,
            )
        } else {
            content
        }
    } else {
        // Cover column, on the preset's side; it glides to the center as the panel leaves.
        let frac = if cs.layout == Layout::CoverHero {
            0.5
        } else {
            0.42
        };
        let col_w = content.width() * frac;
        let col_panel = if cs.side == Side::Right {
            Rect::from_min_size(
                pos2(content.right() - col_w, content.top()),
                vec2(col_w, content.height()),
            )
        } else {
            Rect::from_min_size(content.min, vec2(col_w, content.height()))
        };
        let col = Rect::from_min_max(
            col_art.min.lerp(col_panel.min, glide),
            col_art.max.lerp(col_panel.max, glide),
        );
        // One image size for the whole glide, the bigger of its two ends.
        let px = (art_side(cs, col_art).max(art_side(cs, col_panel)) * ppp) as u32;
        cover_column(app, ui, col, &track, no_lyrics, now, px);
        if cs.side == Side::Right {
            Rect::from_min_max(content.min, pos2(col_panel.left() - 28.0, content.bottom()))
        } else {
            Rect::from_min_max(pos2(col_panel.right() + 28.0, content.top()), content.max)
        }
    };
    if panel_vis > 0.001 {
        let toward = if !lyrics_only && cs.side == Side::Right {
            -slide
        } else {
            slide
        };
        let rect = right.translate(vec2(toward * (1.0 - panel_vis), 0.0));
        // Switching between Lyrics and Up next: the old one fades out over the first 55%,
        // the new one fades in and rises into place from a third of the way.
        for (tab, key) in [
            (NpTab::Lyrics, "np-tab-lyrics"),
            (NpTab::UpNext, "np-tab-upnext"),
        ] {
            let w = ui.ctx().animate_bool_with_time(
                egui::Id::unique(key),
                panel_tab == tab,
                0.45 * theme::SPEED,
            );
            if w > 0.0 && w < 1.0 {
                ui.ctx().request_repaint();
            }
            let vis = if panel_tab == tab {
                theme::ease_out((w - 0.35) / 0.65)
            } else {
                let x = ((w - 0.45) / 0.55).clamp(0.0, 1.0);
                x * x * (3.0 - 2.0 * x)
            };
            if vis <= 0.001 || (tab == NpTab::Lyrics && no_lyrics) {
                continue;
            }
            let rise = if panel_tab == tab {
                18.0 * (1.0 - vis)
            } else {
                0.0
            };
            let r = rect.translate(vec2(0.0, rise));
            // The lyrics/queue panel owns vertical drags in its visible area.
            // Child scroll areas and queue reorder handles are registered later.
            ui.interact(
                r.intersect(content).intersect(ui.clip_rect()),
                ui.scope_id().with(("np-panel-drag-shield", key)),
                Sense::drag(),
            );
            let mut rui = ui.new_child(egui::UiBuilder::new().max_rect(r));
            rui.set_clip_rect(content.intersect(ui.clip_rect()));
            rui.multiply_opacity(panel_vis * vis);
            match tab {
                NpTab::Lyrics => lyrics_panel(app, &mut rui, r, now, centered),
                _ => super::shell::queue_list(app, &mut rui, "np"),
            }
        }
    }
    header_drag
}

#[derive(Clone)]
struct AuroraV43State {
    key: String,
    ready: bool,
    from: [Color32; 5],
    to: [Color32; 5],
    changed_at: f64,
    cache: Vec<(String, [Color32; 5])>,
}

impl Default for AuroraV43State {
    fn default() -> Self {
        let colors = [Color32::from_rgb(40, 34, 48); 5];
        Self {
            key: String::new(),
            ready: false,
            from: colors,
            to: colors,
            changed_at: 0.0,
            cache: Vec::new(),
        }
    }
}

fn aurora_v43_fallback(accent: Color32) -> [Color32; 5] {
    [
        accent,
        theme::lerp_color(accent, Color32::WHITE, 0.38),
        theme::lerp_color(accent, Color32::from_rgb(176, 100, 211), 0.27),
        theme::lerp_color(accent, Color32::from_rgb(79, 133, 196), 0.22),
        theme::lerp_color(accent, Color32::from_rgb(219, 132, 91), 0.21),
    ]
}

/// Extract representative colors from already-decoded artwork.
/// Samples roughly 4,000 pixels, not the entire full-resolution image.
fn aurora_v43_extract(image: &egui::ColorImage, accent: Color32) -> [Color32; 5] {
    let fallback = aurora_v43_fallback(accent);
    let [width, height] = image.size;

    if width == 0 || height == 0 {
        return fallback;
    }

    // Eight bins per RGB channel, 512 buckets total.
    let mut buckets = [(0u32, 0u32, 0u32, 0u32); 512];

    let dx = (width / 64).max(1);
    let dy = (height / 64).max(1);

    for y in (0..height).step_by(dy) {
        for x in (0..width).step_by(dx) {
            let c = image.pixels[y * width + x];

            let r = c.r();
            let g = c.g();
            let b = c.b();

            let bright = r.max(g).max(b);
            let dark = r.min(g).min(b);

            // Avoid near-black, near-white and nearly grey
            // samples dominating the moving aurora.
            if bright < 40 || dark > 230 || bright - dark < 22 {
                continue;
            }

            let index = ((r as usize >> 5) << 6) | ((g as usize >> 5) << 3) | (b as usize >> 5);

            let bucket = &mut buckets[index];
            bucket.0 += 1;
            bucket.1 += r as u32;
            bucket.2 += g as u32;
            bucket.3 += b as u32;
        }
    }

    let mut candidates = Vec::new();

    for &(count, rs, gs, bs) in &buckets {
        if count == 0 {
            continue;
        }

        let r = (rs / count) as u8;
        let g = (gs / count) as u8;
        let b = (bs / count) as u8;

        let chroma = r.max(g).max(b) - r.min(g).min(b);
        let score = count as f32 * (0.65 + chroma as f32 / 255.0);

        candidates.push((score, Color32::from_rgb(r, g, b)));
    }

    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut selected: Vec<Color32> = Vec::new();

    for (_, color) in candidates {
        let distinct = selected.iter().all(|existing| {
            let dr = existing.r() as i32 - color.r() as i32;
            let dg = existing.g() as i32 - color.g() as i32;
            let db = existing.b() as i32 - color.b() as i32;

            dr * dr + dg * dg + db * db > 58 * 58
        });

        if distinct {
            selected.push(color);
        }

        if selected.len() == 5 {
            break;
        }
    }

    // Some covers genuinely contain fewer than five distinct
    // useful colors. Supplement them with toned accent shades.
    for color in fallback {
        if selected.len() == 5 {
            break;
        }

        let distinct = selected.iter().all(|existing| {
            let dr = existing.r() as i32 - color.r() as i32;
            let dg = existing.g() as i32 - color.g() as i32;
            let db = existing.b() as i32 - color.b() as i32;

            dr * dr + dg * dg + db * db > 30 * 30
        });

        if distinct {
            selected.push(color);
        }
    }

    while selected.len() < 5 {
        selected.push(fallback[selected.len()]);
    }

    std::array::from_fn(|i| selected[i])
}

fn aurora_v43_palette(app: &App, ui: &Ui, track: &crate::model::Track) -> ([Color32; 5], bool) {
    let id = egui::Id::new("commandztain-aurora-v43-state");

    // Use exactly the same visual artwork selection as
    // the Now Playing cover, including video-ID thumbnails.
    let thumbs = np_visual_thumbs(track);
    let uri = crate::model::pick(thumbs.as_ref(), 320).map(str::to_owned);

    let key = format!("{}|{}", track.id, uri.as_deref().unwrap_or(""));

    let cached = ui.ctx().data(|data| {
        data.get_temp::<AuroraV43State>(id).and_then(|state| {
            state
                .cache
                .iter()
                .find(|(k, _)| k == &key)
                .map(|(_, colors)| *colors)
        })
    });

    let extracted = if let Some(colors) = cached {
        Some(colors)
    } else if let Some(url) = uri.as_deref() {
        // Reuse egui's installed image loaders.
        // No separate HTTP client or dependency is added.
        match ui
            .ctx()
            .try_load_image(url, egui::load::SizeHint::Width(160))
        {
            Ok(egui::load::ImagePoll::Ready { image }) => {
                Some(aurora_v43_extract(image.as_ref(), app.accent_color()))
            }
            _ => None,
        }
    } else {
        None
    };

    let fallback = aurora_v43_fallback(app.accent_color());
    let desired = extracted.unwrap_or(fallback);
    let now = ui.input(|input| input.time);

    ui.ctx().data_mut(|data| {
        let mut state = data.get_temp::<AuroraV43State>(id).unwrap_or_default();

        let old_progress = ((now - state.changed_at) / 0.55).clamp(0.0, 1.0) as f32;

        let previous =
            std::array::from_fn(|i| theme::lerp_color(state.from[i], state.to[i], old_progress));

        let needs_update = state.key != key || (extracted.is_some() && !state.ready);

        if needs_update {
            if state.key.is_empty() {
                state.from = desired;
            } else {
                state.from = previous;
            }

            state.to = desired;
            state.key = key.clone();
            state.ready = extracted.is_some();
            state.changed_at = now;
        }

        if let Some(colors) = extracted {
            if !state.cache.iter().any(|(k, _)| k == &key) {
                state.cache.push((key, colors));

                // Keep the cache bounded across long sessions.
                if state.cache.len() > 24 {
                    state.cache.remove(0);
                }
            }
        }

        let progress = ((now - state.changed_at) / 0.55).clamp(0.0, 1.0) as f32;

        let eased = progress * progress * (3.0 - 2.0 * progress);

        let result = std::array::from_fn(|i| theme::lerp_color(state.from[i], state.to[i], eased));

        data.insert_temp(id, state);

        (result, progress < 1.0)
    })
}

fn paint_canvas_ambient(app: &App, ui: &Ui, col: Rect, _art: Rect, track: &crate::model::Track) {
    // COMMANDZTAIN_AURORA_V461
    // Dark Material You aurora with softer highlights
    // and more distinct flowing ribbons.

    let panel = col.shrink2(vec2(4.0, 4.0));
    let width = panel.width().max(1.0);
    let height = panel.height().max(1.0);

    let radius = 32.0f32.min(width * 0.5).min(height * 0.5);

    let painter = ui.painter().with_clip_rect(col);

    let base = theme::lerp_color(Color32::from_rgb(18, 17, 24), app.accent_color(), 0.045);

    // Solid dark base first.
    painter.rect_filled(panel, radius, base);

    if !app.canvas_visuals {
        return;
    }

    let (mut palette, transitioning) = aurora_v43_palette(app, ui, track);

    // If the extracted palette is too monochrome,
    // inject muted supporting tones.
    let chromatic = palette
        .iter()
        .filter(|color| {
            let hi = color.r().max(color.g()).max(color.b());
            let lo = color.r().min(color.g()).min(color.b());
            hi - lo >= 34
        })
        .count();

    if chromatic < 2 {
        let support = [
            Color32::from_rgb(170, 112, 198),
            Color32::from_rgb(92, 140, 178),
            Color32::from_rgb(184, 116, 88),
            Color32::from_rgb(88, 149, 125),
        ];

        for (i, color) in support.iter().enumerate() {
            palette[i + 1] = *color;
        }
    }

    // Tone down the palette so bright yellow and beige
    // don't take over the whole player.
    for i in 0..5 {
        palette[i] = theme::lerp_color(palette[i], base, 0.10);
    }

    let time = if app.canvas_reduce_motion {
        0.0
    } else {
        app.bg_time as f32 * 0.38
    };

    // More sampling than before for smoother ribbons.
    let mut ys = Vec::new();

    for i in 0..=12 {
        ys.push(radius * i as f32 / 12.0);
    }

    for i in 1..=42 {
        ys.push(radius + (height - 2.0 * radius) * i as f32 / 42.0);
    }

    for i in 1..=12 {
        ys.push(height - radius + radius * i as f32 / 12.0);
    }

    const COLS: usize = 64;

    let mut mesh = egui::epaint::Mesh::default();

    for &local_y in &ys {
        let inset = if local_y < radius {
            let d = radius - local_y;
            radius - (radius * radius - d * d).max(0.0).sqrt()
        } else if local_y > height - radius {
            let d = local_y - (height - radius);
            radius - (radius * radius - d * d).max(0.0).sqrt()
        } else {
            0.0
        };

        let left = panel.left() + inset;
        let right = panel.right() - inset;
        let y = local_y / height;

        for i in 0..=COLS {
            let u = i as f32 / COLS as f32;
            let px = left + (right - left) * u;
            let x = (px - panel.left()) / width;

            let mut total_weight = 0.0f32;
            let mut red = 0.0f32;
            let mut green = 0.0f32;
            let mut blue = 0.0f32;
            let mut field_strength = 0.0f32;

            for k in 0..5 {
                let f = k as f32;

                // Each ribbon has its own speed and curve.
                let phase = x * (4.4 + f * 0.24) - time * (0.60 + f * 0.06) + f * 1.18;

                let center =
                    0.14 + f * 0.16 + 0.045 * phase.sin() + 0.018 * (time * 0.35 + f).cos();

                // Narrower spreads produce more ribbon-like
                // structure instead of one large gradient wash.
                let spread = 0.088 + f * 0.010;
                let distance = (y - center) / spread;
                let band = (-distance * distance).exp();

                let movement = 0.74 + 0.26 * (phase * 0.92 + f).cos();

                let weight = (band * movement).clamp(0.0, 1.0);

                let ink = theme::lerp_color(palette[k], Color32::WHITE, 0.03);

                total_weight += weight;
                field_strength += weight;

                red += ink.r() as f32 * weight;
                green += ink.g() as f32 * weight;
                blue += ink.b() as f32 * weight;
            }

            let blended = if total_weight > 0.001 {
                Color32::from_rgb(
                    (red / total_weight).clamp(0.0, 255.0) as u8,
                    (green / total_weight).clamp(0.0, 255.0) as u8,
                    (blue / total_weight).clamp(0.0, 255.0) as u8,
                )
            } else {
                base
            };

            // Fade only near the true rounded edge.
            let edge_distance = (px - left)
                .min(right - px)
                .min(local_y)
                .min(height - local_y)
                .max(0.0);

            let edge = (edge_distance / 14.0).clamp(0.0, 1.0);
            let edge = edge * edge * (3.0 - 2.0 * edge);

            // Lower overall intensity so the dark base remains visible.
            let intensity = (field_strength * 0.36).clamp(0.0, 0.50) * edge;

            let color = theme::lerp_color(base, blended, intensity);

            mesh.vertices.push(egui::epaint::Vertex {
                pos: pos2(px, panel.top() + local_y),
                uv: egui::epaint::WHITE_UV,
                color,
            });
        }
    }

    let stride = COLS + 1;

    for j in 0..ys.len().saturating_sub(1) {
        for i in 0..COLS {
            let a = (j * stride + i) as u32;
            let b = a + 1;
            let c = a + stride as u32;
            let d = c + 1;

            mesh.indices.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }

    painter.add(egui::Shape::mesh(mesh));

    if transitioning || (app.playing() && !app.canvas_reduce_motion) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(50));
    }
}

/// Size of the artwork laid out in `col`: what is left once the sleeve's information,
/// its bar and the transport underneath it have taken their room.
fn art_side(cs: &crate::preset::CoverStyle, col: Rect) -> f32 {
    (col.width() * 0.82 * cs.size.clamp(0.5, 1.35))
        .min((col.height() - 300.0).max(160.0))
        .max(160.0)
}

/// The sleeve: art, title and artists, the seek line with its two times, then the
/// transport — the order the reference keeps them in. `px`: the size to fetch the image
/// at (fixed while the column glides).
#[allow(clippy::too_many_arguments)]
fn cover_column(
    app: &mut App,
    ui: &mut Ui,
    col: Rect,
    track: &crate::model::Track,
    no_lyrics: bool,
    now: f64,
    px: u32,
) {
    use crate::preset::Shape;
    // A handoff's outgoing song is still what's heard: its star, menu and seek are its own.
    let hold = app
        .mix_hold()
        .map(|h| (h.total, h.mix, app.mix_hold_pos(h)));
    let heard = if hold.is_some() {
        track.clone()
    } else {
        app.playing_track()
            .cloned()
            .unwrap_or_else(|| track.clone())
    };
    let look = app.look();
    let cs = &look.cover;
    let immersive = app.np_immersive_blend;

    let classic = app.np_classic_layout || immersive;

    // COMMANDZTAIN_LG32D_TRUE_MINIMAL
    let minimal = app.np_minimal_card && !classic;

    let normal_side = art_side(cs, col);

    let side = if minimal {
        (normal_side * 0.84).max(normal_side.min(200.0))
    } else {
        normal_side
    };
    let art = Rect::from_center_size(
        pos2(
            col.center().x,
            col.top() + 24.0 + side / 2.0 + (col.height() - side - 300.0).max(0.0) * 0.22,
        ),
        Vec2::splat(side),
    );
    let round = cs.shape != Shape::Rounded;
    let radius = if round {
        side / 2.0
    } else {
        if classic {
            cs.radius.clamp(0.0, side / 2.0)
        } else {
            cs.radius.max(22.0).clamp(0.0, side / 2.0)
        }
    };
    let cr = egui::CornerRadius::same(radius.min(255.0) as u8);
    // Classic keeps the original page background.
    // CommandZtain retains the existing Aurora card.
    // Minimal mode skips only the surrounding card.
    // Artwork, transport and lyrics remain unchanged.
    if !classic && !app.np_minimal_card {
        paint_canvas_ambient(app, ui, col, art, track);
    }
    if cs.glow > 0.0 && !immersive && !minimal {
        let s = egui::epaint::Shadow {
            offset: [0, 16],
            blur: 90,
            spread: 6,
            color: theme::with_alpha(app.accent_color(), cs.glow.min(1.0) * 0.7),
        };
        ui.painter().add(s.as_shape(art, cr));
    }
    if cs.shadow > 0.0 && !immersive {
        widgets::soft_shadow(ui, art, radius.min(255.0), 60.0, cs.shadow.min(1.0));
    }
    let tint = Color32::from_gray((cs.brightness.clamp(0.1, 1.0) * 255.0) as u8);
    if immersive {
        // Use a wider artwork surface while retaining
        // the existing control and information layout.
        let available = (col.width() - art.width() - 12.0).max(0.0);

        let expansion = (available * 0.5).min(56.0);

        let blended_art = art.expand2(vec2(expansion, 0.0));

        paint_immersive_artwork(ui, blended_art, track, cs.brightness, px);
    } else if round {
        if cs.shape == Shape::Record && app.playing() {
            let dt = ui.input(|i| i.stable_dt).min(0.1) as f64;
            app.record_angle = (app.record_angle
                + dt * std::f64::consts::TAU / cs.spin_secs.max(4.0) as f64)
                % std::f64::consts::TAU;
        }
        let angle = if cs.shape == Shape::Record {
            app.record_angle as f32
        } else {
            0.0
        };
        widgets::paint_disc(
            ui,
            egui::Id::new(("np-art", track.id.as_str())),
            art.center(),
            side / 2.0,
            np_visual_thumbs(&track).as_ref(),
            angle,
            tint,
            px,
        );
        if cs.shape == Shape::Record {
            // Vinyl: faint grooves and a spindle hole.
            let p = ui.painter();
            for i in 1..6 {
                p.circle_stroke(
                    art.center(),
                    side / 2.0 * (0.42 + i as f32 * 0.1),
                    egui::Stroke::new(1.0, theme::shade(0.18)),
                );
            }
            p.circle_filled(art.center(), side * 0.09, theme::shade(0.35));
            p.circle_filled(art.center(), side * 0.022, Color32::from_rgb(10, 10, 12));
        }
    } else {
        widgets::paint_cover_xfade_px(
            ui,
            egui::Id::new(("np-art", track.id.as_str())),
            art,
            np_visual_thumbs(&track).as_ref(),
            radius,
            1.0,
            px,
        );
        // Only use Apple motion sleeves for ordinary music artwork.
        // Video-specific visuals must not be replaced by album motion art.
        if let Some(album) = track
            .album
            .as_ref()
            .map(|a| a.name.clone())
            .filter(|a| !a.is_empty() && np_video_thumbnail_id(track).is_none())
        {
            let artist = track
                .artists
                .first()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| track.artist_line());
            app.apple_cover(&album, &artist, Some(&track.title));
            if let Some(s) = app.apple_sprite(ui.ctx(), &album, &artist, px) {
                widgets::paint_motion(ui, art, radius, &s);
            }
        }
        if cs.brightness < 0.99 {
            ui.painter()
                .rect_filled(art, cr, theme::shade(1.0 - cs.brightness));
        }
    }
    // Title and artists: 17 semibold over 15 secondary, left-aligned to the art.
    let w = side;
    let x0 = art.left();
    let info_y = art.bottom() + 22.0;
    // The star and the ⋯ menu share the information line's right end.
    // Reserve space for all three right-side buttons: alarm, star and options.
    // widgets::galley truncates the title and artist line to this width.
    let text_w = if minimal { w } else { (w - 122.0).max(24.0) };

    let title_x = if minimal {
        let g = widgets::galley(
            ui,
            &track.title,
            theme::semibold(17.0),
            Color32::WHITE,
            text_w,
        );

        art.center().x - g.size().x / 2.0
    } else {
        x0
    };

    text_at(
        ui,
        pos2(title_x, info_y),
        &track.title,
        theme::semibold(17.0),
        Color32::WHITE,
        text_w,
    );
    // The shortened title remains readable without opening a separate dialog.
    let title_hover = Rect::from_min_size(
        pos2(if minimal { x0 } else { title_x }, info_y),
        vec2(text_w, 20.0),
    );
    ui.interact(
        title_hover,
        ui.scope_id().with(("np-title-hover", &heard.id)),
        Sense::hover(),
    )
    .on_hover_text(track.title.as_str());
    // Each artist opens their own page (features included); the album follows the
    // artist behind an em dash, as the reference writes the line.
    let mut line = track.artist_line();
    if let Some(album) = &track.album
        && !album.name.is_empty()
    {
        line = format!("{line} — {}", album.name);
    }
    let line_w = text_w;

    let line_x = if minimal {
        let g = widgets::galley(ui, &line, theme::regular(15.0), theme::text_dim(), line_w);

        art.center().x - g.size().x / 2.0
    } else {
        x0
    };

    let line_rect = widgets::linked_text(
        ui,
        pos2(line_x, info_y + 21.0),
        &line,
        &track.artists,
        theme::regular(15.0),
        theme::text_dim(),
        line_w,
        &mut app.actions,
    );
    // The album after the em dash opens its page too, underlined like the artists.
    if let Some(album) = track.album.as_ref().filter(|a| !a.name.is_empty())
        && let Some(id) = album.id.clone()
    {
        let g = widgets::galley(ui, &line, theme::regular(15.0), theme::text_dim(), line_w);
        if let Some(at) = g.job.text.rfind(album.name.as_str()) {
            let c0 = g.job.text[..at].chars().count();
            let c1 = c0 + album.name.chars().count();
            let a0 = g.pos_from_cursor(egui::text::CCursor::new(c0)).min.x;
            let a1 = g.pos_from_cursor(egui::text::CCursor::new(c1)).min.x;
            if a1 - a0 >= 2.0 {
                let r = Rect::from_min_max(
                    pos2(line_rect.left() + a0, line_rect.top()),
                    pos2(line_rect.left() + a1, line_rect.bottom()),
                );
                let resp = ui.interact(
                    r,
                    ui.scope_id().with(("album-link", &album.name)),
                    Sense::click(),
                );
                let resp = named(resp, &album.name).on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.hovered() {
                    ui.painter().hline(
                        r.x_range(),
                        r.bottom() - 1.0,
                        egui::Stroke::new(1.0, theme::text_dim()),
                    );
                }
                if resp.clicked() {
                    app.actions.push(Action::Open(super::Target::Album(id)));
                }
            }
        }
    }
    // The star: a 30 px disc that washes under the pointer and fills in the accent
    // once liked. The ⋯ menu sits at the line's end, as on music.youtube.com.
    let secondary_y = if minimal {
        info_y + 63.0
    } else {
        info_y + 14.0
    };

    let liked = app.liked.contains(&heard.id);
    let star = Rect::from_center_size(pos2(art.right() - 55.0, secondary_y), Vec2::splat(30.0));
    let sr = ui.interact(
        star,
        ui.scope_id().with(("np-like", &heard.id)),
        Sense::click(),
    );
    let sr = named(
        sr,
        if liked {
            "Remove from favourites"
        } else {
            "Add to favourites"
        },
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand);
    let sh = theme::anim_bool(ui.ctx(), sr.id.with("h"), sr.hovered(), 0.1);
    let pop = theme::anim_bool(ui.ctx(), ("liked", &heard.id), liked, 0.3);
    // The same translucent disc as the ⋯ beside it, a little brighter once liked.
    let disc = (0.09 + 0.07 * sh + 0.05 * pop).min(0.30);
    if disc > 0.0 {
        ui.painter()
            .circle_filled(star.center(), 15.0, theme::glass(disc));
    }
    let dim = 0.85 + 0.15 * sh;
    let tint = theme::lerp_color(
        theme::with_alpha(Color32::WHITE, dim),
        app.accent_color(),
        pop,
    );
    super::glyphs::draw(ui, star.center(), 19.0, super::glyphs::STAR, tint);
    if pop > 0.0 {
        super::glyphs::draw(
            ui,
            star.center(),
            19.0,
            super::glyphs::STAR_FILLED,
            theme::with_alpha(app.accent_color(), pop),
        );
    }
    if sr.clicked() {
        app.actions.push(Action::Like(heard.clone(), !liked));
    }
    // COMMANDZTAIN_DIRECT_ALARM_COVER_V2: visible even when the menu is closed.
    let alarm_rect =
        Rect::from_center_size(pos2(art.right() - 95.0, secondary_y), Vec2::splat(34.0));
    sleep_alarm_button(app, ui, alarm_rect);
    // The song's options, beside the star.
    let options = Rect::from_center_size(pos2(art.right() - 15.0, secondary_y), Vec2::splat(34.0));
    options_menu(
        app,
        ui,
        options,
        &heard,
        app.np_tab == NpTab::Lyrics && !no_lyrics,
    );

    // Seek: a 4 px line that grows under the pointer, its times below.
    let status = app.audio.status.clone();
    let held = hold.is_some();
    let (total, mix) = match &hold {
        Some((total, mix, _)) => (*total, *mix),
        None => {
            let total = status
                .duration()
                .map(|d| d.as_secs_f32())
                .or(track.duration.map(|d| d as f32))
                .unwrap_or(0.0);
            let next = app.queue.upcoming().is_some() || app.autoplay;
            let mix = match (total > 0.0, next, app.queue.repeat) {
                (true, true, repeat) if repeat != Repeat::One => status
                    .mix_secs(status.duration().or_else(|| {
                        track
                            .duration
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

    // COMMANDZTAIN_PARITY_BUILD3_BEST_PART_UI
    let best_part = if !held {
        super::np_extras::best_part_for(app, ui.ctx(), &heard, total)
    } else {
        None
    };

    if let Some(seconds) = best_part {
        let stamp = seconds.floor() as u64;

        let label = format!("Best Part {}:{:02}", stamp / 60, stamp % 60,);

        let button_rect = Rect::from_min_size(
            pos2(art.right() - 146.0, art.top() + 12.0),
            vec2(134.0, 29.0),
        );

        let response = ui.put(
            button_rect,
            egui::Button::new(egui::RichText::new(label).color(Color32::WHITE))
                .fill(Color32::from_black_alpha(175)),
        );

        if response
            .on_hover_text("Jump to YouTube's most-replayed section")
            .clicked()
        {
            app.seek_drag = None;
            app.actions.push(Action::Seek(seconds));
        }
    }
    // The two small pills stay above the waveform, not on top of the artist line.
    // This is the native egui player, so no WebView or separate audio context is needed.
    let toggle_y = info_y + 52.0;

    let mode_gap = 4.0;
    let mode_width = ((w - 2.0 * mode_gap) / 3.0).clamp(1.0, 56.0);

    let modes_width = if minimal {
        122.0
    } else {
        3.0 * mode_width + 2.0 * mode_gap
    };

    if !minimal && app.np_wave_controls {
        for (i, (mode, label)) in [
            (WaveMode::Standard, "BAR"),
            (WaveMode::Live, "LIVE"),
            (WaveMode::Seekable, "SEEK"),
        ]
        .into_iter()
        .enumerate()
        {
            let r = Rect::from_min_size(
                pos2(
                    art.right() - modes_width + i as f32 * (mode_width + mode_gap),
                    toggle_y,
                ),
                vec2(mode_width, 22.0),
            );
            let resp = ui.interact(r, ui.scope_id().with(("np-wave-mode", i)), Sense::click());
            let chosen = app.wave_mode == mode;
            ui.painter().rect_filled(
                r,
                11.0,
                if chosen {
                    theme::with_alpha(app.accent_color(), 0.72)
                } else {
                    Color32::from_white_alpha(if resp.hovered() { 42 } else { 18 })
                },
            );
            let ink = if chosen {
                Color32::WHITE
            } else {
                Color32::from_white_alpha(175)
            };
            let g = widgets::galley(ui, label, theme::semibold(9.0), ink, r.width());
            ui.painter().galley(
                pos2(
                    r.center().x - g.size().x / 2.0,
                    r.center().y - g.size().y / 2.0,
                ),
                g,
                ink,
            );
            if resp.clicked() {
                app.wave_mode = mode;
                app.seek_drag = None;
            }
        }
    }

    let badge_w = audio_badge_width(ui, app, false);

    // With the mode controls hidden, the badge gets the whole row.
    let reserved_modes = if app.np_wave_controls {
        modes_width
    } else {
        0.0
    };
    if badge_w > 0.0 && w >= badge_w + reserved_modes + 24.0 {
        audio_badge(app, ui, pos2(x0 + 10.0, toggle_y), false);
    }

    let wave_mode = if app.np_wave_controls {
        app.wave_mode
    } else {
        WaveMode::Standard
    };
    let hit = Rect::from_min_size(pos2(x0, info_y + 82.0), vec2(w, 37.0));
    let sresp = ui.interact(
        hit,
        ui.scope_id().with("np-seek"),
        if held || wave_mode == WaveMode::Live {
            Sense::hover()
        } else {
            Sense::click_and_drag()
        },
    );
    let sresp = if total > 0.0 && !held && wave_mode != WaveMode::Live {
        sresp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        sresp
    };
    sresp.widget_info(|| {
        egui::WidgetInfo::slider(
            total > 0.0 && !held && wave_mode != WaveMode::Live,
            pos as f64,
            "Seek",
        )
    });
    let frac = if total > 0.0 {
        (pos / total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let active = app.accent_color();
    let mut drew_wave = false;

    let playing_generation = status
        .playing_gen
        .load(std::sync::atomic::Ordering::Relaxed);

    let observed_peaks = if wave_mode != WaveMode::Standard
        && total > 0.0
        && !held
        && playing_generation != 0
        && playing_generation == app.generation
    {
        let key = ui.scope_id().with("np-observed-waveform");

        ui.ctx().data_mut(|data| {
            let mut observed = data.get_temp::<ObservedWave>(key).unwrap_or_default();

            if observed.generation != playing_generation || observed.peaks.len() != 96 {
                observed.generation = playing_generation;
                observed.peaks = vec![0.0; 96];
            }

            if app.playing() {
                let index =
                    ((smooth / total).clamp(0.0, 0.9999) * observed.peaks.len() as f32) as usize;

                let recent = status.live_wave();
                let actual = recent[31].max(status.level()).clamp(0.0, 1.0);

                observed.peaks[index] = observed.peaks[index].max(actual.max(0.001));
            }

            let snapshot = observed.peaks.clone();
            data.insert_temp(key, observed);
            snapshot
        })
    } else {
        Vec::new()
    };
    match wave_mode {
        WaveMode::Standard => {
            // Same seek hitbox, timestamps and playback
            // position as the existing SEEK waveform.
            let hovered = sresp.hovered() && !held;

            let thickness = if hovered { 5.0 } else { 3.5 };

            let line = Rect::from_center_size(hit.center(), vec2(hit.width(), thickness));

            ui.painter()
                .rect_filled(line, thickness / 2.0, Color32::from_white_alpha(45));

            if frac > 0.0 {
                let filled = Rect::from_min_max(
                    line.min,
                    pos2(line.left() + frac * line.width(), line.bottom()),
                );

                ui.painter().rect_filled(filled, thickness / 2.0, active);
            }

            if total > 0.0 && !held {
                let x = line.left() + frac * line.width();

                if hovered || sresp.dragged() {
                    ui.painter()
                        .circle_filled(pos2(x, line.center().y), 5.0, Color32::WHITE);
                }
            }
        }

        WaveMode::Live if !held => {
            let levels = status.live_wave();
            let minimum = levels.iter().copied().fold(1.0f32, f32::min);
            let maximum = levels.iter().copied().fold(0.0f32, f32::max);
            let span = (maximum - minimum).max(0.025);
            let step = hit.width() / levels.len() as f32;
            let bar_width = (step * 0.58).clamp(2.0, 6.0);

            for (i, sample) in levels.iter().enumerate() {
                if *sample <= 0.0005 {
                    continue;
                }

                let contrast = ((*sample - minimum) / span).clamp(0.0, 1.0).sqrt();

                let loudness = (*sample / maximum.max(0.01)).clamp(0.0, 1.0).sqrt();

                let strength = (contrast * 0.78 + loudness * 0.22).clamp(0.0, 1.0);

                let half = 1.5 + strength * (hit.height() * 0.5 - 3.0);

                let x = hit.left() + (i as f32 + 0.5) * step;

                let bar = Rect::from_min_max(
                    pos2(x - bar_width / 2.0, hit.center().y - half),
                    pos2(x + bar_width / 2.0, hit.center().y + half),
                );

                ui.painter()
                    .rect_filled(bar, bar_width / 2.0, theme::with_alpha(active, 0.95));
            }

            if app.playing() {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(33));
            }

            drew_wave = true;
        }
        WaveMode::Seekable if !held => {
            if playing_generation == app.generation
                && status.waveform_for(playing_generation).is_none()
                && status.request_waveform(playing_generation)
            {
                app.audio.send(crate::audio::AudioCmd::AnalyzeWaveform {
                    generation: playing_generation,
                });
            }

            let full = status
                .waveform_for(playing_generation)
                .filter(|_| playing_generation == app.generation);

            let levels: &[f32] = if let Some(peaks) = full.as_ref() {
                peaks.as_slice()
            } else {
                observed_peaks.as_slice()
            };

            if !levels.is_empty() {
                let maximum = levels.iter().copied().fold(0.015f32, f32::max);
                let step = hit.width() / levels.len() as f32;
                let bar_width = (step * 0.68).clamp(1.2, 4.0);

                for (i, level) in levels.iter().enumerate() {
                    // Zero means this region is not analyzed yet.
                    if *level <= 0.0 {
                        continue;
                    }

                    let amp = (*level / maximum).clamp(0.0, 1.0).sqrt();
                    let half = 1.0 + amp * (hit.height() * 0.5 - 3.0);
                    let x = hit.left() + (i as f32 + 0.5) * step;

                    let bar = Rect::from_min_max(
                        pos2(x - bar_width / 2.0, hit.center().y - half),
                        pos2(x + bar_width / 2.0, hit.center().y + half),
                    );

                    let color = if (i as f32 + 0.5) / levels.len() as f32 <= frac {
                        theme::lerp_color(active, Color32::WHITE, 0.25)
                    } else {
                        theme::with_alpha(active, 0.29)
                    };

                    ui.painter().rect_filled(bar, bar_width / 2.0, color);

                    drew_wave = true;
                }
            }

            if total > 0.0 {
                let x = hit.left() + frac * hit.width();

                ui.painter().line_segment(
                    [pos2(x, hit.top()), pos2(x, hit.bottom())],
                    egui::Stroke::new(1.3, Color32::WHITE),
                );
            }
        }
        _ => {}
    }
    if !drew_wave && wave_mode == WaveMode::Seekable && !held && total > 0.0 {
        // Preserve the playback marker without displaying
        // development messages on top of the waveform.
        let x = hit.left() + frac * hit.width();

        ui.painter().line_segment(
            [pos2(x, hit.top() + 5.0), pos2(x, hit.bottom() - 5.0)],
            egui::Stroke::new(1.0, theme::with_alpha(active, 0.65)),
        );

        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(350));
    }
    // Automix's handoff window remains visible in either mode.
    if mix > 0.5 && total > 0.0 {
        let edge = x0 + w * ((total - mix) / total);
        ui.painter().line_segment(
            [pos2(edge, hit.top()), pos2(edge, hit.bottom())],
            egui::Stroke::new(1.0, theme::with_alpha(active, 0.8)),
        );
    }
    let at = |p: egui::Pos2| (((p.x - x0) / w.max(1.0)).clamp(0.0, 1.0) * total).max(0.0);
    let tc = theme::with_alpha(Color32::WHITE, 0.62);
    let g = widgets::galley(
        ui,
        &super::fmt_time(pos as u32),
        theme::semibold(11.0),
        tc,
        80.0,
    );
    ui.painter().galley(pos2(x0, hit.bottom() + 2.0), g, tc);
    let left = super::fmt_time((total - pos).max(0.0) as u32);
    let g = widgets::galley(ui, &format!("-{left}"), theme::semibold(11.0), tc, 80.0);
    ui.painter()
        .galley(pos2(x0 + w - g.size().x, hit.bottom() + 2.0), g, tc);
    // Compact artwork keeps the quality chip between the time labels.
    if badge_w > 0.0 && w < badge_w + modes_width + 24.0 {
        audio_badge(
            app,
            ui,
            pos2(x0 + (w - badge_w) / 2.0, hit.bottom() + 1.0),
            false,
        );
    }
    // While the two songs blend, its name sits between the two times.
    let mixed = theme::anim_bool(ui.ctx(), "np-automix-on", app.mixing(), 0.3);
    if mixed > 0.01 && badge_w == 0.0 {
        let accent = theme::with_alpha(app.accent_color(), mixed);
        let g = widgets::galley(ui, "Mixing", theme::semibold(10.5), accent, 80.0);
        ui.painter().galley(
            pos2(x0 + (w - g.size().x) / 2.0, hit.bottom() + 3.0),
            g,
            accent,
        );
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

    if wave_mode == WaveMode::Seekable && total > 0.0 {
        if let Some(seconds) = best_part {
            let x = hit.left() + (seconds / total).clamp(0.0, 1.0) * hit.width();

            ui.painter()
                .circle_filled(pos2(x, hit.top() + 2.0), 2.5, Color32::WHITE);
        }
    }

    // Transport: the reference's row — shuffle, previous, play, next, repeat — 52 tall,
    // no wider than 315, its buttons 36/48/56/48/36 with icons of 30/40/48/40/30.
    let ty = info_y + 161.0;

    // Compact marks with sensible mouse targets.
    // Preserve the existing geometry on narrow layouts.
    let compact = app.compact_controls && w >= 260.0;

    let row_w = if compact { w.min(248.0) } else { w.min(315.0) };

    let sizes = if compact {
        [36.0f32, 44.0, 48.0, 44.0, 36.0]
    } else {
        [36.0f32, 48.0, 56.0, 48.0, 36.0]
    };

    let icons = if compact {
        [20.0f32, 27.0, 32.0, 27.0, 20.0]
    } else {
        [30.0f32, 40.0, 48.0, 40.0, 30.0]
    };

    let liquid = app.liquid_glass;

    if !minimal && (liquid && w >= row_w + 12.0) {
        let height = if compact { 54.0 } else { 64.0 };

        let capsule = Rect::from_center_size(pos2(art.center().x, ty), vec2(row_w + 12.0, height));

        super::shell::paint_liquid_surface(ui, app, capsule, height / 2.0, 0.30);
    }
    let gap = ((row_w - sizes.iter().sum::<f32>()) / 4.0).max(4.0);
    let mut xs = [0.0f32; 5];
    let mut cx = art.center().x - row_w / 2.0;
    for (i, s) in sizes.iter().enumerate() {
        xs[i] = cx + s / 2.0;
        cx += s + gap;
    }
    // The marks are primary white, an off shuffle or repeat tertiary; a pressed button
    // shrinks to 90%, as the reference's does.
    let ink = |h: f32, base: f32, on: f32| {
        theme::with_alpha(
            theme::lerp_color(theme::with_alpha(Color32::WHITE, base), Color32::WHITE, h),
            on,
        )
    };
    let enabled = app.current().is_some();
    let dim = if enabled { 1.0 } else { 0.4 };
    let btn =
        |ui: &mut Ui, i: usize, key: &str, name: &str, live: bool| -> (egui::Response, f32, f32) {
            let r = Rect::from_center_size(pos2(xs[i], ty), Vec2::splat(sizes[i]));
            let resp = ui.interact(
                r,
                ui.scope_id().with(("np-t", key)),
                if live { Sense::click() } else { Sense::hover() },
            );
            let resp = named(resp, name);
            let resp = if live {
                resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            } else {
                resp
            };
            if live && i != 2 && !classic && !minimal && !liquid {
                ui.painter().circle_filled(
                    r.center(),
                    sizes[i] * 0.46,
                    Color32::from_white_alpha(14),
                );
            }
            let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), live && resp.hovered(), 0.1);
            let p = theme::anim_bool(
                ui.ctx(),
                resp.id.with("p"),
                live && resp.is_pointer_button_down_on(),
                0.1,
            );
            if h > 0.0 {
                ui.painter().circle_filled(
                    pos2(xs[i], ty),
                    sizes[i] / 2.0 * (1.0 - 0.1 * p),
                    Color32::from_white_alpha((0.1 * h * 255.0) as u8),
                );
            }
            (resp, h, p)
        };
    let (r, h, p) = btn(ui, 0, "shuffle", "Shuffle up next", true);
    super::glyphs::draw(
        ui,
        r.rect.center(),
        icons[0] * (1.0 - 0.1 * p),
        super::glyphs::SHUFFLE,
        ink(h, 0.55, 1.0),
    );
    if r.clicked() {
        app.shuffle_upcoming();
    }
    let (r, h, p) = btn(ui, 1, "prev", "Previous", enabled);
    super::glyphs::draw(
        ui,
        r.rect.center(),
        icons[1] * (1.0 - 0.1 * p),
        super::glyphs::PREVIOUS,
        ink(h, 1.0, dim),
    );
    if r.clicked() && enabled {
        app.prev();
    }
    let (r, h, p) = btn(
        ui,
        2,
        "play",
        if app.playing() || app.buffering {
            "Pause"
        } else {
            "Play"
        },
        enabled,
    );
    let c = r.rect.center();

    if !classic && !minimal {
        ui.painter().rect_filled(
            r.rect.expand2(vec2(5.0, 0.0)),
            26.0,
            theme::with_alpha(app.accent_color(), 0.55),
        );

        ui.painter().rect_stroke(
            r.rect.expand2(vec2(5.0, 0.0)),
            26.0,
            egui::Stroke::new(1.0, Color32::from_white_alpha(45)),
            egui::StrokeKind::Inside,
        );
    }
    let size = icons[2] * (1.0 - 0.1 * p);
    let mark = ink(h, 1.0, dim);
    let morph = theme::anim_bool(
        ui.ctx(),
        "np-play-morph",
        app.playing() || app.buffering,
        0.18,
    );
    if app.buffering {
        let a = now as f32 * 6.0;
        let pts: Vec<egui::Pos2> = (0..16)
            .map(|i| c + vec2((a + i as f32 * 0.24).cos(), (a + i as f32 * 0.24).sin()) * 11.0)
            .collect();
        ui.painter()
            .add(egui::Shape::Path(egui::epaint::PathShape::line(
                pts,
                egui::epaint::PathStroke::new(2.4, mark),
            )));
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(33));
    } else {
        // The two marks cross-fade: the reference keeps its pause up through a buffer,
        // and a hard cut between them flickers.
        if morph < 1.0 {
            super::glyphs::draw(
                ui,
                c,
                size,
                super::glyphs::PLAY,
                theme::with_alpha(mark, 1.0 - morph),
            );
        }
        if morph > 0.0 {
            super::glyphs::draw(
                ui,
                c,
                size,
                super::glyphs::PAUSE,
                theme::with_alpha(mark, morph),
            );
        }
    }
    if r.clicked() && enabled {
        app.toggle();
    }
    let (r, h, p) = btn(ui, 3, "next", "Next", enabled);
    super::glyphs::draw(
        ui,
        r.rect.center(),
        icons[3] * (1.0 - 0.1 * p),
        super::glyphs::NEXT,
        ink(h, 1.0, dim),
    );
    if r.clicked() && enabled {
        app.next();
    }
    let (glyph, on) = match app.queue.repeat {
        Repeat::Off => (super::glyphs::REPEAT, false),
        Repeat::All => (super::glyphs::REPEAT, true),
        Repeat::One => (super::glyphs::REPEAT_ONE, true),
    };
    let (r, h, p) = btn(ui, 4, "repeat", "Repeat", true);
    super::glyphs::draw(
        ui,
        r.rect.center(),
        icons[4] * (1.0 - 0.1 * p),
        glyph,
        if on {
            app.accent_color()
        } else {
            ink(h, 0.55, 1.0)
        },
    );
    if r.clicked() {
        app.queue.repeat = match app.queue.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
    }

    if no_lyrics && app.np_tab == NpTab::Lyrics {
        // Keep the reason visible instead of fading away. Only an explicit,
        // metadata-verified LRCLIB flag qualifies for "Instrumental track".
        let instrumental = app.lyrics.as_ref().is_some_and(|(_, set)| set.instrumental);
        let (heading, detail) = if instrumental {
            (
                "Instrumental track",
                "No lyrics available for this recording",
            )
        } else {
            ("Lyrics unavailable", "No matching lyrics found")
        };
        let y = ty + 38.0;
        let c = theme::text_dim();
        text_at(ui, pos2(x0, y), heading, theme::semibold(14.0), c, w);
        // On shorter windows the single-line heading avoids overflowing the player.
        if col.bottom() - y >= 37.0 {
            text_at(
                ui,
                pos2(x0, y + 18.0),
                detail,
                theme::regular(12.0),
                theme::text_faint(),
                w,
            );
        }
    }
}

// ------------------------------------------------------------------ lyrics

fn lyrics_panel(app: &mut App, ui: &mut Ui, rect: Rect, now: f64, centered: bool) {
    // Lent out for the frame rather than cloned (the drawing needs `app` mutably).
    let Some((id, set)) = app.lyrics.take() else {
        ui.add_space(rect.height() * 0.35);
        ui.vertical_centered(|ui| {
            ui.spinner();
            ui.label(egui::RichText::new("Loading lyrics…").color(theme::text_dim()));
        });
        return;
    };
    if let Some(lyrics) = app.lyric_prefs.choose(&id, &set).and_then(|p| set.get(p)) {
        let panel = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 4.0));
        if lyrics.sync == Sync::None {
            plain_lyrics(app, ui, panel, lyrics);
        } else {
            synced(app, ui, panel, &id, lyrics, now, centered);
        }
    } else {
        ui.add_space(rect.height() * 0.4);
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new("No lyrics found for this song")
                    .font(theme::semibold(20.0))
                    .color(theme::text_dim()),
            );
        });
    }
    app.lyrics = Some((id, set));
}

/// Romanization and translation for each line, the way the extension picks them: what
/// the lyrics ship (Apple-style TTML) first, then Unison/Google.
fn decorations<'a>(
    show_roman: bool,
    show_trans: bool,
    target: &'a str,
    extras: Option<&'a (String, String, String, crate::translate::Extras)>,
    id: &str,
    lyrics: &'a Lyrics,
) -> (Vec<Option<karaoke::Roman<'a>>>, Vec<Option<&'a str>>) {
    let extras = extras
        .filter(|(v, s, t, _)| v == id && s == lyrics.provider.key() && t == target)
        .map(|(_, _, _, e)| e);
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    let roman = lyrics
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if !show_roman || l.instrumental {
                return None;
            }
            if let Some(r) = l.romanization.as_deref().filter(|r| !same(r, &l.text)) {
                return Some(if l.timed_roman.is_empty() {
                    karaoke::Roman::Text(r)
                } else {
                    karaoke::Roman::Timed(&l.timed_roman, r)
                });
            }
            let r = extras?.roman.get(i)?.as_deref()?;
            (!same(r, &l.text)).then_some(karaoke::Roman::Text(r))
        })
        .collect();
    let trans = lyrics
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if !show_trans || l.instrumental {
                return None;
            }
            let t = super::lyric_prefs::shipped_translation(l, target)
                .or_else(|| extras?.trans.get(i)?.as_deref())?;
            (!same(t, &l.text)).then_some(t)
        })
        .collect();
    (roman, trans)
}

fn synced(
    app: &mut App,
    ui: &mut Ui,
    rect: Rect,
    id: &str,
    lyrics: &Lyrics,
    now: f64,
    narrow: bool,
) {
    let style = &app.look().lyrics;
    let accent = app.accent_color();
    let centered = narrow || style.align == crate::preset::Align::Center;
    let playing = if app.mix_hold().is_some() {
        app.audio.status.outgoing_playing()
    } else {
        app.playing()
    };
    // Audible position: the device plays what the player hands it a buffer later. A
    // handoff's first half is still the outgoing song's tail, which lines up with it.
    let pos = match app.mix_hold() {
        Some(h) => app.mix_hold_pos(h) as f64 - app.audio.status.latency().as_secs_f64(),
        None => {
            app.audio.status.position_smooth().as_secs_f64()
                - app.audio.status.latency().as_secs_f64()
        }
    };
    let pos = app.lyric_clock.tick(pos, playing, now);
    let t = pos
        - app
            .lyric_prefs
            .offset(id, lyrics.provider, lyrics.sync == Sync::Word);
    let (roman, trans) = decorations(
        app.show_roman,
        app.show_trans,
        &app.lyric_prefs.target,
        app.lyrics_extras.as_ref(),
        id,
        lyrics,
    );
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut h);
        lyrics.provider.key().hash(&mut h);
        app.theme_id.hash(&mut h);
        for r in &roman {
            match r {
                Some(karaoke::Roman::Timed(_, s)) | Some(karaoke::Roman::Text(s)) => s.hash(&mut h),
                None => 0u8.hash(&mut h),
            }
        }
        trans.hash(&mut h);
        h.finish()
    };
    let scale = app.lyric_prefs.text_scale;
    let frame = karaoke::Frame {
        lyrics,
        key,
        roman,
        trans,
        t,
        playing,
        now,
        rect,
        style,
        accent,
        centered,
        scale,
    };
    // The view lives in `app`; the frame borrows `app` for decorations, so swap it out.
    let mut view = std::mem::take(&mut app.lyric_view);
    let out = if karaoke::dev_off("view") {
        karaoke::Out {
            seek: None,
            animating: true,
            user_scrolling: false,
        }
    } else {
        view.show(ui, frame)
    };
    app.lyric_view = view;
    if let Some(s) = out.seek {
        app.actions.push(Action::Seek(s as f32));
    }
    if out.animating {
        ui.ctx().request_repaint();
    }
    // The extension's `.autoscroll-resume-button` (YouTube Music's rem is 10 px): a frosted
    // pill under the top edge in the lyrics font at 600, 1.75rem; padding .5rem 1rem;
    // white 5% fill, 1px white 10% border, radius 1rem, over a 5px backdrop blur (which
    // reads as about twice those on screen). It slides down from -3em to 2em as it fades
    // in, and its text glows on hover.
    let shown = theme::anim_bool(ui.ctx(), "lyr-resume", out.user_scrolling, 0.2);
    if shown > 0.0 {
        let font = theme::lyric_font(&style.font, crate::preset::Weight::Semibold, 17.5);
        let g = widgets::galley(
            ui,
            "Resume Autoscroll",
            font,
            Color32::WHITE,
            rect.width() - 40.0,
        );
        let size = g.size() + vec2(20.0, 10.0) + Vec2::splat(2.0);
        let em = 17.5;
        let y = rect.top() + 8.0 + egui::lerp(-3.0 * em..=0.5 * em, theme::ease_out(shown));
        let r = Rect::from_min_size(pos2(rect.center().x - size.x / 2.0, y), size);
        let resp = ui.interact(
            r,
            ui.scope_id().with("lyr-resume-btn"),
            if out.user_scrolling {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let resp = named(resp, "Resume Autoscroll").on_hover_cursor(egui::CursorIcon::PointingHand);
        let hover = theme::anim_bool(
            ui.ctx(),
            "lyr-resume-h",
            resp.hovered() && out.user_scrolling,
            0.25,
        );
        let p = ui.painter().with_clip_rect(rect.expand2(vec2(0.0, 4.0)));
        p.rect_filled(r, 10.0, theme::with_alpha(Color32::WHITE, 0.10 * shown));
        p.rect_stroke(
            r,
            10.0,
            egui::Stroke::new(1.0, theme::with_alpha(Color32::WHITE, 0.2 * shown)),
            egui::StrokeKind::Inside,
        );
        let at = r.center() - g.size() / 2.0;
        if hover > 0.0
            && let Some((tex, glow_rect, uv)) =
                app.lyric_view.text_glow(ui.ctx(), g.clone(), at, 15.0)
        {
            // `text-shadow: 0 0 1.5rem var(--blyrics-glow-color)`: a real blur of the letters.
            let glow = crate::preset::paint(&style.glow_color, accent);
            p.image(tex, glow_rect, uv, theme::with_alpha(glow, hover * shown));
        }
        p.galley_with_override_text_color(at, g, theme::with_alpha(Color32::WHITE, shown));
        if shown < 1.0 {
            ui.ctx().request_repaint();
        }
        if resp.clicked() {
            app.lyric_view.resume();
        }
    }
}

fn plain_lyrics(app: &mut App, ui: &mut Ui, rect: Rect, lyrics: &Lyrics) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    egui::ScrollArea::vertical()
        .id_salt("plain-lyrics")
        .auto_shrink(false)
        .show(&mut child, |ui| {
            ui.label(
                egui::RichText::new("These lyrics aren't synced")
                    .font(theme::regular(13.0))
                    .color(theme::text_faint()),
            );
            ui.add_space(14.0);
            let style = &app.look().lyrics;
            let size = (32.0 * style.size.clamp(0.6, 1.6))
                .min(rect.width() / 12.5)
                .max(18.0);
            for l in &lyrics.lines {
                let font = theme::lyric_font_for(&style.font, style.weight, size, &l.text);
                let color = theme::with_alpha(Color32::WHITE, 0.85);
                if crate::bidi::has_rtl(&l.text) {
                    // Wrapped in reading order, each row in display order; RTL lines start on the right.
                    let width = ui.available_width();
                    let g =
                        super::widgets::galley_wrapped(ui, &l.text, font, color, width, usize::MAX);
                    let (r, _) = ui.allocate_exact_size(vec2(width, g.size().y), Sense::hover());
                    let x = if crate::bidi::rtl_base(&l.text) {
                        r.right() - g.size().x
                    } else {
                        r.left()
                    };
                    ui.painter().galley(pos2(x, r.top()), g, color);
                } else {
                    ui.label(egui::RichText::new(&l.text).font(font).color(color));
                }
                ui.add_space(size * 0.25);
            }
            ui.add_space(80.0);
        });
}

/// Sync-type colours from the extension's dock (syllable, word, line, unsynced).
fn sync_color(k: SyncKind) -> Color32 {
    match k {
        SyncKind::Syllable => Color32::from_rgb(196, 160, 255),
        SyncKind::Word => Color32::from_rgb(130, 200, 255),
        SyncKind::Line => Color32::from_rgb(255, 205, 110),
        SyncKind::Unsynced => Color32::from_rgb(170, 170, 170),
    }
}

fn sync_label(k: SyncKind) -> &'static str {
    match k {
        SyncKind::Syllable => "Syllable synced",
        SyncKind::Word => "Word synced",
        SyncKind::Line => "Line synced",
        SyncKind::Unsynced => "Not synced",
    }
}

/// The ⋯ menu: the song's actions, and with lyrics showing, the source picker,
/// translation and romanization toggles, and this song's timing offset above them.
// COMMANDZTAIN_DIRECT_ALARM_V2
// One-tap alarm icon beside the song's other Now Playing actions.
// The popup controls the existing app-wide sleep timer; no new timer thread.
fn sleep_alarm_button(app: &mut App, ui: &mut Ui, rect: Rect) {
    let response = ui.interact(
        rect,
        ui.scope_id().with("np-direct-sleep-alarm-v2"),
        Sense::click(),
    );
    let active = super::np_extras::sleep_remaining(ui.ctx());
    let description = match active {
        Some(remaining) => format!("Sleep timer: {} min left", (remaining.as_secs() + 59) / 60),
        None => "Set sleep timer".to_owned(),
    };
    let response = named(response, &description)
        .on_hover_text(&description)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let opened = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
    // COMMANDZTAIN_DIRECT_ALARM_CIRCLE_V4: match the 34px circular More button.
    let highlighted = response.hovered() || opened || active.is_some();
    let fill = if highlighted { 0.19 } else { 0.09 };
    ui.painter()
        .circle_filled(rect.center(), 17.0, theme::glass(fill));
    let center = rect.center();
    let tint = if active.is_some() {
        app.accent_color()
    } else {
        theme::text()
    };
    let stroke = egui::Stroke::new(1.7, tint);
    let painter = ui.painter();
    painter.circle_stroke(center, 7.0, stroke);
    painter.line_segment([center, center + vec2(0.0, -3.8)], stroke);
    painter.line_segment([center, center + vec2(3.0, 1.5)], stroke);
    painter.line_segment(
        [center + vec2(-5.0, -9.0), center + vec2(-8.0, -5.5)],
        stroke,
    );
    painter.line_segment([center + vec2(5.0, -9.0), center + vec2(8.0, -5.5)], stroke);
    painter.line_segment([center + vec2(-5.0, 6.5), center + vec2(-6.5, 9.0)], stroke);
    painter.line_segment([center + vec2(5.0, 6.5), center + vec2(6.5, 9.0)], stroke);

    egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(222.0);
            ui.label(&description);
            ui.separator();
            for minutes in [1_u64, 15, 30, 45, 60] {
                if widgets::menu_action(ui, None, &format!("Pause in {minutes} min")) {
                    super::np_extras::set_sleep_timer(ui.ctx(), minutes);
                    app.toast(format!("Sleep timer set for {minutes} minutes"));
                }
            }
            ui.separator();
            ui.label("Fade-out duration");

            let selected_fade = super::np_extras::sleep_fade_secs(ui.ctx());

            ui.horizontal_wrapped(|ui| {
                for seconds in [0_u64, 10, 30, 60] {
                    let label = if seconds == 0 {
                        "Off".to_owned()
                    } else {
                        format!("{seconds}s")
                    };

                    if ui
                        .selectable_label(selected_fade == seconds, label)
                        .clicked()
                    {
                        super::np_extras::set_sleep_fade_secs(ui.ctx(), seconds);
                    }
                }
            });

            if active.is_some() {
                ui.separator();
                if widgets::menu_action(ui, None, "Cancel timer") {
                    super::np_extras::clear_sleep_timer(ui.ctx());
                    app.toast("Sleep timer cancelled");
                }
            }
        });
}

fn options_menu(app: &mut App, ui: &mut Ui, rect: Rect, track: &crate::model::Track, lyrics: bool) {
    let resp = ui.interact(rect, ui.scope_id().with("np-options"), Sense::click());
    let resp = named(resp, "Options").on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.12);
    ui.painter()
        .circle_filled(rect.center(), 17.0, theme::glass(0.09 + 0.07 * h));
    for dx in [-6.0, 0.0, 6.0] {
        ui.painter().circle_filled(
            rect.center() + vec2(dx, 0.0),
            1.9,
            theme::with_alpha(Color32::WHITE, 0.75 + 0.25 * h),
        );
    }
    egui::Popup::menu(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(276.0);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            // Keep all actions reachable on short windows. The popup itself remains a
            // single scroll target, rather than extending below the display edge.
            let max_height = (ui.ctx().content_rect().height() - 48.0).clamp(180.0, 480.0);
            egui::ScrollArea::vertical()
                .id_salt("np-options-scroll")
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    let liked = app.liked.contains(&track.id);
                    if lyrics {
                        lyric_options(app, ui);
                        menu_divider(ui);
                    }
                    // Both playback effects live in Settings too. This compact panel
                    // makes them reachable without leaving Now Playing.
                    if menu_expandable_row(ui, "np-effects-expanded", "Playback speed & pitch") {
                        playback_effects_options(app, ui);
                    }
                    menu_divider(ui);
                    widgets::song_actions(ui, track, liked, None, &mut app.actions);
                    menu_divider(ui);
                    if widgets::menu_action(ui, None, "Share song") {
                        app.actions
                            .push(Action::Share(crate::model::Target::Song(track.clone())));
                    }
                    if widgets::menu_action(ui, None, "Song Info & Credits") {
                        super::np_extras::open_song_info(ui.ctx(), track);
                    }
                    if let Some(id) = track.album.as_ref().and_then(|a| a.id.as_ref()) {
                        if widgets::menu_action(ui, None, "Open album") {
                            app.np_open = false;
                            app.actions
                                .push(Action::Open(crate::model::Target::Album(id.clone())));
                        }
                    }
                    if let Some(id) = track.first_artist_id() {
                        if widgets::menu_action(ui, None, "Open artist") {
                            app.np_open = false;
                            app.actions
                                .push(Action::Open(crate::model::Target::Artist(id.to_owned())));
                        }
                    }
                    if widgets::menu_action(ui, None, "Copy diagnostic log") {
                        super::np_extras::copy_diagnostic_log(app, ui);
                    }
                    if app.no_lyrics() {
                        menu_divider(ui);
                        if widgets::menu_action(ui, None, "Retry lyrics") {
                            log::info!("lyrics: manually retrying {}", track.id);
                            app.refresh_lyrics(track.clone());
                        }
                    }
                    menu_divider(ui);
                    if widgets::menu_action(ui, Some(icon::LIST_PLUS), "Play next") {
                        app.actions.push(Action::PlayNext(track.clone()));
                    }
                    if widgets::menu_action(ui, Some(icon::LIST_MUSIC), "Add to queue") {
                        app.actions.push(Action::Enqueue(track.clone()));
                    }
                    let queue = app.np_tab == NpTab::UpNext;
                    if widgets::menu_action(
                        ui,
                        Some(icon::LIST_MUSIC),
                        if queue { "View lyrics" } else { "View queue" },
                    ) {
                        app.np_tab = if queue { NpTab::Lyrics } else { NpTab::UpNext };
                    }
                    if widgets::menu_action(ui, Some(icon::RADIO), "Start radio") {
                        app.actions.push(Action::Radio(track.clone()));
                    }
                    let hires_playing = app
                        .audio_info
                        .as_ref()
                        .is_some_and(|(_, i)| i.lossless() || i.atmos);
                    if hires_playing || !app.hires_sources.is_empty() {
                        menu_divider(ui);
                        if hires_playing {
                            if widgets::menu_action(ui, Some(icon::MUSIC), "Revert quality") {
                                app.actions.push(Action::RevertQuality);
                            }
                        }
                        if !app.hires_sources.is_empty()
                            && widgets::menu_action(
                                ui,
                                Some(icon::MUSIC),
                                "Retry / upgrade quality",
                            )
                        {
                            app.actions.push(Action::UpgradeQuality);
                        }
                    }
                    ui.add_space(4.0);
                });
        });
}

fn lyric_options(app: &mut App, ui: &mut Ui) {
    let Some((id, set)) = app.lyrics.as_ref() else {
        return;
    };
    let id = id.clone();
    let available = app.lyric_prefs.available(set);
    let Some(shown) = app.lyric_prefs.choose(&id, set) else {
        return;
    };
    let n = available.len();
    let mut pick = None;
    // The full source list is often taller than the Now Playing window. Keep
    // it collapsed by default; users can expand it to choose a provider.
    let source_label = if n > 1 {
        format!("Lyrics source ({n})")
    } else {
        "Lyrics source".to_owned()
    };
    if menu_expandable_row(ui, "np-lyrics-sources-expanded", &source_label) {
        menu_caption(
            ui,
            if n > 1 {
                "AVAILABLE SOURCES"
            } else {
                "ONLY ONE SOURCE"
            },
        );
        for p in &available {
            if source_row(ui, p.name(), p.sync(), *p == shown) {
                pick = Some(*p);
            }
        }
        menu_divider(ui);
    }
    let tip = format!("Translation · {}", lang_name(&app.lyric_prefs.target));
    switch_row(ui, &tip, &mut app.show_trans);
    switch_row(ui, "Romanization", &mut app.show_roman);
    // This song's timing for the shown source: ‹ +0.0s ›
    let off = app.lyric_prefs.song_offset(&id, shown);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    ui.painter().text(
        pos2(row.left() + 12.0, row.center().y),
        egui::Align2::LEFT_CENTER,
        "Timing",
        theme::regular(14.0),
        theme::text(),
    );
    let mut sub = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(row.shrink2(vec2(8.0, 0.0)))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    sub.spacing_mut().item_spacing.x = 2.0;
    if mini_icon(&mut sub, icon::CHEVRON_RIGHT, "Lyrics later (+0.1 s)", true).clicked() {
        app.lyric_prefs.set_song_offset(&id, shown, off + 0.1);
    }
    let label = format!("{off:+.1}s").replace("+0.0", "0.0");
    if mini_text(
        &mut sub,
        &label,
        false,
        "This song's lyrics timing. Double-click to reset.",
    )
    .double_clicked()
    {
        app.lyric_prefs.set_song_offset(&id, shown, 0.0);
    }
    if mini_icon(
        &mut sub,
        icon::CHEVRON_LEFT,
        "Lyrics earlier (−0.1 s)",
        true,
    )
    .clicked()
    {
        app.lyric_prefs.set_song_offset(&id, shown, off - 0.1);
    }
    if let Some(p) = pick.filter(|p| *p != shown) {
        app.lyric_prefs.pick(&id, set, p);
        log::info!(
            "lyrics: showing {} ({}/{}) by choice",
            p.key(),
            available.iter().position(|x| *x == p).map_or(0, |i| i + 1),
            n
        );
        app.lyric_view.reset();
    }
}

/// A non-closing menu row, suitable for nested quick settings. A regular
/// `widgets::menu_action` would close the popup as soon as it was clicked.
fn menu_expandable_row(ui: &mut Ui, key: &'static str, label: &str) -> bool {
    let id = egui::Id::new(key);
    let mut expanded = ui.ctx().data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let response = named(response, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() {
        expanded = !expanded;
        ui.ctx().data_mut(|d| d.insert_temp(id, expanded));
    }
    if response.hovered() {
        ui.painter().rect_filled(rect, 7.0, theme::glass(0.12));
    }
    ui.painter().text(
        pos2(rect.left() + 12.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::semibold(13.5),
        theme::text(),
    );
    widgets::icon_at(
        ui,
        pos2(rect.right() - 19.0, rect.center().y),
        if expanded {
            icon::CHEVRON_UP
        } else {
            icon::CHEVRON_DOWN
        },
        16.0,
        theme::text_dim(),
    );
    expanded
}

/// Song-specific Apply / Reset controls. Moving a slider does not restart
/// playback; Apply explicitly sends the new DSP configuration to the engine.
/// Starting the next song resets the requested effects without seeking
/// the outgoing decoder during a crossfade.
fn playback_effects_options(app: &mut App, ui: &mut Ui) {
    ui.add_space(6.0);
    ui.vertical(|ui| {
        ui.add(
            egui::Slider::new(&mut app.playback_speed, 0.5..=2.0)
                .step_by(0.05)
                .text("Speed")
                .suffix("x"),
        );
        ui.add(
            egui::Slider::new(&mut app.playback_pitch, -12..=12)
                .text("Pitch")
                .suffix(" st"),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Apply").clicked() {
                app.audio
                    .set_effects(app.playback_speed, app.playback_pitch);
            }
            if ui.button("Reset (1x / 0 st)").clicked() {
                app.playback_speed = 1.0;
                app.playback_pitch = 0;
                app.audio.set_effects(1.0, 0);
            }
        });
        ui.label(
            egui::RichText::new(
                "Effects apply to this song only. Non-default processing alters decoded audio and may briefly reopen playback.",
            )
            .font(theme::regular(11.5))
            .color(theme::text_dim()),
        );
    });
    ui.add_space(6.0);
}

fn menu_caption(ui: &mut Ui, text: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().text(
        pos2(r.left() + 12.0, r.center().y + 2.0),
        egui::Align2::LEFT_CENTER,
        text,
        theme::semibold(11.0),
        theme::text_faint(),
    );
}

fn menu_divider(ui: &mut Ui) {
    ui.add_space(5.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter()
        .rect_filled(r.shrink2(vec2(8.0, 0.0)), 0.0, theme::glass(0.08));
    ui.add_space(5.0);
}

// ------------------------------------------------------------------ audio quality

fn badge_font(small: bool) -> egui::FontId {
    theme::semibold(if small { 9.0 } else { 11.0 })
}

fn glyph_side(small: bool) -> f32 {
    if small { 11.0 } else { 13.0 }
}

/// Whether the mark leads with an icon: Apple's lossless wave, or Dolby's double-D.
fn has_quality_glyph(info: &crate::hires::Info) -> bool {
    info.atmos || info.lossless()
}

/// Apple's own marks, from its "Symbols used in Music" page.
fn quality_icon(atmos: bool) -> &'static [u8] {
    if atmos {
        include_bytes!("../../assets/quality/atmos.png")
    } else {
        include_bytes!("../../assets/quality/lossless.png")
    }
}

fn quality_icon_aspect(atmos: bool) -> f32 {
    if atmos { 78.0 / 60.0 } else { 86.0 / 60.0 }
}

/// The icon as white pixels with its own alpha, so it takes the badge's tint.
fn quality_icon_texture(ui: &Ui, atmos: bool) -> egui::TextureHandle {
    let ctx = ui.ctx();
    let id = egui::Id::new(("quality-icon", atmos));
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return tex;
    }
    let rgba = image::load_from_memory(quality_icon(atmos))
        .expect("quality icon")
        .to_rgba8();
    let mut img = egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    );
    for p in &mut img.pixels {
        *p = Color32::from_white_alpha(p.a());
    }
    let tex = ctx.load_texture(
        if atmos {
            "apple-atmos"
        } else {
            "apple-lossless"
        },
        img,
        egui::TextureOptions::LINEAR,
    );
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    tex
}

fn paint_quality_icon(ui: &Ui, center: egui::Pos2, height: f32, atmos: bool, tint: Color32) {
    let w = height * quality_icon_aspect(atmos);
    let rect = Rect::from_center_size(center, vec2(w, height));
    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    ui.painter()
        .image(quality_icon_texture(ui, atmos).id(), rect, uv, tint);
}

/// How wide the quality mark is, so a line can leave room for it.
pub(super) fn audio_badge_width(ui: &Ui, app: &App, small: bool) -> f32 {
    let Some((_, info)) = app.audio_info.as_ref() else {
        return 0.0;
    };
    let label = if app.mixing() { "Mixing" } else { info.badge() };
    let text = widgets::galley(ui, label, badge_font(small), Color32::WHITE, 200.0)
        .size()
        .x;
    if has_quality_glyph(info) {
        text + glyph_side(small) * quality_icon_aspect(info.atmos) + 5.0
    } else {
        text
    }
}

/// The quality mark — a glyph and the stream's name, tinted with the theme — drawn at
/// `at`; a click opens its details. Returns how much room it took.
pub(super) fn audio_badge(app: &App, ui: &mut Ui, at: egui::Pos2, small: bool) -> f32 {
    let Some((_, info)) = app.audio_info.as_ref() else {
        return 0.0;
    };
    let font = badge_font(small);
    // A mix in progress wears its own name over the quality mark; the details keep the truth.
    let g = widgets::galley(
        ui,
        if app.mixing() { "Mixing" } else { info.badge() },
        font,
        Color32::WHITE,
        200.0,
    );
    let gh = glyph_side(small);
    let glyph = has_quality_glyph(info);
    let w = audio_badge_width(ui, app, small);
    let h = g.size().y.max(if glyph { gh } else { 0.0 });
    let rect = Rect::from_min_size(at, vec2(w, h));
    let click_rect = if small {
        rect.expand(3.0)
    } else {
        rect.expand2(vec2(8.0, 5.0))
    };
    if !small {
        ui.painter()
            .rect_filled(click_rect, 9.0, Color32::from_white_alpha(24));
    }
    let resp = ui.interact(
        click_rect,
        ui.scope_id().with("audio-badge"),
        Sense::click(),
    );
    let resp = named(resp, "Audio quality").on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let hover = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.12);
    // Lossless and Atmos wear the song's colour; anything lossy stays quiet.
    let (ink, mark) = if info.lossless() || info.atmos {
        let accent = app.accent_color();
        (
            theme::lerp_color(accent, Color32::WHITE, 0.10 + 0.30 * hover),
            theme::with_alpha(accent, 0.85 + 0.15 * hover),
        )
    } else {
        (
            theme::with_alpha(theme::text_dim(), 0.85 + 0.15 * hover),
            theme::text_dim(),
        )
    };
    let mut x = at.x;
    if glyph {
        let icon_w = gh * quality_icon_aspect(info.atmos);
        paint_quality_icon(
            ui,
            pos2(x + icon_w / 2.0, at.y + h / 2.0),
            gh,
            info.atmos,
            mark,
        );
        x += icon_w + 5.0;
    }
    ui.painter()
        .galley(pos2(x, at.y + (h - g.size().y) / 2.0), g, ink);
    egui::Popup::menu(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| audio_info_menu(ui, info));
    w
}

/// Just the quality glyph, centred on `center`, for the mini player's artist line.
pub(super) fn audio_badge_icon_width(app: &App, small: bool) -> f32 {
    let Some((_, info)) = app
        .audio_info
        .as_ref()
        .filter(|(_, i)| has_quality_glyph(i))
    else {
        return 0.0;
    };
    glyph_side(small) * quality_icon_aspect(info.atmos)
}

pub(super) fn audio_badge_icon(app: &App, ui: &mut Ui, center: egui::Pos2, small: bool) {
    let Some((_, info)) = app
        .audio_info
        .as_ref()
        .filter(|(_, i)| has_quality_glyph(i))
    else {
        return;
    };
    let gh = glyph_side(small);
    let rect = Rect::from_center_size(center, vec2(gh * quality_icon_aspect(info.atmos), gh));
    let resp = ui.interact(rect, ui.scope_id().with("audio-badge"), Sense::click());
    let resp = named(resp, "Audio quality").on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let hover = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.12);
    let accent = app.accent_color();
    let mark = theme::with_alpha(accent, 0.85 + 0.15 * hover);
    paint_quality_icon(ui, center, gh, info.atmos, mark);
    egui::Popup::menu(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| audio_info_menu(ui, info));
}

/// What the stream is: its source, format and the numbers under those.
fn audio_info_menu(ui: &mut Ui, info: &crate::hires::Info) {
    ui.set_width(300.0);
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    ui.add_space(4.0);
    menu_caption(ui, "REPORTED AUDIO QUALITY");
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    let g = widgets::galley(
        ui,
        info.badge(),
        theme::semibold(17.0),
        theme::text(),
        200.0,
    );
    let mut x = r.left() + 12.0;
    if has_quality_glyph(info) {
        let ih = 17.0;
        let icon_w = ih * quality_icon_aspect(info.atmos);
        paint_quality_icon(
            ui,
            pos2(x + icon_w / 2.0, r.center().y),
            ih,
            info.atmos,
            theme::text(),
        );
        x += icon_w + 8.0;
    }
    ui.painter().galley(
        pos2(x, r.center().y - g.size().y / 2.0),
        g.clone(),
        theme::text(),
    );
    menu_divider(ui);
    info_row(
        ui,
        "Source",
        if info.source.is_empty() {
            &info.host
        } else {
            &info.source
        },
    );
    if !info.codec.is_empty() {
        info_row(ui, "Codec", &info.codec.to_ascii_uppercase());
    }
    if let Some(kbps) = bitrate(info) {
        info_row(ui, "Bitrate", &format!("{} kbps", thousands(kbps)));
    }
    if let Some(hz) = info.sample_rate {
        info_row(ui, "Sample rate", &rate_text(hz));
    }
    if let Some(bits) = info.bit_depth {
        info_row(ui, "Bit depth", &format!("{bits}-bit"));
    }
    if let Some(n) = info.channels {
        let text = match n {
            1 => "Mono".to_owned(),
            2 => "Stereo".to_owned(),
            _ => format!("{n} channels"),
        };
        info_row(ui, "Channels", &text);
    }
    if info.size > 0 {
        info_row(ui, "Size", &size_text(info.size));
    }
    if info.duration_ms > 0 {
        info_row(
            ui,
            "Duration",
            &super::fmt_time((info.duration_ms / 1000) as u32),
        );
    }
    ui.add_space(6.0);
}

fn info_row(ui: &mut Ui, label: &str, value: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    ui.painter().text(
        pos2(r.left() + 12.0, r.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::regular(13.0),
        theme::text_dim(),
    );
    let g = widgets::galley(ui, value, theme::semibold(13.0), theme::text(), 190.0);
    ui.painter().galley(
        pos2(
            r.right() - 12.0 - g.size().x,
            r.center().y - g.size().y / 2.0,
        ),
        g,
        theme::text(),
    );
}

/// The stated bitrate, or the one the file's size and length imply.
fn bitrate(info: &crate::hires::Info) -> Option<u32> {
    info.bitrate_kbps
        .or_else(|| {
            (info.duration_ms > 0 && info.size > 0)
                .then(|| (info.size * 8 / info.duration_ms) as u32)
        })
        .filter(|k| *k > 0)
}

fn thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn rate_text(hz: u32) -> String {
    if hz % 1000 == 0 {
        format!("{} kHz", hz / 1000)
    } else {
        format!("{:.1} kHz", hz as f64 / 1000.0)
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}

/// A lyrics source: its sync type's dot, name and sync type, with a check on the one shown.
fn source_row(ui: &mut Ui, name: &str, sync: SyncKind, current: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
    let resp = named(resp, &format!("Lyrics source {name}"))
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 || current {
        ui.painter().rect_filled(
            rect,
            8.0,
            theme::glass(0.05 * current as u8 as f32 + 0.08 * h),
        );
    }
    ui.painter().circle_filled(
        pos2(rect.left() + 19.0, rect.center().y),
        3.5,
        sync_color(sync),
    );
    let x = rect.left() + 40.0;
    text_at(
        ui,
        pos2(x, rect.top() + 6.0),
        name,
        theme::semibold(13.5),
        theme::text(),
        rect.right() - x - 34.0,
    );
    text_at(
        ui,
        pos2(x, rect.top() + 24.0),
        sync_label(sync),
        theme::regular(12.0),
        theme::text_dim(),
        rect.right() - x - 34.0,
    );
    if current {
        widgets::icon_at(
            ui,
            pos2(rect.right() - 18.0, rect.center().y),
            icon::CHECK,
            16.0,
            theme::text(),
        );
    }
    resp.clicked()
}

/// A label with an on/off switch; the whole row toggles.
fn switch_row(ui: &mut Ui, label: &str, on: &mut bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect, 8.0, theme::glass(0.08 * h));
    }
    ui.painter().text(
        pos2(rect.left() + 12.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        theme::regular(14.0),
        theme::text(),
    );
    let t = theme::anim_bool(ui.ctx(), resp.id.with("t"), *on, 0.16);
    let track =
        Rect::from_center_size(pos2(rect.right() - 30.0, rect.center().y), vec2(36.0, 20.0));
    let accent = ui
        .ctx()
        .data(|d| d.get_temp::<Color32>(egui::Id::unique("accent")))
        .unwrap_or(theme::RED);
    ui.painter().rect_filled(
        track,
        10.0,
        theme::lerp_color(theme::glass(0.16 + 0.06 * h), accent, t),
    );
    let knob = pos2(
        egui::lerp(track.left() + 10.0..=track.right() - 10.0, t),
        track.center().y,
    );
    ui.painter().circle_filled(knob, 8.0, Color32::WHITE);
}

/// A small icon button (24 × 24).
fn mini_icon(ui: &mut Ui, glyph: char, tip: &str, enabled: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        vec2(22.0, 24.0),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let resp = named(resp, tip).on_hover_text(tip);
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() && enabled, 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect, 7.0, theme::glass(0.12 * h));
    }
    let a = if enabled { 0.6 + 0.35 * h } else { 0.25 };
    widgets::icon_at(
        ui,
        rect.center(),
        glyph,
        14.0,
        theme::with_alpha(Color32::WHITE, a),
    );
    resp
}

/// A small text toggle or label (24 px tall), highlighted when `on`.
fn mini_text(ui: &mut Ui, text: &str, on: bool, tip: &str) -> egui::Response {
    let font = theme::semibold(12.0);
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font, Color32::WHITE));
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 12.0, 24.0), Sense::click());
    let resp = named(resp, tip)
        .on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    let gold = Color32::from_rgb(255, 214, 120);
    let fill = if on {
        theme::with_alpha(Color32::from_rgb(255, 196, 64), 0.16 + 0.06 * h)
    } else {
        theme::glass(0.12 * h)
    };
    if fill.a() > 0 {
        ui.painter().rect_filled(rect, 7.0, fill);
    }
    let color = if on {
        gold
    } else {
        theme::with_alpha(Color32::WHITE, 0.6 + 0.35 * h)
    };
    ui.painter()
        .galley_with_override_text_color(rect.center() - g.size() / 2.0, g, color);
    resp
}

fn lang_name(code: &str) -> &str {
    super::lyric_prefs::LANGUAGES
        .iter()
        .find(|(c, _)| *c == code)
        .map_or(code, |(_, n)| n)
}

/// COMMANDZTAIN_PARITY_BUILD5_ARTWORK_BLEND
/// Draw actual artwork with graduated transparency.
/// The underlying application background stays visible.

fn paint_immersive_artwork(
    ui: &Ui,
    rect: Rect,
    track: &crate::model::Track,
    brightness: f32,
    px: u32,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }

    let thumbs = np_visual_thumbs(track);

    let Some(url) = widgets::immersive_cover_url(ui.ctx(), thumbs.as_ref(), px) else {
        return;
    };

    let Ok(egui::load::TexturePoll::Ready { texture }) =
        egui::Image::new(url.as_str()).load_for_size(ui.ctx(), rect.size())
    else {
        // The existing image loader wakes the UI when ready.
        return;
    };

    let image_aspect = texture.size.x / texture.size.y.max(1.0);

    let target_aspect = rect.width() / rect.height().max(1.0);

    // Center crop without stretching the artwork.
    let (u_span, v_span) = if image_aspect > target_aspect {
        (target_aspect / image_aspect, 1.0)
    } else {
        (1.0, image_aspect / target_aspect)
    };

    let u0 = (1.0 - u_span) * 0.5;
    let v0 = (1.0 - v_span) * 0.5;

    const COLS: usize = 24;
    const ROWS: usize = 32;

    let mut mesh = egui::Mesh::with_texture(texture.id);

    fn smoothstep(v: f32) -> f32 {
        let x = v.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    }

    for y in 0..=ROWS {
        let fy = y as f32 / ROWS as f32;

        // Keep the upper artwork visible.
        // Gradually dissolve its bottom into the theme.
        let bottom = smoothstep((1.0 - fy) / 0.42);

        let top = smoothstep(fy / 0.06);

        for x in 0..=COLS {
            let fx = x as f32 / COLS as f32;

            let side = smoothstep(fx.min(1.0 - fx) / 0.09);

            let alpha = (bottom * top * side * 255.0).clamp(0.0, 255.0) as u8;

            let tint = Color32::from_white_alpha(alpha).gamma_multiply(brightness.clamp(0.1, 1.0));

            mesh.vertices.push(egui::epaint::Vertex {
                pos: pos2(
                    rect.left() + fx * rect.width(),
                    rect.top() + fy * rect.height(),
                ),
                uv: pos2(u0 + fx * u_span, v0 + fy * v_span),
                color: tint,
            });
        }
    }

    let stride = COLS + 1;

    for y in 0..ROWS {
        for x in 0..COLS {
            let a = (y * stride + x) as u32;
            let b = a + 1;
            let c = a + stride as u32;
            let d = c + 1;

            mesh.add_triangle(a, b, c);
            mesh.add_triangle(b, d, c);
        }
    }

    ui.painter().add(egui::Shape::mesh(mesh));
}

// COMMANDZTAIN_V251_BUILD22_SWIPE_DISMISS

fn dismiss_swipe(delta: Vec2) -> bool {
    // Reject short, upward and horizontal gestures.
    delta.y >= 72.0 && delta.y >= delta.x.abs() * 1.5
}

fn close_player(app: &mut App, ctx: &egui::Context) {
    app.np_open = false;
    if app.fullscreen {
        app.set_fullscreen(ctx, false);
    }
    ctx.request_repaint();
}

fn blank_header_drag_rect(
    header: Rect,
    left_clear: f32,
    right_clear: f32,
    top: f32,
) -> Option<Rect> {
    // Four logical pixels of extra clearance on either side of the controls.
    let left = left_clear.max(header.left()) + 4.0;
    let right = right_clear.min(header.right()) - 4.0;
    (right > left).then(|| Rect::from_min_max(pos2(left, top), pos2(right, header.bottom() + 12.0)))
}

fn surface_swipe_origin(
    rect: Rect,
    screen: Rect,
    header_drag: Option<Rect>,
    point: egui::Pos2,
) -> bool {
    rect.intersect(screen).contains(point)
        && (point.y >= rect.top() + 76.0
            || header_drag.is_some_and(|header| header.contains(point)))
}

/// Track only egui's selected primary drag target. Idle responses must never
/// erase another target's drag state (especially the chevron vs. the surface).
fn track_dismiss_drag(
    ctx: &egui::Context,
    response: &egui::Response,
    progress: f32,
    open: bool,
    allow_start: bool,
) -> bool {
    let owner = response.id;
    let existing = ctx.data(|d| d.get_temp::<DismissGesture>(dismiss_gesture_id()));
    let ours = existing.filter(|g| g.owner == owner);
    if open && response.dragged_by(egui::PointerButton::Primary) {
        let gesture = ours.or_else(|| {
            if !allow_start || existing.is_some() {
                return None;
            }
            ctx.input(|i| i.pointer.press_origin())
                .map(|origin| DismissGesture {
                    owner,
                    origin,
                    start: progress,
                })
        });
        if let Some(g) = gesture {
            if let Some(point) = ctx.input(|i| i.pointer.interact_pos()) {
                let height = super::titlebar::content_screen(ctx).height();
                ctx.data_mut(|d| {
                    d.insert_temp(dismiss_gesture_id(), g);
                    d.insert_temp(
                        swipe_position_id(),
                        swipe_position(g.start, point - g.origin, height),
                    );
                });
                ctx.request_repaint();
            }
        }
        return false;
    }
    if let Some(g) = ours {
        let released = response.drag_stopped_by(egui::PointerButton::Primary);
        let end = response
            .interact_pointer_pos()
            .or_else(|| ctx.input(|i| i.pointer.interact_pos()));
        ctx.data_mut(|d| {
            d.remove::<DismissGesture>(dismiss_gesture_id());
            d.remove::<f32>(swipe_position_id());
        });
        ctx.request_repaint();
        return open && released && end.is_some_and(|p| dismiss_swipe(p - g.origin));
    }
    false
}

/// Click normally, or drag downward and release.
fn swipe_dismiss_button(ui: &mut Ui, progress: f32, open: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::click_and_drag());

    let response = named(response, "Close now playing")
        .on_hover_text("Close now playing or drag downward")
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    let ctx = ui.ctx().clone();
    let dragging = response.dragged_by(egui::PointerButton::Primary);
    let dismiss = track_dismiss_drag(&ctx, &response, progress, open, true) || response.clicked();

    // Retain the original circular hover treatment.
    let hover = theme::anim_bool(
        &ctx,
        response.id.with("hover"),
        response.hovered() || dragging,
        0.15,
    );

    if hover > 0.0 {
        ui.painter()
            .circle_filled(rect.center(), 19.0, theme::glass(0.10 * hover));
    }

    let color = theme::lerp_color(theme::text_dim(), theme::text(), hover);

    let center = rect.center();

    ui.painter().line_segment(
        [center + vec2(-5.0, -2.0), center + vec2(0.0, 3.0)],
        egui::Stroke::new(1.8, color),
    );

    ui.painter().line_segment(
        [center + vec2(0.0, 3.0), center + vec2(5.0, -2.0)],
        egui::Stroke::new(1.8, color),
    );

    if response.has_focus() {
        ui.painter()
            .circle_stroke(center, 17.0, egui::Stroke::new(1.0, theme::text()));
    }

    dismiss
}

#[cfg(test)]
mod swipe_dismiss_tests {
    use super::*;

    #[test]
    fn build5a_slide_reaches_exact_endpoints() {
        let mut slide = PlayerSlide {
            from: 0.0,
            target: 1.0,
            started: 0.0,
        };
        assert_eq!(slide.at(0.0), 0.0);
        assert!((slide.at(0.16) - 0.5).abs() < 0.001);
        assert_eq!(slide.at(1.0), 1.0);
        slide.retarget(0.0, 1.0);
        assert_eq!(slide.at(1.0), 1.0);
        assert_eq!(slide.at(2.0), 0.0);
    }

    #[test]
    fn build5a_reversal_starts_at_current_position() {
        let mut slide = PlayerSlide {
            from: 0.0,
            target: 1.0,
            started: 0.0,
        };
        let before = slide.at(0.12);
        slide.retarget(0.0, 0.12);
        assert_eq!(slide.at(0.12), before);
        assert!(slide.at(0.2) < before);
    }

    #[test]
    fn build5a_swipe_tracks_and_clamps() {
        assert!((swipe_position(1.0, vec2(0.0, 120.0), 600.0) - 0.8).abs() < 0.001);
        assert_eq!(swipe_position(1.0, vec2(0.0, 9999.0), 600.0), 0.35);
        assert_eq!(swipe_position(1.0, vec2(120.0, 40.0), 600.0), 1.0);
        assert_eq!(swipe_position(1.0, vec2(0.0, -50.0), 600.0), 1.0);
        assert_eq!(swipe_position(0.2, vec2(0.0, 999.0), 600.0), 0.2);
    }

    #[test]
    fn build5a2_surface_includes_blank_header_not_controls_or_offscreen() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let header = Rect::from_min_max(pos2(32.0, 20.0), pos2(768.0, 64.0));
        let blank = blank_header_drag_rect(header, 90.0, 620.0, 0.0);
        assert!(surface_swipe_origin(
            screen,
            screen,
            blank,
            pos2(400.0, 300.0)
        ));
        assert!(surface_swipe_origin(
            screen,
            screen,
            blank,
            pos2(400.0, 40.0)
        ));
        assert!(!surface_swipe_origin(
            screen,
            screen,
            blank,
            pos2(60.0, 40.0)
        ));
        assert!(!surface_swipe_origin(
            screen,
            screen,
            blank,
            pos2(700.0, 40.0)
        ));
        assert!(!surface_swipe_origin(
            screen,
            screen,
            blank,
            pos2(900.0, 300.0)
        ));
        let shifted = screen.translate(vec2(0.0, 200.0));
        assert!(!surface_swipe_origin(
            shifted,
            screen,
            None,
            pos2(400.0, 100.0)
        ));
        assert!(surface_swipe_origin(
            shifted,
            screen,
            None,
            pos2(400.0, 400.0)
        ));
    }

    #[test]
    fn build5a2_no_blank_header_when_controls_overlap() {
        let header = Rect::from_min_size(pos2(32.0, 20.0), vec2(300.0, 44.0));
        assert!(blank_header_drag_rect(header, 200.0, 190.0, 0.0).is_none());
        assert!(blank_header_drag_rect(header, 100.0, 107.0, 0.0).is_none());
    }

    #[test]
    fn accepts_downward_swipes() {
        assert!(dismiss_swipe(vec2(0.0, 100.0)));
        assert!(dismiss_swipe(vec2(20.0, 90.0)));
    }

    #[test]
    fn rejects_accidental_movements() {
        assert!(!dismiss_swipe(vec2(0.0, 20.0)));
        assert!(!dismiss_swipe(vec2(0.0, -100.0)));
        assert!(!dismiss_swipe(vec2(120.0, 80.0)));
        assert!(!dismiss_swipe(vec2(100.0, 0.0)));
    }
}
