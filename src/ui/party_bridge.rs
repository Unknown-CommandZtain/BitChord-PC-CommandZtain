use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};

use super::App;
use crate::backend::Backend;
use crate::theme;

// COMMANDZTAIN_LG34B2B1_DEFAULT_SERVER
const DEFAULT_SERVER: &str = "https://api.bitchord.kushagrasingh.in";

// COMMANDZTAIN_LG34B1_PARTY_BRIDGE
//
// This stage verifies REST and WebSocket interoperability.
// It intentionally does not control the audio engine.

#[derive(Default, Clone)]
struct View {
    running: bool,
    status: String,
    code: String,
    connected: bool,
    welcome: bool,
    members: Vec<Participant>,
    stopping: bool,
    title: String,
    queue_length: u64,
    frames: u64,
    latency_ms: Option<u64>,
    clock_offset_ms: Option<i64>,

    member_id: String,
    is_host: bool,
    control_error: bool,
    controls_sent: u64,
    remote: Option<RemotePlayback>,
    clock_origin: Option<Instant>,
}

// BUILD6: Keep participant identity, presence and display name separate.
#[derive(Clone)]
struct Participant {
    id: String,
    name: String,
    host: bool,
    connected: bool,
    avatar: Option<String>,
}

fn participant_name(raw: &str) -> String {
    let name: String = raw
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(32)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "Member".into()
    } else {
        name.to_owned()
    }
}

// Optional avatar metadata only. Never send the local account picture to the party server.
// Accept the known Google profile-image CDN, not arbitrary URLs or credentials.
fn participant_avatar(raw: &str) -> Option<String> {
    if raw.len() > 2048 {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("lh3.googleusercontent.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.path().starts_with("/a/") || url.path().starts_with("/a-/"))
    {
        return None;
    }
    Some(url.to_string())
}

fn decode_participant(value: &Value) -> Participant {
    Participant {
        id: value["memberId"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(128)
            .collect(),
        name: participant_name(value["displayName"].as_str().unwrap_or("Member")),
        host: value["isHost"].as_bool().unwrap_or(false),
        connected: value["connected"].as_bool().unwrap_or(false),
        avatar: value["avatarUrl"].as_str().and_then(participant_avatar),
    }
}

impl Participant {
    fn is_local(&self, local_id: &str) -> bool {
        !self.id.is_empty() && self.id == local_id
    }
}

// COMMANDZTAIN_LG34B2B_FOLLOW
#[derive(Clone)]
struct RemotePlayback {
    seq: u64,
    track: Option<crate::model::Track>,
    position_ms: u64,
    anchor_ms: i64,
    playing: bool,
}

impl RemotePlayback {
    fn target_ms(&self, server_now: i64) -> u64 {
        let elapsed = if self.playing {
            server_now.saturating_sub(self.anchor_ms).max(0) as u64
        } else {
            0
        };

        let position = self.position_ms.saturating_add(elapsed);

        self.track
            .as_ref()
            .and_then(|track| track.duration)
            .filter(|duration| *duration > 0)
            .map_or(position, |duration| position.min(duration as u64 * 1000))
    }
}

fn decode_remote_track(value: &Value) -> Option<crate::model::Track> {
    use crate::model::{Link, Thumb, Track};

    let id = value["videoId"].as_str()?;

    if !valid_track_id(id) {
        return None;
    }

    let title = value["title"]
        .as_str()
        .unwrap_or("Unknown track")
        .chars()
        .take(512)
        .collect();

    let artist: String = value["artist"]
        .as_str()
        .unwrap_or("Unknown artist")
        .chars()
        .take(256)
        .collect();

    let thumbs = value["thumbnailUrl"]
        .as_str()
        .filter(|raw| raw.len() <= 2048)
        .and_then(|raw| {
            let url = url::Url::parse(raw).ok()?;
            let host = url.host_str()?;

            let trusted = ["ytimg.com", "ggpht.com", "googleusercontent.com"]
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")));

            if url.scheme() != "https"
                || !trusted
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return None;
            }

            Some(Thumb {
                url: raw.to_owned(),
                width: 544,
                height: 544,
            })
        })
        .into_iter()
        .collect();

    Some(Track {
        id: id.to_owned(),
        title,
        artists: vec![Link {
            name: artist,
            id: None,
        }],
        album: None,
        duration: value["durationMs"]
            .as_u64()
            .map(|ms| ms.div_ceil(1000).min(u32::MAX as u64) as u32),
        thumbs,
        track_nr: None,
        plays: None,
        music_video: false,
    })
}

// COMMANDZTAIN_LG34B2A_PLAYBACK
struct Published {
    id: String,
    generation: u64,
    position_ms: u64,
    playing: bool,
    at: Instant,
}

#[derive(Default)]
pub(super) struct Bridge {
    server: String,
    code_input: String,
    name: String,
    device_id: Option<String>,
    view: Arc<Mutex<View>>,
    stop: Option<oneshot::Sender<()>>,
    control: Option<mpsc::Sender<Value>>,
    share_pc: bool,
    published: Option<Published>,
    last_publish_check: Option<Instant>,
    follow_party: bool,
    show_participant_photos: bool,

    // COMMANDZTAIN_LG35A_PARTY_UI
    auto_mode_pending: Option<bool>,

    // COMMANDZTAIN_LG35B_PARTY_SETTINGS
    account_epoch: Option<u64>,
    last_follow_check: Option<Instant>,
    last_follow_seq: Option<u64>,
    last_follow_seek: Option<Instant>,
    last_follow_start: Option<(String, Instant)>,
    // BUILD7: Local playback diagnostics; never sent over the party protocol.
    follow_drift_ms: Option<i64>,
    follow_drift_samples: u8,
    follow_resync_requested: bool,
}

impl Bridge {
    pub(super) fn new() -> Self {
        Self {
            server: DEFAULT_SERVER.to_owned(),
            ..Default::default()
        }
    }

    pub(super) fn load_preferences(&mut self, server: Option<String>, name: Option<String>) {
        self.server = server
            .and_then(|value| normalize_server(&value).ok())
            .unwrap_or_else(|| DEFAULT_SERVER.to_owned());

        self.name = name.unwrap_or_default().chars().take(32).collect();
    }

    pub(super) fn save_preferences(&self, storage: &mut dyn eframe::Storage) {
        if let Ok(server) = normalize_server(&self.server) {
            storage.set_string("party_server", server);
        }

        storage.set_string("party_display_name", self.name.chars().take(32).collect());
    }

    pub(super) fn active(&self) -> bool {
        self.view.lock().unwrap().running
    }

    pub(super) fn stop_session(&mut self) {
        self.auto_mode_pending = None;
        self.share_pc = false;
        self.follow_party = false;
        self.published = None;
        self.control = None;
        self.account_epoch = None;
        self.last_publish_check = None;
        self.reset_follow();

        if let Some(stop) = self.stop.take() {
            self.show_participant_photos = false;
            {
                let mut state = self.view.lock().unwrap();
                if state.running {
                    state.stopping = true;
                    state.status = "Closing party session...".into();
                }
            }
            let _ = stop.send(());
        }
    }

    pub(super) fn following(&self) -> bool {
        self.follow_party
    }

    fn reset_follow(&mut self) {
        self.last_follow_check = None;
        self.last_follow_seq = None;
        self.last_follow_seek = None;
        self.last_follow_start = None;
        self.follow_drift_ms = None;
        self.follow_drift_samples = 0;
        self.follow_resync_requested = false;
    }
}

fn update(view: &Arc<Mutex<View>>, backend: &Backend, f: impl FnOnce(&mut View)) {
    {
        let mut state = view.lock().unwrap();
        f(&mut state);
    }

    backend.wake();
}

fn normalize_server(raw: &str) -> anyhow::Result<String> {
    let raw = raw.trim().trim_end_matches('/');

    if raw.is_empty() {
        return Ok(DEFAULT_SERVER.to_owned());
    }

    let address = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };

    let url = url::Url::parse(&address).map_err(|_| anyhow::anyhow!("Invalid server address."))?;

    anyhow::ensure!(
        url.scheme() == "https",
        "A secure HTTPS server is required."
    );

    anyhow::ensure!(
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "Enter the server base URL without a path or credentials."
    );

    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn normalize_code(raw: &str) -> anyhow::Result<String> {
    let code: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();

    anyhow::ensure!(
        code.len() == 6 && code.bytes().all(|c| c.is_ascii_alphanumeric()),
        "Enter a six-character party code."
    );

    Ok(code)
}

fn random_id() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];

    getrandom::fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Could not generate a local device ID."))?;

    Ok(bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(""))
}

fn party_http() -> anyhow::Result<reqwest::Client> {
    Ok(crate::proxy::apply(reqwest::Client::builder())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

fn apply_members(state: &mut View, frame: &Value) {
    if let Some(members) = frame["members"].as_array() {
        state.is_host = members.iter().any(|member| {
            member["memberId"].as_str() == Some(state.member_id.as_str())
                && member["isHost"].as_bool() == Some(true)
        });

        state.members = members.iter().take(50).map(decode_participant).collect();
    }
}

fn apply_playback(state: &mut View, frame: &Value) {
    if let Some(playback) = frame.get("playback") {
        if let Some(seq) = playback["seq"].as_u64() {
            let fresh = state.remote.as_ref().is_none_or(|old| seq > old.seq);

            if !fresh {
                return;
            }

            state.remote = Some(RemotePlayback {
                seq,
                track: decode_remote_track(&playback["track"]),
                position_ms: playback["positionMs"].as_u64().unwrap_or(0),
                anchor_ms: playback["anchorMs"].as_i64().unwrap_or(0),
                playing: playback["isPlaying"].as_bool().unwrap_or(false),
            });
        }

        state.title = playback["track"]["title"].as_str().unwrap_or("").to_owned();

        state.queue_length = playback["queueLength"].as_u64().unwrap_or(0);
    }
}

async fn health(http: &reqwest::Client, base: &str) -> anyhow::Result<u64> {
    let start = Instant::now();

    let response = http
        .get(format!("{base}/healthz"))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Server health check failed."))?;

    anyhow::ensure!(
        response.status().is_success(),
        "Health check returned HTTP {}.",
        response.status().as_u16()
    );

    let bytes = crate::audio_fetch::body(response, 64 * 1024)
        .await
        .map_err(|_| anyhow::anyhow!("Health response failed or exceeded size limit."))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Server did not return valid health JSON."))?;

    anyhow::ensure!(
        value["ok"].as_bool() == Some(true),
        "Not a compatible BitChord health endpoint."
    );

    Ok(start.elapsed().as_millis() as u64)
}

async fn session(
    backend: &Backend,
    view: &Arc<Mutex<View>>,
    http: &reqwest::Client,
    base: &str,
    code: &str,
    token: &str,
    mut stop: oneshot::Receiver<()>,
    mut controls: mpsc::Receiver<Value>,
) -> anyhow::Result<()> {
    let address = format!(
        "wss://{}/ws/parties/{code}",
        base.trim_start_matches("https://")
    );

    let mut request = address
        .as_str()
        .into_client_request()
        .map_err(|_| anyhow::anyhow!("Invalid WebSocket endpoint."))?;

    request.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow::anyhow!("Invalid party authentication token."))?,
    );

    let parsed = url::Url::parse(&address)?;

    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("Missing party server hostname."))?
        .to_owned();

    let port = parsed.port_or_known_default().unwrap_or(443);

    update(view, backend, |state| {
        state.status = "Connecting WebSocket...".into();
    });

    let connection = async {
        let tcp = crate::proxy::connect(&host, port).await?;

        let (ws, _) = tokio_tungstenite::client_async_tls(request, tcp).await?;

        anyhow::Ok(ws)
    };

    let mut ws = tokio::select! {
        biased;
        _ = &mut stop => return Ok(()),
        result = tokio::time::timeout(Duration::from_secs(15), connection) => {
            result.map_err(|_| anyhow::anyhow!("WebSocket connection timed out."))?
                .map_err(|_| anyhow::anyhow!("WebSocket handshake rejected."))?
        }
    };

    let origin = Instant::now();

    let mut timer = tokio::time::interval(Duration::from_secs(5));

    let mut pending_ping: Option<(i64, Instant)> = None;
    let mut best_rtt = u64::MAX;
    let mut last_received = Instant::now();

    update(view, backend, |state| {
        state.connected = true;
        state.clock_origin = Some(origin);
        state.status = "Waiting for party welcome...".into();
    });

    loop {
        tokio::select! {
            biased;

            _ = &mut stop => {
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    ws.close(None),
                ).await;

                break;
            }

            Some(control) = controls.recv() => {
                let allowed = {
                    let state = view.lock().unwrap();

                    state.connected
                        && state.welcome
                        && state.is_host
                        && !state.control_error
                };

                if allowed {
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        ws.send(Message::text(
                            control.to_string()
                        )),
                    )
                    .await
                    .map_err(|_| anyhow::anyhow!(
                        "Playback control timed out."
                    ))?
                    .map_err(|_| anyhow::anyhow!(
                        "Could not send playback control."
                    ))?;

                    update(view, backend, |state| {
                        state.controls_sent =
                            state.controls_sent.saturating_add(1);
                    });
                }
            }

            _ = timer.tick() => {
                anyhow::ensure!(
                    last_received.elapsed()
                        < Duration::from_secs(30),
                    "Party server stopped responding."
                );

                let sent_ms =
                    origin.elapsed().as_millis() as i64;

                pending_ping =
                    Some((sent_ms, Instant::now()));

                let ping = json!({
                    "type": "ping",
                    "clientMs": sent_ms,
                });

                ws.send(Message::text(
                    ping.to_string()
                )).await.map_err(|_| anyhow::anyhow!(
                    "Could not send clock ping."
                ))?;
            }

            message = ws.next() => {
                let Some(message) = message else {
                    anyhow::bail!(
                        "Party connection closed."
                    );
                };

                let message = message.map_err(|_| {
                    anyhow::anyhow!(
                        "Party connection interrupted."
                    )
                })?;

                last_received = Instant::now();

                match message {
                    Message::Text(text) => {
                        let Ok(frame) =
                            serde_json::from_str::<Value>(
                                text.as_str()
                            )
                        else {
                            continue;
                        };

                        let kind = frame["type"]
                            .as_str()
                            .unwrap_or("");

                        if kind == "bye" {
                            break;
                        }

                        if kind == "pong" {
                            if let (
                                Some((sent, started)),
                                Some(client_ms),
                                Some(server_ms),
                            ) = (
                                pending_ping,
                                frame["clientMs"].as_i64(),
                                frame["serverMs"].as_i64(),
                            ) {
                                if sent == client_ms {
                                    let rtt = started
                                        .elapsed()
                                        .as_millis() as u64;

                                    let offset =
                                        server_ms.saturating_sub(
                                            sent.saturating_add(
                                                (rtt / 2) as i64
                                            )
                                        );

                                    update(view, backend, |state| {
                                        state.latency_ms = Some(rtt);

                                        if rtt < best_rtt {
                                            best_rtt = rtt;
                                            state.clock_offset_ms =
                                                Some(offset);
                                        }
                                    });

                                    pending_ping = None;
                                }
                            }
                        }

                        update(view, backend, |state| {
                            state.frames =
                                state.frames.saturating_add(1);

                            match kind {
                                "welcome" => {
                                    state.welcome = true;

                                    if let Some(id) =
                                        frame["you"]["memberId"].as_str()
                                    {
                                        state.member_id = id.to_owned();
                                    }
                                    state.status =
                                        "BitChord protocol connected"
                                            .into();

                                    apply_members(
                                        state, &frame["party"]
                                    );

                                    apply_playback(
                                        state, &frame["party"]
                                    );
                                }

                                "members" => {
                                    apply_members(state, &frame);
                                }

                                "state" => {
                                    apply_playback(state, &frame);
                                }

                                "queue" => {
                                    if let Some(items) =
                                        frame["queue"]["items"]
                                            .as_array()
                                    {
                                        state.queue_length =
                                            items.len() as u64;
                                    }
                                }

                                "error" => {
                                    state.control_error = true;

                                    let code = frame["error"]
                                        .as_str()
                                        .unwrap_or("unknown_error");

                                    let safe: String = code.chars()
                                        .filter(|c| {
                                            c.is_ascii_alphanumeric()
                                                || *c == '_'
                                        })
                                        .take(64)
                                        .collect();

                                    state.status = format!(
                                        "Party control rejected: {safe}"
                                    );
                                }

                                _ => {}
                            }
                        });
                    }

                    Message::Ping(payload) => {
                        ws.send(Message::Pong(payload))
                            .await
                            .map_err(|_| anyhow::anyhow!(
                                "WebSocket ping reply failed."
                            ))?;
                    }

                    Message::Close(_) => break,

                    _ => {}
                }
            }
        }
    }

    let _ = http;

    Ok(())
}

async fn run_party(
    backend: Backend,
    view: Arc<Mutex<View>>,
    base: String,
    join_code: Option<String>,
    identity: Value,
    mut stop: oneshot::Receiver<()>,
    controls: mpsc::Receiver<Value>,
) {
    let result: anyhow::Result<()> = async {
        let http = party_http()?;

        let latency = tokio::select! {
            biased;
            _ = &mut stop => return Ok(()),
            result = health(&http, &base) => result?,
        };

        update(&view, &backend, |state| {
            state.latency_ms = Some(latency);
            state.status = "Registering membership...".into();
        });

        let endpoint = match join_code {
            Some(code) => {
                format!("{base}/api/parties/{code}/join")
            }

            None => format!("{base}/api/parties"),
        };

        let response = http
            .post(endpoint)
            .json(&identity)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Party registration request failed."))?;

        anyhow::ensure!(
            response.status().is_success(),
            "Party registration rejected: HTTP {}.",
            response.status().as_u16()
        );

        let bytes = crate::audio_fetch::body(response, 1024 * 1024)
            .await
            .map_err(|_| anyhow::anyhow!("Membership response failed or exceeded size limit."))?;
        let membership: Value = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Invalid membership response."))?;

        let code = normalize_code(membership["code"].as_str().unwrap_or(""))?;

        let token = membership["token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Missing party authentication token."))?
            .to_owned();

        update(&view, &backend, |state| {
            state.code = code.clone();

            state.member_id = membership["you"]["memberId"]
                .as_str()
                .unwrap_or("")
                .to_owned();

            apply_members(state, &membership["party"]);

            apply_playback(state, &membership["party"]);
        });

        let outcome = session(&backend, &view, &http, &base, &code, &token, stop, controls).await;

        // Explicitly release the slot after the test,
        // including when the socket handshake fails.
        let released = http
            .post(format!("{base}/api/parties/{code}/leave"))
            .bearer_auth(&token)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success());

        outcome?;
        anyhow::ensure!(
            released,
            "Party closed locally; server-side leave was not confirmed."
        );
        Ok(())
    }
    .await;

    update(&view, &backend, |state| {
        state.running = false;
        state.connected = false;
        state.welcome = false;
        state.status = match result {
            Ok(()) if state.stopping && state.code.is_empty() => "Connection cancelled.".into(),
            Ok(()) if state.stopping => "You left the party.".into(),
            Ok(()) => "Party session ended.".into(),
            Err(error) => error.to_string(),
        };
        state.stopping = false;
        state.members.clear();
    });
}

fn start(app: &mut App, create: bool) -> anyhow::Result<()> {
    anyhow::ensure!(
        !app.jam.active(),
        "Leave Legacy Jam before joining a BitChord party."
    );

    anyhow::ensure!(
        !app.party_bridge.active(),
        "Leave your current party first."
    );

    anyhow::ensure!(app.logged_in, "Sign in to BitChord first.");

    let base = normalize_server(&app.party_bridge.server)?;

    let code = if create {
        None
    } else {
        Some(normalize_code(&app.party_bridge.code_input)?)
    };

    let account = app
        .backend
        .api()
        .account()
        .ok_or_else(|| anyhow::anyhow!("No signed-in account is available."))?;

    let (local_id, channel) = account.library_cache_scope();

    anyhow::ensure!(
        !local_id.is_empty(),
        "The local account identity is unavailable."
    );

    // Pseudonymous local identity.
    // Never send Google cookies or Google auth tokens.
    let digest = Sha256::digest(
        format!(
            "commandztain-party:{}:{}",
            local_id,
            channel.unwrap_or_default()
        )
        .as_bytes(),
    );

    let user_id = digest[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("");

    if app.party_bridge.device_id.is_none() {
        app.party_bridge.device_id = Some(random_id()?);
    }

    let entered = app.party_bridge.name.trim();

    let name: String = if entered.is_empty() {
        app.account_name.as_deref().unwrap_or("CommandZtain PC")
    } else {
        entered
    }
    .chars()
    .take(32)
    .collect();

    let identity = json!({
        "userId": user_id,
        "deviceId": app.party_bridge.device_id.clone(),
        "displayName": name,
    });

    let (stop, receiver) = oneshot::channel();

    // Bounded channel: never accumulate unlimited
    // controls during network interruptions.
    let (control_tx, control_rx) = mpsc::channel::<Value>(8);

    let view = Arc::new(Mutex::new(View {
        running: true,
        status: "Checking server...".into(),
        ..Default::default()
    }));

    app.party_bridge.view = view.clone();
    app.party_bridge.show_participant_photos = false;
    app.party_bridge.stop = Some(stop);
    app.party_bridge.control = Some(control_tx);
    app.party_bridge.share_pc = false;
    app.party_bridge.published = None;
    app.party_bridge.last_publish_check = None;
    app.party_bridge.follow_party = false;
    app.party_bridge.reset_follow();

    // Create: share PC playback.
    // Join: follow the party's playback.
    // Wait until the membership is confirmed.
    app.party_bridge.auto_mode_pending = Some(create);
    app.party_bridge.account_epoch = Some(app.backend.api().epoch());

    let backend = app.backend.clone();
    let task_backend = backend.clone();

    backend.spawn(async move {
        run_party(
            task_backend,
            view,
            base,
            code,
            identity,
            receiver,
            control_rx,
        )
        .await;
    });

    Ok(())
}

fn party_track(track: &crate::model::Track) -> Value {
    let thumbnail = track
        .thumbs
        .iter()
        .filter(|thumb| thumb.url.starts_with("https://"))
        .max_by_key(|thumb| thumb.width)
        .map(|thumb| thumb.url.clone());

    json!({
        "videoId": track.id,
        "title": track.title,
        "artist": track.artist_line(),
        "thumbnailUrl": thumbnail,
        "durationMs": track.duration.map(|d| d as u64 * 1000),
        "fromAutoplay": false,
    })
}

fn valid_track_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

// ==============================================
// Publish PC playback to the Android party.
// Host-only, explicitly enabled, music only.
// ==============================================

// Fast observations, bounded corrections. Do not repeatedly seek while a decoder
// is rebuilding its stream. A persistent small error is more useful than jitter.
const PARTY_TICK_MS: u64 = 100;
const PARTY_SEEK_COOLDOWN_MS: u64 = 4000;

fn party_drift_ms(actual: u64, target: u64) -> i64 {
    (actual as i128 - target as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn party_needs_seek(drift: u64, new_state: bool, samples: u8, manual: bool) -> bool {
    if manual {
        return drift >= 100;
    }
    if new_state && drift >= 350 {
        return true;
    }
    drift >= 650 && samples >= 3
}

fn follow_tick(app: &mut App, ctx: &egui::Context) {
    use crate::audio::AudioCmd;
    use std::sync::atomic::Ordering;

    ctx.request_repaint_after(Duration::from_millis(PARTY_TICK_MS));

    let now = Instant::now();

    if app.party_bridge.last_follow_check.is_some_and(|last| {
        now.saturating_duration_since(last) < Duration::from_millis(PARTY_TICK_MS)
    }) {
        return;
    }

    app.party_bridge.last_follow_check = Some(now);
    // Clear stale readings until we know the current track is actually loaded.
    app.party_bridge.follow_drift_ms = None;

    // Music only: don't interfere with embedded video.
    #[cfg(windows)]
    if app.video_active {
        return;
    }

    let (remote, server_now) = {
        let state = app.party_bridge.view.lock().unwrap();

        let (Some(remote), Some(origin), Some(offset)) = (
            state.remote.clone(),
            state.clock_origin,
            state.clock_offset_ms,
        ) else {
            return;
        };

        let server_now = offset.saturating_add(origin.elapsed().as_millis() as i64);

        (remote, server_now)
    };

    let Some(track) = remote.track.as_ref() else {
        return;
    };

    // Wait until a scheduled resume actually becomes due.
    if remote.playing && remote.anchor_ms > server_now {
        return;
    }

    let target_ms = remote.target_ms(server_now);
    let target = Duration::from_millis(target_ms);

    let at_end = track
        .duration
        .filter(|duration| *duration > 0)
        .is_some_and(|duration| target_ms >= duration as u64 * 1000);

    let want_playing = remote.playing && !at_end;

    let new_state = app.party_bridge.last_follow_seq != Some(remote.seq);

    let changed_track = app.current_id() != Some(track.id.as_str());

    if changed_track {
        // Keep the existing local queue. Select the matching
        // item if present, otherwise append the party track.
        let index = app
            .queue
            .tracks
            .iter()
            .position(|item| item.id == track.id)
            .unwrap_or_else(|| {
                app.queue.tracks.push(track.clone());
                app.queue.tracks.len() - 1
            });

        app.queue.index = Some(index);
        app.queue.fill = None;
        app.queue_source = None;
        app.play_pending = None;

        app.handoff = false;
        app.pending_mix = None;
        app.mix_from = None;
        app.playing_as = None;

        app.party_bridge.last_follow_seek = None;
        app.party_bridge.last_follow_start = None;
        app.party_bridge.follow_drift_samples = 0;
        app.party_bridge.follow_resync_requested = false;
    }

    let ready_generation = app.audio.status.playing_gen.load(Ordering::Relaxed);

    let loaded = !changed_track
        && ready_generation != 0
        && ready_generation == app.generation
        && app.resume_at.is_none()
        && app.playing_id() == Some(track.id.as_str());

    if !loaded {
        app.party_bridge.follow_drift_samples = 0;
        if app.buffering && !changed_track {
            return;
        }

        if want_playing {
            let retry_allowed = app
                .party_bridge
                .last_follow_start
                .as_ref()
                .is_none_or(|(id, at)| id != &track.id || at.elapsed() >= Duration::from_secs(8));

            if !retry_allowed {
                return;
            }

            let report = app
                .party_bridge
                .last_follow_start
                .as_ref()
                .is_none_or(|(id, _)| id != &track.id);

            app.party_bridge.last_follow_start = Some((track.id.clone(), now));

            app.handoff = false;
            app.pending_mix = None;
            app.mix_from = None;
            app.playing_as = None;

            app.play_current_at(target, report);

            return;
        }

        // A paused remote song should not start audibly.
        // Keep it positioned for the next remote resume.
        if changed_track || app.resume_at.is_none() {
            app.generation += 1;

            app.audio
                .status
                .wanted_gen
                .store(app.generation, Ordering::Relaxed);

            app.audio.send(AudioCmd::Stop);
            app.buffering = false;
            app.audio_info = None;
            app.resume_at = Some(target);
            app.resume_counts = false;

            app.audio.status.duration_ms.store(
                track.duration.map_or(0, |d| d as u64 * 1000),
                Ordering::Relaxed,
            );

            app.request_art();
            app.show_in_media(track);
            app.refresh_lyrics(track.clone());
        }

        app.seek_to(target);

        app.party_bridge.last_follow_seq = Some(remote.seq);

        return;
    }

    if app.buffering {
        app.party_bridge.follow_drift_samples = 0;
        return;
    }

    if app.playing() != want_playing {
        app.audio.send(if want_playing {
            AudioCmd::Resume
        } else {
            AudioCmd::Pause
        });
    }

    let actual_ms = app.audio.status.position_smooth().as_millis() as u64;

    let drift = actual_ms.abs_diff(target_ms);
    app.party_bridge.follow_drift_ms = Some(party_drift_ms(actual_ms, target_ms));
    if drift >= 650 {
        app.party_bridge.follow_drift_samples =
            app.party_bridge.follow_drift_samples.saturating_add(1);
    } else {
        app.party_bridge.follow_drift_samples = 0;
    }

    let seek_allowed = app.party_bridge.last_follow_seek.is_none_or(|last| {
        now.saturating_duration_since(last) >= Duration::from_millis(PARTY_SEEK_COOLDOWN_MS)
    });
    let manual = app.party_bridge.follow_resync_requested;
    if manual && (drift < 100 || at_end) {
        app.party_bridge.follow_resync_requested = false;
    }

    if party_needs_seek(
        drift,
        new_state,
        app.party_bridge.follow_drift_samples,
        manual,
    ) && seek_allowed
        && !at_end
    {
        app.audio.send(if want_playing {
            AudioCmd::SeekLive {
                pos: target,
                at: now,
            }
        } else {
            AudioCmd::Seek(target)
        });

        app.party_bridge.last_follow_seek = Some(now);
        app.party_bridge.follow_drift_samples = 0;
        app.party_bridge.follow_resync_requested = false;
    }

    app.party_bridge.last_follow_seq = Some(remote.seq);
}

pub(super) fn tick(app: &mut App, ctx: &egui::Context) {
    if app.party_bridge.active() {
        let changed_account = app
            .party_bridge
            .account_epoch
            .is_some_and(|epoch| epoch != app.backend.api().epoch());

        if !app.logged_in || changed_account {
            app.party_bridge.stop_session();
            return;
        }

        if app.party_bridge.stop.is_none() {
            return;
        }
    } else {
        app.party_bridge.stop_session();
        return;
    }

    if let Some(created) = app.party_bridge.auto_mode_pending {
        let (running, ready, host) = {
            let state = app.party_bridge.view.lock().unwrap();

            (
                state.running,
                state.connected && state.welcome,
                state.is_host,
            )
        };

        if !running {
            app.party_bridge.auto_mode_pending = None;
        } else if ready {
            app.party_bridge.auto_mode_pending = None;
            app.party_bridge.share_pc = created && host;
            app.party_bridge.follow_party = !(created && host);
            app.party_bridge.published = None;
            app.party_bridge.last_publish_check = None;
            app.party_bridge.reset_follow();

            let mut state = app.party_bridge.view.lock().unwrap();

            state.status = if created && host {
                "Sharing PC playback".into()
            } else {
                "Following party playback".into()
            };
        }
    }

    if app.party_bridge.follow_party {
        let live = {
            let state = app.party_bridge.view.lock().unwrap();

            state.running && state.connected && state.welcome
        };

        app.party_bridge.share_pc = false;
        app.party_bridge.published = None;

        if !live || !app.logged_in || app.jam.active() {
            app.party_bridge.follow_party = false;
            app.party_bridge.reset_follow();
            return;
        }

        follow_tick(app, ctx);

        // Never publish incoming playback back to the server.
        return;
    }

    let allowed = {
        let state = app.party_bridge.view.lock().unwrap();

        state.running && state.connected && state.welcome && state.is_host && !state.control_error
    };

    if !allowed {
        app.party_bridge.share_pc = false;
        app.party_bridge.published = None;
        return;
    }

    if !app.party_bridge.share_pc {
        return;
    }

    ctx.request_repaint_after(Duration::from_millis(PARTY_TICK_MS));

    let now = Instant::now();

    if app.party_bridge.last_publish_check.is_some_and(|last| {
        now.saturating_duration_since(last) < Duration::from_millis(PARTY_TICK_MS)
    }) {
        return;
    }

    app.party_bridge.last_publish_check = Some(now);

    #[cfg(windows)]
    if app.video_active {
        return;
    }

    // Do not publish a new track until the audio engine
    // has actually loaded the matching generation.
    let ready_generation = app
        .audio
        .status
        .playing_gen
        .load(std::sync::atomic::Ordering::Relaxed);

    if ready_generation == 0 || ready_generation != app.generation || app.buffering {
        return;
    }

    let Some(track) = app.playing_track() else {
        return;
    };

    if !valid_track_id(&track.id) {
        return;
    }

    let generation = app.generation;
    let id = track.id.clone();

    let position_ms = app.audio.status.position_smooth().as_millis() as u64;

    let playing = app.playing();

    let track_changed = app
        .party_bridge
        .published
        .as_ref()
        .is_none_or(|last| last.id != id || last.generation != generation);

    let message = if track_changed {
        Some(json!({
            "type": "control",
            "action": "setTrack",
            "track": party_track(track),
            "positionMs": position_ms,
            "isPlaying": playing,
        }))
    } else if let Some(last) = app.party_bridge.published.as_ref() {
        if playing != last.playing {
            Some(json!({
                "type": "control",
                "action": if playing {
                    "play"
                } else {
                    "pause"
                },
                "positionMs": position_ms,
            }))
        } else {
            let elapsed = now.saturating_duration_since(last.at).as_millis() as u64;

            let expected = if last.playing {
                last.position_ms.saturating_add(elapsed)
            } else {
                last.position_ms
            };

            // Large discontinuities normally mean seeking.
            // Avoid sending progress continuously.
            if position_ms.abs_diff(expected) >= 1500 {
                Some(json!({
                    "type": "control",
                    "action": "seek",
                    "positionMs": position_ms,
                }))
            } else {
                None
            }
        }
    } else {
        None
    };

    let Some(message) = message else {
        return;
    };

    if let Some(tx) = app.party_bridge.control.as_ref() {
        match tx.try_send(message) {
            Ok(()) => {
                app.party_bridge.published = Some(Published {
                    id,
                    generation,
                    position_ms,
                    playing,
                    at: now,
                });
            }

            Err(mpsc::error::TrySendError::Full(_)) => {
                // Retry from the current state on a later tick.
            }

            Err(mpsc::error::TrySendError::Closed(_)) => {
                app.party_bridge.share_pc = false;
                app.party_bridge.published = None;
            }
        }
    }
}

fn party_card() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::glass(0.07))
        .stroke(egui::Stroke::new(1.0, theme::glass(0.20)))
        .corner_radius(18)
        .inner_margin(18)
}

pub(super) fn panel(app: &mut App, ui: &mut egui::Ui) -> bool {
    let snapshot = app.party_bridge.view.lock().unwrap().clone();

    let running = snapshot.running;

    let live = running && snapshot.connected && snapshot.welcome && !snapshot.stopping;

    let mut requested: Option<bool> = None;
    let mut leave = false;
    let mut mode: Option<u8> = None;

    ui.add_space(10.0);

    if !running {
        // ==================================
        // PARTY LOBBY
        // ==================================

        party_card().show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.vertical_centered(|ui| {
                ui.add_space(14.0);

                ui.label(
                    egui::RichText::new("Listen together")
                        .size(19.0)
                        .color(theme::text_dim()),
                );

                ui.add_space(14.0);

                ui.label(egui::RichText::new("Start a party").size(32.0).strong());

                ui.add_space(8.0);

                ui.label(
                    "Invite your friends to enjoy music \
                     together, on Android and Windows.",
                );

                ui.add_space(22.0);
            });

            ui.label("Your display name");

            ui.add(
                egui::TextEdit::singleline(&mut app.party_bridge.name)
                    .hint_text(app.account_name.as_deref().unwrap_or("CommandZtain PC"))
                    .char_limit(32)
                    .desired_width(f32::INFINITY),
            );

            ui.add_space(12.0);

            let can_start = app.logged_in && !app.jam.active();
            if !can_start {
                ui.small(if !app.logged_in {
                    "Sign in before creating or joining a party."
                } else {
                    "Leave Legacy Jam before creating or joining a party."
                });
            }
            let create_width = ui.available_width();
            if ui
                .add_enabled_ui(can_start, |ui| {
                    ui.add_sized(
                        [create_width, 46.0],
                        egui::Button::new(
                            egui::RichText::new("Create a party")
                                .strong()
                                .color(egui::Color32::BLACK),
                        )
                        .fill(egui::Color32::from_gray(240))
                        .corner_radius(20),
                    )
                })
                .inner
                .clicked()
            {
                requested = Some(true);
            }

            ui.small("Create a room and share your current PC playback.");

            ui.add_space(18.0);
            ui.separator();
            ui.add_space(12.0);

            ui.heading("Join existing");

            ui.add_space(8.0);

            ui.horizontal(|ui| {
                let width = (ui.available_width() - 115.0).max(75.0);

                let edit = ui.add(
                    egui::TextEdit::singleline(&mut app.party_bridge.code_input)
                        .hint_text("Six-character party code")
                        .char_limit(12)
                        .desired_width(width),
                );
                let can_join = can_start && normalize_code(&app.party_bridge.code_input).is_ok();
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let clicked = ui
                    .add_enabled_ui(can_join, |ui| {
                        ui.add_sized(
                            [100.0, 36.0],
                            egui::Button::new("Join party").corner_radius(16),
                        )
                    })
                    .inner
                    .clicked();
                if can_join && (clicked || enter) {
                    requested = Some(false);
                }
            });

            ui.small("Join an existing room and follow its playback.");

            ui.add_space(8.0);
        });

        if !snapshot.status.is_empty() {
            ui.add_space(8.0);
            ui.label(&snapshot.status);
        }
    } else {
        // ==================================
        // ACTIVE PARTY
        // ==================================

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(if snapshot.stopping {
                    "Leaving..."
                } else if live {
                    "Connected"
                } else {
                    "Connecting..."
                })
                .strong()
                .color(if live {
                    egui::Color32::from_rgb(110, 205, 155)
                } else {
                    theme::text_dim()
                }),
            );

            if let Some(latency) = snapshot.latency_ms {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(format!("{latency} ms"));
                });
            }
        });

        ui.add_space(12.0);

        if !snapshot.code.is_empty() {
            ui.small("PARTY CODE");

            party_card().show(ui, |ui| {
                ui.set_width(ui.available_width());

                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);

                    let spaced = snapshot
                        .code
                        .chars()
                        .map(|c| c.to_string())
                        .collect::<Vec<_>>()
                        .join(" ");

                    ui.label(egui::RichText::new(spaced).size(35.0).strong());

                    ui.add_space(12.0);

                    if ui.button("Copy party code").clicked() {
                        ui.ctx().copy_text(snapshot.code.clone());
                    }

                    ui.add_space(8.0);

                    ui.small("Share this code with your friends.");
                });
            });

            ui.add_space(16.0);
        }

        ui.small("NOW PLAYING");

        party_card().show(ui, |ui| {
            ui.set_width(ui.available_width());

            if let Some(remote) = &snapshot.remote {
                if let Some(track) = &remote.track {
                    ui.horizontal(|ui| {
                        let (art, _) =
                            ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());

                        super::widgets::paint_cover(ui, art, &track.thumbs, 10.0, 1.0);

                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(&track.title).size(17.0).strong());

                            ui.label(track.artist_line());

                            ui.small(if remote.playing { "Playing" } else { "Paused" });
                        });
                    });
                } else {
                    ui.label("Nothing playing yet");
                }
            } else {
                ui.label("Nothing playing yet");
            }
        });

        ui.add_space(16.0);

        let online = snapshot.members.iter().filter(|m| m.connected).count();
        ui.small(format!(
            "PARTICIPANTS - {online}/{} ONLINE",
            snapshot.members.len()
        ));

        party_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            if live {
                ui.checkbox(&mut app.party_bridge.show_participant_photos, "Show profile pictures")
                    .on_hover_text("Optional: fetch available profile images from the Google image CDN. Your account picture is never sent to the party server by this feature.");
            }
            for (index, member) in snapshot.members.iter().enumerate() {
                if index > 0 { ui.separator(); }
                let local = member.is_local(&snapshot.member_id);
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
                    let palette = [(64, 87, 136), (108, 68, 125), (42, 103, 96),
                                   (137, 83, 54), (106, 74, 91), (72, 98, 62)];
                    let digest = Sha256::digest(if member.id.is_empty() { member.name.as_bytes() } else { member.id.as_bytes() });
                    let (r, g, b) = palette[digest[0] as usize % palette.len()];
                    ui.painter().circle_filled(rect.center(), 18.0, egui::Color32::from_rgb(r, g, b));
                    let initial: String = member.name.chars().next().unwrap_or('?').to_uppercase().take(2).collect();
                    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, initial,
                        egui::FontId::proportional(16.0), egui::Color32::WHITE);
                    if live && app.party_bridge.show_participant_photos {
                        let avatar = if local {
                            app.account_avatar.as_deref().and_then(participant_avatar)
                                .or_else(|| member.avatar.clone())
                        } else { member.avatar.clone() };
                        if let Some(url) = avatar {
                            super::widgets::paint_remote(ui, &url, rect, 18.0,
                                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                egui::Color32::WHITE);
                        }
                    }
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(&member.name).strong());
                        let role = match (local, member.host) {
                            (true, true) => "You - Host", (true, false) => "You",
                            (false, true) => "Host", _ => "Participant",
                        };
                        ui.small(format!("{role} - {}", if member.connected { "Online" } else { "Offline" }));
                    });
                });
                ui.add_space(4.0);
            }
            if snapshot.members.is_empty() { ui.label("Waiting for participants..."); }
        });

        if live {
            ui.add_space(16.0);
            ui.small("PLAYBACK MODE");

            party_card().show(ui, |ui| {
                ui.set_width(ui.available_width());

                if snapshot.is_host {
                    if ui
                        .selectable_label(app.party_bridge.share_pc, "Share PC playback")
                        .clicked()
                    {
                        mode = Some(1);
                    }
                }

                if ui
                    .selectable_label(app.party_bridge.follow_party, "Follow party playback")
                    .clicked()
                {
                    mode = Some(2);
                }

                if ui
                    .selectable_label(
                        !app.party_bridge.share_pc && !app.party_bridge.follow_party,
                        "Independent playback",
                    )
                    .clicked()
                {
                    mode = Some(0);
                }

                ui.add_space(5.0);

                ui.small(
                    "Playback direction can be changed here. \
                     Shared queue editing is not available yet.",
                );
            });
        }

        ui.add_space(16.0);

        if !snapshot.status.is_empty() {
            ui.label(&snapshot.status);
        }

        let leave_width = ui.available_width();
        if ui
            .add_enabled_ui(!snapshot.stopping, |ui| {
                ui.add_sized(
                    [leave_width, 44.0],
                    egui::Button::new(
                        egui::RichText::new(if snapshot.stopping {
                            "Closing session..."
                        } else if live {
                            "Leave the party"
                        } else {
                            "Cancel connection"
                        })
                        .color(egui::Color32::from_rgb(235, 130, 130)),
                    )
                    .corner_radius(12),
                )
            })
            .inner
            .clicked()
        {
            leave = true;
        }

        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    // ======================================
    // SERVER SETTINGS
    // ======================================

    ui.add_space(18.0);
    ui.small("SERVER CONFIGURATION");

    let using_default = app.party_bridge.server.trim().is_empty()
        || app.party_bridge.server.trim() == DEFAULT_SERVER;

    ui.collapsing("Use your own server", |ui| {
        ui.add_enabled_ui(!running, |ui| {
            ui.label("HTTPS party server");

            ui.add(
                egui::TextEdit::singleline(&mut app.party_bridge.server)
                    .hint_text(DEFAULT_SERVER)
                    .desired_width(f32::INFINITY),
            );

            if ui.button("Reset to default").clicked() {
                app.party_bridge.server = DEFAULT_SERVER.to_owned();
            }
        });

        ui.small("All participants must use the same server.");
    });

    ui.small(if using_default {
        "Using default BitChord server"
    } else {
        "Using custom server"
    });

    // ======================================
    // OPTIONAL DIAGNOSTICS
    // ======================================

    ui.add_space(10.0);

    ui.collapsing("Connection diagnostics", |ui| {
        ui.label(format!(
            "WebSocket: {}",
            if snapshot.connected {
                "Connected"
            } else {
                "Disconnected"
            }
        ));

        ui.label(format!(
            "Welcome frame: {}",
            if snapshot.welcome {
                "Received"
            } else {
                "Waiting"
            }
        ));

        ui.label(format!(
            "Clock: {}",
            if snapshot.clock_offset_ms.is_some() {
                "Measured"
            } else {
                "Waiting"
            }
        ));

        ui.label(format!("Messages received: {}", snapshot.frames));

        ui.label(format!(
            "Playback controls sent: {}",
            snapshot.controls_sent
        ));

        ui.label(format!("Shared queue: {} tracks", snapshot.queue_length));

        if live && app.party_bridge.follow_party {
            if let Some(drift) = app.party_bridge.follow_drift_ms {
                ui.label(format!("Estimated local playhead offset: {drift:+} ms"));
                ui.small(
                    "Positive = ahead; negative = behind. Not an acoustic latency measurement.",
                );
                if ui
                    .add_enabled(
                        !app.party_bridge.follow_resync_requested,
                        egui::Button::new("Resync playback"),
                    )
                    .clicked()
                {
                    app.party_bridge.follow_resync_requested = true;
                    ui.ctx().request_repaint();
                }
                if app.party_bridge.follow_resync_requested {
                    ui.small("Resync pending (waiting for the correction cooldown).");
                }
            } else {
                ui.small("Playback offset: waiting for a loaded track and server clock.");
            }
        }
    });

    // ======================================
    // APPLY UI ACTIONS
    // ======================================

    if let Some(mode) = mode {
        app.party_bridge.auto_mode_pending = None;

        app.party_bridge.share_pc = mode == 1 && snapshot.is_host;

        app.party_bridge.follow_party = mode == 2;
        app.party_bridge.published = None;
        app.party_bridge.last_publish_check = None;
        app.party_bridge.reset_follow();

        let mut state = app.party_bridge.view.lock().unwrap();

        state.control_error = false;

        state.status = match mode {
            1 => "Sharing PC playback",
            2 => "Following party playback",
            _ => "Independent playback",
        }
        .into();
    }

    if let Some(create) = requested {
        if let Err(error) = start(app, create) {
            app.party_bridge.view.lock().unwrap().status = error.to_string();
        }
    }

    if leave {
        app.party_bridge.stop_session();
    }

    ui.add_space(12.0);

    app.party_bridge.view.lock().unwrap().running
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_server_normalization() {
        assert_eq!(normalize_server("").unwrap(), DEFAULT_SERVER);

        assert_eq!(normalize_server("   ").unwrap(), DEFAULT_SERVER);

        assert_eq!(
            normalize_server("party.example.com/").unwrap(),
            "https://party.example.com"
        );

        assert!(normalize_server("http://party.example.com").is_err());

        assert!(normalize_server("https://party.example.com/private").is_err());

        assert!(normalize_server("https://user:password@party.example.com").is_err());
    }

    #[test]
    fn party_code_normalization() {
        assert_eq!(normalize_code("ab c234").unwrap(), "ABC234");

        assert!(normalize_code("ABC").is_err());
        assert!(normalize_code("ABC/23").is_err());
    }
}

#[cfg(test)]
mod build6_tests {
    use super::*;

    #[test]
    fn roster_preserves_identity_and_role() {
        let mut state = View {
            member_id: "local".into(),
            ..Default::default()
        };
        apply_members(
            &mut state,
            &json!({"members": [
                {"memberId": "local", "displayName": "Same", "isHost": true, "connected": true},
                {"memberId": "other", "displayName": "Same", "connected": false}
            ]}),
        );
        assert!(state.is_host);
        assert_eq!(state.members.len(), 2);
        assert!(state.members[0].is_local(&state.member_id));
        assert!(state.members[0].host && state.members[0].connected);
        assert!(!state.members[1].is_local(&state.member_id));
        assert!(!state.members[1].connected);
        apply_members(&mut state, &json!({"members": []}));
        assert!(!state.is_host && state.members.is_empty());
    }

    #[test]
    fn avatar_metadata_is_optional_and_restricted() {
        assert!(decode_participant(&json!({})).avatar.is_none());
        assert!(participant_avatar("https://lh3.googleusercontent.com/a/example=s96-c").is_some());
        for raw in [
            "http://lh3.googleusercontent.com/a/x",
            "https://example.com/a/x",
            "https://lh3.googleusercontent.com.evil.test/a/x",
            "https://user@lh3.googleusercontent.com/a/x",
            "https://lh3.googleusercontent.com/a/x?token=secret",
            "https://lh3.googleusercontent.com/other",
        ] {
            assert!(participant_avatar(raw).is_none());
        }
        assert_eq!(participant_name("\u{202e}\n  "), "Member");
    }

    #[test]
    fn cancellation_disables_local_party_controls() {
        let mut bridge = Bridge::new();
        let (stop, mut rx) = oneshot::channel();
        bridge.stop = Some(stop);
        bridge.view.lock().unwrap().running = true;
        bridge.follow_party = true;
        bridge.share_pc = true;
        bridge.show_participant_photos = true;
        bridge.stop_session();
        assert!(rx.try_recv().is_ok());
        assert!(bridge.view.lock().unwrap().stopping);
        assert!(!bridge.follow_party && !bridge.share_pc && !bridge.show_participant_photos);
    }
}

#[cfg(test)]
mod build7_sync_tests {
    use super::*;

    #[test]
    fn drift_direction_is_signed() {
        assert_eq!(party_drift_ms(1200, 1000), 200);
        assert_eq!(party_drift_ms(1000, 1200), -200);
        assert_eq!(party_drift_ms(1000, 1000), 0);
    }

    #[test]
    fn corrections_require_persistent_drift_or_fresh_state() {
        assert!(!party_needs_seek(649, false, 20, false));
        assert!(!party_needs_seek(1000, false, 2, false));
        assert!(party_needs_seek(1000, false, 3, false));
        assert!(party_needs_seek(350, true, 0, false));
        assert!(!party_needs_seek(349, true, 0, false));
    }

    #[test]
    fn manual_resync_ignores_minor_jitter() {
        assert!(!party_needs_seek(99, false, 0, true));
        assert!(party_needs_seek(100, false, 0, true));
    }
}

#[cfg(test)]
mod follow_tests {
    use super::*;

    #[test]
    fn remote_playhead_follows_server_clock() {
        let mut remote = RemotePlayback {
            seq: 1,
            track: None,
            position_ms: 42000,
            anchor_ms: 100000,
            playing: true,
        };

        assert_eq!(remote.target_ms(99500), 42000);

        assert_eq!(remote.target_ms(102000), 44000);

        remote.playing = false;

        assert_eq!(remote.target_ms(110000), 42000);
    }
}
