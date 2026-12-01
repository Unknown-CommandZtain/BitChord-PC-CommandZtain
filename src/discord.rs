//! Discord Rich Presence: "Listening to <song>" with cover art and a progress bar.
//!
//! A worker thread owns the IPC pipe so a missing or restarting Discord never blocks the
//! UI. The UI sends the wanted state whenever it changes; the worker coalesces bursts
//! (Discord rate-limits activity updates) and reconnects every 15 s while Discord is
//! closed.

use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use discord_rich_presence::activity::{
    Activity, ActivityType, Assets, Button, StatusDisplayType, Timestamps,
};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};

/// Application ID from the Discord Developer Portal. Its name is what Discord shows
/// as "Listening to <name>" in the profile card.
const CLIENT_ID: &str = "1576577699911311452";
const LOGO_ASSET: &str = "icon";

/// The name the profile card shows, in place of the Discord app's registered name.
const APP_NAME: &str = "BitChord PC CommandZtain";
pub const RELEASES_URL: &str =
    "https://github.com/Unknown-CommandZtain/BitChord-PC-CommandZtain/releases";

fn valid_application_id(id: &str) -> bool {
    (17..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

fn safe_https(url: &str) -> bool {
    url.len() <= 2048
        && url::Url::parse(url).is_ok_and(|u| {
            u.scheme() == "https"
                && u.host_str().is_some()
                && u.username().is_empty()
                && u.password().is_none()
        })
}

const RETRY: Duration = Duration::from_secs(15);

// COMMANDZTAIN_DISCORD_CARD_V1
// Settings shared by music and video Rich Presence. Discord's actual online/idle
// status belongs to the Discord user and cannot be controlled by this app.
#[derive(Clone, Debug, PartialEq)]
pub struct CardOptions {
    pub customize: bool,
    pub lead_song: bool,
    pub name: String,
    pub first_button: bool,
    pub second_button: bool,
    pub second_url: String,
    pub show_paused: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Presence {
    pub video_id: String,
    pub watching: bool,
    pub paused: bool,
    pub title: String,
    pub artist: String,
    pub quality: Option<String>,
    pub album: Option<String>,
    pub art: Option<String>,
    /// Unix ms when the song (virtually) started, so Discord draws elapsed time.
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    pub card: CardOptions,
}

pub struct Discord {
    tx: Sender<Option<Presence>>,
}

impl Discord {
    pub fn spawn() -> Option<Self> {
        let id = std::env::var("COMMANDZTAIN_DISCORD_ID")
            .ok()
            .or_else(|| std::env::var("YTM_DISCORD_ID").ok())
            .filter(|s| valid_application_id(s))
            .or_else(|| {
                option_env!("COMMANDZTAIN_DISCORD_ID")
                    .filter(|s| valid_application_id(s))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| CLIENT_ID.to_owned());
        let logo_key = std::env::var("COMMANDZTAIN_DISCORD_LOGO_ASSET")
            .ok()
            .filter(|key| valid_logo_asset(key))
            .or_else(|| {
                option_env!("COMMANDZTAIN_DISCORD_LOGO_ASSET")
                    .filter(|key| valid_logo_asset(key))
                    .map(str::to_owned)
            })
            .or_else(|| default_logo_asset(&id).map(str::to_owned));
        log::info!("discord: small logo configured: {}", logo_key.is_some());
        let (tx, rx) = crossbeam_channel::unbounded();
        std::thread::Builder::new()
            .name("discord".into())
            .spawn(move || run(&id, logo_key.as_deref(), rx))
            .ok()?;
        Some(Self { tx })
    }

    /// `None` clears the status (stopped or hidden paused activity).
    pub fn set(&self, p: Option<Presence>) {
        let _ = self.tx.send(p);
    }
}

fn run(id: &str, logo_key: Option<&str>, rx: Receiver<Option<Presence>>) {
    let mut client: Option<DiscordIpcClient> = None;
    let mut want: Option<Presence> = None;
    let mut dirty = false;
    let mut next_try = Instant::now();
    loop {
        match rx.recv_timeout(RETRY) {
            Ok(p) => {
                // Let a burst (skip, skip, seek) settle, then send only the last state.
                std::thread::sleep(Duration::from_millis(400));
                want = rx.try_iter().last().unwrap_or(p);
                dirty = true;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if !dirty {
            continue;
        }
        if client.is_none() {
            if Instant::now() < next_try {
                continue;
            }
            let mut c = DiscordIpcClient::new(id);
            match c.connect() {
                Ok(()) => {
                    log::info!("discord: connected");
                    client = Some(c);
                }
                Err(_) => {
                    next_try = Instant::now() + RETRY;
                    continue;
                }
            }
        }
        let c = client.as_mut().expect("connected above");
        let res = match &want {
            Some(p) => c.set_activity(activity(p, logo_key)),
            None => c.clear_activity(),
        };
        // Read Discord's reply: it reports rejected payloads there, and leaving
        // replies unread would fill the pipe over a long session.
        let res = res.and_then(|()| c.recv());
        match res {
            Ok((_, reply)) => {
                if reply["evt"] == "ERROR" {
                    log::warn!("discord rejected activity");
                } else {
                    log::debug!("discord: activity set");
                }
                dirty = false;
            }
            Err(_) => {
                log::warn!("discord: IPC error; reconnecting");
                let _ = c.close();
                client = None;
                next_try = Instant::now() + RETRY;
            }
        }
    }
    if let Some(mut c) = client {
        let _ = c.close();
    }
}

fn activity<'a>(p: &'a Presence, logo_key: Option<&'a str>) -> Activity<'a> {
    let mut assets = Assets::new();
    if let Some(art) = p.art.as_deref().filter(|u| u.len() <= 256 && safe_https(u)) {
        assets = assets.large_image(art);
        if p.watching {
            assets = assets.large_text("YouTube video");
        }
    }
    if !p.watching {
        // Keep the artist and quality separate. Some Discord clients render
        // artwork text as a third line; others expose it only on hover.
        if let Some(text) = p
            .quality
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| p.album.as_deref().filter(|s| !s.trim().is_empty()))
        {
            assets = assets.large_text(field(text));
        }
    }
    // Asset keys belong to the selected Discord application ID.
    if let Some(key) = logo_key.filter(|key| valid_logo_asset(key)) {
        assets = assets.small_image(key).small_text(APP_NAME);
    }
    let url = if p.watching {
        format!("https://www.youtube.com/watch?v={}", p.video_id)
    } else {
        format!("https://music.youtube.com/watch?v={}", p.video_id)
    };
    let label = if p.watching {
        "Watch on YouTube"
    } else {
        "Listen on YouTube Music"
    };
    let mut buttons = Vec::new();
    if !p.card.customize || p.card.first_button {
        buttons.push(Button::new(label, url.clone()));
    }
    if p.card.customize && p.card.second_button {
        let link = p.card.second_url.trim();
        if safe_https(link) {
            let label = if link == RELEASES_URL {
                "Get CommandZtain"
            } else {
                "Visit CommandZtain"
            };
            buttons.push(Button::new(label, link.to_owned()));
        }
    }
    let base_name = if p.card.customize && !p.card.name.trim().is_empty() {
        field(p.card.name.trim())
    } else {
        APP_NAME.to_owned()
    };
    // Discord's Watching activity does not add "on" itself, so preserve the
    // previously working "Watching on BitChord CommandZtain" wording.
    let name = if p.watching {
        format!("on {}", base_name.trim_start_matches("on "))
    } else {
        base_name
    };
    let (details, state) = if p.card.lead_song {
        (&p.title, &p.artist)
    } else {
        (&p.artist, &p.title)
    };
    let state = visible_state(state, p.watching, p.paused);
    let mut activity = Activity::new()
        .name(name)
        .activity_type(if p.watching {
            ActivityType::Watching
        } else {
            ActivityType::Listening
        })
        .status_display_type(StatusDisplayType::Details)
        .details(field(details))
        .details_url(url)
        .state(field(&state))
        .assets(assets)
        .buttons(buttons);
    if !p.watching && !p.paused {
        let mut ts = Timestamps::new().start(p.start_ms);
        if let Some(end) = p.end_ms {
            ts = ts.end(end);
        }
        activity = activity.timestamps(ts);
    }
    activity
}

// Keep the activity state readable, independently of technical metadata.
fn visible_state(text: &str, watching: bool, paused: bool) -> String {
    let prefix = if paused { "Paused · " } else { "" };
    let suffix = if watching { " · YouTube video" } else { "" };
    let available = 128usize.saturating_sub(prefix.chars().count() + suffix.chars().count());
    let main: String = text.chars().take(available).collect();
    format!("{prefix}{main}{suffix}")
}

// The built-in asset belongs only to our official application.
fn default_logo_asset(id: &str) -> Option<&'static str> {
    (id == CLIENT_ID).then_some(LOGO_ASSET)
}

fn valid_logo_asset(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Discord rejects text fields shorter than 2 or longer than 128 characters.
fn field(s: &str) -> String {
    let mut out: String = s.chars().take(128).collect();
    while out.chars().count() < 2 {
        out.push('\u{2800}');
    }
    out
}

#[cfg(test)]
mod commandztain_tests {
    use super::{field, safe_https, valid_application_id, valid_logo_asset, visible_state};
    #[test]
    fn rc1_discord_visible_metadata() {
        assert_eq!(visible_state("Artist", false, false), "Artist");
        assert_eq!(
            visible_state("Brennan Heart and TNT, TNT", false, false),
            "Brennan Heart and TNT, TNT"
        );
        assert_eq!(visible_state("Artist", false, true), "Paused · Artist");
        assert_eq!(
            visible_state("Channel", true, false),
            "Channel · YouTube video"
        );
        let long = visible_state(&"音".repeat(200), false, true);
        assert_eq!(long.chars().count(), 128);
        assert!(long.starts_with("Paused · "));
        assert!(valid_logo_asset("commandztain_logo"));
        assert!(!valid_logo_asset("https://example.com/logo.png"));
        assert!(!valid_logo_asset(""));
    }
    #[test]
    fn rc1_discord_official_defaults() {
        assert_eq!(super::CLIENT_ID, "1576577699911311452");
        assert!(valid_application_id(super::CLIENT_ID));
        assert_eq!(super::default_logo_asset(super::CLIENT_ID), Some("icon"));
        assert_eq!(super::default_logo_asset("1521756469433991299"), None);
        assert!(valid_logo_asset(super::LOGO_ASSET));
    }
    #[test]
    fn rc1_discord_links_and_id() {
        assert!(valid_application_id(super::CLIENT_ID));
        assert!(!valid_application_id("not-an-id"));
        assert!(safe_https(super::RELEASES_URL));
        assert!(!safe_https("https://user:secret@example.com"));
        assert!(!safe_https("http://example.com"));
    }
    #[test]
    fn discord_text_limits_count_unicode_characters() {
        assert_eq!(field("").chars().count(), 2);
        assert_eq!(field(&"音".repeat(150)).chars().count(), 128);
    }
}
