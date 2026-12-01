//! Settings › Network › Proxy. Everything ytm-rs fetches goes through one setting:
//! the API and song streams, lyrics, translation, updates, the Spotify transfer,
//! yt-dlp, the sign-in windows and Listen together.
//!
//! - System: whatever Windows is set to (Settings › Network › Proxy), else the
//!   `HTTPS_PROXY`/`HTTP_PROXY` environment variables, else direct.
//! - Off: always direct.
//! - Custom: `http://host:port`, `https://host:port`, or `socks5://host:port`, optionally `user:pass@`.
//!
//! Streams and the requests that resolve them must leave from the same address (a
//! stream URL is tied to the IP that asked for it), which one setting for everything
//! guarantees. The setting is read once at launch; a change applies after a restart.
//! The mode lives in `<data dir>/proxy`; a custom URL can carry a password, so it's
//! kept in the credential store.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Setting {
    #[default]
    System,
    Off,
    Custom(String),
}

impl Setting {
    pub fn label(&self) -> &'static str {
        match self {
            Setting::System => "Use Windows settings",
            Setting::Off => "No proxy",
            Setting::Custom(_) => "Custom",
        }
    }

    /// The proxy this setting sends traffic through right now, if any.
    pub fn resolve(&self) -> Option<url::Url> {
        match self {
            Setting::Off => None,
            Setting::Custom(u) => parse(u).ok(),
            Setting::System => system(),
        }
    }
}

/// Environment variable that hands the setting to child processes (sign-in windows).
const CHILD_ENV: &str = "YTM_PROXY_CHILD";
const VAULT: &str = "proxy";

static ACTIVE: OnceLock<Setting> = OnceLock::new();

/// Read the saved setting for the main application. The child-only environment
/// variable is deliberately ignored here so a shell or another process cannot
/// override the user's saved proxy configuration when launching the main app.
pub fn init(data_dir: &Path) {
    let setting = match load(data_dir) {
        Setting::Custom(raw) if parse(&raw).is_err() => {
            log::warn!("proxy: saved proxy configuration is invalid; network access is blocked");
            blocked_proxy_setting()
        }
        setting => setting,
    };
    publish(setting);
}

/// Read the parent-to-child handoff used only by the sign-in and challenge windows.
/// A missing or invalid handoff fails closed rather than silently using a direct
/// connection or an arbitrary inherited environment proxy.
pub fn init_child() {
    let setting = match std::env::var(CHILD_ENV) {
        Ok(value) if value == "off" => Setting::Off,
        Ok(value) if value == "system" => Setting::System,
        Ok(value) => match parse(&value) {
            Ok(parsed) => Setting::Custom(parsed.to_string()),
            Err(_) => invalid_child_setting(),
        },
        Err(_) => invalid_child_setting(),
    };
    publish(setting);
}

fn invalid_child_setting() -> Setting {
    log::warn!("proxy: invalid or missing child proxy handoff; network access is blocked");
    blocked_proxy_setting()
}

fn blocked_proxy_setting() -> Setting {
    Setting::Custom("http://127.0.0.1:1".to_owned())
}

fn publish(setting: Setting) {
    if let Some(proxy) = setting.resolve() {
        log::info!("proxy: {} ({})", setting.label(), redact(&proxy));
    }
    let _ = ACTIVE.set(setting);
}

/// The setting in effect for this run.
pub fn active() -> &'static Setting {
    ACTIVE.get_or_init(Setting::default)
}

pub fn load(data_dir: &Path) -> Setting {
    match std::fs::read_to_string(data_dir.join("proxy"))
        .unwrap_or_default()
        .trim()
    {
        "off" => Setting::Off,
        "custom" => crate::vault::get(VAULT, data_dir)
            .and_then(|b| String::from_utf8(b).ok())
            .map_or(Setting::System, Setting::Custom),
        _ => Setting::System,
    }
}

pub fn save(data_dir: &Path, s: &Setting) -> anyhow::Result<()> {
    let mode = match s {
        Setting::System => "system",
        Setting::Off => "off",
        Setting::Custom(u) => {
            parse(u)?;
            crate::vault::set(VAULT, data_dir, u.trim().as_bytes())?;
            "custom"
        }
    };
    if !matches!(s, Setting::Custom(_)) {
        crate::vault::delete(VAULT, data_dir);
    }
    std::fs::write(data_dir.join("proxy"), mode)?;
    Ok(())
}

/// Check a custom proxy URL: scheme, host and port.
pub fn parse(s: &str) -> anyhow::Result<url::Url> {
    let s = s.trim();
    // "host:port" alone means an HTTP proxy, as Windows writes it.
    let full = if s.contains("://") {
        s.to_owned()
    } else {
        format!("http://{s}")
    };
    let u = url::Url::parse(&full)
        .map_err(|_| anyhow::anyhow!("that isn't a proxy address, like http://127.0.0.1:8080"))?;
    anyhow::ensure!(
        matches!(u.scheme(), "http" | "https" | "socks5" | "socks5h"),
        "use an http:// or socks5:// address"
    );
    anyhow::ensure!(
        u.host_str().is_some_and(|h| !h.is_empty()),
        "the address needs a host"
    );
    anyhow::ensure!(
        u.port_or_known_default().is_some_and(|p| p != 0),
        "the address needs a valid port, like :8080"
    );
    anyhow::ensure!(
        u.query().is_none() && u.fragment().is_none() && (u.path().is_empty() || u.path() == "/"),
        "a proxy address must not contain a path, query, or fragment"
    );
    anyhow::ensure!(
        u.password().is_none() || !u.username().is_empty(),
        "a proxy password requires a username"
    );
    anyhow::ensure!(
        !s.chars().any(char::is_whitespace),
        "a proxy address must not contain whitespace"
    );
    Ok(u)
}

/// The URL with any password hidden, for logs and the settings page.
pub fn redact(u: &url::Url) -> String {
    let host = u.host_str().unwrap_or_default();
    let port = u
        .port_or_known_default()
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    let user = match (u.username(), u.password()) {
        ("", _) => String::new(),
        (name, Some(_)) => format!("{}:•••@", percent(name)),
        (name, None) => format!("{}@", percent(name)),
    };
    format!("{}://{user}{host}{port}", u.scheme())
}

/// Route a client through the active setting.
pub fn apply(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    apply_with(b, active())
}

/// Tor gives each SOCKS username a circuit of its own, so a new name is a new exit.
/// 0 = no name (the proxy's own choice).
static CIRCUIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static HTTP: std::sync::RwLock<Option<reqwest::Client>> = std::sync::RwLock::new(None);

/// The client for YouTube Music and its streams. It's rebuilt when `new_circuit`
/// picks another exit: pooled connections would otherwise stay on the old one.
pub fn http() -> reqwest::Client {
    if let Some(c) = HTTP.read().unwrap().as_ref() {
        return c.clone();
    }
    HTTP.write()
        .unwrap()
        .get_or_insert_with(|| build_for(CIRCUIT.load(std::sync::atomic::Ordering::Relaxed)))
        .clone()
}

fn build_for(n: u32) -> reqwest::Client {
    builder_for(n).build().unwrap_or_default()
}

// Separate pool for account-bearing API calls. Never fall back to a client that
// follows redirects if construction fails. Keep the active proxy/circuit.
static AUTH_HTTP: std::sync::Mutex<Option<(u32, reqwest::Client)>> = std::sync::Mutex::new(None);

pub fn authenticated_http() -> anyhow::Result<reqwest::Client> {
    let n = CIRCUIT.load(std::sync::atomic::Ordering::Relaxed);
    let mut slot = AUTH_HTTP.lock().unwrap();
    if let Some((cached, client)) = slot.as_ref() {
        if *cached == n {
            return Ok(client.clone());
        }
    }
    let client = builder_for(n)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    *slot = Some((n, client.clone()));
    Ok(client)
}

fn builder_for(n: u32) -> reqwest::ClientBuilder {
    let b = match (n, active().resolve()) {
        (1.., Some(mut p)) => {
            let _ = p.set_username(&format!("ytm-rs-{n}"));
            let _ = p.set_password(Some("x"));
            reqwest::Proxy::all(p.as_str()).map_or_else(
                |_| apply(reqwest::Client::builder()),
                |p| reqwest::Client::builder().proxy(p),
            )
        }
        _ => apply(reqwest::Client::builder()),
    };
    b.connect_timeout(Duration::from_secs(if active().resolve().is_some() { 15 } else { 5 }))
        .pool_idle_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            if !safe_http_redirect(attempt.previous().last(), attempt.url()) {
                return attempt.error("unsafe HTTP redirect refused");
            }
            attempt.follow()
        }))
        // A server that stops sending mid-response; streams have their own, tighter check.
        .read_timeout(Duration::from_secs(30))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36")
}

// Do not forward requests to credential-bearing URLs or downgrade HTTPS to HTTP.
fn safe_http_redirect(previous: Option<&url::Url>, next: &url::Url) -> bool {
    matches!(next.scheme(), "http" | "https")
        && next.host_str().is_some_and(|h| !h.is_empty())
        && next.username().is_empty()
        && next.password().is_none()
        && !previous.is_some_and(|p| p.scheme() == "https" && next.scheme() != "https")
}

#[cfg(test)]
mod rc1_redirect_tests {
    #[test]
    fn rejects_downgrade_and_embedded_credentials() {
        let https = url::Url::parse("https://example.org/a").unwrap();
        let http = url::Url::parse("http://example.org/a").unwrap();
        let cdn = url::Url::parse("https://cdn.example.org/a").unwrap();
        let credentials = url::Url::parse("https://u:p@example.org/a").unwrap();
        assert!(super::safe_http_redirect(Some(&https), &cdn));
        assert!(super::safe_http_redirect(Some(&http), &https));
        assert!(!super::safe_http_redirect(Some(&https), &http));
        assert!(!super::safe_http_redirect(Some(&https), &credentials));
    }
}

/// Whether the proxy can be asked for another exit: a SOCKS proxy without a sign-in
/// of its own, i.e. Tor (which isolates circuits by username).
pub fn can_switch_exit() -> bool {
    active()
        .resolve()
        .is_some_and(|p| p.scheme().starts_with("socks") && p.username().is_empty())
}

/// Move to an exit where YouTube Music is offered (it isn't where the current one
/// is). Asks for a few circuits at once and keeps the first that works; false when
/// the proxy can't switch or none of them did.
pub async fn new_circuit(available: impl AsyncFn(&reqwest::Client) -> bool) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    const AT_ONCE: u32 = 4;
    const ROUNDS: u32 = 3;
    if !can_switch_exit() {
        return false;
    }
    let base = CIRCUIT.load(Relaxed);
    for round in 0..ROUNDS {
        let tries = (1..=AT_ONCE).map(|i| base + round * AT_ONCE + i).map(|n| {
            let available = &available;
            async move {
                let c = build_for(n);
                anyhow::ensure!(available(&c).await, "no");
                anyhow::Ok((n, c))
            }
        });
        if let Ok(((n, c), _)) = futures_util::future::select_ok(tries.map(Box::pin)).await {
            log::info!("proxy: switched to another exit (circuit {n})");
            CIRCUIT.store(n, Relaxed);
            *HTTP.write().unwrap() = Some(c);
            return true;
        }
    }
    false
}

fn apply_with(b: reqwest::ClientBuilder, s: &Setting) -> reqwest::ClientBuilder {
    match (s, s.resolve()) {
        (_, Some(p)) => match reqwest::Proxy::all(p.as_str()) {
            Ok(proxy) => b.proxy(proxy),
            Err(e) => {
                log::warn!("proxy {}: {e}", redact(&p));
                b
            }
        },
        (Setting::Off, None) => b.no_proxy(),
        // System with nothing set in Windows: reqwest still honours HTTPS_PROXY & co.
        _ => b,
    }
}

/// The child window's intended destination class. Each class gets a different
/// loopback listener, so a Spotify window cannot reuse the Google listener's scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayPurpose {
    Google,
    Spotify,
    Turnstile,
}

#[derive(Clone, Copy)]
struct RelayPorts {
    google: u16,
    spotify: u16,
    turnstile: u16,
}

impl RelayPorts {
    fn for_purpose(self, purpose: RelayPurpose) -> u16 {
        match purpose {
            RelayPurpose::Google => self.google,
            RelayPurpose::Spotify => self.spotify,
            RelayPurpose::Turnstile => self.turnstile,
        }
    }
}

static RELAYS: OnceLock<RelayPorts> = OnceLock::new();

fn proxy_requires_relay(p: &url::Url) -> bool {
    !p.username().is_empty()
        || p.password().is_some()
        || p.scheme().starts_with("socks")
        || p.scheme() == "https"
}

/// Hand the active setting to a child WebView. Credential-bearing proxy URLs are
/// never copied into a child's environment: if the required relay is unavailable,
/// starting that WebView fails closed instead of silently exposing credentials or
/// connecting directly.
pub fn pass_to(cmd: &mut std::process::Command, purpose: RelayPurpose) -> std::io::Result<()> {
    let value = match active() {
        Setting::System => "system".to_owned(),
        Setting::Off => "off".to_owned(),
        Setting::Custom(raw) => {
            let proxy = parse(raw)
                .map_err(|_| std::io::Error::other("the configured proxy address is invalid"))?;
            if proxy_requires_relay(&proxy) {
                let ports = RELAYS.get().ok_or_else(|| {
                    std::io::Error::other(
                        "the scoped sign-in proxy relay could not be started; check the proxy configuration and restart the app",
                    )
                })?;
                format!("http://127.0.0.1:{}", ports.for_purpose(purpose))
            } else {
                proxy.to_string()
            }
        }
    };
    cmd.env(CHILD_ENV, value);
    Ok(())
}

/// Whether the sign-in windows need a local relay. Chromium cannot reliably use
/// authenticated proxies through command-line configuration, and SOCKS/HTTPS proxy
/// credentials must stay in the parent process.
pub fn needs_relay() -> bool {
    matches!(active(), Setting::Custom(_))
        && active().resolve().is_some_and(|p| proxy_requires_relay(&p))
}

const RELAY_MAX_CONNECTIONS: usize = 16;
const RELAY_HEADER_LIMIT: usize = 8192;
const RELAY_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Start three loopback-only HTTP CONNECT relays, each restricted to the HTTPS
/// destinations needed by one child WebView. The listeners intentionally do not
/// accept arbitrary hosts or ports. They are destination-scoped, not authenticated;
/// see the network relay patch notes for that remaining local-process limitation.
pub async fn start_relay() -> anyhow::Result<()> {
    if RELAYS.get().is_some() {
        return Ok(());
    }

    // Bind all listeners before publishing any of them. A partial startup must not
    // leave an apparently usable but incomplete relay configuration behind.
    let google = TcpListener::bind("127.0.0.1:0").await?;
    let spotify = TcpListener::bind("127.0.0.1:0").await?;
    let turnstile = TcpListener::bind("127.0.0.1:0").await?;
    let ports = RelayPorts {
        google: google.local_addr()?.port(),
        spotify: spotify.local_addr()?.port(),
        turnstile: turnstile.local_addr()?.port(),
    };
    RELAYS
        .set(ports)
        .map_err(|_| anyhow::anyhow!("proxy relay was already initialized"))?;

    tokio::spawn(serve_relay(google, RelayPurpose::Google));
    tokio::spawn(serve_relay(spotify, RelayPurpose::Spotify));
    tokio::spawn(serve_relay(turnstile, RelayPurpose::Turnstile));
    log::info!("proxy: purpose-restricted sign-in relays are ready on loopback");
    Ok(())
}

async fn serve_relay(listener: TcpListener, purpose: RelayPurpose) {
    let permits = Arc::new(Semaphore::new(RELAY_MAX_CONNECTIONS));
    loop {
        let (mut client, _) = match listener.accept().await {
            Ok(pair) => pair,
            Err(_) => break,
        };
        let permit = match permits.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let _ = client
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }
        };
        tokio::spawn(async move {
            let _permit = permit;
            if relay_one(&mut client, purpose).await.is_err() {
                // Do not include raw request data or upstream proxy errors in logs.
                log::debug!("proxy relay: a scoped CONNECT request failed");
            }
        });
    }
}

async fn read_connect_head(client: &mut TcpStream) -> anyhow::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(512);
    while !head.ends_with(b"\r\n\r\n") {
        anyhow::ensure!(head.len() < RELAY_HEADER_LIMIT, "oversized CONNECT request");
        head.push(client.read_u8().await?);
    }
    Ok(head)
}

async fn relay_one(client: &mut TcpStream, purpose: RelayPurpose) -> anyhow::Result<()> {
    let head = match tokio::time::timeout(RELAY_HEADER_TIMEOUT, read_connect_head(client)).await {
        Ok(Ok(head)) => head,
        _ => {
            client.write_all(RELAY_BAD_REQUEST).await?;
            anyhow::bail!("invalid or incomplete CONNECT request");
        }
    };
    let (host, port) = match parse_connect_request(&head) {
        Ok(target) => target,
        Err(_) => {
            client.write_all(RELAY_BAD_REQUEST).await?;
            anyhow::bail!("malformed CONNECT request");
        }
    };
    if !relay_destination_allowed(purpose, &host, port) {
        client.write_all(RELAY_FORBIDDEN).await?;
        anyhow::bail!("CONNECT destination is outside this relay's scope");
    }

    let mut upstream = match tokio::time::timeout(RELAY_CONNECT_TIMEOUT, connect(&host, port)).await
    {
        Ok(Ok(stream)) => stream,
        _ => {
            client.write_all(RELAY_BAD_GATEWAY).await?;
            anyhow::bail!("upstream proxy connection failed");
        }
    };
    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    tokio::io::copy_bidirectional(client, &mut upstream).await?;
    Ok(())
}

const RELAY_BAD_REQUEST: &[u8] =
    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const RELAY_FORBIDDEN: &[u8] =
    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const RELAY_BAD_GATEWAY: &[u8] =
    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Parse a strict HTTP CONNECT request. Only the headers emitted by Chromium's
/// ordinary proxy client are accepted; request bodies and hop-by-hop extensions are
/// deliberately not supported.
fn parse_connect_request(head: &[u8]) -> anyhow::Result<(String, u16)> {
    anyhow::ensure!(head.ends_with(b"\r\n\r\n"), "incomplete CONNECT head");
    let text = std::str::from_utf8(head)?;
    let content = &text[..text.len() - 4];
    let mut lines = content.split("\r\n");
    let request = lines.next().unwrap_or_default();
    let mut parts = request.split(' ');
    let method = parts.next().unwrap_or_default();
    let authority = parts.next().unwrap_or_default();
    let version = parts.next().unwrap_or_default();
    anyhow::ensure!(
        method == "CONNECT" && !authority.is_empty() && parts.next().is_none(),
        "only CONNECT is supported"
    );
    anyhow::ensure!(
        version == "HTTP/1.1" || version == "HTTP/1.0",
        "invalid HTTP version"
    );
    let target = parse_connect_authority(authority)?;

    let mut host_seen = false;
    for line in lines {
        anyhow::ensure!(!line.is_empty(), "unexpected empty header");
        anyhow::ensure!(
            !line.starts_with(' ') && !line.starts_with('\t'),
            "folded headers are not accepted"
        );
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("malformed header"))?;
        anyhow::ensure!(
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid header name"
        );
        anyhow::ensure!(
            !value.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f),
            "invalid header value"
        );
        match name.to_ascii_lowercase().as_str() {
            "host" => {
                anyhow::ensure!(!host_seen, "duplicate Host header");
                host_seen = true;
                let header_target = parse_connect_authority(value.trim())?;
                anyhow::ensure!(
                    header_target.0.eq_ignore_ascii_case(&target.0) && header_target.1 == target.1,
                    "Host header does not match CONNECT target"
                );
            }
            "proxy-connection" | "connection" | "user-agent" => {}
            _ => anyhow::bail!("unsupported CONNECT header"),
        }
    }
    anyhow::ensure!(host_seen, "missing Host header");
    Ok(target)
}

/// Parse host:port or [IPv6]:port without lossy last-colon splitting.
fn parse_connect_authority(authority: &str) -> anyhow::Result<(String, u16)> {
    anyhow::ensure!(
        !authority.is_empty()
            && authority.bytes().all(|b| b.is_ascii_graphic())
            && !authority
                .chars()
                .any(|c| matches!(c, '@' | '/' | '\\' | '?' | '#' | '%')),
        "invalid CONNECT authority"
    );
    let (host_part, port_part) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| anyhow::anyhow!("invalid IPv6 authority"))?;
        let rest = &authority[close + 1..];
        let port = rest
            .strip_prefix(':')
            .ok_or_else(|| anyhow::anyhow!("missing CONNECT port"))?;
        (&authority[..=close], port)
    } else {
        let (host, port) = authority
            .rsplit_once(':')
            .ok_or_else(|| anyhow::anyhow!("missing CONNECT port"))?;
        anyhow::ensure!(!host.contains(':'), "IPv6 addresses must use brackets");
        (host, port)
    };
    anyhow::ensure!(
        !host_part.is_empty() && !port_part.is_empty(),
        "invalid authority"
    );
    anyhow::ensure!(
        port_part.bytes().all(|b| b.is_ascii_digit()),
        "invalid port"
    );
    let port = port_part.parse::<u16>()?;
    anyhow::ensure!(port != 0, "invalid port");
    let parsed = url::Url::parse(&format!("https://{authority}/"))?;
    anyhow::ensure!(
        parsed.username().is_empty() && parsed.password().is_none(),
        "userinfo is not allowed"
    );
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("missing host"))?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    anyhow::ensure!(!host.is_empty(), "missing host");
    Ok((host, port))
}

fn domain_or_subdomain(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn relay_destination_allowed(purpose: RelayPurpose, host: &str, port: u16) -> bool {
    if port != 443 || host.is_empty() || host.contains(':') {
        return false;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    match purpose {
        RelayPurpose::Google => [
            "google.com",
            "gstatic.com",
            "googleapis.com",
            "googleusercontent.com",
            "youtube.com",
            "youtube-nocookie.com",
            "ytimg.com",
            "googlevideo.com",
        ]
        .iter()
        .any(|domain| domain_or_subdomain(&host, domain)),
        // Spotify supports email/password plus Google and Apple sign-in, and
        // existing accounts may still have Facebook as a login method. These
        // additional domains are limited to the Spotify relay only.
        RelayPurpose::Spotify => [
            "spotify.com",
            "scdn.co",
            "google.com",
            "gstatic.com",
            "googleapis.com",
            "googleusercontent.com",
            "apple.com",
            "icloud.com",
            "cdn-apple.com",
            "facebook.com",
            "facebook.net",
            "fbcdn.net",
            "fbsbx.com",
        ]
        .iter()
        .any(|domain| domain_or_subdomain(&host, domain)),
        RelayPurpose::Turnstile => {
            host == "lyrics.api.dacubeking.com" || host == "challenges.cloudflare.com"
        }
    }
}

/// A sign-in window's webview. WebView2 follows Windows' proxy by itself, so only a
/// custom proxy, or none at all, needs saying. Proxies that need credentials or a
/// transport Chromium cannot configure are handed off through the scoped relay.
/// `unbound`: no device-bound sessions
/// (see `login::run`).
pub fn webview(b: wry::WebViewBuilder<'_>, unbound: bool) -> wry::WebViewBuilder<'_> {
    #[cfg(windows)]
    {
        use wry::WebViewBuilderExtWindows;
        // wry's own defaults, which these arguments replace.
        const DEFAULT: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";
        let features = if unbound {
            format!("{DEFAULT},DeviceBoundSessions,EnableBoundSessionCredentials")
        } else {
            DEFAULT.to_owned()
        };
        match (active(), active().resolve()) {
            (Setting::Off, _) => {
                return b.with_additional_browser_args(format!("{features} --no-proxy-server"));
            }
            (Setting::Custom(_), Some(p)) => {
                let scheme = if p.scheme().starts_with("socks") {
                    "socks5"
                } else {
                    p.scheme()
                };
                let (host, port) = (
                    p.host_str().unwrap_or_default(),
                    p.port_or_known_default().unwrap_or(8080),
                );
                return b.with_additional_browser_args(format!(
                    "{features} --proxy-server={scheme}://{host}:{port}"
                ));
            }
            _ if unbound => return b.with_additional_browser_args(features),
            _ => {}
        }
    }
    #[cfg(not(windows))]
    let _ = unbound;
    b
}

/// For yt-dlp: `--proxy <url>`, or `--proxy ""` (direct) when the proxy is off.
pub fn ytdlp_args() -> Vec<String> {
    match (active(), active().resolve()) {
        (_, Some(p)) => vec!["--proxy".into(), p.to_string()],
        (Setting::Off, None) => vec!["--proxy".into(), String::new()],
        _ => vec![],
    }
}

/// A bidirectional stream connected to `host:port` through the active proxy. The
/// boxed stream also supports HTTPS proxies, whose TLS layer must remain in place
/// after the CONNECT handshake.
pub trait ProxyIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T> ProxyIo for T where T: AsyncRead + AsyncWrite + Unpin + Send {}
pub type BoxedProxyStream = Box<dyn ProxyIo>;

pub async fn connect(host: &str, port: u16) -> anyhow::Result<BoxedProxyStream> {
    let p = match active() {
        Setting::Off => None,
        Setting::Custom(raw) => Some(parse(raw)?),
        Setting::System => system().or_else(env_proxy),
    };
    let Some(p) = p else {
        return Ok(Box::new(TcpStream::connect((host, port)).await?));
    };
    let ph = p.host_str().unwrap_or_default().to_owned();
    let pp = p.port_or_known_default().unwrap_or(8080);
    let tcp = TcpStream::connect((ph.as_str(), pp)).await?;
    match p.scheme() {
        "socks5" | "socks5h" => {
            let mut stream = tcp;
            socks5(&mut stream, &p, host, port).await?;
            Ok(Box::new(stream))
        }
        "http" => {
            let mut stream = tcp;
            http_connect(&mut stream, &p, host, port).await?;
            Ok(Box::new(stream))
        }
        "https" => {
            let native = tokio_native_tls::native_tls::TlsConnector::builder().build()?;
            let connector = tokio_native_tls::TlsConnector::from(native);
            let mut stream = connector.connect(&ph, tcp).await?;
            http_connect(&mut stream, &p, host, port).await?;
            Ok(Box::new(stream))
        }
        other => anyhow::bail!("unsupported proxy scheme: {other}"),
    }
}

async fn http_connect<S>(s: &mut S, p: &url::Url, host: &str, port: u16) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    anyhow::ensure!(
        !host.is_empty()
            && !host
                .chars()
                .any(|c| matches!(c, '\r' | '\n' | ' ' | '\t' | '@')),
        "invalid CONNECT destination"
    );
    let authority = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if !p.username().is_empty() {
        use base64::Engine;
        let user = percent(p.username());
        let pass = percent(p.password().unwrap_or_default());
        anyhow::ensure!(
            user.len() <= 255 && pass.len() <= 255,
            "proxy credentials are too long"
        );
        req += &format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
        );
    }
    req += "\r\n";
    s.write_all(req.as_bytes()).await?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        anyhow::ensure!(head.len() < 8192, "proxy sent an oversized response");
        head.push(s.read_u8().await?);
    }
    let response = std::str::from_utf8(&head)?;
    let line = response.lines().next().unwrap_or_default();
    let mut fields = line.split_whitespace();
    let version = fields.next().unwrap_or_default();
    anyhow::ensure!(
        version == "HTTP/1.1" || version == "HTTP/1.0",
        "invalid proxy response"
    );
    anyhow::ensure!(
        fields.next() == Some("200"),
        "proxy refused the CONNECT request"
    );
    Ok(())
}

async fn socks5(s: &mut TcpStream, p: &url::Url, host: &str, port: u16) -> anyhow::Result<()> {
    let auth = !p.username().is_empty();
    s.write_all(if auth { &[5, 2, 0, 2] } else { &[5, 1, 0] })
        .await?;
    let mut reply = [0u8; 2];
    s.read_exact(&mut reply).await?;
    match reply {
        [5, 0] => {}
        [5, 2] => {
            let (user, pass) = (
                percent(p.username()),
                percent(p.password().unwrap_or_default()),
            );
            anyhow::ensure!(
                user.len() <= 255 && pass.len() <= 255,
                "SOCKS credentials are too long"
            );
            let mut msg = vec![1, user.len() as u8];
            msg.extend(user.as_bytes());
            msg.push(pass.len() as u8);
            msg.extend(pass.as_bytes());
            s.write_all(&msg).await?;
            s.read_exact(&mut reply).await?;
            anyhow::ensure!(
                reply[1] == 0,
                "the SOCKS proxy rejected the username or password"
            );
        }
        _ => anyhow::bail!("the SOCKS proxy wants a sign-in ytm-rs doesn't support"),
    }
    anyhow::ensure!(
        !host.is_empty() && host.len() <= 255 && port != 0,
        "invalid SOCKS destination"
    );
    let mut req = vec![5, 1, 0, 3, host.len() as u8];
    req.extend(host.as_bytes());
    req.extend(port.to_be_bytes());
    s.write_all(&req).await?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head).await?;
    anyhow::ensure!(
        head[1] == 0,
        "the SOCKS proxy couldn't connect (code {})",
        head[1]
    );
    // Skip the bound address it reports.
    let skip = match head[3] {
        1 => 4,
        4 => 16,
        3 => s.read_u8().await? as usize,
        _ => anyhow::bail!("unexpected SOCKS reply"),
    };
    let mut rest = vec![0u8; skip + 2];
    s.read_exact(&mut rest).await?;
    Ok(())
}

fn percent(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

/// `HTTPS_PROXY`/`HTTP_PROXY`, which reqwest honours by itself; Listen together reads them here.
fn env_proxy() -> Option<url::Url> {
    if matches!(active(), Setting::Off) {
        return None;
    }
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    .and_then(|v| parse(&v).ok())
}

/// The proxy Windows is set to use (Settings › Network › Proxy › Manual), if on.
/// Setup scripts (PAC) aren't read.
pub fn system() -> Option<url::Url> {
    #[cfg(windows)]
    {
        let (enabled, server) = windows_proxy()?;
        if !enabled || server.trim().is_empty() {
            return None;
        }
        // "host:port", or per protocol: "http=h:p;https=h:p;socks=h:p".
        let pick = |key: &str| {
            server
                .split(';')
                .find_map(|part| part.trim().strip_prefix(key).map(str::to_owned))
        };
        let addr = if server.contains('=') {
            pick("https=")
                .or_else(|| pick("http="))
                .map(|a| format!("http://{a}"))
                .or_else(|| pick("socks=").map(|a| format!("socks5://{a}")))?
        } else {
            format!("http://{}", server.trim())
        };
        parse(&addr).ok()
    }
    #[cfg(not(windows))]
    None
}

#[cfg(windows)]
fn windows_proxy() -> Option<(bool, String)> {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::w;
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    // SAFETY: out-buffers sized to what we pass; the strings are static.
    unsafe {
        let mut enabled = 0u32;
        let mut size = 4u32;
        let ok = RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            w!("ProxyEnable"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut enabled as *mut u32 as *mut _),
            Some(&mut size),
        );
        if ok.is_err() {
            return Some((false, String::new()));
        }
        let mut buf = [0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let ok = RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            w!("ProxyServer"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        );
        let server = if ok.is_ok() {
            String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)])
        } else {
            String::new()
        };
        Some((enabled != 0, server))
    }
}

/// Try a setting before saving it: one request through it to YouTube Music.
pub async fn test(s: &Setting) -> anyhow::Result<Duration> {
    if let Setting::Custom(u) = s {
        parse(u)?;
    }
    let http = apply_with(
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(12)),
        s,
    )
    .build()?;
    let t0 = Instant::now();
    if let Err(e) = http
        .get("https://music.youtube.com/generate_204")
        .send()
        .await
        .and_then(|r| r.error_for_status())
    {
        anyhow::bail!(plain(e.without_url(), s.resolve().as_ref()));
    }
    let took = t0.elapsed();
    // Reaching YouTube isn't enough: where the proxy comes out, YouTube Music must be offered.
    if !crate::ytmapi::offered_through(&http).await {
        let tor = s
            .resolve()
            .is_some_and(|p| p.scheme().starts_with("socks") && p.username().is_empty());
        anyhow::ensure!(
            tor,
            "it connects, but YouTube Music isn't available where this proxy comes out. Try a server in another country."
        );
        log::info!(
            "proxy test: this exit isn't offered YouTube Music; the app switches exits by itself"
        );
    }
    Ok(took)
}

/// The usual ways a proxy fails, said plainly.
fn plain(e: reqwest::Error, proxy: Option<&url::Url>) -> String {
    let mut chain = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        chain += &format!(": {s}");
        src = s.source();
    }
    let chain = chain.to_lowercase();
    let at = proxy
        .map(|p| {
            format!(
                "{}:{}",
                p.host_str().unwrap_or_default(),
                p.port_or_known_default().unwrap_or(0)
            )
        })
        .unwrap_or_default();
    if chain.contains("10061") || chain.contains("refused") {
        format!("nothing is answering at {at}. Is the proxy running?")
    } else if e.is_timeout() || chain.contains("timed out") {
        "the proxy didn't answer in time.".to_owned()
    } else if chain.contains("407") || chain.contains("authentication") || chain.contains("auth") {
        "the proxy didn't accept the username or password.".to_owned()
    } else if chain.contains("dns") || chain.contains("resolve") || chain.contains("11001") {
        "couldn't find that proxy's address.".to_owned()
    } else {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_addresses() {
        assert_eq!(
            parse("127.0.0.1:8080").unwrap().as_str(),
            "http://127.0.0.1:8080/"
        );
        assert_eq!(parse("socks5://u:p@10.0.0.2:1080").unwrap().username(), "u");
        assert!(parse("ftp://x:1").is_err());
        assert!(parse("http://").is_err());
        assert!(parse("not a url at all").is_err());
        assert!(parse("http://proxy.example:3128/path").is_err());
        assert!(parse("http://proxy.example:3128?token=secret").is_err());
        assert!(parse("http://:secret@proxy.example:3128").is_err());
        let u = parse("http://me:secret@host:3128").unwrap();
        assert_eq!(redact(&u), "http://me:•••@host:3128");
    }
}

#[cfg(test)]
mod relay_security_tests {
    use super::*;

    #[test]
    fn parses_valid_connect_authorities_including_ipv6() {
        assert_eq!(
            parse_connect_authority("accounts.google.com:443").unwrap(),
            ("accounts.google.com".to_owned(), 443)
        );
        let (host, port) = parse_connect_authority("[2606:4700:4700::1111]:443").unwrap();
        assert!(host.contains(':'));
        assert_eq!(port, 443);
    }

    #[test]
    fn rejects_malformed_connect_authorities() {
        for authority in [
            "accounts.google.com",
            "accounts.google.com:0",
            "accounts.google.com:65536",
            "accounts.google.com:abc",
            "user@accounts.google.com:443",
            "accounts.google.com:443/path",
            "accounts.google.com:443?x=1",
            "2001:db8::1:443",
            "[2001:db8::1]",
            "[2001:db8::1]:nope",
        ] {
            assert!(
                parse_connect_authority(authority).is_err(),
                "accepted {authority}"
            );
        }
    }

    #[test]
    fn accepts_only_well_formed_connect_headers() {
        let request = b"CONNECT accounts.google.com:443 HTTP/1.1\r\nHost: accounts.google.com:443\r\nProxy-Connection: Keep-Alive\r\nUser-Agent: test\r\n\r\n";
        assert_eq!(
            parse_connect_request(request).unwrap(),
            ("accounts.google.com".to_owned(), 443)
        );

        let mismatch =
            b"CONNECT accounts.google.com:443 HTTP/1.1\r\nHost: attacker.example:443\r\n\r\n";
        let unexpected = b"CONNECT accounts.google.com:443 HTTP/1.1\r\nHost: accounts.google.com:443\r\nX-Forwarded-For: 127.0.0.1\r\n\r\n";
        let get = b"GET https://accounts.google.com/ HTTP/1.1\r\nHost: accounts.google.com\r\n\r\n";
        assert!(parse_connect_request(mismatch).is_err());
        assert!(parse_connect_request(unexpected).is_err());
        assert!(parse_connect_request(get).is_err());
    }

    #[test]
    fn relay_destination_scopes_do_not_match_lookalike_domains() {
        assert!(relay_destination_allowed(
            RelayPurpose::Google,
            "accounts.google.com",
            443
        ));
        assert!(relay_destination_allowed(
            RelayPurpose::Google,
            "fonts.gstatic.com",
            443
        ));
        assert!(!relay_destination_allowed(
            RelayPurpose::Google,
            "evilgoogle.com",
            443
        ));
        assert!(!relay_destination_allowed(
            RelayPurpose::Google,
            "accounts.google.com.evil.example",
            443
        ));
        assert!(!relay_destination_allowed(
            RelayPurpose::Google,
            "accounts.google.com",
            80
        ));

        assert!(relay_destination_allowed(
            RelayPurpose::Spotify,
            "open.spotify.com",
            443
        ));
        assert!(relay_destination_allowed(
            RelayPurpose::Spotify,
            "encore.scdn.co",
            443
        ));
        assert!(relay_destination_allowed(
            RelayPurpose::Spotify,
            "accounts.google.com",
            443
        ));
        assert!(relay_destination_allowed(
            RelayPurpose::Spotify,
            "appleid.apple.com",
            443
        ));
        assert!(relay_destination_allowed(
            RelayPurpose::Spotify,
            "www.facebook.com",
            443
        ));
        assert!(!relay_destination_allowed(
            RelayPurpose::Spotify,
            "example.com",
            443
        ));

        assert!(relay_destination_allowed(
            RelayPurpose::Turnstile,
            "lyrics.api.dacubeking.com",
            443
        ));
        assert!(relay_destination_allowed(
            RelayPurpose::Turnstile,
            "challenges.cloudflare.com",
            443
        ));
        assert!(!relay_destination_allowed(
            RelayPurpose::Turnstile,
            "example.cloudflare.com",
            443
        ));
    }

    #[test]
    fn credentialed_socks_and_https_proxies_require_the_relay() {
        assert!(proxy_requires_relay(
            &parse("http://user:pass@proxy.example:8080").unwrap()
        ));
        assert!(proxy_requires_relay(
            &parse("socks5://proxy.example:1080").unwrap()
        ));
        assert!(proxy_requires_relay(
            &parse("https://proxy.example:8443").unwrap()
        ));
        assert!(!proxy_requires_relay(
            &parse("http://proxy.example:8080").unwrap()
        ));
    }
}
