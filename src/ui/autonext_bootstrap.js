// COMMANDZTAIN_WEBVIEW_AUTONEXT_V2: independently advance the WebView2 player.
// In the background, eframe may not draw a frame when YouTube reaches state 0.
// React in the WebView process; Rust receives the new queue index asynchronously.
(function () {
  if (window !== window.top) return; // never run in the YouTube iframe
  if (window.__czAutonextBootstrapped) return;
  window.__czAutonextBootstrapped = true;
  window.__czQueue = [];
  window.__czQueueIndex = -1;
  window.__czAutoplay = false;
  window.__czAutoNextAt = 0;
  function hook() {
    if (!window.ipc || typeof window.ipc.postMessage !== "function") return false;
    if (window.ipc.__czAutonextHooked) return true;
    const nativePost = window.ipc.postMessage.bind(window.ipc);
    window.ipc.postMessage = function (message) {
      if (message === "state:0" && window.__czAutoplay === true) {
        const index = window.__czQueueIndex;
        const nextIndex = index + 1;
        const id = (window.__czQueue || [])[nextIndex];
        const now = Date.now();
        if (Number.isInteger(index) && index >= 0 &&
            typeof id === "string" && /^[A-Za-z0-9_-]{11}$/.test(id) &&
            now - window.__czAutoNextAt > 800 &&
            typeof player !== "undefined" && player &&
            typeof player.loadVideoById === "function") {
          try {
            player.loadVideoById(id);
            window.__czAutoNextAt = now;
            window.__czQueueIndex = nextIndex;
            // Do not pass the old ENDED event to Rust: it would load twice.
            nativePost("autonext:" + nextIndex + ":" + id);
            return;
          } catch (e) {
            // Fall back to the existing Rust end-of-video path.
          }
        }
      }
      return nativePost(message);
    };
    window.ipc.__czAutonextHooked = true;
    nativePost("autonext-hook:ready");
    return true;
  }
  if (!hook()) {
    const timer = window.setInterval(function () {
      if (hook()) window.clearInterval(timer);
    }, 100);
  }
})();
