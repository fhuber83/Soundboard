// Video player window. The window is created hidden ahead of time and kept
// alive (closing only hides it). Receives `video-play` / `video-stop` events
// from the backend; requests made before this page was ready are fetched with
// `take_pending_video`. The page shows the window itself (`video_show`) once
// the first frame is decoded, so it never appears empty or half laid out.
//
// The videos assigned to buttons are kept loaded (paused at the start) in
// their own <video> elements, so starting one skips building a new media
// pipeline and decoding the first frame.
const { invoke } = window.__TAURI__.core;
const { getCurrentWebviewWindow } = window.__TAURI__.webviewWindow;
const { listen } = window.__TAURI__.event;

const win = getCurrentWebviewWindow();
const log = (level, message) => invoke("ui_log", { level, message: `video: ${message}` }).catch(() => {});
window.addEventListener("error", (e) => log("error", e.message));
window.addEventListener("unhandledrejection", (e) => log("error", String(e.reason)));
const hint = document.getElementById("hint");

/** url -> preloaded <video> element */
const preloaded = new Map();
/** The element of the current request (shown once its first frame is ready). */
let active = null;
let current = null;

function showHint(text) {
  hint.textContent = text;
  hint.style.opacity = 1;
}

function makeVideo(url) {
  const v = document.createElement("video");
  v.className = "hidden";
  v.playsInline = true;
  v.preload = "auto";
  v.src = url;
  v.addEventListener("ended", () => {
    if (v === active) finish();
  });
  v.addEventListener("error", () => {
    if (v !== active || !current) return;
    const err = v.error;
    log("error", `media error ${err?.code}: ${err?.message || ""} (${current.path})`);
    showHint(
      `Cannot play this video (code ${err?.code ?? "?"}). On Linux, install the GStreamer plugins (gst-plugins-good/bad/ugly, gst-libav).`,
    );
  });
  document.body.prepend(v);
  return v;
}

function destroy(v) {
  v.pause();
  v.removeAttribute("src");
  v.load();
  v.remove();
}

/** Hides the active element and puts it back to its initial state. */
function release() {
  const v = active;
  active = null;
  hint.style.opacity = 0;
  if (!v) return;
  v.classList.add("hidden");
  v.pause();
  if (preloaded.get(v.getAttribute("src")) === v) {
    if (v.currentTime !== 0) v.currentTime = 0;
  } else {
    destroy(v);
  }
}

async function refreshPreloads() {
  const urls = new Set(await invoke("video_preloads"));
  for (const [url, v] of preloaded) {
    if (urls.has(url)) continue;
    preloaded.delete(url);
    if (v !== active) destroy(v);
  }
  for (const url of urls) {
    if (!preloaded.has(url)) preloaded.set(url, makeVideo(url));
  }
}

function viewportIsFullscreen() {
  return window.innerWidth >= screen.width - 2 && window.innerHeight >= screen.height - 2;
}

const nextFrame = () => new Promise((r) => requestAnimationFrame(() => r()));

// A window that only just became fullscreen may still have its old size for
// a moment; frames drawn then end up in a small top-left rectangle.
function waitForFullscreenLayout(timeoutMs = 500) {
  if (viewportIsFullscreen()) return Promise.resolve();
  return new Promise((resolve) => {
    const done = () => {
      window.removeEventListener("resize", check);
      clearTimeout(timer);
      // Let the compositor paint one frame at the new size first.
      nextFrame().then(resolve);
    };
    const check = () => {
      if (viewportIsFullscreen()) done();
    };
    const timer = setTimeout(() => {
      log("warn", `viewport ${innerWidth}x${innerHeight} did not reach ${screen.width}x${screen.height}`);
      done();
    }, timeoutMs);
    window.addEventListener("resize", check);
  });
}

// Resolves once the frame at the current position is decoded (or on error /
// timeout).
function frameReady(v, timeoutMs = 1500) {
  if (v.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA && !v.seeking) return Promise.resolve();
  return new Promise((resolve) => {
    const events = ["loadeddata", "seeked", "canplay", "error"];
    const check = () => {
      if (v.error || (v.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA && !v.seeking)) done();
    };
    const done = () => {
      for (const e of events) v.removeEventListener(e, check);
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(() => {
      log("warn", `no frame after ${timeoutMs} ms (${current?.path})`);
      done();
    }, timeoutMs);
    for (const e of events) v.addEventListener(e, check);
  });
}

// Stops playback; with `close`, also hides the window. The page is blanked
// and repainted first so the window doesn't flash the old frame when shown
// again.
async function finish(close = current?.closeOnEnd) {
  current = null;
  release();
  if (close) {
    await nextFrame();
    if (current === null) invoke("video_finished");
  }
}

async function play(req) {
  if (req.toggle && current?.id === req.id && active && !active.paused) {
    finish();
    return;
  }
  release();
  current = req;
  log("info", `playing ${req.path}`);
  const v = preloaded.get(req.url) ?? makeVideo(req.url);
  if (v.currentTime !== 0) v.currentTime = 0;
  v.volume = Math.min(1, Math.max(0, req.volume));
  v.loop = !!req.looped;
  active = v;
  try {
    await frameReady(v);
    if (current !== req) return; // superseded or stopped while loading
    await invoke("video_show");
    if (req.fullscreen) await waitForFullscreenLayout();
    if (current !== req) return;
    v.classList.remove("hidden");
    await v.play();
  } catch (e) {
    if (current !== req) return;
    log("error", `play() failed for ${req.path}: ${e.message || e}`);
    showHint(`Cannot play: ${e.message || e}`);
  }
}

window.addEventListener("dblclick", async () => {
  await win.setFullscreen(!(await win.isFullscreen()));
});
window.addEventListener("keydown", async (e) => {
  if (e.key === "Escape") {
    if (await win.isFullscreen()) await win.setFullscreen(false);
    else finish(true);
  }
});

await listen("video-play", (e) => play(e.payload));
await listen("video-stop", (e) => finish(!!e.payload));
await listen("video-preload", () => refreshPreloads().catch((e) => log("error", `preload: ${e}`)));

const pending = await invoke("take_pending_video");
if (pending) play(pending);
await refreshPreloads();
