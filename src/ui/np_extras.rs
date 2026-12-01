//! Additive Now Playing helpers: song metadata, local sleep timer and diagnostic log copy.
//! This module intentionally does not require Google OAuth or a network request.

use super::App;
use crate::model::Track;
use egui::{Context, Id, Ui};
use std::time::{Duration, Instant};

fn info_id() -> Id {
    Id::new("commandztain-song-info-window-v1")
}
fn timer_id() -> Id {
    Id::new("commandztain-sleep-timer-v1")
}

pub(super) fn open_song_info(ctx: &Context, track: &Track) {
    ctx.data_mut(|d| d.insert_temp(info_id(), Some(track.clone())));
    ctx.request_repaint();
}

/// COMMANDZTAIN_PARITY_BUILD2_CREDITS_UI

type CreditRows = Vec<(String, String)>;
type CreditResult = Result<CreditRows, String>;

#[derive(Clone)]
struct CreditsJob {
    track_id: String,
    result: std::sync::Arc<std::sync::Mutex<Option<CreditResult>>>,
}

fn credits_id() -> Id {
    Id::new("commandztain-song-credits-build2")
}

fn credits_for(app: &App, ctx: &Context, track: &Track) -> Option<CreditResult> {
    let existing = ctx.data(|d| d.get_temp::<Option<CreditsJob>>(credits_id()).flatten());

    let job = match existing.filter(|j| j.track_id == track.id) {
        Some(job) => job,
        None => {
            let job = CreditsJob {
                track_id: track.id.clone(),
                result: std::sync::Arc::new(std::sync::Mutex::new(None)),
            };

            let result = job.result.clone();
            let api = app.backend.api();
            let selected = track.clone();
            let repaint = ctx.clone();

            // Use the application's existing Tokio runtime.
            app.backend.spawn(async move {
                let fetched = tokio::time::timeout(
                    Duration::from_secs(20),
                    crate::ytm::song_credits(api.as_ref(), &selected),
                )
                .await;

                let outcome = match fetched {
                    Ok(Ok(rows)) => Ok(rows),
                    Ok(Err(_)) => Err("Could not retrieve song credits.".into()),
                    Err(_) => Err("Song credits request timed out.".into()),
                };

                *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);

                repaint.request_repaint();
            });

            ctx.data_mut(|d| {
                d.insert_temp(credits_id(), Some(job.clone()));
            });

            job
        }
    };

    let result = job.result.lock().unwrap_or_else(|e| e.into_inner()).clone();

    if result.is_none() {
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    result
}

fn details_text(app: &App, track: &Track) -> String {
    let mut lines = vec![
        format!("Title: {}", track.title),
        format!("Artist(s): {}", track.artist_line()),
        format!("Track ID: {}", track.id),
    ];
    if let Some(album) = &track.album {
        lines.push(format!("Album: {}", album.name));
    }
    if let Some(seconds) = track.duration {
        lines.push(format!("Duration: {}:{:02}", seconds / 60, seconds % 60));
    }
    if let Some(n) = track.track_nr {
        lines.push(format!("Track number: {n}"));
    }
    if let Some(plays) = track.plays {
        lines.push(format!("Plays (reported): {plays}"));
    }
    if let Some((_, quality)) = app.audio_info.as_ref().filter(|(generation, _)| {
        *generation == app.generation
            && app.playing_id() == Some(track.id.as_str())
            && app.mix_hold().is_none()
    }) {
        lines.push(format!("Reported quality: {}", quality.badge()));
        if !quality.codec.is_empty() {
            lines.push(format!("Codec: {}", quality.codec));
        }
        if let Some(hz) = quality.sample_rate {
            lines.push(format!("Sample rate: {hz} Hz"));
        }
        if let Some(bits) = quality.bit_depth {
            lines.push(format!("Bit depth: {bits} bit"));
        }
        if let Some(kbps) = quality.bitrate_kbps {
            lines.push(format!("Bitrate: {kbps} kbps"));
        }
    }
    lines.join("\n")
}

pub(super) fn draw_info(app: &mut App, ctx: &Context) {
    let Some(track) = ctx.data(|d| d.get_temp::<Option<Track>>(info_id()).flatten()) else {
        return;
    };

    let credits = credits_for(app, ctx, &track);
    let details = details_text(app, &track);

    let mut copied = details.clone();

    copied.push_str("\n\nSong credits (YouTube Music):\n");

    match &credits {
        None => copied.push_str("Loading credits..."),
        Some(Ok(rows)) if rows.is_empty() => copied.push_str("No credits available."),
        Some(Ok(rows)) => {
            for (role, names) in rows {
                copied.push_str(&format!("{role}: {names}\n"));
            }
        }
        Some(Err(message)) => copied.push_str(message),
    }

    let mut open = true;
    let mut close_clicked = false;

    egui::Window::new("Song Info & Credits")
        .id(Id::new("commandztain-song-info-dialog-v1"))
        .open(&mut open)
        .default_width(460.0)
        .resizable(true)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::Vec2::splat(76.0), egui::Sense::hover());

                super::widgets::paint_cover(ui, rect, &track.thumbs, 12.0, 1.0);

                ui.vertical(|ui| {
                    ui.heading(&track.title);
                    ui.label(track.artist_line());

                    if let Some(album) = &track.album {
                        ui.label(&album.name);
                    }
                });
            });

            ui.add_space(12.0);
            ui.separator();

            egui::ScrollArea::vertical()
                .max_height(440.0)
                .show(ui, |ui| {
                    ui.heading("Song credits");

                    ui.label(
                        egui::RichText::new("Source: YouTube Music")
                            .color(crate::theme::text_dim()),
                    );

                    ui.add_space(6.0);

                    match &credits {
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Loading credits...");
                            });
                        }
                        Some(Ok(rows)) if rows.is_empty() => {
                            ui.label("No credits available for this recording.");
                        }
                        Some(Ok(rows)) => {
                            for (role, names) in rows {
                                ui.group(|ui| {
                                    ui.label(egui::RichText::new(role).strong());

                                    ui.label(names);
                                });

                                ui.add_space(4.0);
                            }
                        }
                        Some(Err(message)) => {
                            ui.label(message);
                        }
                    }

                    if credits.as_ref().is_some_and(|result| match result {
                        Ok(rows) => rows.is_empty(),
                        Err(_) => true,
                    }) {
                        if ui.button("Retry credits").clicked() {
                            ctx.data_mut(|d| {
                                d.insert_temp(credits_id(), None::<CreditsJob>);
                            });

                            ctx.request_repaint();
                        }
                    }

                    ui.add_space(14.0);
                    ui.separator();
                    ui.heading("Track information");

                    for line in details.lines() {
                        ui.label(line);
                    }
                });

            ui.add_space(10.0);

            ui.horizontal(|ui| {
                if ui.button("Copy song details").clicked() {
                    ctx.copy_text(copied.clone());
                    app.toast("Song details copied");
                }

                if ui.button("Close").clicked() {
                    close_clicked = true;
                }
            });
        });

    if !open || close_clicked {
        ctx.data_mut(|d| {
            d.insert_temp::<Option<Track>>(info_id(), None);
        });
    }
}

pub(super) fn sleep_remaining(ctx: &Context) -> Option<Duration> {
    let deadline = ctx.data(|d| d.get_temp::<Option<Instant>>(timer_id()).flatten())?;
    Some(deadline.saturating_duration_since(Instant::now()))
}

pub(super) fn set_sleep_timer(ctx: &Context, mins: u64) {
    ctx.data_mut(|d| {
        d.insert_temp(
            timer_id(),
            Some(Instant::now() + Duration::from_secs(mins * 60)),
        )
    });
    ctx.request_repaint_after(Duration::from_secs(1));
}

pub(super) fn clear_sleep_timer(ctx: &Context) {
    ctx.data_mut(|d| d.insert_temp::<Option<Instant>>(timer_id(), None));
}

/// COMMANDZTAIN_PARITY_BUILD3_SLEEP_TIMER

fn fade_setting_id() -> Id {
    Id::new("commandztain-sleep-fade-duration")
}

pub(super) fn sleep_fade_secs(ctx: &Context) -> u64 {
    ctx.data(|d| d.get_temp::<u64>(fade_setting_id()).unwrap_or(30))
}

pub(super) fn set_sleep_fade_secs(ctx: &Context, seconds: u64) {
    ctx.data_mut(|d| {
        d.insert_temp(fade_setting_id(), seconds.min(60));
    });

    ctx.request_repaint();
}

/// Linear output gain, independent of the volume slider.
fn sleep_gain(remaining: Duration, fade_seconds: u64) -> f32 {
    if fade_seconds == 0 {
        return 1.0;
    }

    (remaining.as_secs_f32() / fade_seconds as f32).clamp(0.0, 1.0)
}

#[cfg(windows)]
fn video_fade_id() -> Id {
    Id::new("commandztain-video-sleep-fading")
}

/// The embedded YouTube player has its own volume.
/// Do not change music volume to fade a video.
#[cfg(windows)]
fn video_sleep_gain(app: &mut App, gain: f32, pause: bool) {
    let script = r#"
(function () {
    if (typeof player === 'undefined' || !player) return;

    const p = player;
    const gain = __GAIN__;
    const shouldPause = __PAUSE__;

    if (shouldPause && typeof p.pauseVideo === 'function') {
        p.pauseVideo();
    }

    if (
        typeof p.getVolume !== 'function' ||
        typeof p.setVolume !== 'function'
    ) return;

    let state = window.__czSleepFade;

    if (state && state.player !== p) {
        try {
            state.player.setVolume(state.original);
        } catch (_) {}

        delete window.__czSleepFade;
        state = null;
    }

    if (gain >= 1) {
        if (state) {
            const current = p.getVolume();

            // Preserve manual user volume adjustments.
            if (
                state.last !== null &&
                Math.abs(current - state.last) > 1
            ) {
                state.original = current;
            }

            p.setVolume(state.original);
            delete window.__czSleepFade;
        }
        return;
    }

    if (!state) {
        state = {
            player: p,
            original: p.getVolume(),
            last: null
        };

        window.__czSleepFade = state;
    }

    const current = p.getVolume();

    if (
        state.last !== null &&
        Math.abs(current - state.last) > 1
    ) {
        state.original = current;
    }

    state.last = Math.round(
        Math.max(0, Math.min(100, state.original * gain))
    );

    p.setVolume(state.last);
})();
"#;

    let command = script
        .replace("__GAIN__", &gain.clamp(0.0, 1.0).to_string())
        .replace("__PAUSE__", if pause { "true" } else { "false" });

    app.video_panel.command(&command);
}

/// Runs in the application's existing logic pass.
pub(super) fn tick(app: &mut App, ctx: &Context) {
    let remaining = sleep_remaining(ctx);

    let active_fade = remaining
        .map(|r| sleep_gain(r, sleep_fade_secs(ctx)))
        .unwrap_or(1.0);

    #[cfg(windows)]
    {
        let was_fading = ctx.data(|d| d.get_temp::<bool>(video_fade_id()).unwrap_or(false));

        let video_finished = app.video_active && remaining.is_some_and(|r| r.is_zero());

        if video_finished {
            // Pause and restore the video's volume.
            video_sleep_gain(app, 1.0, true);

            ctx.data_mut(|d| {
                d.insert_temp(video_fade_id(), false);
            });

            app.audio.set_sleep_gain(1.0);
            clear_sleep_timer(ctx);

            app.toast("Sleep timer ended; video paused");
            return;
        }

        if app.video_active && active_fade < 1.0 {
            app.audio.set_sleep_gain(1.0);

            video_sleep_gain(app, active_fade, false);

            ctx.data_mut(|d| {
                d.insert_temp(video_fade_id(), true);
            });

            ctx.request_repaint_after(Duration::from_millis(250));

            return;
        }

        if was_fading {
            // Timer cancelled, changed, or switched to music.
            video_sleep_gain(app, 1.0, false);

            ctx.data_mut(|d| {
                d.insert_temp(video_fade_id(), false);
            });
        }
    }

    let Some(remaining) = remaining else {
        app.audio.set_sleep_gain(1.0);
        return;
    };

    if remaining.is_zero() {
        clear_sleep_timer(ctx);

        if app.jam.guest() {
            app.audio.set_sleep_gain(1.0);

            app.toast("Sleep timer ended; only the jam host can pause playback");

            return;
        }

        if app.playing() {
            // Queue Pause before restoring normal volume.
            app.audio.send(crate::audio::AudioCmd::Pause);

            app.toast("Sleep timer ended; playback paused");
        } else {
            app.toast("Sleep timer ended");
        }

        app.audio.set_sleep_gain(1.0);
        return;
    }

    if !app.jam.guest() {
        app.audio.set_sleep_gain(active_fade);
    } else {
        app.audio.set_sleep_gain(1.0);
    }

    let interval = if active_fade < 1.0 {
        Duration::from_millis(100)
    } else {
        Duration::from_millis(500)
    };

    ctx.request_repaint_after(remaining.min(interval));
}

/// Copies the most recent lines of the local release/debug log, omitting obvious
/// authentication-related lines. Users should still review logs before sharing.
pub(super) fn copy_diagnostic_log(app: &mut App, ui: &mut Ui) {
    let path = std::env::var_os("YTM_LOG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate::data_dir().join("ytm-rs.log"));
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) if !s.is_empty() => s,
        _ => {
            app.toast("No file log found (debug builds need YTM_LOG)");
            return;
        }
    };
    let mut recent: Vec<&str> = raw.lines().rev().take(400).collect();
    recent.reverse();
    let mut safe = String::new();
    for line in recent {
        let lower = line.to_ascii_lowercase();
        if [
            "authorization",
            "cookie",
            "bearer ",
            "client_secret",
            "refresh_token",
            "access_token",
            "api_key",
            "signature=",
            "token=",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            safe.push_str("[potential credential line omitted]\n");
        } else {
            safe.push_str(line);
            safe.push('\n');
        }
    }
    ui.ctx().copy_text(safe);
    app.toast("Recent log copied; review for private details before sharing");
}

/// COMMANDZTAIN_PARITY_BUILD3_BEST_PART

#[derive(Clone, Copy, Debug)]
struct ReplayPeak {
    seconds: f32,
    duration: f32,
}

#[derive(Clone)]
struct ReplayJob {
    track_id: String,
    result: std::sync::Arc<std::sync::Mutex<Option<ReplayPeak>>>,
}

fn replay_job_id() -> Id {
    Id::new("commandztain-best-part-job")
}

fn replay_number(value: &serde_json::Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse::<f64>().ok())
        .filter(|n| n.is_finite())
}

/// Parse the actual YouTube replay heatmap.
/// No chorus or waveform-amplitude guesses.
fn replay_peak(data: &serde_json::Value, duration: f32) -> Option<ReplayPeak> {
    let mutations = data
        .pointer("/frameworkUpdates/entityBatchUpdate/mutations")?
        .as_array()?;

    if !duration.is_finite() || duration <= 0.0 {
        return None;
    }

    let mut best: Option<(f64, f64)> = None;
    let mut low = 1.0_f64;
    let mut count = 0usize;

    for mutation in mutations {
        let Some(list) = mutation.pointer("/payload/macroMarkersListEntity/markersList") else {
            continue;
        };

        if list["markerType"].as_str() != Some("MARKER_TYPE_HEATMAP") {
            continue;
        }

        let Some(markers) = list["markers"].as_array() else {
            continue;
        };

        for marker in markers {
            let Some(start) = replay_number(&marker["startMillis"]) else {
                continue;
            };

            let Some(length) = replay_number(&marker["durationMillis"]) else {
                continue;
            };

            let Some(score) = replay_number(&marker["intensityScoreNormalized"]) else {
                continue;
            };

            let seconds = start / 1000.0;

            if seconds < 0.0
                || length <= 0.0
                || seconds >= duration as f64
                || !(0.0..=1.0).contains(&score)
            {
                continue;
            }

            count += 1;
            low = low.min(score);

            if best.is_none_or(|(previous, previous_time)| {
                score > previous || (score == previous && seconds < previous_time)
            }) {
                best = Some((score, seconds));
            }
        }
    }

    let (score, seconds) = best?;

    // Uniform or empty data cannot identify a meaningful peak.
    if count < 2 || score <= low || score <= 0.0 {
        return None;
    }

    Some(ReplayPeak {
        seconds: seconds as f32,
        duration,
    })
}

/// Extract a JSON object assigned within a public watch page.
fn watch_json(html: &str, name: &str) -> Option<serde_json::Value> {
    let anchors = [
        format!("{name} ="),
        format!("{name}="),
        format!("window[\"{name}\"] ="),
        format!("window[\"{name}\"]="),
    ];

    for anchor in anchors {
        for (index, _) in html.match_indices(&anchor) {
            let tail = html[index + anchor.len()..].trim_start();

            if !tail.starts_with('{') {
                continue;
            }

            let mut values =
                serde_json::Deserializer::from_str(tail).into_iter::<serde_json::Value>();

            if let Some(Ok(value)) = values.next() {
                return Some(value);
            }
        }
    }

    None
}

async fn fetch_replay_peak(http: reqwest::Client, video_id: &str) -> Option<ReplayPeak> {
    if video_id.len() != 11
        || !video_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }

    let response = http
        .get("https://www.youtube.com/watch")
        .query(&[("v", video_id)])
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;

    let html = response.text().await.ok()?;

    let player = watch_json(&html, "ytInitialPlayerResponse")?;

    let details = &player["videoDetails"];

    // Never reuse a different video's replay data.
    if details["videoId"].as_str() != Some(video_id) {
        return None;
    }

    let duration = replay_number(&details["lengthSeconds"])? as f32;

    let data = watch_json(&html, "ytInitialData")?;

    if let Some(id) = data
        .pointer("/currentVideoEndpoint/watchEndpoint/videoId")
        .and_then(serde_json::Value::as_str)
    {
        if id != video_id {
            return None;
        }
    }

    replay_peak(&data, duration)
}

/// Start at most one lookup for the current recording.
/// Hide the feature until trustworthy data is returned.
pub(super) fn best_part_for(app: &App, ctx: &Context, track: &Track, duration: f32) -> Option<f32> {
    if app.jam.guest()
        || app.handoff
        || app.mix_hold().is_some()
        || app.mixing()
        || app.playing_id() != Some(track.id.as_str())
        || duration <= 0.0
    {
        return None;
    }

    #[cfg(windows)]
    if app.video_active {
        return None;
    }

    let playing_generation = app
        .audio
        .status
        .playing_gen
        .load(std::sync::atomic::Ordering::Relaxed);

    if playing_generation == 0 || playing_generation != app.generation {
        return None;
    }

    let existing = ctx.data(|d| d.get_temp::<ReplayJob>(replay_job_id()));

    let job = match existing.filter(|j| j.track_id == track.id) {
        Some(job) => job,
        None => {
            let job = ReplayJob {
                track_id: track.id.clone(),
                result: std::sync::Arc::new(std::sync::Mutex::new(None)),
            };

            let result = job.result.clone();
            let id = track.id.clone();
            let http = app.backend.http();
            let repaint = ctx.clone();

            app.backend.spawn(async move {
                let found = fetch_replay_peak(http, &id).await;

                *result.lock().unwrap_or_else(|e| e.into_inner()) = found;

                repaint.request_repaint();
            });

            ctx.data_mut(|d| {
                d.insert_temp(replay_job_id(), job.clone());
            });

            job
        }
    };

    let found = *job.result.lock().unwrap_or_else(|e| e.into_inner());

    let peak = found?;

    // Avoid using a music video's timestamp for a
    // differently edited audio recording.
    if (peak.duration - duration).abs() > 2.0 {
        return None;
    }

    if peak.seconds >= duration {
        return None;
    }

    Some(peak.seconds)
}

#[cfg(test)]
mod cz_build3_tests {
    use super::*;

    #[test]
    fn sleep_fade_has_correct_gain() {
        assert_eq!(sleep_gain(Duration::from_secs(45), 30), 1.0);

        assert_eq!(sleep_gain(Duration::from_secs(15), 30), 0.5);

        assert_eq!(sleep_gain(Duration::ZERO, 30), 0.0);

        assert_eq!(sleep_gain(Duration::from_secs(1), 0), 1.0);
    }

    fn heatmap(markers: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "frameworkUpdates": {
                "entityBatchUpdate": {
                    "mutations": [{
                        "payload": {
                            "macroMarkersListEntity": {
                                "markersList": {
                                    "markerType": "MARKER_TYPE_HEATMAP",
                                    "markers": markers
                                }
                            }
                        }
                    }]
                }
            }
        })
    }

    #[test]
    fn best_part_selects_real_highest_peak() {
        let data = heatmap(serde_json::json!([
            {
                "startMillis": "0",
                "durationMillis": "1000",
                "intensityScoreNormalized": 0.1
            },
            {
                "startMillis": "84000",
                "durationMillis": "1000",
                "intensityScoreNormalized": 0.95
            },
            {
                "startMillis": "120000",
                "durationMillis": "1000",
                "intensityScoreNormalized": 0.4
            }
        ]));

        let peak = replay_peak(&data, 180.0).unwrap();

        assert_eq!(peak.seconds, 84.0);
        assert_eq!(peak.duration, 180.0);
    }

    #[test]
    fn best_part_missing_data_is_hidden() {
        assert!(replay_peak(&serde_json::json!({}), 180.0).is_none());
    }

    #[test]
    fn best_part_rejects_uniform_heatmap() {
        let data = heatmap(serde_json::json!([
            {
                "startMillis": 0,
                "durationMillis": 1000,
                "intensityScoreNormalized": 0.5
            },
            {
                "startMillis": 1000,
                "durationMillis": 1000,
                "intensityScoreNormalized": 0.5
            }
        ]));

        assert!(replay_peak(&data, 180.0).is_none());
    }

    #[test]
    fn watch_page_json_extraction() {
        let html = r#"
            <script>
                var ytInitialData = {"example": 123};
            </script>
        "#;

        assert_eq!(
            watch_json(html, "ytInitialData").unwrap()["example"].as_u64(),
            Some(123)
        );
    }
}
