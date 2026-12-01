//! High-resolution audio from a compatible addon server.
//!
//! The addon protocol is three GET endpoints returning JSON: `{base}/manifest.json`,
//! `{base}/search?q=…&quality=LOSSLESS` and `{base}/stream/{trackId}?quality=LOSSLESS`.
//! A track found there plays from the addon's own URL instead of YouTube Music; when
//! the addon has no copy, or the answer isn't playable, playback falls back to YouTube.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::stream::Format;

/// Addons key off this prefix; anything else is answered `403 UA_BLOCKED`.
pub const USER_AGENT: &str = concat!("BitChord/v", env!("CARGO_PKG_VERSION"));
const TIER: &str = "LOSSLESS";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const SEARCH_LIMIT: usize = 25;
const MAX_ADDON_JSON_BYTES: usize = 4 * 1024 * 1024;
/// How many of the search's candidates get a `/stream` call before giving up.
const STREAM_TRIES: usize = 3;

/// What the player says about the stream it is playing.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// The addon's own name (or its host when it publishes none).
    pub source: String,
    /// The host the audio comes from, without the path (it can carry a token).
    pub host: String,
    /// `FLAC`, `ALAC`, `MP3`, … as stated by the addon or read off the URL.
    pub codec: String,
    /// The quality label the addon sent, when it sent one.
    pub quality: String,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<u8>,
    /// The stream is a Dolby Atmos rendition.
    pub atmos: bool,
    pub size: u64,
    pub duration_ms: u64,
}

impl Info {
    pub fn lossless(&self) -> bool {
        matches!(
            self.codec.to_ascii_lowercase().as_str(),
            "flac" | "alac" | "wav" | "aiff"
        ) || has_lossless_word(&self.quality)
    }

    /// More than CD: better than 48 kHz or more than 16 bits.
    pub fn hires(&self) -> bool {
        self.lossless()
            && (self.sample_rate.is_some_and(|r| r > 48_000)
                || self.bit_depth.is_some_and(|b| b > 16))
    }

    /// The quality mark's text, worded as Apple Music words it.
    pub fn badge(&self) -> &'static str {
        if self.atmos {
            "Dolby Atmos"
        } else if self.hires() {
            "Hi-Res Lossless"
        } else if self.lossless() {
            "Lossless"
        } else if self.source == "YouTube Music" && self.codec == "AAC" {
            "AAC"
        } else if self.source == "YouTube Music" && self.codec == "Opus" {
            "Opus"
        } else if self.bitrate_kbps.is_some_and(|k| k >= 320) {
            "320 kbps"
        } else {
            "Unknown"
        }
    }
}

/// One playable answer from the addon.
pub struct Stream {
    pub url: String,
    pub size: u64,
    pub duration_ms: u64,
    pub format: Format,
    pub info: Info,
    /// Already-decoded audio (Dolby Atmos out of DASH): no download to run.
    pub data: Option<Vec<u8>>,
}

// COMMANDZTAIN_BUILD5C_ADDON_QUALITY
/// The server-defined value goes in the request; the label is for display only.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QualityOption {
    pub value: String,
    pub label: String,
}

/// One addon server, with its manifest and recent searches remembered.
pub struct Client {
    base: String,
    requested_quality: Option<String>,
    manifest: tokio::sync::Mutex<Option<Manifest>>,
    searches: tokio::sync::Mutex<HashMap<String, Vec<Candidate>>>,
}

#[derive(Clone)]
struct Manifest {
    name: Option<String>,
    defaults: Vec<(String, String)>,
    quality: String,
    quality_options: Vec<QualityOption>,
    explicit_quality: bool,
}

#[derive(Clone)]
struct Candidate {
    id: String,
    title: String,
    artist: String,
    duration: Option<u32>,
    quality: String,
    format: String,
    atmos: bool,
    stream_url: Option<String>,
}

impl Client {
    /// A client for whatever the listener pasted. `None` when it isn't an http(s) URL.
    pub fn new(raw: &str) -> Option<Self> {
        Self::with_quality(raw, None)
    }

    pub fn with_quality(raw: &str, requested_quality: Option<String>) -> Option<Self> {
        let base = normalize_base(raw);
        if !playable_url(&base) {
            return None;
        }
        Some(Self {
            base,
            requested_quality,
            manifest: Default::default(),
            searches: Default::default(),
        })
    }

    /// A private lookup client with the same configured quality, but no cached
    /// manifest, candidates, empty results or signed stream URLs.
    pub fn fresh_lookup(&self) -> Self {
        Self {
            base: self.base.clone(),
            requested_quality: self.requested_quality.clone(),
            manifest: Default::default(),
            searches: Default::default(),
        }
    }

    /// The addon's host, for a log line (the link's path may carry a token).
    pub fn host(&self) -> String {
        host_of(&self.base)
    }

    /// Discover the advertised choices without resolving or playing any track.
    pub async fn quality_options(
        &self,
        http: &reqwest::Client,
    ) -> anyhow::Result<Vec<QualityOption>> {
        Ok(self.manifest(http).await?.quality_options)
    }

    /// Validate the same manifest and search API used by playback.
    /// This does not assert that a particular track is playable.
    pub async fn test_connection(&self, http: &reqwest::Client) -> anyhow::Result<String> {
        let manifest = self.manifest(http).await?;
        self.search(http, &manifest, "CommandZtain connection test", false)
            .await?;
        Ok(manifest.name.unwrap_or_else(|| self.host()))
    }

    /// The addon's copy of `track`, already probed for its size. `None`: a miss (which is
    /// not a fault), so the caller plays it from YouTube. `atmos`: prefer a Dolby Atmos
    /// rendition when the addon offers one, but still accept lossless/hi-res copies.
    pub async fn find(
        &self,
        http: &reqwest::Client,
        track: &crate::model::Track,
        atmos: bool,
    ) -> anyhow::Result<Option<Stream>> {
        let manifest = self.manifest(http).await?;
        // An explicit manifest quality takes precedence over the global Atmos preference.
        let atmos = atmos && !manifest.explicit_quality;
        // An uploaded Vocaloid song can credit its producer first and its voicebank
        // second. Keep all credited artists for identity validation, and search by
        // both before trying a title-only query. Never infer a match from a title alone.
        let artist = track.artist_line();
        let title = track.title.clone();
        let queries = search_queries(track);
        log::debug!("hi-res: prepared {} search query/queries", queries.len());
        // When Atmos is preferred, try Atmos-aware results first, then fall back to a
        // normal lossless lookup so non-Atmos hi-res/lossless still works.
        let passes: &[(bool, bool)] = if atmos {
            &[(true, true), (false, false)]
        } else {
            &[(false, false)]
        };
        let mut tried: BTreeSet<(String, bool)> = BTreeSet::new();
        let mut last_err = None;
        for &(search_atmos, prefer_atmos) in passes {
            for query in &queries {
                let candidates = match self.search(http, &manifest, query, search_atmos).await {
                    Ok(c) => c,
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                };
                let total = candidates.len();
                let ranked = rank(candidates, &title, &artist, track.duration, prefer_atmos);
                log::debug!(
                    "hi-res: search returned {total} result(s), {} identity-verified candidate(s)",
                    ranked.len()
                );
                for candidate in ranked
                    .into_iter()
                    .filter(|c| tried.insert((c.id.clone(), prefer_atmos && c.atmos)))
                    .take(STREAM_TRIES)
                {
                    // Ask for the Atmos rendition only in the Atmos-preferred pass for
                    // candidates that are actually Atmos; otherwise request normally so
                    // lossless/hi-res copies resolve.
                    let stream_atmos = prefer_atmos && candidate.atmos;
                    match self.stream(http, &manifest, &candidate, stream_atmos).await {
                        Ok(Some(s)) => return Ok(Some(s)),
                        Ok(None) => {}
                        Err(e) => {
                            // Candidate IDs and server errors can contain signed URLs or tokens.
                            log::info!(
                                "hi-res {}: candidate stream failed; trying another",
                                self.host()
                            );
                            last_err = Some(e);
                        }
                    }
                }
            }
        }
        if let Some(e) = last_err {
            return Err(e);
        }
        Ok(None)
    }

    async fn manifest(&self, http: &reqwest::Client) -> anyhow::Result<Manifest> {
        let mut slot = self.manifest.lock().await;
        if let Some(m) = slot.as_ref() {
            return Ok(m.clone());
        }
        let url = format!("{}/manifest.json", self.base);
        let json = get_json(http, &url).await?;
        let id = json.get("id").and_then(Value::as_str).unwrap_or("").trim();
        anyhow::ensure!(
            !id.is_empty(),
            "that URL answered, but not with an addon manifest"
        );
        let resources: Vec<&str> = json
            .get("resources")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        anyhow::ensure!(
            resources.is_empty() || resources.iter().any(|r| r.eq_ignore_ascii_case("search")),
            "the addon doesn't offer search"
        );
        let name = json
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let (defaults, automatic, quality_options) = settings(json.get("settings"));
        let (quality, explicit_quality) = choose_quality(
            &quality_options,
            &automatic,
            self.requested_quality.as_deref(),
        );
        if self.requested_quality.is_some() && !explicit_quality {
            log::info!(
                "hi-res {}: saved quality no longer advertised; using automatic",
                self.host()
            );
        }
        let manifest = Manifest {
            name,
            defaults,
            quality,
            quality_options,
            explicit_quality,
        };
        *slot = Some(manifest.clone());
        Ok(manifest)
    }

    async fn search(
        &self,
        http: &reqwest::Client,
        manifest: &Manifest,
        query: &str,
        atmos: bool,
    ) -> anyhow::Result<Vec<Candidate>> {
        let key = format!("{}|{query}|{atmos}", manifest.quality);
        if let Some(hit) = self.searches.lock().await.get(&key) {
            return Ok(hit.clone());
        }
        let mut params = manifest.defaults.clone();
        params.push(("quality".to_owned(), manifest.quality.clone()));
        if atmos {
            params.push(("atmos".to_owned(), "auto".to_owned()));
        }
        params.push(("q".to_owned(), query.to_owned()));
        let url = self.endpoint(&["search"], &params)?;
        let json = get_json(http, &url).await?;
        let tracks = json
            .get("tracks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let found: Vec<Candidate> = tracks.iter().filter_map(candidate).take(400).collect();
        let mut cache = self.searches.lock().await;
        if cache.len() > 64 {
            cache.clear();
        }
        cache.insert(key, found.clone());
        Ok(found)
    }

    async fn stream(
        &self,
        http: &reqwest::Client,
        manifest: &Manifest,
        candidate: &Candidate,
        atmos: bool,
    ) -> anyhow::Result<Option<Stream>> {
        let mut params = manifest.defaults.clone();
        params.push(("quality".to_owned(), manifest.quality.clone()));
        if atmos {
            params.push(("atmos".to_owned(), "auto".to_owned()));
        }
        let url = self.endpoint(&["stream", &candidate.id], &params)?;
        let json = match get_json(http, &url).await {
            Ok(j) => j,
            // A miss, not a fault: the row may still carry its own URL.
            Err(e) if e.to_string().contains("not found") => Value::Null,
            Err(e) => return Err(e),
        };
        let stated_url = json
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let stated_url = if stated_url.is_empty() {
            candidate.stream_url.clone().unwrap_or_default()
        } else {
            stated_url
        };
        anyhow::ensure!(!stated_url.is_empty(), "the addon returned no stream URL");
        anyhow::ensure!(
            playable_url(&stated_url),
            "the addon returned an invalid HTTP(S) stream URL"
        );
        anyhow::ensure!(
            !url::Url::parse(&self.base).is_ok_and(|u| u.scheme() == "https")
                || url::Url::parse(&stated_url).is_ok_and(|u| u.scheme() == "https"),
            "an HTTPS addon returned an insecure stream URL"
        );
        anyhow::ensure!(!encrypted(&json), "the addon returned an encrypted stream");
        let transport = json
            .get("manifest")
            .and_then(Value::as_str)
            .or(json.get("mediaType").and_then(Value::as_str))
            .unwrap_or("");
        let quality = json
            .get("quality")
            .and_then(Value::as_str)
            .or(json.get("streamQuality").and_then(Value::as_str))
            .or(json.get("audioQuality").and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_owned();
        let label = format!("{quality} {} {}", candidate.quality, candidate.format);
        let codec = json
            .get("codec")
            .and_then(Value::as_str)
            .or(json.get("fileCodec").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_default();
        let container = json
            .get("container")
            .and_then(Value::as_str)
            .or(json.get("containerFormat").and_then(Value::as_str))
            .unwrap_or("");
        let mime = json.get("mimeType").and_then(Value::as_str).unwrap_or("");
        let path = url::Url::parse(&stated_url)
            .ok()
            .map(|u| u.path().to_ascii_lowercase())
            .unwrap_or_default();
        let manifest_stream = is_manifest(transport)
            || is_manifest(mime)
            || path.ends_with(".mpd")
            || path.ends_with(".m3u8");
        if manifest_stream {
            // Dolby Atmos arrives as a DASH E-AC-3 rendition, not a file: fetch and
            // decode it whole, so it plays (and seeks) like any other stream.
            let dash = matches!(
                transport.trim().to_ascii_lowercase().as_str(),
                "dash" | "mpd" | "application/dash+xml"
            ) || mime.eq_ignore_ascii_case("application/dash+xml")
                || path.ends_with(".mpd");
            let dolby = ["eac3", "ec-3", "ac3", "ac-3", "dolby", "atmos"]
                .iter()
                .any(|w| codec.to_ascii_lowercase().contains(w))
                || json_is_atmos(&json);
            if !(dash && dolby) {
                let audio = crate::manifest_audio::fetch(http, &stated_url, dash).await?;
                let size = audio.bytes.len() as u64;
                let duration_ms = candidate.duration.map_or(0, |s| s as u64 * 1000);
                let info = Info {
                    source: manifest.name.clone().unwrap_or_else(|| host_of(&self.base)),
                    host: host_of(&stated_url),
                    codec: audio.codec.to_uppercase(),
                    quality: "Lossless".into(),
                    bitrate_kbps: None,
                    sample_rate: audio.rate,
                    bit_depth: audio.bits,
                    channels: audio.channels,
                    atmos: false,
                    size,
                    duration_ms,
                };
                log::info!(
                    "hi-res: manifest audio copied without re-encoding ({})",
                    audio.codec
                );
                return Ok(Some(Stream {
                    url: stated_url,
                    size,
                    duration_ms,
                    format: Format::File {
                        hint: audio.hint,
                        mime: None,
                    },
                    info,
                    data: Some(audio.bytes),
                }));
            }
            let audio = crate::dash::fetch(http, &stated_url).await?;
            let size = audio.pcm.len() as u64;
            let info = Info {
                source: manifest.name.clone().unwrap_or_else(|| host_of(&self.base)),
                host: host_of(&stated_url),
                codec: "E-AC-3".to_owned(),
                quality: if quality.is_empty() {
                    candidate.quality.clone()
                } else {
                    quality
                },
                bitrate_kbps: Some(audio.bitrate_kbps).filter(|k| *k > 0),
                sample_rate: Some(audio.sample_rate),
                bit_depth: Some(16),
                channels: Some(2),
                atmos: true,
                size,
                duration_ms: audio.duration_ms,
            };
            return Ok(Some(Stream {
                url: stated_url,
                size,
                duration_ms: audio.duration_ms,
                format: Format::Pcm {
                    rate: audio.sample_rate,
                    channels: 2,
                },
                info,
                data: Some(audio.pcm),
            }));
        }
        let Some(format) = format_of(&codec, container, mime, &stated_url, &label) else {
            anyhow::bail!("the addon's format isn't playable ({codec} {container} {mime})");
        };
        let mut size = json_size(&json);
        if size == 0 {
            size = content_size(http, &stated_url).await.unwrap_or(0);
        }
        let data = if size == 0 {
            let _permit = crate::audio_fetch::WHOLE_AUDIO.acquire().await?;
            log::info!("hi-res: downloading unknown-length audio within memory limit");
            let response = http
                .get(&stated_url)
                .header("User-Agent", USER_AGENT)
                .header("Accept-Encoding", "identity")
                .timeout(Duration::from_secs(45))
                .send()
                .await
                .map_err(reqwest::Error::without_url)?
                .error_for_status()
                .map_err(reqwest::Error::without_url)?;
            let bytes =
                crate::audio_fetch::body(response, crate::audio_fetch::MAX_AUDIO_BYTES).await?;
            anyhow::ensure!(!bytes.is_empty(), "empty audio response");
            size = bytes.len() as u64;
            Some(bytes)
        } else {
            None
        };
        let sample_rate = json
            .get("sampleRate")
            .and_then(Value::as_f64)
            .filter(|r| *r > 0.0)
            .map(|r| {
                if r < 1000.0 {
                    (r * 1000.0) as u32
                } else {
                    r as u32
                }
            })
            .or_else(|| number_before(&label, "khz").map(|r| (r * 1000.0) as u32));
        let bit_depth = json
            .get("bitDepth")
            .and_then(Value::as_f64)
            .filter(|b| *b > 0.0)
            .map(|b| b as u32)
            .or_else(|| {
                number_before(&label, "bit")
                    .filter(|b| (8.0..=32.0).contains(b))
                    .map(|b| b as u32)
            });
        let bitrate_kbps = json
            .get("bitrate")
            .and_then(Value::as_f64)
            .filter(|k| *k > 0.0)
            .map(|k| {
                if k > 3000.0 {
                    (k / 1000.0) as u32
                } else {
                    k as u32
                }
            })
            .or_else(|| number_before(&label, "kbps").map(|k| k as u32));
        let duration_ms = candidate.duration.map_or(0, |s| s as u64 * 1000);
        let atmos = candidate.atmos || json_is_atmos(&json);
        let info = Info {
            source: manifest.name.clone().unwrap_or_else(|| host_of(&self.base)),
            host: host_of(&stated_url),
            codec: codec_name(&codec, &format),
            quality: if quality.is_empty() {
                candidate.quality.clone()
            } else {
                quality
            },
            bitrate_kbps,
            sample_rate,
            bit_depth,
            channels: None,
            atmos,
            size,
            duration_ms,
        };
        Ok(Some(Stream {
            url: stated_url,
            size,
            duration_ms,
            format,
            info,
            data,
        }))
    }

    fn endpoint(&self, segments: &[&str], params: &[(String, String)]) -> anyhow::Result<String> {
        let mut url = url::Url::parse(&self.base)?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| anyhow::anyhow!("that addon address can't take paths"))?;
            path.pop_if_empty();
            for segment in segments {
                path.push(segment);
            }
        }
        {
            let mut query = url.query_pairs_mut();
            for (key, value) in params {
                query.append_pair(key, value);
            }
        }
        Ok(url.into())
    }
}

/// The base URL with a trailing slash or a pasted `…/manifest.json` taken off.
pub fn normalize_base(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or("");
    if last.to_ascii_lowercase().ends_with(".json") && trimmed.contains("://") {
        trimmed[..trimmed.len() - last.len()]
            .trim_end_matches('/')
            .to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default()
}

fn settings(value: Option<&Value>) -> (Vec<(String, String)>, String, Vec<QualityOption>) {
    let mut defaults = Vec::new();
    let mut quality = TIER.to_owned();
    let mut choices = Vec::new();
    let Some(list) = value.and_then(Value::as_array) else {
        return (defaults, quality, choices);
    };
    for entry in list {
        let Some(key) = entry
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|k| !k.is_empty())
        else {
            continue;
        };
        if key.eq_ignore_ascii_case("quality") {
            // Keep exact advertised values; never derive a request from the friendly label.
            if let Some(options) = entry.get("options").and_then(Value::as_array) {
                for option in options.iter().take(128) {
                    let Some(value) = option
                        .get("value")
                        .and_then(query_value)
                        .or_else(|| query_value(option))
                    else {
                        continue;
                    };
                    if value.len() > 256
                        || value.chars().any(char::is_control)
                        || choices.iter().any(|c: &QualityOption| c.value == value)
                    {
                        continue;
                    }
                    let label = option
                        .get("label")
                        .or_else(|| option.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| {
                            !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
                        })
                        .unwrap_or(&value)
                        .to_owned();
                    choices.push(QualityOption { value, label });
                }
            }
            quality = match_tier(&choices.iter().map(|c| c.value.clone()).collect::<Vec<_>>());
        } else if let Some(default) = entry.get("default").and_then(query_value) {
            defaults.push((key.to_owned(), default));
        }
    }
    (defaults, quality, choices)
}

fn choose_quality(
    options: &[QualityOption],
    automatic: &str,
    requested: Option<&str>,
) -> (String, bool) {
    if let Some(requested) = requested {
        if let Some(option) = options.iter().find(|o| o.value == requested) {
            return (option.value.clone(), true);
        }
    }
    (automatic.to_owned(), false)
}
fn query_value(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// The option that best answers a lossless request.
fn match_tier(options: &[String]) -> String {
    if options.is_empty() {
        return TIER.to_owned();
    }
    if let Some(exact) = options.iter().find(|o| o.eq_ignore_ascii_case(TIER)) {
        return exact.clone();
    }
    const WORDS: [&str; 7] = ["lossless", "flac", "hifi", "hi-res", "hires", "max", "best"];
    options
        .iter()
        .find(|o| WORDS.iter().any(|w| o.to_ascii_lowercase().contains(w)))
        .cloned()
        .unwrap_or_else(|| options[0].clone())
}

fn candidate(v: &Value) -> Option<Candidate> {
    let id = v.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let title = v.get("title").and_then(Value::as_str).unwrap_or("").trim();
    if id.is_empty() || title.is_empty() {
        return None;
    }
    Some(Candidate {
        id: id.to_owned(),
        title: title.to_owned(),
        artist: candidate_artists(v),
        duration: seconds(v.get("duration").unwrap_or(&Value::Null)),
        quality: v
            .get("audioQuality")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned(),
        format: v
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned(),
        atmos: json_is_atmos(v),
        stream_url: v
            .get("streamURL")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    })
}

/// Addon search results are inconsistent: one server returns `artist` as text,
/// another returns `artists: [{"name": ...}]`. Preserve credited artists in both.
fn candidate_artists(v: &Value) -> String {
    fn names(value: &Value) -> Vec<String> {
        match value {
            Value::String(s) => vec![s.trim().to_owned()],
            Value::Array(values) => values.iter().flat_map(names).collect(),
            Value::Object(fields) => fields
                .get("name")
                .and_then(Value::as_str)
                .map(|s| vec![s.trim().to_owned()])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
    let artists = v.get("artists").map(names).unwrap_or_default();
    let values = if artists.iter().any(|name| !name.is_empty()) {
        artists
    } else {
        v.get("artist").map(names).unwrap_or_default()
    };
    values
        .into_iter()
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn seconds(v: &Value) -> Option<u32> {
    if let Some(n) = v.as_f64() {
        return (n > 0.0).then_some(n as u32);
    }
    let text = v.as_str()?.trim();
    if let Some((m, s)) = text.split_once(':') {
        let m: u32 = m.parse().ok()?;
        let s: f64 = s.parse().ok()?;
        return Some(m * 60 + s as u32);
    }
    text.parse::<f64>()
        .ok()
        .filter(|n| *n > 0.0)
        .map(|n| n as u32)
}

fn json_size(v: &Value) -> u64 {
    for key in [
        "fileSize",
        "filesize",
        "size",
        "contentLength",
        "content_length",
        "length",
        "bytes",
    ] {
        if let Some(n) = v.get(key) {
            if let Some(u) = n.as_u64().filter(|u| *u > 0) {
                return u;
            }
            if let Some(f) = n.as_f64().filter(|f| *f > 0.0) {
                return f as u64;
            }
            if let Some(s) = n
                .as_str()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .filter(|u| *u > 0)
            {
                return s;
            }
        }
    }
    0
}

/// A row or stream that says it's Dolby Atmos, under any of the names addons use for it.
fn json_is_atmos(v: &Value) -> bool {
    const KEYS: [&str; 7] = [
        "audioMode",
        "audioModes",
        "quality",
        "streamQuality",
        "audioQuality",
        "format",
        "codec",
    ];
    KEYS.iter()
        .any(|key| v.get(*key).is_some_and(value_is_atmos))
}

fn value_is_atmos(v: &Value) -> bool {
    match v {
        Value::String(s) => {
            let s = s.to_ascii_lowercase();
            ["atmos", "dolby", "ac-3", "ac3", "eac3", "ec-3"]
                .iter()
                .any(|w| s.contains(w))
        }
        Value::Array(items) => items.iter().any(value_is_atmos),
        _ => false,
    }
}

fn encrypted(v: &Value) -> bool {
    match v.get("encrypted") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            let s = s.trim().to_ascii_lowercase();
            !s.is_empty() && !matches!(s.as_str(), "false" | "none" | "0" | "no" | "off")
        }
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        _ => false,
    }
}

fn is_manifest(transport: &str) -> bool {
    matches!(
        transport.trim().to_ascii_lowercase().as_str(),
        "hls"
            | "m3u8"
            | "dash"
            | "mpd"
            | "application/x-mpegurl"
            | "application/vnd.apple.mpegurl"
            | "application/dash+xml"
    )
}

fn playable_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some_and(|h| !h.is_empty())
            && u.username().is_empty()
            && u.password().is_none()
    })
}

/// The container/codec rodio will be handed.
fn format_of(codec: &str, container: &str, mime: &str, url: &str, label: &str) -> Option<Format> {
    let codec = codec.to_ascii_lowercase();
    let container = container.to_ascii_lowercase();
    let mime = mime.to_ascii_lowercase();
    let ext = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let all = format!("{codec} {container} {mime} {ext}");
    // Symphonia has no AC-3 family decoder, so an Atmos rendition in E-AC-3/TrueHD isn't
    // playable and the next copy is tried instead.
    if ["ac-3", "ac3", "eac-3", "eac3", "ec-3", "truehd", "mlp"]
        .iter()
        .any(|w| all.contains(w))
    {
        return None;
    }
    let file = |hint: &'static str, mime: &str| Format::File {
        hint,
        mime: Some(mime.to_owned()),
    };
    if all.contains("flac") {
        return Some(file("flac", "audio/flac"));
    }
    if (all.contains("alac") || ext == "m4a" || ext == "mp4" || mime.contains("mp4"))
        && has_lossless_word(label)
    {
        return Some(file("m4a", "audio/mp4"));
    }
    if all.contains("wav") && !all.contains("wave") {
        return Some(file("wav", "audio/wav"));
    }
    if all.contains("mp3") || mime.contains("mpeg") {
        return Some(file("mp3", "audio/mpeg"));
    }
    if all.contains("vorbis") || ext == "ogg" || mime.contains("ogg") {
        return Some(file("ogg", "audio/ogg"));
    }
    if all.contains("opus") || ext == "webm" || mime.contains("webm") {
        return Some(Format::Opus);
    }
    if all.contains("aac") || all.contains("m4a") || ext == "m4a" {
        return Some(file("m4a", "audio/mp4"));
    }
    if has_lossless_word(label) {
        // A lossless row that names no codec is FLAC in practice.
        return Some(file("flac", "audio/flac"));
    }
    None
}

fn codec_name(codec: &str, format: &Format) -> String {
    let codec = codec.trim();
    if !codec.is_empty() {
        return codec.to_ascii_uppercase();
    }
    match format {
        Format::Aac => "AAC",
        Format::Opus => "OPUS",
        Format::Pcm { .. } => "PCM",
        Format::File { hint, .. } => match *hint {
            "flac" => "FLAC",
            "wav" => "WAV",
            "mp3" => "MP3",
            "ogg" => "VORBIS",
            _ => "ALAC",
        },
    }
    .to_owned()
}

fn has_lossless_word(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "lossless", "flac", "hifi", "hi-res", "hires", "master", "24bit", "24-bit",
    ]
    .iter()
    .any(|w| text.contains(w))
}

/// The number just before `unit` in free text (`24-bit`, `96 kHz`, `1411kbps`).
fn number_before(text: &str, unit: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(unit) {
        let at = from + found;
        let mut end = at;
        // `24-bit`, `96 kHz` and `1411 kbps` all read the same.
        while end > 0 && matches!(lower.as_bytes()[end - 1], b' ' | b'-') {
            end -= 1;
        }
        let mut start = end;
        while start > 0
            && (lower.as_bytes()[start - 1].is_ascii_digit() || lower.as_bytes()[start - 1] == b'.')
        {
            start -= 1;
        }
        if start < end
            && let Ok(n) = lower[start..end].trim_matches('.').parse::<f64>()
            && n > 0.0
        {
            return Some(n);
        }
        from = at + unit.len();
        if from >= lower.len() {
            break;
        }
    }
    None
}

// ── Matching ─────────────────────────────────────────────────────────────

/// Limited, provider-agnostic query variants. Keep Unicode in titles and allow
/// the producer or singer to be the artist. The candidate still needs to pass
/// strict title, artist and duration checks before a stream request is sent.
fn search_queries(track: &crate::model::Track) -> Vec<String> {
    let artist_line = track.artist_line();
    let cleaned = searchable_title(&track.title, &artist_line);
    let original = track.title.trim();
    let mut artists = Vec::new();
    for artist in &track.artists {
        let name = primary_artist(&artist.name);
        if !name.is_empty() && !artists.contains(&name) {
            artists.push(name.clone());
        }
        if let Some(alias) = vocaloid_search_alias(&name) {
            let alias = alias.to_owned();
            if !artists.contains(&alias) {
                artists.push(alias);
            }
        }
    }
    let mut queries = Vec::new();
    let mut push = |query: String| {
        let query = query.trim().to_owned();
        if !query.is_empty() && !queries.contains(&query) {
            queries.push(query);
        }
    };
    for name in artists.iter().take(3) {
        if !cleaned.is_empty() {
            push(format!("{cleaned} {name}"));
        }
    }
    if !cleaned.is_empty() {
        push(cleaned.clone());
    }
    // Exact metadata sometimes searches better than the stripped title,
    // notably when a Japanese alternate title is inside brackets.
    if !original.is_empty() && original.to_lowercase() != cleaned {
        if let Some(name) = artists.first() {
            push(format!("{original} {name}"));
        }
        push(original.to_owned());
    }
    queries
}

fn vocaloid_search_alias(name: &str) -> Option<&'static str> {
    match artist_alias(&[clean(name)])? {
        "hatsune-miku" => Some("Hatsune Miku"),
        "kagamine-rin" => Some("Kagamine Rin"),
        "kagamine-len" => Some("Kagamine Len"),
        "megurine-luka" => Some("Megurine Luka"),
        _ => None,
    }
}

fn rank(
    mut candidates: Vec<Candidate>,
    title: &str,
    artist: &str,
    duration: Option<u32>,
    prefer_atmos: bool,
) -> Vec<Candidate> {
    let mut scored: Vec<(Candidate, i32)> = candidates
        .drain(..)
        .filter_map(|c| score(&c, title, artist, duration, prefer_atmos).map(|s| (c, s)))
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1));
    scored.into_iter().map(|(c, _)| c).collect()
}

fn score(
    candidate: &Candidate,
    title: &str,
    artist: &str,
    duration: Option<u32>,
    prefer_atmos: bool,
) -> Option<i32> {
    let wanted = title_parts(title, artist);
    let got = title_parts(&candidate.title, &candidate.artist);
    if wanted.0.is_empty() || wanted.0 != got.0 || wanted.1 != got.1 {
        return None;
    }
    let target_artists = artist_names(artist);
    let candidate_artists = artist_names(&candidate.artist);
    // A copy that doesn't name any credited artist is not the same song: never
    // swap the listener's stream for it, even when the title matches exactly.
    if !target_artists.is_empty()
        && (candidate_artists.is_empty()
            || !target_artists
                .iter()
                .any(|w| candidate_artists.iter().any(|g| same_artist(w, g))))
    {
        return None;
    }
    if let (Some(wanted), Some(got)) = (duration, candidate.duration)
        && wanted.abs_diff(got) > 30
    {
        return None;
    }
    let artist_score = match (
        target_artists.is_empty() || candidate_artists.is_empty(),
        target_artists == candidate_artists,
    ) {
        (true, _) => 0,
        (false, true) => 30,
        (false, false) => 20,
    };
    let duration_score = match (duration, candidate.duration) {
        (Some(wanted), Some(got)) => (20 - wanted.abs_diff(got) as i32).max(0),
        _ => 0,
    };
    let atmos_score = if prefer_atmos && candidate.atmos {
        8
    } else {
        0
    };
    Some(100 + artist_score + duration_score + atmos_score)
}

/// The title with the packaging taken off, version markers kept.
fn searchable_title(title: &str, artist: &str) -> String {
    let (words, versions) = title_parts(title, artist);
    let mut out = words;
    for version in versions {
        out.push(' ');
        out.push_str(&version);
    }
    out.trim().to_owned()
}

fn primary_artist(artist: &str) -> String {
    artist
        .split([',', '&', '/', ';', '·', '|'])
        .next()
        .unwrap_or("")
        .trim()
        .to_owned()
}

type TitleParts = (String, Vec<String>);

/// A title split into its core words and its version markers.
fn title_parts(raw: &str, artist: &str) -> TitleParts {
    let mut versions = BTreeSet::new();
    // NFKC folds full-width Latin and compatibility kana without destroying
    // kanji, hangul, hiragana or other letters (the old ASCII filter did).
    let mut text = raw
        .nfkc()
        .collect::<String>()
        .to_lowercase()
        .replace('&', " and ");
    for _ in 0..3 {
        let Some((start, end)) = bracket_span(&text) else {
            break;
        };
        classify(&text[start + 1..end], &mut versions);
        text.replace_range(start..=end, " ");
    }
    if let Some(at) = text.find(['(', '[']) {
        classify(&text[at..], &mut versions);
        text.truncate(at);
    }
    for _ in 0..3 {
        let Some(at) = text.find(" - ") else { break };
        let (head, tail) = (text[..at].to_owned(), text[at + 3..].to_owned());
        if is_artist_name(&head, artist) {
            classify(&head, &mut versions);
            text = tail;
        } else if is_artist_name(&tail, artist) {
            classify(&tail, &mut versions);
            text = head;
        } else {
            classify(&tail, &mut versions);
            text = head;
        }
    }
    for marker in [" feat.", " feat ", " ft.", " ft ", " featuring ", " with "] {
        if let Some(at) = text.find(marker) {
            text.truncate(at);
        }
    }
    let mut words: Vec<String> = text
        .split([' ', '.', '·'])
        .map(clean)
        .filter(|w| !w.is_empty() && w != "and")
        .collect();
    while words.len() > 1
        && matches!(
            words.last().map(String::as_str),
            Some(
                "song"
                    | "songs"
                    | "video"
                    | "audio"
                    | "lyrics"
                    | "official"
                    | "full"
                    | "hd"
                    | "hq"
                    | "4k"
                    | "mp3"
                    | "ost"
                    | "soundtrack"
            )
        )
    {
        words.pop();
    }
    (words.join(" "), versions.into_iter().collect())
}

fn bracket_span(text: &str) -> Option<(usize, usize)> {
    let open = text.find(['(', '['])?;
    let close = text[open..].find([')', ']'])? + open;
    Some((open, close))
}

fn classify(segment: &str, versions: &mut BTreeSet<String>) {
    let words: Vec<String> = segment
        .split([' ', '.', '·'])
        .map(clean)
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return;
    }
    let joined = words.join("");
    if matches!(
        joined.as_str(),
        "albumversion"
            | "originalversion"
            | "originalmix"
            | "singleversion"
            | "radioversion"
            | "radioedit"
            | "stereoversion"
            | "monoversion"
            | "studioversion"
            | "fullversion"
            | "standardversion"
            | "explicitversion"
            | "deluxeversion"
            | "originaltrack"
    ) {
        return;
    }
    for word in words {
        if VERSION_WORDS.contains(&word.as_str()) {
            versions.insert(word);
        }
    }
}

fn is_artist_name(text: &str, artist: &str) -> bool {
    if artist.is_empty() {
        return false;
    }
    let words: Vec<String> = text
        .split([' ', '.', '·'])
        .map(clean)
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return false;
    }
    artist_names(artist)
        .iter()
        .any(|credited| same_artist(&words, credited))
}

fn artist_names(value: &str) -> Vec<Vec<String>> {
    let normalized = value
        .nfkc()
        .collect::<String>()
        .to_lowercase()
        .trim()
        .to_owned();
    if normalized.is_empty()
        || matches!(
            normalized.as_str(),
            "unknown" | "unknown artist" | "unknown artist(s)"
        )
    {
        return Vec::new();
    }
    normalized
        .split([',', '&', '/', ';', '·', '|'])
        .map(|name| {
            let mut parts: Vec<String> = name
                .split([' ', '.'])
                .map(clean)
                .filter(|w| w.len() > 1)
                .collect();
            if parts.is_empty() {
                parts = vec![name.trim().to_owned()];
            }
            parts
        })
        .collect::<Vec<Vec<String>>>()
        .into_iter()
        .filter(|parts| parts.iter().any(|w| !w.is_empty()))
        .collect()
}

fn same_artist(first: &[String], second: &[String]) -> bool {
    // Explicit voicebank aliases only: don't use fuzzy transliteration to pick
    // an unrelated cover or remix when Japanese and Latin scripts differ.
    if let (Some(a), Some(b)) = (artist_alias(first), artist_alias(second)) {
        return a == b;
    }
    if contains_words(first, second) || contains_words(second, first) {
        return true;
    }
    // Addons sometimes drop a middle name; accept only when every token of the shorter
    // credited name appears in order in the longer one.
    ordered_subset(first, second) || ordered_subset(second, first)
}

fn ordered_subset(shorter: &[String], longer: &[String]) -> bool {
    if shorter.is_empty() || shorter.len() >= longer.len() {
        return false;
    }
    let mut at = 0;
    for word in shorter {
        let Some(pos) = longer[at..].iter().position(|w| w == word) else {
            return false;
        };
        at += pos + 1;
    }
    true
}

fn contains_words(outer: &[String], inner: &[String]) -> bool {
    !inner.is_empty()
        && inner.len() <= outer.len()
        && (0..=outer.len() - inner.len()).any(|start| outer[start..start + inner.len()] == *inner)
}

fn clean(word: &str) -> String {
    word.nfkc()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Known Japanese/English names for the *same* voicebank, not a general
/// transliteration engine. Different voicebanks must never share an alias.
fn artist_alias(words: &[String]) -> Option<&'static str> {
    match words.join("").as_str() {
        "hatsunemiku" | "mikuhatsune" | "初音ミク" | "初音未来" | "初音未來" => {
            Some("hatsune-miku")
        }
        "kagaminerin" | "rinkagamine" | "鏡音リン" => Some("kagamine-rin"),
        "kagaminelen" | "lenkagamine" | "鏡音レン" => Some("kagamine-len"),
        "megurineluka" | "lukamegurine" | "巡音ルカ" => Some("megurine-luka"),
        _ => None,
    }
}

const VERSION_WORDS: &[&str] = &[
    "remix",
    "remixes",
    "rmx",
    "refix",
    "flip",
    "bootleg",
    "mashup",
    "medley",
    "live",
    "concert",
    "unplugged",
    "acoustic",
    "instrumental",
    "karaoke",
    "vocals",
    "vocal",
    "acapella",
    "acappella",
    "backing",
    "stems",
    "stem",
    "cover",
    "demo",
    "reprise",
    "remake",
    "rework",
    "extended",
    "edit",
    "version",
    "mix",
    "dub",
    "vip",
    "session",
    "sessions",
    "sped",
    "slowed",
    "reverb",
    "nightcore",
    "lofi",
    "orchestral",
    "symphonic",
    "part",
    "pt",
    "chapter",
];

// ── HTTP ─────────────────────────────────────────────────────────────────

async fn get_json(http: &reqwest::Client, url: &str) -> anyhow::Result<Value> {
    let response = http
        .get(url)
        .timeout(REQUEST_TIMEOUT)
        .header("Accept", "application/json")
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        anyhow::bail!("not found");
    }
    anyhow::ensure!(status.is_success(), "HTTP {}", status.as_u16());
    let bytes = crate::audio_fetch::body(response, MAX_ADDON_JSON_BYTES)
        .await
        .map_err(|_| anyhow::anyhow!("addon JSON response failed or exceeded size limit"))?;
    anyhow::ensure!(!bytes.is_empty(), "the addon answered with nothing");
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid addon JSON response"))
}

#[cfg(test)]
mod rc1_addon_tests {
    #[test]
    fn addon_urls_reject_embedded_credentials() {
        use super::playable_url;
        assert!(playable_url("https://example.org/path?token=example"));
        assert!(playable_url("http://127.0.0.1:8080/audio"));
        assert!(!playable_url("https://user:password@example.org/audio"));
        assert!(!playable_url("https://user@example.org/audio"));
        assert!(!playable_url("file:///secret"));
        assert!(!playable_url("ftp://example.org/audio"));
    }
}

/// How many bytes the stream holds, from a HEAD or a one-byte range request.
async fn content_size(http: &reqwest::Client, url: &str) -> Option<u64> {
    if let Ok(response) = http
        .head(url)
        .timeout(PROBE_TIMEOUT)
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        && response.status().is_success()
        && let Some(size) = response.content_length().filter(|n| *n > 0)
    {
        return Some(size);
    }
    let response = http
        .get(url)
        .timeout(PROBE_TIMEOUT)
        .header("User-Agent", USER_AGENT)
        .header("Range", "bytes=0-0")
        .header("Accept-Encoding", "identity")
        .send()
        .await
        .ok()?;
    if let Some(range) = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        && let Some(total) = range
            .rsplit('/')
            .next()
            .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Some(total);
    }
    response.content_length().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build5c_manifest_quality_choices() {
        let json = serde_json::json!([
            {"key":"quality","options":[
                {"label":"Ultimate Larpless (Auto)","value":"AUTO"},
                {"label":"Dolby Atmost Works <3","value":"ATMOS"},
                {"label":"Lossless","value":"LOSSLESS"},
                {"label":"High","value":"HIGH"},
                {"label":"Duplicate","value":"HIGH"}
            ]},
            {"key":"region","default":"US"}
        ]);
        let (defaults, automatic, options) = settings(Some(&json));
        assert_eq!(defaults, vec![(String::from("region"), String::from("US"))]);
        assert_eq!(automatic, "LOSSLESS");
        assert_eq!(options.len(), 4);
        assert_eq!(options[1].label, "Dolby Atmost Works <3");
        assert_eq!(
            choose_quality(&options, &automatic, Some("HIGH")),
            (String::from("HIGH"), true)
        );
        assert_eq!(
            choose_quality(&options, &automatic, Some("ATMOS")),
            (String::from("ATMOS"), true)
        );
        assert_eq!(
            choose_quality(&options, &automatic, Some("removed")),
            (String::from("LOSSLESS"), false)
        );
        assert_eq!(
            choose_quality(&options, &automatic, None),
            (String::from("LOSSLESS"), false)
        );
    }

    #[test]
    fn build5c_legacy_manifest_and_saved_preferences() {
        let (_, automatic, options) = settings(None);
        assert!(options.is_empty());
        assert_eq!(automatic, TIER);
        let saved = vec![
            None,
            Some(QualityOption {
                value: "HIGH".into(),
                label: "High".into(),
            }),
        ];
        let encoded = serde_json::to_string(&saved).unwrap();
        let decoded: Vec<Option<QualityOption>> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(saved, decoded);
    }

    #[test]
    fn base_is_normalized_like_the_addon_protocol() {
        assert_eq!(
            normalize_base(" https://music.example/addon/ "),
            "https://music.example/addon"
        );
        assert_eq!(
            normalize_base("https://music.example/addon/manifest.json"),
            "https://music.example/addon"
        );
        assert_eq!(
            normalize_base("https://music.example/addon/MANIFEST.JSON"),
            "https://music.example/addon"
        );
        assert_eq!(
            normalize_base("https://music.example"),
            "https://music.example"
        );
    }

    #[test]
    fn quality_labels_are_read() {
        assert_eq!(
            number_before("Hi-Res FLAC 24-bit 96 kHz", "khz"),
            Some(96.0)
        );
        assert_eq!(
            number_before("Hi-Res FLAC 24-bit 96 kHz", "bit"),
            Some(24.0)
        );
        assert_eq!(number_before("320 kbps", "kbps"), Some(320.0));
        assert_eq!(number_before("lossless", "kbps"), None);
    }

    #[test]
    fn a_row_matches_only_its_own_recording() {
        let target = |title: &str| Candidate {
            id: "1".into(),
            title: title.into(),
            artist: "Carly Rae Jepsen".into(),
            duration: Some(200),
            quality: String::new(),
            format: String::new(),
            atmos: false,
            stream_url: None,
        };
        let pick = |title: &str| {
            rank(
                vec![target(title)],
                "Call Me Maybe",
                "Carly Rae Jepsen",
                Some(202),
                false,
            )
            .len()
        };
        assert_eq!(pick("Call Me Maybe"), 1);
        assert_eq!(pick("Call Me Maybe (Live at Wembley)"), 0);
        assert_eq!(pick("Call Me Maybe (Official Audio)"), 1);
    }

    #[test]
    fn a_copy_without_the_artist_is_not_the_song() {
        let row = |artist: &str| Candidate {
            id: "1".into(),
            title: "Call Me Maybe".into(),
            artist: artist.into(),
            duration: Some(200),
            quality: String::new(),
            format: String::new(),
            atmos: false,
            stream_url: None,
        };
        let pick = |artist: &str| {
            rank(
                vec![row(artist)],
                "Call Me Maybe",
                "Carly Rae Jepsen",
                Some(202),
                false,
            )
            .len()
        };
        assert_eq!(pick(""), 0);
        assert_eq!(pick("Someone Else"), 0);
        assert_eq!(pick("Carly Rae Jepsen"), 1);
        assert_eq!(pick("Carly Jepsen"), 1);
    }

    #[test]
    fn the_badge_says_what_the_stream_is() {
        let info = |codec: &str, rate: Option<u32>, bits: Option<u32>| Info {
            source: "Addon".into(),
            host: "example".into(),
            codec: codec.into(),
            quality: String::new(),
            bitrate_kbps: None,
            sample_rate: rate,
            bit_depth: bits,
            channels: None,
            atmos: false,
            size: 1,
            duration_ms: 1,
        };
        assert_eq!(info("FLAC", Some(44_100), Some(16)).badge(), "Lossless");
        assert_eq!(
            info("FLAC", Some(96_000), Some(24)).badge(),
            "Hi-Res Lossless"
        );
        // A codec alone does not establish a quality tier.
        assert_eq!(info("MP3", None, None).badge(), "Unknown");
        assert_eq!(info("", None, None).badge(), "Unknown");
        let high_bitrate = Info {
            bitrate_kbps: Some(320),
            ..info("MP3", None, None)
        };
        assert_eq!(high_bitrate.badge(), "320 kbps");
        let youtube = Info {
            source: "YouTube Music".into(),
            bitrate_kbps: Some(246),
            ..info("AAC", None, None)
        };
        assert_eq!(youtube.badge(), "AAC");
        assert!(!youtube.lossless());
        let youtube_opus = Info {
            codec: "Opus".into(),
            ..youtube
        };
        assert_eq!(youtube_opus.badge(), "Opus");
        assert!(!youtube_opus.lossless());
        let atmos = Info {
            atmos: true,
            ..info("EAC3", None, None)
        };
        assert_eq!(atmos.badge(), "Dolby Atmos");
    }

    #[test]
    fn atmos_rows_are_read_off_the_names_addons_use() {
        let row = |json: Value| json_is_atmos(&json);
        assert!(row(serde_json::json!({"audioMode": "DOLBY_ATMOS"})));
        assert!(row(
            serde_json::json!({"audioModes": ["STEREO", "DOLBY_ATMOS"]})
        ));
        assert!(row(serde_json::json!({"quality": "E-AC-3 JOC"})));
        assert!(!row(
            serde_json::json!({"audioMode": "STEREO", "format": "FLAC"})
        ));
    }
}

// PlusPC DesktopAddon.asFlag accepts no/off as false. Unknown encryption
// declarations remain conservatively treated as encrypted.
#[cfg(test)]
mod commandztain_tests {
    use super::*;
    #[test]
    fn addon_false_flags_do_not_reject_clear_streams() {
        for flag in ["false", "0", "no", "off", " OFF "] {
            assert!(!encrypted(&serde_json::json!({"encrypted": flag})));
        }
        for flag in ["true", "1", "yes", "on", "unknown"] {
            assert!(encrypted(&serde_json::json!({"encrypted": flag})));
        }
    }
}

#[cfg(test)]
mod vocaloid_matching_tests {
    use super::*;
    use crate::model::{Link, Track};

    fn track(title: &str, artist_names: &[&str]) -> Track {
        Track {
            id: "song".to_owned(),
            title: title.to_owned(),
            artists: artist_names
                .iter()
                .map(|name| Link {
                    name: (*name).to_owned(),
                    id: None,
                })
                .collect(),
            album: None,
            duration: Some(210),
            thumbs: Vec::new(),
            track_nr: None,
            plays: None,
            music_video: false,
        }
    }

    fn row(title: &str, artist: &str, duration: u32) -> Candidate {
        Candidate {
            id: "candidate".into(),
            title: title.into(),
            artist: artist.into(),
            duration: Some(duration),
            quality: "LOSSLESS".into(),
            format: "flac".into(),
            atmos: false,
            stream_url: None,
        }
    }

    #[test]
    fn japanese_korean_and_fullwidth_text_survive_title_matching() {
        for (a, b) in [
            ("千本桜", "千本桜"),
            ("안녕", "안녕"),
            ("ＳＥＫＡＩ", "SEKAI"),
            ("ミクのうた", "ﾐｸのうた"),
        ] {
            assert!(!title_parts(a, "").0.is_empty(), "title {a:?} disappeared");
            assert_eq!(title_parts(a, ""), title_parts(b, ""));
        }
        assert_ne!(title_parts("千本桜", ""), title_parts("別の歌", ""));
    }

    #[test]
    fn producer_plus_voicebank_can_resolve_to_either_credit() {
        let wanted = track("千本桜", &["黒うさP", "初音ミク"]);
        let queries = search_queries(&wanted);
        assert!(
            queries
                .iter()
                .any(|q| q.contains("千本桜") && q.contains("黒うさ"))
        );
        assert!(
            queries
                .iter()
                .any(|q| q.contains("千本桜") && q.contains("初音ミク"))
        );
        assert_eq!(
            rank(
                vec![row("千本桜", "Hatsune Miku", 211)],
                &wanted.title,
                &wanted.artist_line(),
                wanted.duration,
                false
            )
            .len(),
            1
        );
        assert_eq!(
            rank(
                vec![row("千本桜", "鏡音リン", 211)],
                &wanted.title,
                &wanted.artist_line(),
                wanted.duration,
                false
            )
            .len(),
            0
        );
        assert_eq!(
            rank(
                vec![row("別の歌", "Hatsune Miku", 211)],
                &wanted.title,
                &wanted.artist_line(),
                wanted.duration,
                false
            )
            .len(),
            0
        );
        assert_eq!(
            rank(
                vec![row("千本桜", "Hatsune Miku", 280)],
                &wanted.title,
                &wanted.artist_line(),
                wanted.duration,
                false
            )
            .len(),
            0
        );
    }

    #[test]
    fn artist_arrays_and_objects_are_understood() {
        let a = serde_json::json!({"artists": [{"name":"DECO*27"},{"name":"初音ミク"}]});
        assert_eq!(candidate_artists(&a), "DECO*27, 初音ミク");
        let b = serde_json::json!({"artist": "Hatsune Miku"});
        assert_eq!(candidate_artists(&b), "Hatsune Miku");
    }

    #[test]
    fn romanized_titles_are_not_assumed_to_equal_other_scripts() {
        assert_eq!(
            rank(
                vec![row("Senbonzakura", "Hatsune Miku", 210)],
                "千本桜",
                "初音ミク",
                Some(210),
                false
            )
            .len(),
            0
        );
    }
}
