//! What clicks and keys ask for: the actions pages queue up, and keyboard shortcuts.

use std::time::Duration;

use crate::backend::Req;
use crate::model::{Target, Track};

use super::lists::LIKED_MUSIC;
use super::queue::QueueFill;
use super::{Action, App, Dialog, LibTab, NpTab, Page, jam, transfer};

impl App {
    pub(super) fn queue_edit_allowed(&self) -> bool {
        !self.jam.guest() && !self.handoff && !self.mixing()
    }

    pub(super) fn queue_move_upcoming(&mut self, from: usize, to: usize) {
        if self.queue_edit_allowed() && self.queue.move_upcoming(from, to) {
            self.prefetch_next();
            self.toast("Queue updated");
        }
    }

    pub(super) fn queue_remove_upcoming(&mut self, indices: Vec<usize>) {
        if self.queue_edit_allowed() && self.queue.remove_upcoming(indices) {
            self.prefetch_next();
            log::info!(
                "queue-edit: removal completed; undo_available={}",
                self.queue.can_undo_edit()
            );

            self.toast("Removed from queue - Undo available");
        }
    }

    pub(super) fn queue_undo_edit(&mut self) {
        let allowed = self.queue_edit_allowed();
        let available = self.queue.can_undo_edit();

        log::info!("queue-edit: undo requested; allowed={allowed}; available={available}");

        if !allowed {
            self.toast("Wait until the playback transition finishes");
            return;
        }

        if self.queue.undo_edit() {
            self.prefetch_next();
            self.toast("Queue restored");

            log::info!("queue-edit: undo succeeded");
        } else {
            self.toast("No compatible queue edit to restore");

            log::info!("queue-edit: undo unavailable");
        }
    }

    pub(super) fn apply(&mut self, a: Action) {
        // In someone else's jam, playback changes become requests to the host.
        let a = if self.jam.guest() {
            match jam::guest_action(self, a) {
                Some(a) => a,
                None => return,
            }
        } else {
            a
        };
        // The first result opened after a search is what Recently Searched remembers.
        self.remember_search_click(&a);

        let a = if self.liked_cache_restored
            && self.page_list() == Some(LIKED_MUSIC)
            && !self.jam.active()
        {
            match a {
                Action::Play(tracks, i) => {
                    let mut local = Vec::new();
                    let mut selected = None;

                    for (index, track) in tracks.iter().enumerate() {
                        if let Some(song) = crate::downloads::local_liked_track(track) {
                            if index == i {
                                selected = Some(local.len());
                            }

                            local.push(song);
                        }
                    }

                    let Some(start) = selected else {
                        self.toast(
                            "Song not downloaded. Use Play downloaded likes or refresh the library."
                        );

                        return;
                    };

                    Action::Play(local, start)
                }

                other => other,
            }
        } else {
            a
        };

        match a {
            // Clicking the song that's already playing pauses/resumes it, not restart it.
            Action::Play(tracks, i)
                if tracks
                    .get(i)
                    .is_some_and(|t| self.current_id() == Some(t.id.as_str()))
                    && self.resume_at.is_none() =>
            {
                self.toggle()
            }
            Action::Play(tracks, i) => {
                // Play buttons and rows live on the page they play from.
                self.queue_source = match &self.page {
                    Page::Album(id) => Some(Target::Album(id.clone())),
                    Page::Playlist(id) => Some(Target::Playlist(id.clone())),
                    Page::Library(LibTab::Songs) => Some(Target::Playlist(LIKED_MUSIC.into())),
                    Page::Artist(id) => Some(Target::Artist(id.clone())),
                    _ => None,
                };
                // All of a playlist that's still coming in, in order or shuffled: the rest follows.
                let fill = self
                    .page_list()
                    .filter(|id| self.receiving(id))
                    .and_then(|id| {
                        let o = self
                            .opened(id)
                            .filter(|o| o.c.tracks.len() == tracks.len())?;
                        Some(QueueFill {
                            id: id.to_owned(),
                            load: o.load,
                            shuffled: o.c.tracks.iter().zip(&tracks).any(|(a, b)| a.id != b.id),
                            ran_out: false,
                        })
                    });
                self.play_list_filling(tracks, i, fill);
            }
            Action::TogglePlay => self.toggle(),
            Action::TransferPick(t) => transfer::use_pick(self, t),
            // Kept already: at once. A playlist that isn't starts with its first page.
            Action::PlayCollection(Target::Album(id) | Target::Playlist(id), shuffle)
                if self.opened(&id).is_some() =>
            {
                self.play_opened(id, shuffle)
            }
            Action::PlayCollection(target, shuffle) => {
                self.toast("Starting playback…");
                self.play_pending = Some((target.clone(), shuffle));
                match target {
                    Target::Playlist(id) => self.load_list(&id, false, false),
                    target => self.backend.request(Req::PlayCollection { target }),
                }
            }
            Action::Open(Target::Song(t)) | Action::Radio(t) => {
                self.queue_source = None;
                self.play_list(vec![t.clone()], 0);
                if !self.radio_pending {
                    self.radio_pending = true;
                    self.backend.request(Req::Radio {
                        song_of: self.song_of(&t),
                        seed: t.id,
                    });
                }
            }
            Action::Open(Target::Album(id)) => self.go(Page::Album(id)),
            Action::Open(Target::Playlist(id)) => self.go(Page::Playlist(id)),
            Action::Open(Target::Artist(id)) => self.go(Page::Artist(id)),
            Action::PlayNext(t) => {
                let start = self.queue.play_next(t);
                self.toast("Playing next");
                if start {
                    self.play_current();
                } else {
                    self.prefetch_next();
                }
            }
            Action::Enqueue(t) => {
                let start = self.queue.enqueue(t);
                self.toast("Added to queue");
                if start {
                    self.play_current();
                }
            }
            Action::Go(p) => self.go(p),
            Action::QueueJump(i) => {
                self.play_pending = None;
                self.queue.clear_edit_history();
                self.queue.index = Some(i);
                self.play_current();
            }
            Action::QueueRemove(i) => {
                self.queue_remove_upcoming(vec![i]);
            }
            Action::ViewQueue => {
                if self.np_open {
                    self.np_tab = NpTab::UpNext;
                } else {
                    self.queue_open = true;
                }
            }
            Action::Seek(secs) => {
                self.seek_to(Duration::from_secs_f32(secs.max(0.0)));
                self.lyric_view.resume();
            }
            Action::Like(t, like) => {
                if !self.logged_in {
                    self.toast("Sign in to like songs");
                    return;
                }
                // Optimistic: update the like state and the cached Liked songs list now.
                self.set_liked(std::slice::from_ref(&t), like);
                self.backend.request(Req::Like {
                    video_id: t.id,
                    like,
                });
            }
            Action::LikeMany(tracks, like) => {
                if !self.logged_in {
                    self.toast("Sign in to like songs");
                    return;
                }
                let tracks: Vec<Track> = tracks
                    .into_iter()
                    .filter(|t| self.liked.contains(&t.id) != like)
                    .collect();
                if tracks.is_empty() {
                    return;
                }
                if like {
                    self.set_liked(&tracks, true);
                } else {
                    // Unlikes go a few a second (YouTube Music drops faster ones): each song
                    // leaves the list when its unlike goes through, not all at once.
                    self.unliking
                        .extend(tracks.iter().map(|t| (t.id.clone(), t.clone())));
                }
                if tracks.len() > 10 {
                    // One at a time, then checked: a few hundred take a few minutes.
                    self.toast(format!(
                        "{} {} songs…",
                        if like {
                            "Liking"
                        } else {
                            "Removing likes from"
                        },
                        tracks.len()
                    ));
                }
                self.backend.request(Req::LikeMany {
                    video_ids: tracks.into_iter().map(|t| t.id).collect(),
                    like,
                });
            }
            Action::Dislike(t) => {
                if !self.logged_in {
                    self.toast("Sign in to rate songs");
                    return;
                }
                self.set_liked(std::slice::from_ref(&t), false);
                self.backend.request(Req::Dislike(t.id));
            }
            Action::Share(target) => {
                self.share_pending = Some(share_url(&target));
                self.toast("Link copied");
            }
            #[cfg(windows)]
            Action::DeleteDownload(track) => {
                self.confirm_delete_download(track);
            }

            Action::Download(track) => {
                self.toast(format!("Downloading \u{201c}{}\u{201d}", track.title));
                // The song version playing for a music video: that video plays the file too.
                let for_video = if self.playing_as().is_some_and(|s| s.id == track.id) {
                    self.current_id().map(str::to_owned)
                } else {
                    None
                };
                self.backend.request(Req::Download { track, for_video });
            }
            Action::AddToPlaylist(tracks) => {
                if self.logged_in {
                    self.dialog = Some(Dialog::PickPlaylist(tracks));
                } else {
                    self.toast("Sign in to edit playlists");
                }
            }
            Action::RemoveFromPlaylist(mut rows) => {
                let Some(c) = self.current_collection().filter(|c| c.owned && !c.is_album) else {
                    return;
                };
                rows.sort_unstable();
                rows.dedup();
                rows.retain(|&i| c.set_ids.get(i).is_some_and(Option::is_some));
                if rows.is_empty() {
                    self.toast("YouTube Music didn't say where these songs are in the playlist. Reload it and try again.");
                    return;
                }
                let items: Vec<(String, String)> = rows
                    .iter()
                    .map(|&i| {
                        (
                            c.tracks[i].id.clone(),
                            c.set_ids[i].clone().unwrap_or_default(),
                        )
                    })
                    .collect();
                let playlist = c.id.clone();
                // Optimistic: drop the rows now; the playlist reloads once YouTube confirms.
                c.remove_rows(&rows);
                log::debug!("list {playlist}: removing {} entries", items.len());
                self.lists
                    .edits
                    .remove(&playlist, items.iter().map(|(_, set)| set.clone()));
                self.selection.clear();
                self.backend.request(Req::RemoveFromPlaylist {
                    playlist_id: playlist,
                    items,
                });
            }
            Action::NewPlaylist(tracks) => {
                if self.logged_in {
                    self.dialog = Some(Dialog::NewPlaylist {
                        title: String::new(),
                        tracks,
                    });
                } else {
                    self.toast("Sign in to create playlists");
                }
            }
            Action::EditPlaylist => {
                if let Some(c) = self.current_collection().filter(|c| !c.is_album) {
                    self.dialog = Some(Dialog::EditPlaylist {
                        id: c.id.clone(),
                        title: c.title.clone(),
                        description: c.description.clone().unwrap_or_default(),
                        privacy: None,
                    });
                }
            }
            Action::Collaborate => {
                if let Some(id) = self
                    .current_collection()
                    .filter(|c| !c.is_album && c.owned)
                    .map(|c| c.id.clone())
                {
                    self.backend.request(Req::Collaboration(id.clone()));
                    self.dialog = Some(Dialog::Collaborate {
                        id,
                        info: None,
                        busy: true,
                        confirm_off: false,
                    });
                }
            }
            Action::DeletePlaylist => {
                if let Some(c) = self.current_collection().filter(|c| !c.is_album) {
                    self.dialog = Some(Dialog::ConfirmDelete {
                        id: c.id.clone(),
                        title: c.title.clone(),
                    });
                }
            }
            Action::SaveCollection(id, save) => {
                if self.logged_in {
                    self.backend.request(Req::SaveCollection { id, save });
                } else {
                    self.toast("Sign in to save to library");
                }
            }
            Action::HomeChip(params) => {
                self.home_loading = true;
                if let Some(h) = &mut self.home {
                    h.shelves.clear();
                    for c in &mut h.chips {
                        c.selected = false;
                    }
                }
                self.backend.request(Req::Home(params));
            }
            Action::OpenNowPlaying(open) => {
                if self.current().is_some() {
                    self.np_open = open;
                }
            }
            Action::Mini(on) => self.mini.request(on),
            Action::RevertQuality => {
                // Mark the playing stream's id (a song version differs from the listed id)
                // so resolve skips hi-res for it, then replay at the same position.
                let listed = self.current_id().map(str::to_owned);
                let playing = self
                    .playing_track()
                    .map(|t| t.id.clone())
                    .or(listed.clone());
                let Some(id) = playing else { return };
                let at = self.audio.status.position();
                self.backend.revert_quality(&id);
                if let Some(listed) = listed.filter(|l| l != &id) {
                    self.backend.revert_quality(&listed);
                }
                self.play_current_at(at, false);
            }
            Action::UpgradeQuality => {
                if self.jam.active() || self.party_bridge.active() {
                    self.toast("Leave Listen Together before retrying audio quality.");
                    return;
                }
                #[cfg(windows)]
                if self.video_active {
                    return;
                }
                if self.buffering || self.handoff || self.mixing() {
                    self.toast("Wait for the current playback transition to finish.");
                    return;
                }
                if !self.hires_enabled.iter().any(|enabled| *enabled) {
                    self.toast("Enable an audio addon in Settings first.");
                    return;
                }
                let listed = self.current_id().map(str::to_owned);
                let playing = self
                    .playing_track()
                    .map(|t| t.id.clone())
                    .or(listed.clone());
                let Some(id) = playing else { return };
                let at = self
                    .resume_at
                    .unwrap_or_else(|| self.audio.status.position());
                self.backend.upgrade_quality(&id);
                if let Some(listed) = listed.filter(|l| l != &id) {
                    self.backend.upgrade_quality(&listed);
                }
                self.toast("Retrying audio quality with fresh addon results...");
                self.play_current_at_with_quality(at, false, true);
            }
        }
    }

    // COMMANDZTAIN_V2_SHORTCUTS: video-aware keyboard controls and page navigation.
    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        let editing = ctx.text_edit_focused();

        // COMMANDZTAIN_LG33B_SHORTCUTS
        if !typing && !editing && !self.mini.busy() {
            let extra = ctx.input(|i| {
                let pressed = |key, shift| {
                    i.events.iter().any(|event| {
                        matches!(
                            event,
                            egui::Event::Key {
                                key: k,
                                pressed: true,
                                repeat: false,
                                modifiers,
                                ..
                            } if *k == key
                                && modifiers.ctrl
                                && modifiers.shift == shift
                                && !modifiers.alt
                        )
                    })
                };

                (
                    pressed(egui::Key::Num7, false),
                    pressed(egui::Key::J, true),
                    pressed(egui::Key::R, true),
                    [
                        pressed(egui::Key::Num1, true),
                        pressed(egui::Key::Num2, true),
                        pressed(egui::Key::Num3, true),
                        pressed(egui::Key::Num4, true),
                    ],
                    pressed(egui::Key::W, true),
                    pressed(egui::Key::U, true),
                )
            });

            if extra.0 || extra.1 || extra.2 {
                if self.fullscreen {
                    self.set_fullscreen(ctx, false);
                }

                self.np_open = false;

                if extra.0 {
                    self.go(Page::Radio);
                } else if extra.1 {
                    self.go(Page::Jam);
                } else {
                    self.go(Page::Replay);
                }

                return;
            }

            if let Some(layout) = extra.3.iter().position(|active| *active) {
                self.np_classic_layout = layout == 0;
                self.np_immersive_blend = layout == 2;
                self.np_minimal_card = layout == 3;

                let label = ["Classic", "CommandZtain", "Immersive Blend", "Minimal"][layout];

                self.toast(format!("Player layout: {label}"));

                return;
            }

            if extra.5 {
                self.actions.push(Action::UpgradeQuality);
                return;
            }

            if extra.4 {
                if !self.np_wave_controls {
                    self.toast("Enable waveform mode controls in Settings first.");
                    return;
                }
                use super::nowplaying::WaveMode;

                self.wave_mode = match self.wave_mode {
                    WaveMode::Standard => WaveMode::Live,
                    WaveMode::Live => WaveMode::Seekable,
                    WaveMode::Seekable => WaveMode::Standard,
                };

                let label = match self.wave_mode {
                    WaveMode::Standard => "BAR",
                    WaveMode::Live => "LIVE",
                    WaveMode::Seekable => "SEEK",
                };

                self.toast(format!("Progress style: {label}"));

                return;
            }
        }

        let i = ctx.input(|i| {
            // Do not pause a song while using Ctrl+Shift+Space for video, and do not
            // steal shortcut keys from text editing or embedded browser inputs.
            let plain = |key| {
                !typing
                    && !i.modifiers.ctrl
                    && !i.modifiers.alt
                    && !i.modifiers.shift
                    && i.key_pressed(key)
            };
            let ctrl = |key| {
                !editing
                    && i.modifiers.ctrl
                    && !i.modifiers.shift
                    && !i.modifiers.alt
                    && i.key_pressed(key)
            };
            let ctrl_shift = |key| {
                !typing
                    && !editing
                    && i.modifiers.ctrl
                    && i.modifiers.shift
                    && !i.modifiers.alt
                    && i.key_pressed(key)
            };
            (
                plain(egui::Key::Space),
                i.pointer.button_pressed(egui::PointerButton::Extra1)
                    || (i.modifiers.alt && i.key_pressed(egui::Key::ArrowLeft)),
                i.pointer.button_pressed(egui::PointerButton::Extra2)
                    || (i.modifiers.alt && i.key_pressed(egui::Key::ArrowRight)),
                ctrl(egui::Key::ArrowRight),
                ctrl(egui::Key::ArrowLeft),
                plain(egui::Key::L),
                plain(egui::Key::Q),
                plain(egui::Key::F),
                i.key_pressed(egui::Key::Escape),
                ctrl(egui::Key::ArrowUp),
                ctrl(egui::Key::ArrowDown),
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::Key {
                    key: egui::Key::M, pressed: true, repeat: false, modifiers, ..
                } if modifiers.ctrl && !modifiers.shift && !modifiers.alt)
                }),
                [
                    ctrl(egui::Key::Num1),
                    ctrl(egui::Key::Num2),
                    ctrl(egui::Key::Num3),
                    ctrl(egui::Key::Num4),
                    ctrl(egui::Key::Num5),
                    ctrl(egui::Key::Num6),
                ],
                ctrl_shift(egui::Key::Space),
                ctrl_shift(egui::Key::ArrowRight),
                ctrl_shift(egui::Key::ArrowLeft),
                ctrl_shift(egui::Key::S),
                ctrl_shift(egui::Key::A),
                ctrl_shift(egui::Key::I),
                ctrl_shift(egui::Key::T),
            )
        });
        let (
            space,
            back,
            fwd,
            next,
            prev,
            lyr,
            queue,
            full,
            esc,
            vol_up,
            vol_down,
            mini,
            pages,
            video_play,
            video_next,
            video_prev,
            video_shuffle,
            video_autoplay,
            song_info,
            sleep_timer,
        ) = i;

        if mini {
            self.actions.push(Action::Mini(!self.mini.target()));
        }
        let (back, fwd, lyr, queue, full, esc) = if self.mini.busy() {
            (false, false, false, false, false, false)
        } else {
            (back, fwd, lyr, queue, full, esc)
        };
        if space {
            self.toggle();
        }
        if back {
            self.nav_back();
        }
        if fwd {
            self.nav_forward();
        }
        if next {
            self.next();
        }
        if prev {
            self.prev();
        }
        if lyr && self.current().is_some() {
            self.np_open = true;
            self.np_tab = NpTab::Lyrics;
        }
        if queue && self.current().is_some() {
            self.np_open = true;
            self.np_tab = NpTab::UpNext;
        }
        if full && self.np_open {
            self.set_fullscreen(ctx, !self.fullscreen);
        }
        if esc {
            if self.fullscreen {
                self.set_fullscreen(ctx, false);
            } else {
                self.np_open = false;
            }
        }
        if vol_up || vol_down {
            let v = (self.audio.volume() + if vol_up { 0.05 } else { -0.05 }).clamp(0.0, 1.0);
            self.audio.set_volume(v);
        }

        // Keep these application-local, not global system hotkeys. Do not navigate
        // mid-transition to or from the native mini player.
        if !self.mini.busy() {
            if pages[0] {
                self.go(Page::Home);
            }
            if pages[1] {
                self.go(Page::Videos);
            }
            if pages[2] {
                self.go(Page::New);
            }
            if pages[3] {
                self.go(Page::Library(LibTab::Playlists));
            }
            if pages[4] {
                self.go(Page::Downloads);
            }
            if pages[5] {
                self.go(Page::Settings);
            }
            if song_info {
                if let Some(track) = self.current().cloned() {
                    super::np_extras::open_song_info(ctx, &track);
                }
            }
            if sleep_timer {
                if super::np_extras::sleep_remaining(ctx).is_some() {
                    super::np_extras::clear_sleep_timer(ctx);
                    self.toast("Sleep timer cancelled");
                } else {
                    super::np_extras::set_sleep_timer(ctx, 30);
                    self.toast("Sleep timer set for 30 minutes");
                }
            }
        }

        // Video commands affect the existing WebView2 player, not music playback.
        // Guard them on Windows: the WebView2 player is a Windows-only module.
        #[cfg(windows)]
        if self.video_active && !self.mini.busy() {
            if video_play {
                self.video_panel.command(
                    "if (typeof player !== 'undefined' && player && typeof player.getPlayerState === 'function') { if (player.getPlayerState() === 1) player.pauseVideo(); else player.playVideo(); }",
                );
            }
            if video_next {
                self.video_next();
            }
            if video_prev {
                self.video_previous();
            }
            if video_shuffle {
                self.video_toggle_shuffle();
            }
            if video_autoplay {
                self.video_autoplay = !self.video_autoplay;
                self.toast(if self.video_autoplay {
                    "Video autoplay enabled"
                } else {
                    "Video autoplay disabled"
                });
            }
        }
        #[cfg(not(windows))]
        let _ = (
            video_play,
            video_next,
            video_prev,
            video_shuffle,
            video_autoplay,
        );
    }

    /// Into the mini player or back. Full screen ends first, a frame ahead.
    pub(super) fn set_mini(&mut self, ctx: &egui::Context, on: bool, now: f64) {
        if on == self.mini.active() {
            return;
        }
        if on && self.fullscreen {
            self.set_fullscreen(ctx, false);
            self.mini.request(true);
            return;
        }
        self.mini.toggle(ctx, now);
    }

    pub(super) fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        // Windows: in one step, without winit's unthemed-frame flash.
        if !crate::fullscreen::set(on) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        }
        ctx.request_repaint();
    }
}

fn share_url(target: &Target) -> String {
    match target {
        Target::Song(t) => format!("https://music.youtube.com/watch?v={}", t.id),
        Target::Playlist(id) => format!("https://music.youtube.com/playlist?list={id}"),
        Target::Album(id) => format!("https://music.youtube.com/browse/{id}"),
        Target::Artist(id) => format!("https://music.youtube.com/channel/{id}"),
    }
}

#[cfg(test)]
mod share_tests {
    use super::*;

    #[test]
    fn shares_youtube_music_urls() {
        let song = Track {
            id: "abc123".into(),
            title: String::new(),
            artists: vec![],
            album: None,
            duration: None,
            thumbs: vec![],
            track_nr: None,
            plays: None,
            music_video: false,
        };
        assert_eq!(
            share_url(&Target::Song(song)),
            "https://music.youtube.com/watch?v=abc123"
        );
        assert_eq!(
            share_url(&Target::Playlist("PL123".into())),
            "https://music.youtube.com/playlist?list=PL123"
        );
        assert_eq!(
            share_url(&Target::Album("MPRE123".into())),
            "https://music.youtube.com/browse/MPRE123"
        );
        assert_eq!(
            share_url(&Target::Artist("UC123".into())),
            "https://music.youtube.com/channel/UC123"
        );
    }
}

#[cfg(windows)]
impl App {
    fn confirm_delete_download(&mut self, track: Track) {
        let Some(path) = crate::downloads::path(&track.id) else {
            self.toast("Download no longer exists");
            return;
        };

        // Conservatively protect the selected recording,
        // including alternate versions and transitions.
        let protected = self.current_id() == Some(track.id.as_str())
            || self.playing_id() == Some(track.id.as_str())
            || self.handoff
            || self.mixing();

        if protected {
            self.toast("Switch to another song before deleting this download");
            return;
        }

        let answer = rfd::MessageDialog::new()
            .set_title("Delete download?")
            .set_level(rfd::MessageLevel::Warning)
            .set_description(format!(
                "Remove the downloaded audio for {}?\n\n\
                Windows will try to move it to the Recycle Bin.\n\
                Your likes and online playlists will not be changed.",
                track.title,
            ))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show();

        if answer != rfd::MessageDialogResult::Yes {
            return;
        }

        match crate::downloads::delete_download(&track.id, &path) {
            Ok(true) => {
                self.selection.clear();
                self.toast("Download deleted");
            }

            Ok(false) => {
                self.selection.clear();

                self.toast("File removed, but download index could not be saved");
            }

            Err(error) => {
                self.toast(format!("Delete download: {error}"));
            }
        }
    }
}
