use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::Duration,
};

use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    window::WindowBuilder,
};
use wry::WebViewBuilder;

const HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="referrer" content="strict-origin-when-cross-origin">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>CommandZtain IFrame Test</title>
<style>
  body {
    background:#14171c; color:#fff;
    font:15px system-ui; margin:20px;
  }
  h2 { margin:0 0 12px; }
  .frame {
    position:relative; width:100%;
    aspect-ratio:16/9; background:#000;
  }
  #player {
    position:absolute; inset:0;
    width:100%; height:100%;
  }
  button {
    margin:12px 8px 0 0;
    padding:9px 18px;
    background:#303843; color:#fff;
    border:0; border-radius:7px; cursor:pointer;
  }
  #status { color:#b9d9ff; margin-top:15px; }
</style>
</head>
<body>
<h2>CommandZtain - YouTube IFrame Test</h2>
<div class="frame"><div id="player"></div></div>

<button onclick="control('play')">Play</button>
<button onclick="control('pause')">Pause</button>
<button onclick="control('restart')">Restart</button>

<div id="status">Loading YouTube Player API...</div>

<script>
let player = null;
let ready = false;

function status(message) {
  document.getElementById("status").textContent = message;
  console.log(message);
}

function onYouTubeIframeAPIReady() {
  player = new YT.Player("player", {
    width: "100%",
    height: "100%",
    videoId: "M7lc1UVf-VE",
    playerVars: {
      playsinline: 1,
      origin: window.location.origin
    },
    events: {
      onReady: function() {
        ready = true;
        status("Player ready. Press Play.");
      },
      onStateChange: function(event) {
        const states = {
          "-1": "Not started",
          "0": "Ended",
          "1": "Playing",
          "2": "Paused",
          "3": "Buffering",
          "5": "Video cued"
        };
        status(states[event.data] || "State: " + event.data);
      },
      onError: function(event) {
        status("YouTube player error: " + event.data);
      },
      onAutoplayBlocked: function() {
        status("Autoplay blocked. Click Play manually.");
      }
    }
  });
}

function control(action) {
  if (!ready || !player) {
    status("Player is not ready yet.");
    return;
  }
  if (action === "play") player.playVideo();
  if (action === "pause") player.pauseVideo();
  if (action === "restart") player.seekTo(0, true);
}

const script = document.createElement("script");
script.src = "https://www.youtube.com/iframe_api";
script.onerror = () => status("Failed to load YouTube API.");
document.head.appendChild(script);
</script>
</body>
</html>"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Bind only to loopback, using an available random port.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let url = format!("http://{address}/");

    println!("Local test origin: {url}");

    thread::spawn(move || {
        for connection in listener.incoming() {
            let Ok(mut stream) = connection else { continue };

            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));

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
    });

    let event_loop = EventLoop::new();

    let window = WindowBuilder::new()
        .with_title("CommandZtain - YouTube IFrame Test")
        .with_inner_size(LogicalSize::new(1000.0, 700.0))
        .build(&event_loop)?;

    let webview = WebViewBuilder::new().with_url(url).build(&window)?;

    event_loop.run(move |event, _, control_flow| {
        let _keep_alive = (&window, &webview);
        *control_flow = ControlFlow::Wait;

        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
}
