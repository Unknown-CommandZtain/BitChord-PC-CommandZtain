//! Copy FLAC/ALAC from supported manifests; never transcode lossy audio to lossless.
use anyhow::{Context, ensure};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

pub struct Audio {
    pub bytes: Vec<u8>,
    pub codec: String,
    pub hint: &'static str,
    pub rate: Option<u32>,
    pub bits: Option<u32>,
    pub channels: Option<u8>,
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn tool(name: &str) -> PathBuf {
    let filename = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name(&filename);
        if sibling.is_file() {
            return sibling;
        }
    }
    filename.into()
}
fn command(name: &str) -> Command {
    let mut c = Command::new(tool(name));
    c.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000);
    }
    c
}
// Only fixed diagnostic labels leave the helper; URLs, headers and tokens do not.
fn error_categories(stderr: &str) -> String {
    let text = stderr.to_ascii_lowercase();
    let rules = [
        ("403", "HTTP 403 Forbidden"),
        ("401", "HTTP 401 Unauthorized"),
        ("404", "HTTP 404 Not Found"),
        ("429", "HTTP 429 rate limited"),
        ("not on whitelist", "protocol blocked by whitelist"),
        ("protocol not found", "protocol unavailable in FFmpeg build"),
        (
            "invalid data found",
            "input is not recognized as playable media",
        ),
        ("invalid argument", "invalid input or helper argument"),
        ("unrecognized option", "helper does not recognize an option"),
        ("option not found", "helper option unavailable"),
        ("connection refused", "connection refused"),
        ("timed out", "network timeout"),
        ("resolve hostname", "DNS resolution failed"),
        ("certificate", "TLS certificate error"),
        ("tls", "TLS-related diagnostic"),
        ("extension", "segment filename/extension restriction"),
        ("encrypted", "encrypted-media diagnostic"),
        (
            "error when loading first segment",
            "first media segment could not be loaded",
        ),
        (
            "failed to open segment",
            "media segment could not be opened",
        ),
        ("moov atom not found", "MP4 initialization metadata missing"),
        (
            "could not write header",
            "output container header could not be written",
        ),
        ("permission denied", "permission denied"),
    ];
    let labels: Vec<&str> = rules
        .iter()
        .filter(|(needle, _)| text.contains(*needle))
        .map(|(_, label)| *label)
        .collect();
    if labels.is_empty() {
        "unclassified helper error (raw output withheld)".into()
    } else {
        labels.join("; ")
    }
}
// Best-effort redaction for FFprobe's diagnostic text. The exact input is
// removed first, followed by every HTTP(S) URL and header/credential lines.
fn error_excerpt(stderr: &str, input: &str) -> String {
    let mut text = if input.is_empty() {
        stderr.to_owned()
    } else {
        stderr.replace(input, "[stream URL]")
    };
    for prefix in ["https://", "http://", "data:"] {
        while let Some(start) = text.find(prefix) {
            let end = text[start..]
                .find(|c: char| c.is_whitespace() || c == '\'' || c == '"' || c == '<' || c == '>')
                .map(|i| start + i)
                .unwrap_or(text.len());
            text.replace_range(start..end, "[URL]");
        }
    }
    text.lines()
        .take(12)
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if [
                "authorization",
                "cookie",
                "token=",
                "signature=",
                "secret=",
                "password",
                "api_key",
                "api-key",
            ]
            .iter()
            .any(|word| lower.contains(word))
            {
                "[credential-bearing line removed]".to_owned()
            } else {
                line.chars()
                    .filter(|c| !c.is_control())
                    .take(300)
                    .collect::<String>()
            }
        })
        .collect::<Vec<_>>()
        .join(" | ")
}
async fn run(
    mut cmd: Command,
    output: &Path,
    max: u64,
    stage: &str,
    input: &str,
) -> anyhow::Result<()> {
    let errors = output.with_extension("stderr");
    cmd.stderr(std::fs::File::create(&errors)?);
    log::info!("manifest: starting {stage}");
    let mut child = Process(cmd.spawn().with_context(|| {
        format!("cannot start {stage}; put FFmpeg and FFprobe beside the app or on PATH")
    })?);
    let start = Instant::now();
    loop {
        ensure!(
            start.elapsed() < Duration::from_secs(35),
            "{stage} timed out"
        );
        ensure!(
            std::fs::metadata(output).map(|m| m.len()).unwrap_or(0) <= max,
            "{stage} output exceeded size limit"
        );
        ensure!(
            std::fs::metadata(&errors).map(|m| m.len()).unwrap_or(0) <= 1024 * 1024,
            "{stage} error output exceeded size limit"
        );
        if let Some(status) = child.0.try_wait()? {
            if !status.success() {
                use std::io::Read;
                let mut raw = Vec::new();
                std::fs::File::open(&errors)?
                    .take(65536)
                    .read_to_end(&mut raw)?;
                let stderr = String::from_utf8_lossy(&raw);
                anyhow::bail!(
                    "{stage} failed (exit {:?}): {}; details: {}",
                    status.code(),
                    error_categories(&stderr),
                    error_excerpt(&stderr, input)
                );
            }
            ensure!(
                std::fs::metadata(output)?.len() <= max,
                "{stage} output exceeded size limit"
            );
            log::info!(
                "manifest: {stage} completed in {:.1}s",
                start.elapsed().as_secs_f32()
            );
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn number(v: &Value, key: &str) -> Option<u32> {
    v.get(key)
        .and_then(|n| n.as_u64().or_else(|| n.as_str()?.parse().ok()))
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
}
fn choose(v: &Value) -> anyhow::Result<&Value> {
    v["streams"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .filter(|s| matches!(s["codec_name"].as_str(), Some("flac" | "alac")))
                .max_by_key(|s| {
                    (
                        number(s, "bits_per_raw_sample").unwrap_or(0),
                        number(s, "sample_rate").unwrap_or(0),
                    )
                })
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "manifest has no supported FLAC/ALAC audio; refusing to label other codecs lossless"
            )
        })
}
fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
/// Preserve the HTTP origin when FFmpeg receives XML through stdin.
fn prepare_mpd(xml: &str, final_url: &str) -> anyhow::Result<String> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|_| anyhow::anyhow!("DASH response is not valid XML"))?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("MPD"),
        "DASH response is not an MPD document"
    );
    ensure!(
        root.children().any(|n| n.has_tag_name("Period")),
        "DASH manifest has no Period"
    );
    ensure!(
        root.attribute("type") != Some("dynamic"),
        "live DASH manifests are not supported by this file playback path"
    );
    ensure!(
        !root
            .descendants()
            .any(|n| n.has_tag_name("ContentProtection")),
        "protected DASH is not supported"
    );
    let base =
        url::Url::parse(final_url).map_err(|_| anyhow::anyhow!("invalid manifest response URL"))?;
    ensure!(
        matches!(base.scheme(), "http" | "https"),
        "manifest response must use HTTP(S)"
    );
    for node in root.descendants().filter(|n| n.is_element()) {
        for attr in node.attributes() {
            ensure!(
                attr.namespace() != Some("http://www.w3.org/1999/xlink"),
                "external DASH XLink references are not supported"
            );
            if matches!(
                attr.name(),
                "media" | "initialization" | "sourceURL" | "href"
            ) {
                let u = base
                    .join(attr.value())
                    .map_err(|_| anyhow::anyhow!("invalid DASH segment address"))?;
                ensure!(
                    matches!(u.scheme(), "http" | "https"),
                    "non-HTTP DASH segment address rejected"
                );
            }
        }
        if node.has_tag_name("BaseURL") {
            let u = base
                .join(node.text().unwrap_or("").trim())
                .map_err(|_| anyhow::anyhow!("invalid DASH base address"))?;
            ensure!(
                matches!(u.scheme(), "http" | "https"),
                "non-HTTP DASH base address rejected"
            );
        }
    }
    let mut edits = Vec::new();
    for node in root.children().filter(|n| n.has_tag_name("BaseURL")) {
        let absolute = base
            .join(node.text().unwrap_or("").trim())
            .map_err(|_| anyhow::anyhow!("invalid root DASH base address"))?;
        edits.push((
            node.range(),
            format!("<BaseURL>{}</BaseURL>", xml_text(absolute.as_str())),
        ));
    }
    let mut result = xml.to_owned();
    if edits.is_empty() {
        // The HTTP directory supplies the base for relative segment references.
        let directory = base.join(".")?;
        let start = root.range().start;
        let mut quote = None;
        let end = xml[start..]
            .char_indices()
            .find_map(|(i, c)| {
                if let Some(q) = quote {
                    if c == q {
                        quote = None;
                    }
                } else if c == '\'' || c == '"' {
                    quote = Some(c);
                } else if c == '>' {
                    return Some(start + i + 1);
                }
                None
            })
            .ok_or_else(|| anyhow::anyhow!("invalid MPD opening element"))?;
        result.insert_str(
            end,
            &format!("<BaseURL>{}</BaseURL>", xml_text(directory.as_str())),
        );
    } else {
        for (range, value) in edits.into_iter().rev() {
            result.replace_range(range, &value);
        }
    }
    Ok(result)
}

static TASKS: std::sync::Mutex<std::collections::BTreeMap<u64, &'static str>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
struct Progress(u64);
impl Progress {
    fn set(&self, stage: &'static str) {
        if let Ok(mut tasks) = TASKS.lock() {
            tasks.insert(self.0, stage);
        }
    }
}
impl Drop for Progress {
    fn drop(&mut self) {
        if let Ok(mut tasks) = TASKS.lock() {
            tasks.remove(&self.0);
        }
    }
}
pub fn progress() -> String {
    TASKS
        .lock()
        .ok()
        .map(|tasks| {
            if tasks.is_empty() {
                "No active manifest tasks".into()
            } else {
                tasks.values().copied().collect::<Vec<_>>().join(" · ")
            }
        })
        .unwrap_or_else(|| "Status unavailable".into())
}
pub fn helper_status() -> String {
    let found = |name: &str| {
        let path = tool(name);
        path.is_file()
            || std::env::var_os("PATH").is_some_and(|value| {
                std::env::split_paths(&value).any(|dir| dir.join(&path).is_file())
            })
    };
    format!(
        "FFmpeg: {} · FFprobe: {} (file check only)",
        if found("ffmpeg") { "found" } else { "missing" },
        if found("ffprobe") { "found" } else { "missing" }
    )
}

pub async fn fetch(http: &reqwest::Client, input: &str, dash: bool) -> anyhow::Result<Audio> {
    let _permit = crate::audio_fetch::WHOLE_AUDIO.acquire().await?;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let task_id = NEXT.fetch_add(1, Ordering::Relaxed);
    let progress = Progress(task_id);
    progress.set("Preparing manifest");
    let dir = std::env::temp_dir().join(format!(
        "commandztain-manifest-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir)?;
    let temp = Temp(dir);
    let snapshot = temp.0.join("manifest.mpd");
    if dash {
        progress.set("Fetching DASH manifest");
        log::info!("manifest: fetching DASH through app HTTP client");
        let mut response = http
            .get(input)
            .timeout(Duration::from_secs(15))
            .header("User-Agent", crate::hires::USER_AGENT)
            .send()
            .await
            .map_err(|_| {
                anyhow::anyhow!("DASH HTTP request failed (network/TLS/timeout; URL omitted)")
            })?;
        let status = response.status();
        ensure!(status.is_success(), "DASH HTTP response: {status}");
        let final_url = response.url().to_string();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow::anyhow!("DASH response body was incomplete or unreadable"))?
        {
            ensure!(
                bytes.len() + chunk.len() <= 2 * 1024 * 1024,
                "DASH manifest exceeds 2 MiB limit"
            );
            bytes.extend_from_slice(&chunk);
        }
        ensure!(!bytes.is_empty(), "DASH response body is empty");
        progress.set("Validating DASH manifest");
        let xml = std::str::from_utf8(&bytes)
            .map_err(|_| anyhow::anyhow!("DASH response is not UTF-8 XML"))?;
        let prepared = prepare_mpd(xml, &final_url)?;
        std::fs::write(&snapshot, prepared)?;
        log::info!(
            "manifest: DASH HTTP {status}, {} bytes validated; using stdin snapshot",
            bytes.len()
        );
    }
    let media_input = if dash { "pipe:0" } else { input };
    let protocols = if dash {
        "pipe,http,https,tcp,tls"
    } else {
        "http,https,tcp,tls"
    };
    let probe = temp.0.join("probe.json");
    progress.set("Inspecting audio streams");
    let mut cmd = command("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-rw_timeout",
        "10000000",
        "-protocol_whitelist",
        protocols,
    ]);
    if !dash {
        cmd.args(["-user_agent", crate::hires::USER_AGENT]);
    }
    if dash {
        cmd.args(["-f", "dash"])
            .stdin(std::fs::File::open(&snapshot)?);
    }
    cmd.args(["-show_streams", "-of", "json", media_input]);
    cmd.stdout(std::fs::File::create(&probe)?);
    run(
        cmd,
        &probe,
        1024 * 1024,
        "FFprobe manifest inspection",
        input,
    )
    .await?;
    let value: Value = serde_json::from_slice(&std::fs::read(&probe)?)?;
    let stream = choose(&value)?;
    let codec = stream["codec_name"].as_str().unwrap().to_owned();
    let index = stream["index"]
        .as_u64()
        .context("manifest stream index missing")?;
    let (hint, mux) = if codec == "flac" {
        ("flac", "flac")
    } else {
        ("m4a", "ipod")
    };
    let output = temp.0.join(format!("audio.{hint}"));
    let mut cmd = command("ffmpeg");
    progress.set("Preparing lossless audio");
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-y",
        "-rw_timeout",
        "10000000",
        "-protocol_whitelist",
        protocols,
    ]);
    if !dash {
        cmd.args(["-user_agent", crate::hires::USER_AGENT]);
    }
    if dash {
        cmd.args(["-f", "dash"])
            .stdin(std::fs::File::open(&snapshot)?);
    }
    cmd.args([
        "-i",
        media_input,
        "-map",
        &format!("0:{index}"),
        "-c:a",
        "copy",
        "-vn",
        "-sn",
        "-dn",
        "-map_metadata",
        "-1",
        "-f",
        mux,
    ]);
    cmd.arg(&output).stdout(Stdio::null());
    run(
        cmd,
        &output,
        256 * 1024 * 1024,
        "FFmpeg lossless stream copy",
        input,
    )
    .await?;
    let bytes = std::fs::read(output)?;
    ensure!(!bytes.is_empty(), "manifest produced no audio");
    Ok(Audio {
        bytes,
        codec,
        hint,
        rate: number(stream, "sample_rate"),
        bits: number(stream, "bits_per_raw_sample").or_else(|| number(stream, "bits_per_sample")),
        channels: number(stream, "channels").and_then(|n| u8::try_from(n).ok()),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dash_snapshot_preserves_remote_base_and_rejects_invalid_inputs() {
        let url = "https://example.org/path/song.mpd?token=private";
        let simple = prepare_mpd("<MPD><Period/></MPD>", url).unwrap();
        assert!(simple.contains("<BaseURL>https://example.org/path/</BaseURL>"));
        let relative = prepare_mpd(
            "<MPD><BaseURL>../audio/?a=1&amp;b=2</BaseURL><Period/></MPD>",
            url,
        )
        .unwrap();
        assert!(relative.contains("https://example.org/audio/?a=1&amp;b=2"));
        assert!(prepare_mpd("<html/>", url).is_err());
        assert!(prepare_mpd("<MPD type='dynamic'/>", url).is_err());
        assert!(prepare_mpd("<MPD><Period><ContentProtection/></Period></MPD>", url).is_err());
        assert!(
            prepare_mpd(
                "<MPD><Period><BaseURL>file:///secret</BaseURL></Period></MPD>",
                url
            )
            .is_err()
        );
    }
    #[test]
    fn error_excerpt_preserves_reason_but_removes_urls_and_headers() {
        let input = "https://private.example/file?token=SECRET";
        let error = format!(
            "Error opening {input}: End of file\nsegment https://cdn.example/secret\nAuthorization: Bearer SECRET"
        );
        let shown = error_excerpt(&error, input);
        assert!(shown.contains("End of file"));
        assert!(!shown.contains("SECRET"));
        assert!(!shown.contains("cdn.example"));
        assert!(shown.contains("credential-bearing line removed"));
    }
    #[test]
    fn diagnostic_categories_do_not_expose_secrets() {
        let result = error_categories(
            "Server returned 403 Forbidden https://private.example/secret?token=abc",
        );
        assert_eq!(result, "HTTP 403 Forbidden");
        assert!(!result.contains("secret"));
        assert_eq!(
            error_categories("Protocol 'crypto' not on whitelist"),
            "protocol blocked by whitelist"
        );
    }
    #[test]
    fn rejects_lossy_and_selects_lossless() {
        assert!(choose(&serde_json::json!({"streams":[{"codec_name":"aac"}]})).is_err());
        let v = serde_json::json!({"streams":[{"codec_name":"aac"},{"codec_name":"flac","sample_rate":"96000","bits_per_raw_sample":"24"}]});
        let s = choose(&v).unwrap();
        assert_eq!(number(s, "sample_rate"), Some(96000));
        assert_eq!(number(s, "bits_per_raw_sample"), Some(24));
    }
}
