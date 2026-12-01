//! COMMANDZTAIN_VIDEO_EVERYWHERE_V2_DRAG_SMTC
//! Single WebView2 player. The floating pane is draggable on any non-Videos page.
//! Native WebView2 consumes clicks on its picture; drag the header instead.

use super::{App, Page};
use crate::theme;

#[cfg(windows)]
pub(super) fn draw(app: &mut App, ctx: &egui::Context, screen: egui::Rect) {
    if !app.video_active
        || app.page == Page::Videos
        || app.np_open
        || app.fullscreen
        || app.video_fullscreen
        || app.window_hidden
        || app.mini.active()
    {
        return;
    }

    // COMMANDZTAIN_LG31D_DYNAMIC_PIP
    let collapse = super::shell::sidebar_collapse(app, ctx);

    let sidebar_width =
        super::shell::SIDEBAR_W - (super::shell::SIDEBAR_W - super::shell::RAIL_W) * collapse;

    let available = (screen.width() - sidebar_width - 60.0).max(0.0);
    if available < 210.0 || screen.height() < 390.0 {
        app.video_panel.hide();
        return;
    }
    let outer_w = (available * 0.44).clamp(250.0, 410.0);
    let video_w = outer_w - 16.0;
    let video_h = video_w * 9.0 / 16.0;
    let outer_h = video_h + 48.0;
    let x = screen.right() - outer_w - 24.0;
    let y = (screen.bottom() - app.bar_height() - outer_h - 28.0).max(screen.top() + 76.0);

    // Keep the whole pane inside the application, away from the sidebar/top
    // navigation and from the bottom music/video transport capsule.
    let safe_rect = egui::Rect::from_min_max(
        egui::pos2(screen.left() + sidebar_width + 8.0, screen.top() + 28.0),
        egui::pos2(
            screen.right() - 8.0,
            screen.bottom() - app.bar_height() - 8.0,
        ),
    );
    let mut back_to_videos = false;
    egui::Area::new(egui::Id::new("commandztain-persistent-video"))
        .default_pos(egui::pos2(x, y))
        .movable(true)
        .constrain_to(safe_rect)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(theme::panel(0.96))
                .stroke(egui::Stroke::new(1.0, theme::glass(0.25)))
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(video_w);
                    ui.horizontal(|ui| {
                        ui.label("⠿ Drag to move · Now playing video")
                            .on_hover_cursor(egui::CursorIcon::Grab);
                        if ui.small_button("Back to Videos").clicked() {
                            back_to_videos = true;
                        }
                    });
                    ui.add_space(4.0);
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(video_w, video_h), egui::Sense::hover());
                    if let Err(error) = app.video_panel.show(rect) {
                        log::warn!("Video floating player: {error}");
                        ui.painter().rect_filled(rect, 8.0, theme::panel(1.0));
                    }
                });
        });
    if back_to_videos {
        app.go(Page::Videos);
        ctx.request_repaint();
    }
}

/// Publish video info to the existing souvlaki/Windows SMTC media session.
/// FluentFlyout reads this OS session; Discord RPC does not affect it.
/// Called from the main UI frame, after music has been paused by video playback.
#[cfg(windows)]
pub(super) fn sync_smtc(app: &mut App) {
    if !app.video_active {
        return;
    }
    let id = app.video_draft.clone();
    if id.is_empty() {
        return;
    }
    // Refresh metadata once per video, not on every frame.
    if app.video_media_key.as_deref() != Some(id.as_str()) {
        let selected = app
            .video_queue_pos
            .and_then(|index| app.video_queue.get(index))
            .filter(|video| video.id == id)
            .cloned();
        let title = selected
            .as_ref()
            .map_or("YouTube video", |t| t.title.as_str());
        let artist = selected
            .as_ref()
            .map(|t| t.artist_line())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "YouTube".to_owned());
        let cover = selected
            .as_ref()
            .and_then(|t| crate::model::pick(&t.thumbs, 320))
            .map(str::to_owned)
            .or_else(|| {
                // Only form the fallback URL for a verified YouTube video ID.
                (id.len() == 11
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
                .then(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"))
            });
        if let Some(media) = &mut app.media {
            media.set_track(
                title,
                &artist,
                None,
                cover.as_deref(),
                selected.as_ref().and_then(|t| t.duration),
            );
        }
        app.video_media_key = Some(id);
    }
    let playing = matches!(app.video_panel.state(), 1 | 3);
    if let Some(media) = &mut app.media {
        media.set_playing(playing);
    }
}
