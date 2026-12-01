use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::model::Track;

use super::App;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

const SAVE_INTERVAL: Duration = Duration::from_secs(30);

const QUALIFIED_PLAY_MS: u64 = 30_000;

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn leap(year: u32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Return UTC year and zero-based month.
fn calendar(mut days: u64) -> (u32, usize) {
    let mut year = 1970u32;

    loop {
        let length = if leap(year) { 366 } else { 365 };

        if days < length {
            break;
        }

        days -= length;
        year += 1;
    }

    let months = [
        31,
        if leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];

    for (month, length) in months.into_iter().enumerate() {
        if days < length {
            return (year, month);
        }

        days -= length;
    }

    (year, 11)
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct SongStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    track: Option<Track>,
    title: String,
    artist: String,
    album: String,
    listened_ms: u64,
    plays: u64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct YearStats {
    listened_ms: u64,
    monthly_ms: [u64; 12],
    songs: BTreeMap<String, SongStats>,
}

#[derive(Default, Serialize, Deserialize)]
struct ReplayData {
    years: BTreeMap<u32, YearStats>,

    // COMMANDZTAIN_LG34A_REPLAY
    // Compact daily counters; track metadata stays in years.
    #[serde(default)]
    days: BTreeMap<u64, BTreeMap<String, DaySong>>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct DaySong {
    listened_ms: u64,
    plays: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplayPeriod {
    Weekly,
    Monthly,
    Yearly,
    Lifetime,
}

impl ReplayPeriod {
    fn label(self) -> &'static str {
        match self {
            Self::Weekly => "Weekly",
            Self::Monthly => "Monthly",
            Self::Yearly => "Yearly",
            Self::Lifetime => "Lifetime",
        }
    }
}

fn merge_song(target: &mut SongStats, source: &SongStats, listened_ms: u64, plays: u64) {
    if !source.title.is_empty() {
        target.title.clone_from(&source.title);
        target.artist.clone_from(&source.artist);
        target.album.clone_from(&source.album);
    }

    if source.track.is_some() {
        target.track.clone_from(&source.track);
    }

    target.listened_ms = target.listened_ms.saturating_add(listened_ms);

    target.plays = target.plays.saturating_add(plays);
}

impl ReplayData {
    fn aggregate(&self, period: ReplayPeriod, selected_year: u32, today: u64) -> YearStats {
        let mut result = YearStats::default();

        match period {
            ReplayPeriod::Yearly => {
                return self.years.get(&selected_year).cloned().unwrap_or_default();
            }

            ReplayPeriod::Lifetime => {
                for stats in self.years.values() {
                    result.listened_ms = result.listened_ms.saturating_add(stats.listened_ms);

                    for (id, song) in &stats.songs {
                        merge_song(
                            result.songs.entry(id.clone()).or_default(),
                            song,
                            song.listened_ms,
                            song.plays,
                        );
                    }
                }
            }

            ReplayPeriod::Weekly | ReplayPeriod::Monthly => {
                // UTC calendar, matching the original Replay database.
                let start = if period == ReplayPeriod::Weekly {
                    // Unix epoch was Thursday; weeks start Monday.
                    today.saturating_sub((today + 3) % 7)
                } else {
                    let month = calendar(today);
                    let mut first = today;

                    while first > 0 && calendar(first - 1) == month {
                        first -= 1;
                    }

                    first
                };

                for (&day, songs) in self.days.range(start..=today) {
                    let (year, _) = calendar(day);

                    let Some(year_stats) = self.years.get(&year) else {
                        continue;
                    };

                    for (id, daily) in songs {
                        let Some(song) = year_stats.songs.get(id) else {
                            continue;
                        };

                        result.listened_ms = result.listened_ms.saturating_add(daily.listened_ms);

                        merge_song(
                            result.songs.entry(id.clone()).or_default(),
                            song,
                            daily.listened_ms,
                            daily.plays,
                        );
                    }
                }
            }
        }

        result
    }
}

// COMMANDZTAIN_LG34A1_ARTWORK
fn replay_has_album_art(track: &Track) -> bool {
    track
        .thumbs
        .iter()
        .any(|thumb| !thumb.url.is_empty() && !thumb.url.starts_with("https://i.ytimg.com/vi/"))
}

fn replay_with_cover(mut track: Track) -> Track {
    let valid_video_id = track.id.len() == 11
        && track
            .id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');

    if valid_video_id && track.thumbs.iter().all(|t| t.url.is_empty()) {
        track.thumbs = vec![crate::model::Thumb {
            url: format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", track.id),
            width: 480,
            height: 360,
        }];
    }

    track
}

fn replay_track(id: &str, song: &SongStats) -> Track {
    if let Some(track) = &song.track {
        return track.clone();
    }

    // Older Replay records did not retain complete metadata.
    Track {
        id: id.to_owned(),
        title: song.title.clone(),
        artists: vec![crate::model::Link {
            name: song.artist.clone(),
            id: None,
        }],
        album: if song.album.is_empty() {
            None
        } else {
            Some(crate::model::Link {
                name: song.album.clone(),
                id: None,
            })
        },
        duration: None,
        thumbs: vec![],
        track_nr: None,
        plays: None,
        music_video: false,
    }
}

struct Sample {
    generation: u64,
    id: String,
    position: u64,
    at: Instant,
}

pub(super) struct Replay {
    path: PathBuf,
    data: ReplayData,
    last_tick: Instant,
    last_save: Instant,
    previous: Option<Sample>,
    session_generation: Option<u64>,
    session_ms: u64,
    session_counted: bool,
    dirty: bool,
    year: u32,
    period: ReplayPeriod,
    artwork_checked: Option<Instant>,
}

fn atomic_write(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));

    let result = (|| -> anyhow::Result<()> {
        let mut file = std::fs::File::create(&temporary)?;

        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);

        std::fs::rename(&temporary, path)?;

        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }

    result
}

/// Ignore pauses, backwards seeks, large forward
/// seeks and long gaps between observations.
fn listening_credit(wall_ms: u64, position_delta: Option<u64>) -> u64 {
    if wall_ms == 0 || wall_ms > 3000 {
        return 0;
    }

    let Some(delta) = position_delta else {
        return 0;
    };

    if delta == 0 || delta > wall_ms.saturating_mul(4) {
        return 0;
    }

    wall_ms.min(delta.saturating_mul(4))
}

impl Replay {
    pub(super) fn load(dir: &Path) -> Self {
        let path = dir.join("commandztain-replay-v1.json");

        let data = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();

        let now = Instant::now();

        Self {
            path,
            data,
            last_tick: now,
            last_save: now,
            previous: None,
            session_generation: None,
            session_ms: 0,
            session_counted: false,
            dirty: false,
            year: calendar(unix_now() / 86400).0,
            period: ReplayPeriod::Lifetime,
            artwork_checked: None,
        }
    }

    fn hydrate_artwork<'a>(&mut self, tracks: impl Iterator<Item = &'a Track>) {
        if self
            .artwork_checked
            .is_some_and(|last| last.elapsed() < Duration::from_secs(10))
        {
            return;
        }

        self.artwork_checked = Some(Instant::now());

        let mut changed = false;

        for track in tracks {
            if !replay_has_album_art(track) {
                continue;
            }

            for year in self.data.years.values_mut() {
                let Some(song) = year.songs.get_mut(&track.id) else {
                    continue;
                };

                if song
                    .track
                    .as_ref()
                    .is_none_or(|old| !replay_has_album_art(old))
                {
                    song.track = Some(track.clone());
                    changed = true;
                }
            }
        }

        if changed {
            self.dirty = true;
        }
    }

    pub(super) fn due(&self) -> bool {
        self.last_tick.elapsed() >= SAMPLE_INTERVAL
    }

    pub(super) fn sample(&mut self, track: Option<&Track>, generation: u64, position: u64) {
        let now = Instant::now();
        self.last_tick = now;

        if self.session_generation != Some(generation) {
            self.session_generation = Some(generation);

            self.session_ms = 0;
            self.session_counted = false;
        }

        if let Some(track) = track {
            let credit = self
                .previous
                .as_ref()
                .filter(|p| p.generation == generation && p.id == track.id)
                .map_or(0, |p| {
                    listening_credit(
                        now.saturating_duration_since(p.at).as_millis() as u64,
                        position.checked_sub(p.position),
                    )
                });

            if credit > 0 {
                self.session_ms = self.session_ms.saturating_add(credit);

                let day = unix_now() / 86400;
                let (year, month) = calendar(day);

                let stats = self.data.years.entry(year).or_default();

                stats.listened_ms = stats.listened_ms.saturating_add(credit);

                stats.monthly_ms[month] = stats.monthly_ms[month].saturating_add(credit);

                let song = stats.songs.entry(track.id.clone()).or_default();

                if song.track.as_ref().is_none_or(|old| {
                    (old.thumbs.is_empty() && !track.thumbs.is_empty())
                        || (!replay_has_album_art(old) && replay_has_album_art(track))
                }) {
                    song.track = Some(track.clone());
                }

                song.title = track.title.clone();
                song.artist = track.artist_line();

                song.album = track
                    .album
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_default();

                song.listened_ms = song.listened_ms.saturating_add(credit);

                let threshold = track
                    .duration
                    .filter(|d| *d > 0)
                    .map_or(QUALIFIED_PLAY_MS, |d| {
                        QUALIFIED_PLAY_MS.min(d as u64 * 1000)
                    });

                let qualified_now = !self.session_counted && self.session_ms >= threshold;

                if qualified_now {
                    song.plays = song.plays.saturating_add(1);

                    self.session_counted = true;
                }

                let daily = self
                    .data
                    .days
                    .entry(day)
                    .or_default()
                    .entry(track.id.clone())
                    .or_default();

                daily.listened_ms = daily.listened_ms.saturating_add(credit);

                if qualified_now {
                    daily.plays = daily.plays.saturating_add(1);
                }

                self.dirty = true;
            }

            self.previous = Some(Sample {
                generation,
                id: track.id.clone(),
                position,
                at: now,
            });
        } else {
            self.previous = None;
        }

        if self.last_save.elapsed() >= SAVE_INTERVAL {
            self.flush();
        }
    }

    pub(super) fn flush(&mut self) {
        self.last_save = Instant::now();

        if !self.dirty {
            return;
        }

        let result = serde_json::to_vec(&self.data)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| atomic_write(&self.path, &bytes));

        match result {
            Ok(()) => self.dirty = false,

            Err(e) => log::warn!("Replay Year: save failed: {e:#}"),
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui) -> Option<(Vec<Track>, usize)> {
        use super::widgets;
        use crate::theme;

        let today = unix_now() / 86400;
        let current = calendar(today).0;
        let mut requested = None;

        ui.heading(egui::RichText::new("Replay").size(36.0).strong());

        let subtitle = match self.period {
            ReplayPeriod::Weekly => "This week",
            ReplayPeriod::Monthly => "This month",
            ReplayPeriod::Yearly => "Your listening year",
            ReplayPeriod::Lifetime => "All time",
        };

        ui.label(
            egui::RichText::new(subtitle)
                .size(15.0)
                .color(theme::text_dim()),
        );

        ui.add_space(16.0);

        let periods = [
            ReplayPeriod::Weekly,
            ReplayPeriod::Monthly,
            ReplayPeriod::Yearly,
            ReplayPeriod::Lifetime,
        ];

        egui::Frame::new()
            .fill(theme::glass(0.08))
            .corner_radius(12)
            .inner_margin(6)
            .show(ui, |ui| {
                ui.columns(4, |columns| {
                    for (column, period) in columns.iter_mut().zip(periods) {
                        let selected = self.period == period;

                        let button =
                            egui::Button::new(egui::RichText::new(period.label()).strong().color(
                                if selected {
                                    egui::Color32::BLACK
                                } else {
                                    theme::text()
                                },
                            ))
                            .fill(if selected {
                                egui::Color32::from_gray(240)
                            } else {
                                theme::glass(0.04)
                            })
                            .corner_radius(9);

                        if column
                            .add_sized([column.available_width(), 36.0], button)
                            .clicked()
                        {
                            self.period = period;
                        }
                    }
                });
            });

        ui.add_space(12.0);

        if self.period == ReplayPeriod::Yearly {
            let mut years: Vec<u32> = self.data.years.keys().copied().collect();

            if !years.contains(&current) {
                years.push(current);
            }

            years.sort_unstable_by(|a, b| b.cmp(a));

            egui::ComboBox::from_id_salt("replay-selected-year")
                .selected_text(self.year.to_string())
                .show_ui(ui, |ui| {
                    for year in years {
                        ui.selectable_value(&mut self.year, year, year.to_string());
                    }
                });
        }

        if matches!(self.period, ReplayPeriod::Weekly | ReplayPeriod::Monthly) {
            ui.label(
                egui::RichText::new("Detailed period statistics collected since LG.3.4A (UTC).")
                    .small()
                    .color(theme::text_dim()),
            );
        }

        let stats = self.data.aggregate(self.period, self.year, today);

        let plays: u64 = stats.songs.values().map(|song| song.plays).sum();

        let mut songs: Vec<_> = stats.songs.iter().collect();

        songs.sort_by(|a, b| {
            b.1.listened_ms
                .cmp(&a.1.listened_ms)
                .then_with(|| b.1.plays.cmp(&a.1.plays))
                .then_with(|| a.0.cmp(b.0))
        });

        let top = songs
            .first()
            .map(|(_, song)| song.title.clone())
            .unwrap_or_else(|| "Not yet".into());

        let metrics = [
            ("MINUTES LISTENED", (stats.listened_ms / 60_000).to_string()),
            ("QUALIFIED PLAYS", plays.to_string()),
            ("TOP SONG", top),
        ];

        ui.add_space(10.0);

        let columns = if ui.available_width() >= 580.0 { 3 } else { 1 };

        for group in metrics.chunks(columns) {
            ui.columns(group.len(), |columns| {
                for (column, (label, value)) in columns.iter_mut().zip(group.iter()) {
                    let width = column.available_width();

                    egui::Frame::new()
                        .fill(theme::glass(0.11))
                        .stroke(egui::Stroke::new(1.0, theme::glass(0.23)))
                        .corner_radius(18)
                        .inner_margin(18)
                        .show(column, |ui| {
                            ui.set_min_width((width - 38.0).max(20.0));

                            ui.set_min_height(118.0);

                            ui.label(
                                egui::RichText::new("YOUR LISTENING EXPERIENCE")
                                    .size(10.0)
                                    .color(theme::text_dim()),
                            );

                            ui.add_space(22.0);

                            ui.label(
                                egui::RichText::new(value)
                                    .size(if *label == "TOP SONG" { 21.0 } else { 32.0 })
                                    .strong(),
                            );

                            ui.label(
                                egui::RichText::new(*label)
                                    .size(12.0)
                                    .color(theme::text_dim()),
                            );

                            ui.add_space(8.0);
                            ui.small("COMMANDZTAIN REPLAY");
                        });
                }
            });

            ui.add_space(8.0);
        }

        if songs.is_empty() {
            ui.add_space(20.0);
            ui.heading("Your Replay starts here");
            ui.label("Listen to some music to build your rankings.");
            return None;
        }

        let playlist = || -> Vec<Track> {
            songs
                .iter()
                .map(|(id, song)| replay_with_cover(replay_track(id, song)))
                .collect()
        };

        ui.add_space(8.0);

        if ui
            .add_sized(
                [ui.available_width(), 46.0],
                egui::Button::new(egui::RichText::new("Play your Replay").strong())
                    .fill(theme::glass(0.13))
                    .corner_radius(12),
            )
            .clicked()
        {
            requested = Some((playlist(), 0));
        }

        ui.add_space(20.0);
        ui.heading("Top songs");
        ui.add_space(10.0);

        let mut summary = format!(
            "My CommandZtain {} Replay\nListening: {}\nQualified plays: {}\nUnique songs: {}\n",
            self.period.label(),
            format_time(stats.listened_ms),
            plays,
            songs.len(),
        );

        for (index, (id, song)) in songs.iter().take(10).enumerate() {
            let width = ui.available_width();

            egui::Frame::new()
                .fill(theme::glass(0.045))
                .corner_radius(10)
                .inner_margin(8)
                .show(ui, |ui| {
                    ui.set_min_width((width - 18.0).max(20.0));

                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [24.0, 48.0],
                            egui::Label::new(
                                egui::RichText::new((index + 1).to_string())
                                    .size(17.0)
                                    .strong()
                                    .color(theme::text_dim()),
                            ),
                        );

                        let (art, _) =
                            ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::hover());

                        let cover_track = replay_with_cover(replay_track(id, song));

                        let thumbs = cover_track.thumbs.as_slice();

                        widgets::paint_cover(ui, art, thumbs, 7.0, 1.0);

                        ui.vertical(|ui| {
                            ui.set_max_width((ui.available_width() - 92.0).max(60.0));

                            if ui
                                .selectable_label(
                                    false,
                                    egui::RichText::new(&song.title).size(15.0).strong(),
                                )
                                .clicked()
                            {
                                requested = Some((playlist(), index));
                            }

                            ui.label(
                                egui::RichText::new(format!(
                                    "{} | {}",
                                    song.artist,
                                    format_time(song.listened_ms),
                                ))
                                .size(12.0)
                                .color(theme::text_dim()),
                            );
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(song.plays.to_string())
                                    .color(theme::text_dim()),
                            );
                        });
                    });
                });

            summary.push_str(&format!(
                "\n{}. {} - {} ({}, {} plays)",
                index + 1,
                song.title,
                song.artist,
                format_time(song.listened_ms),
                song.plays,
            ));

            ui.add_space(5.0);
        }

        for by_album in [false, true] {
            let heading = if by_album {
                "Top albums"
            } else {
                "Top artists"
            };

            ui.add_space(24.0);
            ui.heading(heading);
            ui.add_space(8.0);

            let mut groups = BTreeMap::<String, u64>::new();

            for (_, song) in &songs {
                let key = if by_album {
                    if song.album.is_empty() {
                        continue;
                    }

                    format!("{} - {}", song.album, song.artist)
                } else {
                    song.artist.clone()
                };

                if !key.is_empty() {
                    let total = groups.entry(key).or_default();
                    *total = total.saturating_add(song.listened_ms);
                }
            }

            let mut ranked: Vec<_> = groups.into_iter().collect();

            ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            summary.push_str(&format!("\n\n{heading}\n"));

            for (index, (name, time)) in ranked.iter().take(5).enumerate() {
                egui::Frame::new()
                    .fill(theme::glass(0.06))
                    .corner_radius(9)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(format!("{:02}", index + 1));
                            ui.label(egui::RichText::new(name).strong());

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(format_time(*time));
                                },
                            );
                        });
                    });

                summary.push_str(&format!(
                    "{}. {} ({})\n",
                    index + 1,
                    name,
                    format_time(*time),
                ));

                ui.add_space(5.0);
            }

            if ranked.is_empty() {
                ui.label("Not enough data yet.");
            }
        }

        // Retain the original monthly listening totals.
        if self.period == ReplayPeriod::Yearly {
            ui.add_space(24.0);
            ui.heading("Monthly listening");

            let labels = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];

            let max = stats.monthly_ms.iter().copied().max().unwrap_or(0).max(1);

            for (month, label) in labels.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.add_sized([32.0, 20.0], egui::Label::new(*label));

                    ui.add(
                        egui::ProgressBar::new(stats.monthly_ms[month] as f32 / max as f32)
                            .desired_width(ui.available_width().min(500.0))
                            .text(format_time(stats.monthly_ms[month])),
                    );
                });
            }
        }

        ui.add_space(24.0);

        if ui.button("Copy Replay summary").clicked() {
            ui.ctx().copy_text(summary);
        }

        ui.small("Local listening history. Collaborations are grouped together.");

        requested
    }
}

fn format_time(ms: u64) -> String {
    let minutes = ms / 60_000;

    if minutes == 0 {
        return format!("{}s", ms / 1000);
    }

    if minutes >= 60 {
        format!("{}h {}m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

pub(super) fn replay_button(app: &mut App, ui: &mut egui::Ui) {
    if ui
        .add_sized(
            [ui.available_width().min(260.0), 44.0],
            egui::Button::new(egui::RichText::new("Replay").strong()).corner_radius(12),
        )
        .clicked()
    {
        app.actions.push(super::Action::Go(super::Page::Replay));
    }

    ui.add_space(8.0);
}

pub(super) fn page(app: &mut App, ui: &mut egui::Ui) {
    if ui.button("Back to Library").clicked() {
        app.actions.push(super::Action::Go(super::Page::Library(
            super::LibTab::Playlists,
        )));
    }

    ui.add_space(12.0);

    let available = ui.available_width();
    let width = available.min(1080.0);
    let mut play = None;

    ui.horizontal(|ui| {
        ui.add_space(((available - width) / 2.0).max(0.0));

        ui.vertical(|ui| {
            ui.set_width(width);
            app.replay.hydrate_artwork(
                app.queue
                    .tracks
                    .iter()
                    .chain(app.history.iter().flatten())
                    .chain(app.uploads.iter().flatten())
                    .chain(app.lists.replay_tracks()),
            );

            play = app.replay.draw(ui);
        });
    });

    if let Some((tracks, index)) = play {
        if !tracks.is_empty() {
            app.actions.push(super::Action::Play(tracks, index));
        }
    }
}

// ==============================================
// Backup & Restore
// ==============================================

// Only explicitly approved, non-secret keys.
// No account data, URLs, cookies or file paths.
const BOOL_KEYS: &[&str] = &[
    "autoplay",
    "normalize",
    "log_volume",
    "high_quality",
    "play_songs",
    "prefer_atmos",
    "sponsorblock",
    "crossfade",
    "automix",
    "anim_bg",
    "reactive_bg",
    "live_blur",
    "frosted_glass",
    "liquid_glass",
    "liquid_glass_advanced",
    "compact_controls",
    "efficiency_visuals",
    "canvas_visuals",
    "canvas_reduce_motion",
    "show_roman",
    "show_trans",
    "np_art",
    "np_classic_layout",
    "np_immersive_blend",
    "np_wave_controls",
    "themed_titlebar",
    "close_to_tray",
    "sidebar_collapsed",
    "discord_enabled",
];

fn safe_preference(key: &str, value: &str) -> bool {
    if BOOL_KEYS.contains(&key) {
        return matches!(value, "0" | "1");
    }

    match key {
        "repeat" => matches!(value, "off" | "all" | "one"),

        "appearance" => matches!(value, "system" | "light" | "dark"),

        "np_waveform" => matches!(value, "standard" | "live" | "seekable"),

        // Non-secret appearance preference.
        "player_pill_size" => matches!(value, "0" | "1" | "2"),

        "crossfade_secs" => value.parse::<u32>().is_ok_and(|v| (1..=60).contains(&v)),

        "theme" | "font" => value.len() <= 128 && !value.chars().any(char::is_control),

        _ => false,
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Backup {
    version: u32,
    created_at: u64,

    pub(super) values: BTreeMap<String, String>,
}

impl Backup {
    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.version == 1, "Unsupported backup version");

        anyhow::ensure!(!self.values.is_empty(), "Backup is empty");

        anyhow::ensure!(
            self.values.iter().all(|(k, v)| safe_preference(k, v)),
            "Invalid or unsupported backup setting"
        );

        Ok(())
    }
}

#[derive(Default)]
struct BackupStorage {
    values: BTreeMap<String, String>,
}

impl eframe::Storage for BackupStorage {
    fn get_string(&self, key: &str) -> Option<String> {
        self.values.get(key).cloned()
    }

    fn set_string(&mut self, key: &str, value: String) {
        if safe_preference(key, &value) {
            self.values.insert(key.to_owned(), value);
        }
    }

    fn remove_string(&mut self, key: &str) {
        self.values.remove(key);
    }

    fn flush(&mut self) {}
}

fn pending_path(dir: &Path) -> PathBuf {
    dir.join("commandztain-pending-restore.json")
}

fn read_backup(path: &Path) -> anyhow::Result<Backup> {
    anyhow::ensure!(
        std::fs::metadata(path)?.len() <= 65536,
        "Backup file is too large"
    );

    let backup: Backup = serde_json::from_slice(&std::fs::read(path)?)?;

    backup.validate()?;

    Ok(backup)
}

pub(super) fn read_pending_backup(dir: &Path) -> Option<Backup> {
    let path = pending_path(dir);

    if !path.is_file() {
        return None;
    }

    match read_backup(&path) {
        Ok(backup) => Some(backup),

        Err(e) => {
            log::warn!("Backup restore refused: {e:#}");

            None
        }
    }
}

pub(super) fn consume_pending_backup(dir: &Path) {
    let _ = std::fs::remove_file(pending_path(dir));

    log::info!("CommandZtain preferences restored");
}

fn capture(app: &mut App) -> Backup {
    let mut storage = BackupStorage::default();

    eframe::App::save(app, &mut storage);

    Backup {
        version: 1,
        created_at: unix_now(),
        values: storage.values,
    }
}

pub(super) fn backup_ui(app: &mut App, ui: &mut egui::Ui) {
    ui.label(
        "Export your playback, theme and \
         interface preferences.",
    );

    ui.label(
        "Sign-in credentials, addon URLs \
         and private library data are excluded.",
    );

    ui.add_space(8.0);

    ui.horizontal_wrapped(|ui| {
        if ui.button("Export backup").clicked() {
            if let Some(path) = rfd::FileDialog::new()
                .set_title("Export CommandZtain preferences")
                .set_file_name("CommandZtain-backup.json")
                .add_filter("JSON", &["json"])
                .save_file()
            {
                let backup = capture(app);

                let result = serde_json::to_vec_pretty(&backup)
                    .map_err(anyhow::Error::from)
                    .and_then(|bytes| atomic_write(&path, &bytes));

                match result {
                    Ok(()) => app.toast("Preferences backup exported"),

                    Err(e) => app.toast(format!("Backup failed: {e}")),
                }
            }
        }

        if ui
            .add_enabled(
                !pending_path(app.backend.data_dir()).is_file(),
                egui::Button::new("Import backup"),
            )
            .clicked()
        {
            if let Some(path) = rfd::FileDialog::new()
                .set_title("Import CommandZtain preferences")
                .add_filter("JSON", &["json"])
                .pick_file()
            {
                let result = (|| -> anyhow::Result<()> {
                    let backup = read_backup(&path)?;

                    // Save the current settings
                    // before staging the import.
                    let previous = capture(app);

                    let dir = app.backend.data_dir();

                    atomic_write(
                        &dir.join("commandztain-before-restore.json"),
                        &serde_json::to_vec_pretty(&previous)?,
                    )?;

                    atomic_write(&pending_path(dir), &serde_json::to_vec_pretty(&backup)?)?;

                    Ok(())
                })();

                match result {
                    Ok(()) => {
                        app.toast("Backup staged. Restart to apply.");

                        ui.ctx().data_mut(|d| {
                            d.insert_temp(egui::Id::new("commandztain-backup-ready"), true);
                        });
                    }

                    Err(e) => app.toast(format!("Restore refused: {e}")),
                }
            }
        }
    });

    migration_ui(app, ui);

    let pending = pending_path(app.backend.data_dir()).is_file();

    if pending {
        ui.add_space(8.0);

        ui.label("A backup is ready to restore.");

        ui.horizontal(|ui| {
            if ui.button("Restart and apply").clicked() {
                app.restart(ui.ctx());
            }

            if ui.button("Cancel restore").clicked() {
                match std::fs::remove_file(pending_path(app.backend.data_dir())) {
                    Ok(()) => app.toast("Restore cancelled"),

                    Err(e) => app.toast(format!("Cancel failed: {e}")),
                }
            }
        });
    }
}

#[cfg(test)]
mod commandztain_build8_tests {
    use super::*;

    #[test]
    fn calendar_handles_leap_years() {
        assert_eq!(calendar(0), (1970, 0));

        assert_eq!(calendar(365), (1971, 0));

        assert!(leap(2024));
        assert!(!leap(2100));
        assert!(leap(2000));
    }

    #[test]
    fn normal_playback_is_counted() {
        assert_eq!(listening_credit(1000, Some(1000)), 1000);
    }

    #[test]
    fn buffering_is_not_counted() {
        assert_eq!(listening_credit(1000, Some(0)), 0);
    }

    #[test]
    fn large_seeks_are_not_counted() {
        assert_eq!(listening_credit(1000, Some(30000)), 0);

        assert_eq!(listening_credit(1000, None), 0);
    }

    #[test]
    fn long_sampling_gaps_are_ignored() {
        assert_eq!(listening_credit(10000, Some(10000)), 0);
    }

    #[test]
    fn valid_preferences_are_accepted() {
        assert!(safe_preference("crossfade", "1"));

        assert!(safe_preference("crossfade_secs", "6"));

        assert!(safe_preference("appearance", "dark"));
    }

    #[test]
    fn sensitive_settings_are_excluded() {
        for key in [
            "account_cache",
            "hires_source",
            "session",
            "signature_api",
            "download_dir",
            "cookie",
            "access_token",
        ] {
            assert!(!safe_preference(key, "example"));
        }
    }

    #[test]
    fn malformed_preferences_are_refused() {
        assert!(!safe_preference("crossfade", "yes"));

        assert!(!safe_preference("crossfade_secs", "9999"));

        assert!(!safe_preference("appearance", "unknown"));
    }
}

#[cfg(test)]
mod replay_period_tests {
    use super::*;

    #[test]
    fn old_database_remains_readable() {
        let data: ReplayData = serde_json::from_str(
            r#"{"years":{"2026":{"listened_ms":60000,"monthly_ms":[0,0,0,0,0,0,0,0,0,0,60000,0],"songs":{"test":{"title":"Test","artist":"Artist","album":"","listened_ms":60000,"plays":1}}}}}"#
        ).unwrap();

        assert!(data.days.is_empty());

        let stats = data.aggregate(ReplayPeriod::Lifetime, 2026, 20783);

        assert_eq!(stats.listened_ms, 60000);
        assert_eq!(stats.songs["test"].plays, 1);
    }

    #[test]
    fn daily_totals_are_not_double_counted() {
        let today = 20783u64;
        let year = calendar(today).0;

        let mut data = ReplayData::default();
        let annual = data.years.entry(year).or_default();

        annual.listened_ms = 120000;
        annual.songs.insert(
            "song".to_owned(),
            SongStats {
                title: "Song".to_owned(),
                listened_ms: 120000,
                plays: 2,
                ..Default::default()
            },
        );

        data.days.entry(today).or_default().insert(
            "song".to_owned(),
            DaySong {
                listened_ms: 60000,
                plays: 1,
            },
        );

        let weekly = data.aggregate(ReplayPeriod::Weekly, year, today);

        let monthly = data.aggregate(ReplayPeriod::Monthly, year, today);

        let lifetime = data.aggregate(ReplayPeriod::Lifetime, year, today);

        assert_eq!(weekly.listened_ms, 60000);
        assert_eq!(monthly.listened_ms, 60000);
        assert_eq!(lifetime.listened_ms, 120000);
        assert_eq!(weekly.songs["song"].plays, 1);
        assert_eq!(lifetime.songs["song"].plays, 2);
    }
}

// COMMANDZTAIN_V251_BUILD3A_MIGRATION

/// Only compatible, explicitly permitted preferences.
/// Never migrate account sessions or private data.
fn migration_preferences(values: BTreeMap<String, String>) -> BTreeMap<String, String> {
    values
        .into_iter()
        .filter(|(key, value)| {
            matches!(
                key.as_str(),
                "appearance"
                    | "theme"
                    | "font"
                    | "autoplay"
                    | "repeat"
                    | "normalize"
                    | "log_volume"
                    | "crossfade"
                    | "crossfade_secs"
                    | "automix"
                    | "anim_bg"
                    | "reactive_bg"
                    | "show_roman"
                    | "show_trans"
                    | "np_art"
                    | "np_waveform"
                    | "sidebar_collapsed"
            ) && safe_preference(key, value)
        })
        .collect()
}

fn import_bitchord_preferences(path: &Path) -> anyhow::Result<Backup> {
    use std::io::Read;

    anyhow::ensure!(path.is_file(), "Select an existing BitChord settings file.");

    // Bound memory usage even if the file changes
    // between the metadata check and the read.
    const MAX_SIZE: u64 = 16 * 1024 * 1024;

    let mut bytes = Vec::new();

    std::fs::File::open(path)?
        .take(MAX_SIZE + 1)
        .read_to_end(&mut bytes)?;

    anyhow::ensure!(
        bytes.len() as u64 <= MAX_SIZE,
        "Settings file is too large."
    );

    let raw: BTreeMap<String, String> = ron::de::from_bytes(&bytes)
        .map_err(|_| anyhow::anyhow!("Unsupported BitChord settings format."))?;

    let backup = Backup {
        version: 1,
        created_at: unix_now(),
        values: migration_preferences(raw),
    };

    anyhow::ensure!(
        !backup.values.is_empty(),
        "No compatible preferences were found."
    );

    backup.validate()?;

    Ok(backup)
}

// COMMANDZTAIN_V251_BUILD5B_MIGRATION_PREVIEW
#[derive(Clone)]
struct MigrationPreview {
    incoming: BTreeMap<String, String>,
    selected: std::collections::BTreeSet<String>,
    source: Option<PathBuf>,
}

// Read just the compatible preferences, without calling App::save (which also
// updates window geometry, playlist ordering and other live application state).
fn migration_current(app: &App) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    let b = |v: bool| if v { "1" } else { "0" }.to_owned();
    for (key, value) in [
        ("appearance", app.appearance.key().to_owned()),
        ("theme", app.theme_id.clone()),
        ("font", crate::theme::font_choice()),
        ("autoplay", b(app.autoplay)),
        (
            "repeat",
            match app.queue.repeat {
                super::Repeat::Off => "off",
                super::Repeat::All => "all",
                super::Repeat::One => "one",
            }
            .to_owned(),
        ),
        ("normalize", b(app.normalize)),
        ("log_volume", b(app.log_volume)),
        ("crossfade", b(app.crossfade)),
        ("crossfade_secs", app.crossfade_secs.to_string()),
        ("automix", b(app.automix)),
        ("anim_bg", b(app.anim_bg)),
        ("reactive_bg", b(app.reactive_bg)),
        ("show_roman", b(app.show_roman)),
        ("show_trans", b(app.show_trans)),
        ("np_art", b(app.np_tab == super::NpTab::Art)),
        (
            "np_waveform",
            match app.wave_mode {
                super::nowplaying::WaveMode::Live => "live",
                super::nowplaying::WaveMode::Seekable => "seekable",
                super::nowplaying::WaveMode::Standard => "standard",
            }
            .to_owned(),
        ),
        ("sidebar_collapsed", b(app.sidebar_collapsed)),
    ] {
        values.insert(key.to_owned(), value);
    }
    migration_preferences(values)
}

fn migration_selection(
    preview: &MigrationPreview,
    current: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    migration_preferences(preview.incoming.clone())
        .into_iter()
        .filter(|(key, value)| {
            preview.selected.contains(key) && current.get(key).is_some_and(|old| old != value)
        })
        .collect()
}

fn stage_migration(
    dir: &Path,
    preview: &MigrationPreview,
    current: &BTreeMap<String, String>,
) -> anyhow::Result<(usize, PathBuf)> {
    anyhow::ensure!(!pending_path(dir).exists(), "A restore is already pending.");
    let values = migration_selection(preview, current);
    let count = values.len();
    let incoming = Backup {
        version: 1,
        created_at: unix_now(),
        values,
    };
    incoming.validate()?;
    let previous = Backup {
        version: 1,
        created_at: unix_now(),
        values: current
            .iter()
            .filter(|(key, _)| incoming.values.contains_key(*key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    };
    previous.validate()?;
    // Preserve earlier recovery files, rather than overwriting one fixed backup.
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let recovery = dir.join(format!(
        "commandztain-before-migration-{}-{stamp}.json",
        std::process::id()
    ));
    atomic_write(&recovery, &serde_json::to_vec_pretty(&previous)?)?;
    atomic_write(&pending_path(dir), &serde_json::to_vec_pretty(&incoming)?)?;
    Ok((count, recovery))
}

// COMMANDZTAIN_V251_BUILD5B2_SMART_MIGRATION
// The native BitChord PC Continued storage identifier is ytm-rs.
// Portable profiles are intentionally discovered only through manual browsing.
fn legacy_settings_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "ytm-rs").map(|dirs| dirs.data_dir().join("app.ron"))
}

fn migration_source(path: &Path, own_dir: &Path) -> anyhow::Result<PathBuf> {
    let source = std::fs::canonicalize(path)?;
    anyhow::ensure!(source.is_file(), "Select a settings file.");
    let own = own_dir.join("app.ron");
    if let Ok(own) = std::fs::canonicalize(own) {
        anyhow::ensure!(source != own, "Select the original BitChord settings.");
    }
    Ok(source)
}

fn detect_migration_candidate(candidate: Option<PathBuf>, own_dir: &Path) -> Option<PathBuf> {
    // Metadata only: never parse the settings until Preview is explicitly clicked.
    candidate.filter(|path| migration_source(path, own_dir).is_ok())
}

fn migration_ui(app: &mut App, ui: &mut egui::Ui) {
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(8.0);

    ui.label(egui::RichText::new("Import from BitChord PC").strong());

    ui.small(
        "Transfer compatible preferences from an \
         existing BitChord PC settings file.",
    );

    ui.small(
        "Account credentials, private library data, \
         addon URLs and playback history are excluded.",
    );

    let pending = pending_path(app.backend.data_dir()).is_file();
    let id = egui::Id::new("commandztain-build5b-migration-preview");
    if pending {
        ui.ctx().data_mut(|d| d.remove::<MigrationPreview>(id));
        ui.small("Apply or cancel the pending restore before importing again.");
        return;
    }
    // Cache the lightweight filesystem probe to avoid disk access every frame.
    let detect_id = egui::Id::new("commandztain-build5b2-detection");
    let cached = ui
        .ctx()
        .data(|d| d.get_temp::<(Instant, Option<PathBuf>)>(detect_id));
    let detected = match cached {
        Some((time, path)) if time.elapsed() < Duration::from_secs(3) => path,
        _ => {
            let path = detect_migration_candidate(legacy_settings_path(), app.backend.data_dir());
            ui.ctx().data_mut(|d| {
                d.insert_temp(detect_id, (Instant::now(), path.clone()));
            });
            path
        }
    };
    let mut chosen = None;
    if let Some(path) = &detected {
        ui.strong("Existing BitChord settings detected");
        ui.small("Compatibility will be checked when you preview.");
        ui.small(path.display().to_string());
        ui.horizontal_wrapped(|ui| {
            if ui.button("Preview & import").clicked() {
                chosen = Some(path.clone());
            }
            if ui.button("Open file location").clicked() {
                if migration_source(path, app.backend.data_dir()).is_ok() {
                    crate::downloads::show_file(path);
                } else {
                    app.toast("Settings file no longer available. Refresh detection.");
                }
            }
        });
    } else {
        ui.strong("No existing settings detected");
        ui.small("Portable or custom installations: browse to the original data/app.ron file.");
    }
    let mut browse = false;
    ui.horizontal_wrapped(|ui| {
        if ui.button("Browse manually").clicked() {
            browse = true;
        }
        if ui.button("Refresh detection").clicked() {
            ui.ctx().data_mut(|d| {
                d.remove::<(Instant, Option<PathBuf>)>(detect_id);
            });
            ui.ctx().request_repaint();
        }
    });
    if browse {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Select original BitChord app.ron")
            .add_filter("BitChord settings", &["ron"]);
        if let Some(path) = legacy_settings_path() {
            if let Some(dir) = path.parent().filter(|dir| dir.is_dir()) {
                dialog = dialog.set_directory(dir);
            }
        }
        chosen = dialog.pick_file();
    }
    if let Some(path) = chosen {
        ui.ctx().data_mut(|d| d.remove::<MigrationPreview>(id));
        let result = migration_source(&path, app.backend.data_dir())
            .and_then(|source| import_bitchord_preferences(&source));
        match result {
            Ok(backup) => {
                ui.ctx().data_mut(|d| {
                    d.insert_temp(
                        id,
                        MigrationPreview {
                            incoming: backup.values,
                            selected: Default::default(),
                            source: Some(path),
                        },
                    );
                });
            }
            Err(_) => {
                app.toast("Import refused. Select a compatible BitChord app.ron settings file.")
            }
        }
    }
    let Some(mut preview) = ui.ctx().data(|d| d.get_temp::<MigrationPreview>(id)) else {
        return;
    };
    let current = migration_current(app);
    ui.add_space(6.0);
    ui.strong("Review preference changes");
    if let Some(source) = &preview.source {
        ui.small(format!("Source: {}", source.display()));
    }
    ui.small(
        "Nothing is selected automatically. Only preferences you select will change after restart.",
    );
    ui.small("Your existing account, addons, library, playback history and downloads are not imported or replaced.");
    let mut changed = 0;
    for (key, incoming) in &preview.incoming {
        let Some(existing) = current.get(key) else {
            preview.selected.remove(key);
            continue;
        };
        if existing == incoming {
            preview.selected.remove(key);
            continue;
        }
        changed += 1;
        let mut checked = preview.selected.contains(key);
        ui.checkbox(&mut checked, key.replace('_', " "));
        ui.small(format!("Current: {existing}  |  Imported: {incoming}"));
        if checked {
            preview.selected.insert(key.clone());
        } else {
            preview.selected.remove(key);
        }
    }
    if changed == 0 {
        ui.label("No different compatible preferences found.");
    }
    let count = migration_selection(&preview, &current).len();
    let mut discard = false;
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(changed > 0, egui::Button::new("Select all changes"))
            .clicked()
        {
            preview.selected = preview
                .incoming
                .iter()
                .filter(|(key, value)| current.get(*key).is_some_and(|old| old != *value))
                .map(|(key, _)| key.clone())
                .collect();
        }
        if ui.button("Clear selection").clicked() {
            preview.selected.clear();
        }
        if ui.button("Cancel preview").clicked() {
            discard = true;
        }
    });
    if !discard
        && ui
            .add_enabled(
                count > 0,
                egui::Button::new(format!("Stage {count} selected preferences")),
            )
            .clicked()
    {
        match stage_migration(app.backend.data_dir(), &preview, &current) {
            Ok((count, recovery)) => {
                log::info!("Migration recovery backup: {}", recovery.display());
                app.toast(format!("{count} preferences ready. Restart to apply. Recovery backup saved in app data."));
                discard = true;
            }
            Err(_) => {
                app.toast("Migration could not be staged. Existing preferences were not changed.")
            }
        }
    }
    ui.ctx().data_mut(|d| {
        if discard {
            d.remove::<MigrationPreview>(id);
        } else {
            d.insert_temp(id, preview);
        }
    });
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    #[test]
    fn imports_only_safe_preferences() {
        let raw = BTreeMap::from([
            ("appearance".into(), "dark".into()),
            ("autoplay".into(), "1".into()),
            ("repeat".into(), "all".into()),
            ("crossfade_secs".into(), "999".into()),
            ("cookie".into(), "test-secret".into()),
            ("auth_cookie".into(), "test-secret".into()),
            ("hires_source".into(), "private-url".into()),
            ("session".into(), "private-data".into()),
        ]);

        let imported = migration_preferences(raw);

        assert_eq!(imported.len(), 3);
        assert!(!imported.contains_key("cookie"));
        assert!(!imported.contains_key("session"));
        assert!(!imported.contains_key("hires_source"));
        assert!(!imported.contains_key("crossfade_secs"));
    }

    #[test]
    fn migration_requires_explicit_selection_and_preserves_other_values() {
        let incoming = BTreeMap::from([
            ("autoplay".into(), "1".into()),
            ("repeat".into(), "all".into()),
            ("cookie".into(), "secret".into()),
            ("crossfade_secs".into(), "999".into()),
            ("normalize".into(), "1".into()),
        ]);
        let current = BTreeMap::from([
            ("autoplay".into(), "0".into()),
            ("repeat".into(), "off".into()),
            ("normalize".into(), "1".into()),
            ("crossfade_secs".into(), "6".into()),
        ]);
        let mut preview = MigrationPreview {
            incoming,
            selected: Default::default(),
            source: None,
        };
        assert!(migration_selection(&preview, &current).is_empty());
        preview
            .selected
            .extend(["autoplay", "cookie", "crossfade_secs", "normalize"].map(str::to_owned));
        assert_eq!(
            migration_selection(&preview, &current),
            BTreeMap::from([("autoplay".into(), "1".into())])
        );
    }

    #[test]
    fn build5b2_detection_ignores_missing_and_own_settings() {
        let root = std::env::temp_dir().join(format!(
            "cz-migration-detect-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let own = root.join("own");
        let legacy = root.join("legacy");
        std::fs::create_dir(&own).unwrap();
        std::fs::create_dir(&legacy).unwrap();
        let own_file = own.join("app.ron");
        let candidate = legacy.join("app.ron");
        assert!(detect_migration_candidate(None, &own).is_none());
        assert!(detect_migration_candidate(Some(candidate.clone()), &own).is_none());
        std::fs::write(&own_file, "{}").unwrap();
        assert!(detect_migration_candidate(Some(own_file), &own).is_none());
        assert!(detect_migration_candidate(Some(legacy.clone()), &own).is_none());
        // Detection checks existence, not contents; malformed files are rejected on preview.
        std::fs::write(&candidate, "not valid RON").unwrap();
        assert_eq!(
            detect_migration_candidate(Some(candidate.clone()), &own),
            Some(candidate.clone())
        );
        assert!(import_bitchord_preferences(&candidate).is_err());
        let contents = r#"{"appearance":"dark","session":"fake-test-value"}"#;
        std::fs::write(&candidate, contents).unwrap();
        let backup =
            import_bitchord_preferences(&migration_source(&candidate, &own).unwrap()).unwrap();
        assert_eq!(backup.values.len(), 1);
        assert_eq!(
            backup.values.get("appearance").map(String::as_str),
            Some("dark")
        );
        assert_eq!(std::fs::read_to_string(&candidate).unwrap(), contents);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn accepts_eframe_settings_format() {
        let raw: BTreeMap<String, String> = ron::from_str(
            r#"{
                    "appearance": "dark",
                    "autoplay": "1"
                }"#,
        )
        .unwrap();

        assert_eq!(migration_preferences(raw).len(), 2);
    }
}
