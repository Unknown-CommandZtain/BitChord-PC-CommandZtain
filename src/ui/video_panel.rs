use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    num::NonZeroIsize,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::Duration,
};

use raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use wry::{
    Rect, WebView, WebViewBuilder,
    dpi::{LogicalPosition, LogicalSize},
};

const HTML: &str = include_str!("video_player.html");

struct Parent(NonZeroIsize);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(self.0));
        // The HWND belongs to eframe and outlives this child webview.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

struct Server {
    address: SocketAddr,
    running: Arc<AtomicBool>,
}

impl Server {
    fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;

        let running = Arc::new(AtomicBool::new(true));
        let flag = running.clone();

        std::thread::spawn(move || {
            while flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut request = [0u8; 1024];
                        let _ = stream.read(&mut request);

                        let response = format!(
                            "HTTP/1.1 200 OK\r\n\
                             Content-Type: text/html; charset=utf-8\r\n\
                             Content-Length: {}\r\n\
                             Referrer-Policy: strict-origin-when-cross-origin\r\n\
                             Cache-Control: no-store\r\n\
                             Connection: close\r\n\r\n",
                            HTML.len()
                        );

                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.write_all(HTML.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(40));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self { address, running })
    }

    fn url(&self, id: &str) -> String {
        format!("http://{}/?v={}", self.address, id)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
    }
}

pub struct Panel {
    parent: Option<NonZeroIsize>,
    webview: Option<WebView>,
    // Retained after construction so the explicit WebView2 data directory stays in use.
    web_context: Option<wry::WebContext>,
    server: Option<Server>,
    selected_id: String,
    visible: bool,

    // COMMANDZTAIN_LG21_WEBVIEW_LIFECYCLE
    playback_requested: bool,
    inactive_since: Option<std::time::Instant>,
    started: Arc<AtomicBool>,
    fullscreen_request: Arc<AtomicI32>,
    ended: Arc<AtomicBool>,
    state: Arc<AtomicI32>,
    // COMMANDZTAIN_KNOWN_RESTRICTED_IDS_V1: session-scoped, IFrame-confirmed only.
    restricted_ids: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    repaint: egui::Context,
    // Queue snapshot also lives in the browser so it can advance without egui frames.
    autoplay_config: String,
    autoplay_key: Option<(Vec<String>, Option<usize>, bool)>,
    auto_next: Arc<std::sync::Mutex<Option<(usize, String)>>>,
    // COMMANDZTAIN_NATIVE_WAKE_V3: wake background event processing while autoplay is active.
    wake_for_autoplay: Arc<AtomicBool>,
}

impl Panel {
    pub fn new(hwnd: Option<isize>, repaint: egui::Context) -> Self {
        let wake_for_autoplay = Arc::new(AtomicBool::new(false));
        let weak_flag = Arc::downgrade(&wake_for_autoplay);
        let wake_ctx = repaint.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(350));
                let Some(flag) = weak_flag.upgrade() else {
                    break;
                };
                if flag.load(Ordering::Acquire) {
                    wake_ctx.request_repaint();
                }
            }
        });
        Self {
            parent: hwnd.and_then(NonZeroIsize::new),
            webview: None,
            web_context: None,
            server: None,
            selected_id: "M7lc1UVf-VE".into(),
            visible: false,
            playback_requested: false,
            inactive_since: None,
            started: Arc::new(AtomicBool::new(false)),
            fullscreen_request: Arc::new(AtomicI32::new(-1)),
            ended: Arc::new(AtomicBool::new(false)),
            state: Arc::new(AtomicI32::new(-1)),
            restricted_ids: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            repaint,
            autoplay_config:
                "window.__czQueue=[];window.__czQueueIndex=-1;window.__czAutoplay=false;".into(),
            autoplay_key: None,
            auto_next: Arc::new(std::sync::Mutex::new(None)),
            wake_for_autoplay,
        }
    }

    pub fn select(&mut self, id: &str) -> Result<(), String> {
        let valid = id.len() == 11
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');

        if !valid {
            return Err("Enter a valid 11-character YouTube video ID".into());
        }

        self.selected_id = id.to_owned();
        self.ended.store(false, Ordering::Release);
        self.state.store(-1, Ordering::Release);
        if let Ok(mut pending) = self.auto_next.lock() {
            *pending = None;
        }

        if let (Some(view), Some(server)) = (&self.webview, &self.server) {
            let fallback_url = format!("{}&autoplay=1", server.url(id));
            let script = format!(
                "if (typeof player !== 'undefined' && player && ready) {{ player.loadVideoById({id:?}); }} else {{ location.replace({fallback_url:?}); }}"
            );
            view.evaluate_script(&script).map_err(|e| e.to_string())?;
        }

        // COMMANDZTAIN_VIDEO_AUDIO_HANDOFF_V1
        // A restricted embed can fail before onStateChange(PLAYING).
        // Pause the previous song when a video selection is accepted, not only
        // after the video starts. The audio engine is untouched otherwise.
        self.playback_requested = true;
        self.inactive_since = None;

        self.started.store(true, Ordering::Release);
        self.repaint.request_repaint();
        Ok(())
    }

    pub fn take_fullscreen_request(&self) -> Option<bool> {
        match self.fullscreen_request.swap(-1, Ordering::AcqRel) {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    pub fn take_play_request(&self) -> bool {
        self.started.swap(false, Ordering::AcqRel)
    }

    pub fn take_end_request(&self) -> bool {
        self.ended.swap(false, Ordering::AcqRel)
    }

    // COMMANDZTAIN_WEBVIEW_AUTONEXT_V2: send a safe queue snapshot to WebView2.
    // This is updated whenever the queue, current position, or Autoplay changes.
    // The embedded player can use this snapshot when egui isn't drawing frames.
    pub fn sync_autoplay_queue(
        &mut self,
        queue: &[crate::model::Track],
        pos: Option<usize>,
        enabled: bool,
    ) {
        self.wake_for_autoplay
            .store(enabled && pos.is_some(), Ordering::Release);
        let ids: Vec<String> = queue
            .iter()
            .map(|track| {
                let id = track.id.as_str();
                if id.len() == 11
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    id.to_owned()
                } else {
                    String::new() // keep indices aligned; never inject arbitrary values
                }
            })
            .collect();
        let pos = pos.filter(|i| *i < ids.len());
        let key = (ids.clone(), pos, enabled);
        if self.autoplay_key.as_ref() == Some(&key) {
            return;
        }
        // Only validated ASCII YouTube IDs (and empty placeholders) reach JS.
        let quoted_ids = ids
            .iter()
            .map(|id| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(",");
        self.autoplay_config = format!(
            "window.__czQueue=[{quoted_ids}];window.__czQueueIndex={};window.__czAutoplay={enabled};",
            pos.map_or(-1_i32, |i| i as i32)
        );
        self.autoplay_key = Some(key);
        if let Some(view) = &self.webview {
            let _ = view.evaluate_script(&self.autoplay_config);
        }
    }

    /// Receive the final browser-side advancement even if several videos passed
    /// while the native app was not painting any UI frames.
    pub fn take_auto_next(&self) -> Option<(usize, String)> {
        self.auto_next.lock().ok()?.take()
    }

    /// Update bookkeeping only. The browser has ALREADY loaded this video.
    pub fn confirm_auto_next(&mut self, id: &str) {
        self.selected_id = id.to_owned();
        self.ended.store(false, Ordering::Release);
    }

    pub fn is_restricted(&self, id: &str) -> bool {
        self.restricted_ids.lock().is_ok_and(|set| set.contains(id))
    }

    pub fn state(&self) -> i32 {
        self.state.load(Ordering::Acquire)
    }

    pub fn command(&self, js: &str) {
        if let Some(view) = &self.webview {
            let _ = view.evaluate_script(js);
        }
    }

    pub fn pause_for_music(&self) {
        self.command("if (typeof player !== 'undefined' && player) player.pauseVideo();");
    }

    fn restore_host_focus(&self) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

        let Some(parent) = self.parent else {
            return;
        };

        let hwnd = HWND(parent.get() as *mut std::ffi::c_void);

        // Only restore focus while CommandZtain is foreground.
        // Never activate the app over another application.
        unsafe {
            if GetForegroundWindow() == hwnd {
                let _ = SetFocus(Some(hwnd));
            }
        }
    }

    pub fn give_focus_to_app(&self) {
        if let Some(view) = &self.webview {
            let _ = view.focus_parent();
        }
    }

    pub fn hide(&mut self) {
        if self.visible {
            if let Some(view) = &self.webview {
                let _ = view.focus_parent();
                let _ = view.set_visible(false);
            }
            self.visible = false;
            self.restore_host_focus();
        }
    }

    pub fn show(&mut self, rect: egui::Rect) -> Result<(), String> {
        // Drawing an inactive panel must never
        // initialize a browser or autoplay a video.
        if !self.playback_requested {
            self.hide();
            return Ok(());
        }

        let bounds = Rect {
            position: LogicalPosition::new(rect.left() as f64, rect.top() as f64).into(),
            size: LogicalSize::new(rect.width().max(1.0) as f64, rect.height().max(1.0) as f64)
                .into(),
        };

        if self.server.is_none() {
            self.server = Some(Server::start()?);
        }

        let url = format!(
            "{}&autoplay=1",
            self.server.as_ref().unwrap().url(&self.selected_id)
        );

        if self.webview.is_none() {
            let parent = Parent(self.parent.ok_or("Missing native window handle")?);
            let state = self.state.clone();
            let started = self.started.clone();
            let fullscreen_request = self.fullscreen_request.clone();
            let ended = self.ended.clone();
            let ctx = self.repaint.clone();
            let restricted_ids = self.restricted_ids.clone();
            let auto_next = self.auto_next.clone();

            // COMMANDZTAIN_WEBVIEW2_WRITABLE_PROFILE_V1
            // When installed by MSI, the EXE is often in protected Program Files.
            // WebView2 must not try to create its browser data beside the EXE.
            // crate::data_dir() also respects portable.txt and YTM_DATA_DIR.
            let profile_dir = crate::data_dir().join("video-webview2");
            std::fs::create_dir_all(&profile_dir).map_err(|e| {
                format!(
                    "Cannot create WebView2 profile directory {}: {e}",
                    profile_dir.display()
                )
            })?;
            let mut context = wry::WebContext::new(Some(profile_dir.clone()));
            let view = WebViewBuilder::new_with_web_context(&mut context)
                .with_url(url)
                .with_bounds(bounds)
                .with_focused(false)
                .with_initialization_script(self.autoplay_config.clone())
                .with_ipc_handler(move |request| {
                    if let Some(id) = request.body().strip_prefix("restricted-video:") {
                        if id.len() == 11
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                        {
                            if let Ok(mut ids) = restricted_ids.lock() {
                                ids.insert(id.to_owned());
                            }
                            ctx.request_repaint();
                        }
                        return;
                    }
                    // COMMANDZTAIN_OPEN_FAILED_VIDEO_V1
                    if let Some(id) = request.body().strip_prefix("open-youtube:") {
                        let valid = id.len() == 11
                            && id
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
                        if valid {
                            use windows::Win32::UI::Shell::ShellExecuteW;
                            use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
                            use windows::core::{HSTRING, w};
                            let url = format!("https://www.youtube.com/watch?v={id}");
                            unsafe {
                                let _ = ShellExecuteW(
                                    None,
                                    w!("open"),
                                    &HSTRING::from(url),
                                    None,
                                    None,
                                    SW_SHOWNORMAL,
                                );
                            }
                        }
                        return;
                    }
                    if let Some(data) = request.body().strip_prefix("autonext:") {
                        if let Some((index, id)) = data.split_once(':') {
                            if let Ok(index) = index.parse::<usize>() {
                                if id.len() == 11
                                    && id.bytes().all(|b| {
                                        b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
                                    })
                                {
                                    if let Ok(mut pending) = auto_next.lock() {
                                        *pending = Some((index, id.to_owned()));
                                    }
                                    ctx.request_repaint();
                                }
                            }
                        }
                        return;
                    }
                    if request.body() == "autonext-hook:ready" {
                        log::info!("Video background autoplay hook installed in WebView2");
                        return;
                    }
                    if let Some(value) = request.body().strip_prefix("fullscreen:") {
                        if let Ok(value) = value.parse::<i32>() {
                            if value == 0 || value == 1 {
                                fullscreen_request.store(value, Ordering::Release);
                                ctx.request_repaint();
                            }
                        }
                        return;
                    }
                    if let Some(value) = request.body().strip_prefix("state:")
                        && let Ok(value) = value.parse::<i32>()
                    {
                        state.store(value, Ordering::Release);

                        if value == 1 {
                            started.store(true, Ordering::Release);
                        }

                        if value == 0 {
                            ended.store(true, Ordering::Release);
                        }

                        ctx.request_repaint();
                    }
                })
                .build_as_child(&parent)
                .map_err(|e| {
                    format!(
                        "WebView2 could not start using {}: {e}",
                        profile_dir.display()
                    )
                })?;

            // WebView must drop before its context (field declaration order).
            self.webview = Some(view);
            self.web_context = Some(context);

            log::info!("LG2.1: Video WebView2 initialized on demand");
        }

        if let Some(view) = &self.webview {
            view.set_bounds(bounds).map_err(|e| e.to_string())?;
            if !self.visible {
                view.set_visible(true).map_err(|e| e.to_string())?;

                // Return keyboard focus to CommandZtain.
                // Users can still click the video to interact with it.
                let _ = view.focus_parent();
            }
        }

        self.visible = true;
        Ok(())
    }
}

impl Panel {
    pub fn tick_lifecycle(&mut self, video_active: bool, efficiency: bool) {
        // A paused video is still an active session.
        // Never release a browser just because the
        // window is minimized or the video is hidden.
        if video_active {
            self.inactive_since = None;
            return;
        }

        self.playback_requested = false;

        self.wake_for_autoplay.store(false, Ordering::Release);

        if self.webview.is_none() && self.web_context.is_none() && self.server.is_none() {
            self.inactive_since = None;
            return;
        }

        self.hide();

        let now = std::time::Instant::now();

        let since = match self.inactive_since {
            Some(since) => since,
            None => {
                self.pause_for_music();

                self.inactive_since = Some(now);

                log::info!("LG2.1: Video session inactive");

                now
            }
        };

        let timeout = Duration::from_secs(if efficiency { 15 } else { 60 });

        let elapsed = now.saturating_duration_since(since);

        if elapsed >= timeout {
            self.release_inactive_browser();
        } else {
            self.repaint
                .request_repaint_after(timeout.saturating_sub(elapsed));
        }
    }

    fn release_inactive_browser(&mut self) {
        if self.playback_requested {
            return;
        }

        self.hide();

        // Invalidate the old callback targets.
        // Late messages from the previous browser
        // must not affect a future video session.
        self.started = Arc::new(AtomicBool::new(false));

        self.ended = Arc::new(AtomicBool::new(false));

        self.fullscreen_request = Arc::new(AtomicI32::new(-1));

        self.state = Arc::new(AtomicI32::new(-1));

        self.auto_next = Arc::new(std::sync::Mutex::new(None));

        self.wake_for_autoplay.store(false, Ordering::Release);

        // Drop the child WebView before its context.
        drop(self.webview.take());
        drop(self.web_context.take());

        // Stop our local HTML server.
        drop(self.server.take());

        self.visible = false;
        self.inactive_since = None;
        self.autoplay_key = None;

        self.autoplay_config =
            "window.__czQueue=[];window.__czQueueIndex=-1;window.__czAutoplay=false;".into();

        log::info!("LG2.1: Inactive WebView2 resources released");

        self.repaint.request_repaint();
    }
}
