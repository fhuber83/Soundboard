// Soundboard UI. Uses the global Tauri API (app.withGlobalTauri = true), so
// there is no bundler or npm runtime dependency.
const { invoke, convertFileSrc } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { getCurrentWebview } = window.__TAURI__.webview;

const VIDEO_EXT = ["mp4", "webm", "mkv", "mov", "m4v", "ogv", "avi"];
const MEDIA_EXT = ["mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "aac", ...VIDEO_EXT];
const COLORS = ["#3b82f6", "#8b5cf6", "#ec4899", "#ef4444", "#f97316", "#f59e0b", "#84cc16", "#10b981", "#14b8a6", "#06b6d4", "#64748b", "#334155"];
const MODIFIER_CODES = /^(Control|Shift|Alt|Meta|OS|Super|Hyper)(Left|Right)?$/;

const $ = (sel, root = document) => root.querySelector(sel);

const state = {
  config: { buttons: [], settings: {} },
  decks: [],        // DeckInfo[] from backend, largest first
  deckError: null,
  hotkeys: { backend: "none", active: false, messages: [] },
  wayland: false,
  platform: "",
  playing: new Set(),
  capturing: false,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const ext = (p) => (p.split(/[\\/]/).pop().split(".").pop() || "").toLowerCase();
const basename = (p) => p.split(/[\\/]/).pop().replace(/\.[^.]+$/, "");
const kindFor = (p) => (VIDEO_EXT.includes(ext(p)) ? "video" : "audio");
const uid = () => (crypto.randomUUID ? crypto.randomUUID() : Math.random().toString(36).slice(2));

// Stream Deck keys are stored per device serial: button.deckKeys = { serial: key }.
const deckKeyOf = (b, serial) => b.deckKeys?.[serial] ?? null;
const stopKeyOf = (serial) => state.config.settings.deckStopAllKeys?.[serial] ?? null;
const DECK_MODELS = { Original: "Original", OriginalV2: "Original", Mini: "Mini", MiniMk2: "Mini", MiniDiscord: "Mini", MiniMk2Module: "Mini Module", Xl: "XL", XlV2: "XL", XlV2Module: "XL Module", Mk2: "MK.2", Mk2Scissor: "MK.2", Mk2Module: "MK.2 Module", Mk2ModuleScissor: "MK.2 Module", Neo: "Neo", Plus: "+", PlusXl: "+ XL" };
const deckModel = (deck) => DECK_MODELS[deck.model] ?? deck.model;
const deckName = (deck) => `Stream Deck ${deckModel(deck)}`;

function prettyHotkey(accel) {
  if (!accel) return "";
  return accel
    .split("+")
    .map((t) => t.replace(/^Key(.)$/, "$1").replace(/^Digit(.)$/, "$1").replace(/^Numpad/, "Num ").replace(/^Arrow/, ""))
    .join(" + ");
}

/** Builds `Ctrl+Alt+Shift+Super+Code` from a KeyboardEvent, or null for bare modifiers. */
function accelFromEvent(e) {
  if (MODIFIER_CODES.test(e.code) || !e.code) return null;
  const parts = [];
  if (e.ctrlKey) parts.push("Ctrl");
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");
  if (e.metaKey) parts.push("Super");
  parts.push(e.code);
  return parts.join("+");
}

const uiLog = (level, message) => invoke("ui_log", { level, message }).catch(() => {});
window.addEventListener("error", (e) => uiLog("error", `${e.message} (${e.filename}:${e.lineno})`));
window.addEventListener("unhandledrejection", (e) => uiLog("error", String(e.reason)));

function toast(msg, kind = "error", ms = 6000) {
  if (kind === "error") uiLog("warn", msg);
  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.textContent = msg;
  $("#toasts").append(el);
  setTimeout(() => el.remove(), ms);
}

let saveTimer = null;
async function save({ debounce = 0 } = {}) {
  clearTimeout(saveTimer);
  const run = async () => {
    try {
      await invoke("save_config", { config: state.config });
    } catch (e) {
      toast(`Saving failed: ${e}`);
    }
  };
  if (debounce) saveTimer = setTimeout(run, debounce);
  else await run();
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

const EDIT_SVG = '<svg viewBox="0 0 24 24"><path d="M3 17.25V21h3.75L17.8 9.94l-3.75-3.75L3 17.25zM20.7 7.04a1 1 0 0 0 0-1.41l-2.34-2.34a1 1 0 0 0-1.41 0l-1.83 1.83 3.75 3.75 1.83-1.83z"/></svg>';

function renderGrid() {
  const grid = $("#grid");
  grid.replaceChildren();
  const { buttons } = state.config;
  $("#empty").hidden = buttons.length > 0;

  for (const b of buttons) {
    const tile = document.createElement("div");
    tile.className = "tile";
    tile.dataset.id = b.id;
    tile.tabIndex = 0;
    tile.style.setProperty("--c", b.color || "#3b82f6");
    if (b.icon) {
      tile.classList.add("has-icon");
      tile.style.backgroundImage = `url("${convertFileSrc(b.icon)}")`;
    }
    if (!b.path) tile.classList.add("missing");
    if (state.playing.has(b.id)) tile.classList.add("playing");

    const badges = document.createElement("div");
    badges.className = "badges";
    const addBadge = (text, title) => {
      const s = document.createElement("span");
      s.className = "badge";
      s.textContent = text;
      if (title) s.title = title;
      badges.append(s);
    };
    if (b.kind === "video") addBadge("▶ video");
    if (b.hotkey) addBadge(prettyHotkey(b.hotkey), "Hotkey");
    for (const [serial, key] of Object.entries(b.deckKeys || {})) {
      const deck = state.decks.find((d) => d.serial === serial);
      const multi = state.decks.length > 1 || !deck;
      const name = deck ? deckModel(deck) : "?";
      addBadge(multi ? `SD ${name} ${key + 1}` : `SD ${key + 1}`, `${deck ? deckName(deck) : "Stream Deck (not connected)"}, serial ${serial}, key ${key + 1}`);
    }
    if (b.looped) addBadge("⟳", "Loops");
    if (b.cached && b.kind === "audio") addBadge("⚡", "Kept in memory");

    const label = document.createElement("div");
    label.className = "label";
    label.textContent = b.label || basename(b.path) || "Untitled";

    const edit = document.createElement("button");
    edit.className = "edit";
    edit.title = "Edit";
    edit.innerHTML = EDIT_SVG;
    edit.addEventListener("click", (e) => {
      e.stopPropagation();
      openEditor(b.id);
    });

    tile.append(badges, label, edit);
    tile.addEventListener("click", () => invoke("trigger", { id: b.id }));
    tile.addEventListener("keydown", (e) => {
      if ((e.key === "Enter" || e.key === " ") && e.target === tile) {
        e.preventDefault();
        invoke("trigger", { id: b.id });
      }
    });
    tile.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      openEditor(b.id);
    });
    makeDraggable(tile, () => ({ type: "button", id: b.id }));
    linkHover(tile, () => Object.entries(b.deckKeys || {}).map(([serial, key]) => keyEl(serial, key)));
    grid.append(tile);
  }
}

function renderStatus() {
  const deckChip = $("#chip-deck");
  const decks = state.decks;
  if (decks.length) {
    deckChip.textContent = decks.length === 1
      ? `Stream Deck: ${deckModel(decks[0])} (${decks[0].keyCount} keys)`
      : `Stream Decks: ${decks.map(deckModel).join(", ")}`;
    deckChip.className = `chip ${state.deckError ? "warn" : "ok"}`;
    deckChip.title = decks.map((d) => `${deckName(d)}: ${d.keyCount} keys, serial ${d.serial}`).join("\n");
  } else if (state.deckError) {
    deckChip.textContent = "Stream Deck: error";
    deckChip.className = "chip warn";
    deckChip.title = state.deckError;
  } else {
    deckChip.textContent = "Stream Deck: not connected";
    deckChip.className = "chip";
    deckChip.title = "Plug in a Stream Deck; it is detected automatically.";
  }

  const hk = state.hotkeys;
  const hkChip = $("#chip-hotkeys");
  const label = hk.backend === "portal" ? "Hotkeys: global (portal)" : hk.backend === "global" ? "Hotkeys: global" : "Hotkeys: –";
  hkChip.textContent = hk.active ? label : "Hotkeys: window only";
  hkChip.className = `chip ${hk.active && !hk.messages.length ? "ok" : "warn"}`;
  hkChip.title = hk.messages.join("\n") || (hk.active ? "Hotkeys work system-wide." : "");

  const banner = $("#banner");
  const msgs = [];
  if (state.deckError) msgs.push(state.deckError);
  for (const m of hk.messages) msgs.push(m);
  banner.hidden = msgs.length === 0;
  banner.replaceChildren(...msgs.map((m) => Object.assign(document.createElement("div"), { textContent: "⚠ " + m })));
}

function renderMaster() {
  const v = Math.round((state.config.settings.masterVolume ?? 0.8) * 100);
  $("#master").value = v;
  $("#master-val").textContent = v;
}

function renderAll() {
  renderGrid();
  renderStatus();
  renderMaster();
  renderDeck();
}

// ---------------------------------------------------------------------------
// Stream Deck key images (rendered here, sent to the backend as PNG)
// ---------------------------------------------------------------------------

const iconCache = new Map();
function loadIcon(path) {
  if (!iconCache.has(path)) {
    iconCache.set(
      path,
      new Promise((resolve) => {
        const img = new Image();
        img.crossOrigin = "anonymous";
        img.onload = () => resolve(img);
        img.onerror = () => resolve(null);
        img.src = convertFileSrc(path);
      }),
    );
  }
  return iconCache.get(path);
}

function wrapText(ctx, text, maxWidth, maxLines) {
  const words = text.split(/\s+/).filter(Boolean);
  const lines = [];
  let line = "";
  for (const w of words) {
    const test = line ? `${line} ${w}` : w;
    if (ctx.measureText(test).width <= maxWidth || !line) line = test;
    else {
      lines.push(line);
      line = w;
    }
  }
  if (line) lines.push(line);
  if (lines.length > maxLines) {
    lines.length = maxLines;
    lines[maxLines - 1] = lines[maxLines - 1].replace(/.{0,2}$/, "…");
  }
  return lines;
}

async function renderKey(w, h, { color, label, icon, playing, stop }) {
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  const ctx = c.getContext("2d");
  ctx.fillStyle = color;
  ctx.fillRect(0, 0, w, h);

  if (icon) {
    const img = await loadIcon(icon);
    if (img) {
      const s = Math.max(w / img.width, h / img.height);
      ctx.drawImage(img, (w - img.width * s) / 2, (h - img.height * s) / 2, img.width * s, img.height * s);
      const g = ctx.createLinearGradient(0, h, 0, h * 0.35);
      g.addColorStop(0, "rgba(0,0,0,0.8)");
      g.addColorStop(1, "rgba(0,0,0,0)");
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, w, h);
    }
  }

  if (stop) {
    ctx.fillStyle = "#fff";
    const s = w * 0.3;
    ctx.fillRect((w - s) / 2, h * 0.22, s, s);
  }

  const fontPx = Math.round(w * 0.17);
  ctx.font = `600 ${fontPx}px system-ui, sans-serif`;
  ctx.fillStyle = "#fff";
  ctx.textAlign = "center";
  ctx.textBaseline = "alphabetic";
  ctx.shadowColor = "rgba(0,0,0,0.7)";
  ctx.shadowBlur = 3;
  const lines = wrapText(ctx, label, w * 0.9, 3);
  const lh = fontPx * 1.1;
  const startY = icon || stop ? h - 6 - (lines.length - 1) * lh : (h - lines.length * lh) / 2 + fontPx * 0.85;
  lines.forEach((l, i) => ctx.fillText(l, w / 2, startY + i * lh));
  ctx.shadowBlur = 0;

  if (playing) {
    ctx.strokeStyle = "#fff";
    ctx.lineWidth = Math.max(3, w * 0.05);
    ctx.strokeRect(0, 0, w, h);
  }

  // The Deck renders dark colors poorly; the background is drawn fully saturated already.
  return c.toDataURL("image/png");
}

// Last image sent per deck serial and key, so only changed keys go over USB.
// Cleared whenever the set of connected decks changes (a replugged deck is blank).
const deckSent = new Map();
let deckRenderSeq = 0;
async function renderDeck() {
  renderDeckView();
  const seq = ++deckRenderSeq;
  for (const deck of state.decks) {
    const images = await renderDeckImages(deck, seq);
    if (!images) return; // a newer render started
    if (!images.length) continue;
    const sent = deckSent.get(deck.serial) ?? new Map();
    deckSent.set(deck.serial, sent);
    for (const { key, png } of images) sent.set(key, png);
    invoke("deck_set_images", { serial: deck.serial, images }).catch((e) => {
      deckSent.delete(deck.serial);
      toast(`Stream Deck: ${e}`);
    });
  }
}

/** Renders the keys of one deck that changed since the last send, or null if superseded. */
async function renderDeckImages(deck, seq) {
  const [w, h] = deck.imageSize;
  const stopKey = stopKeyOf(deck.serial);
  const sent = deckSent.get(deck.serial);
  const images = [];
  for (let key = 0; key < deck.keyCount; key++) {
    let png = null;
    if (stopKey === key) {
      png = await renderKey(w, h, { color: "#b91c1c", label: "Stop all", stop: true });
    } else {
      const b = state.config.buttons.find((x) => deckKeyOf(x, deck.serial) === key);
      if (b) {
        try {
          png = await renderKey(w, h, {
            color: b.color || "#3b82f6",
            label: b.label || basename(b.path),
            icon: b.icon,
            playing: state.playing.has(b.id),
          });
        } catch (e) {
          // e.g. a tainted canvas if an icon couldn't be loaded with CORS
          png = await renderKey(w, h, { color: b.color || "#3b82f6", label: b.label || basename(b.path) });
        }
      }
    }
    if (seq !== deckRenderSeq) return null;
    setKeyImage(deck.serial, key, png);
    if (sent?.has(key) && sent.get(key) === png) continue;
    images.push({ key, png });
  }
  return images;
}

// ---------------------------------------------------------------------------
// Stream Deck layout (right side of the split view)
// ---------------------------------------------------------------------------

// Latest rendered image per "serial:key" (null = empty key), shared with the
// on-screen layout so it shows exactly what the device shows.
const keyImages = new Map();
const keyEl = (serial, key) => document.querySelector(`.deck-key[data-serial="${CSS.escape(serial)}"][data-key="${key}"]`);

function setKeyImage(serial, key, png) {
  keyImages.set(`${serial}:${key}`, png);
  const el = keyEl(serial, key);
  if (el) fillKey(el, png);
}

function fillKey(el, png) {
  el.classList.toggle("vacant", !png);
  if (png) {
    let img = el.querySelector("img");
    if (!img) {
      img = document.createElement("img");
      img.alt = "";
      img.draggable = false;
      el.replaceChildren(img);
    }
    if (img.src !== png) img.src = png;
  } else {
    const n = document.createElement("span");
    n.className = "key-num";
    n.textContent = Number(el.dataset.key) + 1;
    el.replaceChildren(n);
  }
}

/** What sits on a key: {stop:true}, {id} or null. */
function occupant(serial, key) {
  if (stopKeyOf(serial) === key) return { stop: true };
  const b = state.config.buttons.find((x) => deckKeyOf(x, serial) === key);
  return b ? { id: b.id } : null;
}

function clearKey(serial, key) {
  const stops = state.config.settings.deckStopAllKeys;
  if (stops?.[serial] === key) delete stops[serial];
  for (const b of state.config.buttons) if (deckKeyOf(b, serial) === key) delete b.deckKeys[serial];
}

/** Puts `occ` on a key. A button or the stop key has one key per deck, so this moves it there. */
function placeOn(serial, key, occ) {
  clearKey(serial, key);
  if (occ.stop) {
    state.config.settings.deckStopAllKeys ??= {};
    state.config.settings.deckStopAllKeys[serial] = key;
  } else {
    const b = state.config.buttons.find((x) => x.id === occ.id);
    if (!b) return;
    b.deckKeys ??= {};
    b.deckKeys[serial] = key;
  }
}

const sameOcc = (a, b) => !!a && !!b && (a.stop ? !!b.stop : a.id === b.id);

/**
 * Moves `occ` to `to`. `from` is where it currently sits ({serial,key}) or null.
 * Within one deck, whatever was on `to` swaps into `from`; otherwise it's replaced.
 */
function assignKey(occ, from, to, { copy = false } = {}) {
  const displaced = occupant(to.serial, to.key);
  if (sameOcc(displaced, occ)) return false;
  if (from && !copy && from.serial !== to.serial) clearKey(from.serial, from.key);
  placeOn(to.serial, to.key, occ);
  if (displaced && from && from.serial === to.serial) placeOn(from.serial, from.key, displaced);
  return true;
}

function deckChanged() {
  renderGrid();
  renderDeck();
  save();
}

let deckViewKey = "";
function renderDeckView() {
  const pane = $("#deck-pane");
  const show = state.decks.length > 0;
  pane.hidden = !show;
  $("#splitter").hidden = !show;
  if (!show || drag.active) return; // don't rebuild under a drag in progress

  // Rebuild only when the set of decks changes; key images update in place.
  const sig = state.decks.map((d) => `${d.serial}/${d.rows}x${d.columns}`).join(",");
  if (sig === deckViewKey) return;
  deckViewKey = sig;

  const views = $("#deck-views");
  views.replaceChildren();
  for (const deck of state.decks) {
    const wrap = document.createElement("div");
    wrap.className = "deck";
    const title = document.createElement("div");
    title.className = "deck-title";
    title.append(deckName(deck) + " ");
    const serial = document.createElement("span");
    serial.className = "muted";
    serial.textContent = `· ${deck.serial}`;
    title.append(serial);
    const body = document.createElement("div");
    body.className = "deck-body";
    body.style.setProperty("--cols", deck.columns);
    for (let key = 0; key < deck.keyCount; key++) body.append(makeKeyEl(deck.serial, key));
    wrap.append(title, body);
    views.append(wrap);
  }
}

function makeKeyEl(serial, key) {
  const el = document.createElement("div");
  el.className = "deck-key";
  el.dataset.serial = serial;
  el.dataset.key = key;
  el.dataset.drop = "key";
  fillKey(el, keyImages.get(`${serial}:${key}`) ?? null);
  const describe = () => {
    const o = occupant(serial, key);
    if (o?.stop) return `Key ${key + 1}: Stop all`;
    const b = o && state.config.buttons.find((x) => x.id === o.id);
    return b ? `Key ${key + 1}: ${b.label || basename(b.path)} (click to play, right-click to edit)` : `Key ${key + 1}: empty`;
  };
  el.addEventListener("mouseenter", () => (el.title = describe()));
  el.addEventListener("click", () => {
    const o = occupant(serial, key);
    if (o?.stop) invoke("stop_all_cmd");
    else if (o) invoke("trigger", { id: o.id });
  });
  el.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    const o = occupant(serial, key);
    if (o?.id) openEditor(o.id);
    else if (o?.stop) openSettings();
  });
  makeDraggable(el, () => {
    const o = occupant(serial, key);
    return o && { type: "key", serial, key, occ: o };
  });
  linkHover(el, () => {
    const o = occupant(serial, key);
    return o?.id ? [document.querySelector(`.tile[data-id="${CSS.escape(o.id)}"]`)] : [];
  });
  return el;
}

/** Outlines the related elements (a tile's keys, a key's tile) while hovering. */
function linkHover(el, related) {
  let on = [];
  el.addEventListener("mouseenter", () => {
    if (drag.active) return;
    on = related().filter(Boolean);
    on.forEach((x) => x.classList.add("linked"));
  });
  el.addEventListener("mouseleave", () => {
    on.forEach((x) => x.classList.remove("linked"));
    on = [];
  });
}

// ---------------------------------------------------------------------------
// Drag & drop inside the window. Pointer events rather than HTML5 DnD: with
// Tauri's OS file drop enabled, WebView2 (Windows) never fires HTML5 drag events.
// ---------------------------------------------------------------------------

const drag = { pending: null, active: false, payload: null, src: null, ghost: null, target: null, suppressClick: false };

function makeDraggable(el, getPayload) {
  el.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || e.target.closest("button")) return;
    drag.pending = { el, getPayload, x: e.clientX, y: e.clientY };
  });
}

function startDrag(e) {
  const { el, getPayload } = drag.pending;
  const payload = getPayload();
  drag.pending = null;
  if (!payload) return;
  drag.active = true;
  drag.payload = payload;
  drag.src = el;
  el.classList.add("drag-src");
  document.body.classList.add("dragging");
  document.querySelectorAll(".linked").forEach((x) => x.classList.remove("linked"));

  const ghost = document.createElement("div");
  ghost.className = "drag-ghost";
  const img = el.querySelector("img");
  if (img) ghost.style.backgroundImage = `url("${img.src}")`;
  else if (payload.type === "stop") {
    ghost.style.background = "#b91c1c";
    ghost.textContent = "■ Stop all";
  } else {
    const b = state.config.buttons.find((x) => x.id === payload.id);
    ghost.style.background = b?.color || "#3b82f6";
    if (b?.icon) {
      ghost.style.backgroundImage = `linear-gradient(to top, rgb(0 0 0 / 0.7), transparent 60%), url("${convertFileSrc(b.icon)}")`;
      ghost.style.backgroundSize = "cover";
    }
    ghost.textContent = b ? b.label || basename(b.path) : "";
  }
  document.body.append(ghost);
  drag.ghost = ghost;
  moveDrag(e);
}

/** The element under the pointer that accepts the current payload, if any. */
function dropTargetAt(x, y) {
  const el = document.elementFromPoint(x, y);
  if (!el) return null;
  const p = drag.payload;
  const key = el.closest(".deck-key");
  if (key) return key === drag.src ? null : key;
  if (p.type === "button") {
    const tile = el.closest(".tile");
    return tile && tile.dataset.id !== p.id ? tile : null;
  }
  if (p.type === "key") return el.closest("#library");
  return null;
}

function moveDrag(e) {
  drag.ghost.style.left = `${e.clientX}px`;
  drag.ghost.style.top = `${e.clientY}px`;
  const target = dropTargetAt(e.clientX, e.clientY);
  if (target !== drag.target) {
    drag.target?.classList.remove("drop-ok");
    target?.classList.add("drop-ok");
    drag.target = target;
  }
}

function endDrag(e, cancelled) {
  const { payload, target } = drag;
  drag.src?.classList.remove("drag-src");
  drag.target?.classList.remove("drop-ok");
  drag.ghost?.remove();
  document.body.classList.remove("dragging");
  Object.assign(drag, { active: false, payload: null, src: null, ghost: null, target: null, suppressClick: true });
  // The click that follows pointerup must not play the sound.
  setTimeout(() => (drag.suppressClick = false), 0);
  if (cancelled || !target) {
    renderDeckView();
    return;
  }
  drop(payload, target, e.ctrlKey);
}

function drop(p, target, ctrl) {
  if (target.classList.contains("deck-key")) {
    const to = { serial: target.dataset.serial, key: Number(target.dataset.key) };
    let changed;
    if (p.type === "key") {
      changed = assignKey(p.occ, { serial: p.serial, key: p.key }, to, { copy: ctrl && p.serial !== to.serial });
    } else {
      const occ = p.type === "stop" ? { stop: true } : { id: p.id };
      const cur = p.type === "stop" ? stopKeyOf(to.serial) : deckKeyOf(state.config.buttons.find((x) => x.id === p.id) || {}, to.serial);
      changed = assignKey(occ, cur == null ? null : { serial: to.serial, key: cur }, to);
    }
    if (changed) deckChanged();
    else renderDeckView();
  } else if (target.classList.contains("tile")) {
    // Reorder the library.
    const list = state.config.buttons;
    const from = list.findIndex((b) => b.id === p.id);
    const [moved] = list.splice(from, 1);
    const to = list.findIndex((b) => b.id === target.dataset.id);
    list.splice(from <= to ? to + 1 : to, 0, moved);
    renderGrid();
    save();
  } else if (target.id === "library") {
    clearKey(p.serial, p.key);
    deckChanged();
  }
}

window.addEventListener("pointermove", (e) => {
  if (drag.pending && !drag.active && Math.hypot(e.clientX - drag.pending.x, e.clientY - drag.pending.y) > 6) startDrag(e);
  else if (drag.active) moveDrag(e);
});
window.addEventListener("pointerup", (e) => {
  drag.pending = null;
  if (drag.active) endDrag(e, false);
});
window.addEventListener("pointercancel", (e) => {
  drag.pending = null;
  if (drag.active) endDrag(e, true);
});
window.addEventListener("keydown", (e) => {
  if (drag.active && e.key === "Escape") {
    e.stopImmediatePropagation();
    endDrag(e, true);
  }
}, true);
window.addEventListener("click", (e) => {
  if (drag.suppressClick) {
    e.stopPropagation();
    e.preventDefault();
  }
}, true);
makeDraggable($("#stop-chip"), () => ({ type: "stop" }));

// Resizable split.
(() => {
  const splitter = $("#splitter");
  const pane = $("#deck-pane");
  const apply = (w) => pane.style.setProperty("--deck-pane-w", `${w}px`);
  try {
    const w = Number(localStorage.getItem("deckPaneWidth"));
    if (w) apply(w);
  } catch {}
  splitter.addEventListener("pointerdown", (e) => {
    splitter.setPointerCapture(e.pointerId);
    splitter.classList.add("active");
    const startX = e.clientX;
    const startW = pane.getBoundingClientRect().width;
    const move = (ev) => apply(Math.max(260, Math.min(window.innerWidth * 0.75, startW - (ev.clientX - startX))));
    const up = () => {
      splitter.classList.remove("active");
      splitter.removeEventListener("pointermove", move);
      splitter.removeEventListener("pointerup", up);
      try {
        localStorage.setItem("deckPaneWidth", Math.round(pane.getBoundingClientRect().width));
      } catch {}
    };
    splitter.addEventListener("pointermove", move);
    splitter.addEventListener("pointerup", up);
  });
})();

// ---------------------------------------------------------------------------
// Adding files
// ---------------------------------------------------------------------------

/** Assignment for a new button: the first free key, trying the largest deck first. */
function nextFreeDeckKeys() {
  for (const deck of state.decks) {
    const used = new Set(state.config.buttons.map((b) => deckKeyOf(b, deck.serial)).filter((k) => k != null));
    const stop = stopKeyOf(deck.serial);
    if (stop != null) used.add(stop);
    for (let k = 0; k < deck.keyCount; k++) if (!used.has(k)) return { [deck.serial]: k };
  }
  return {};
}

/** Adds buttons for files. With `target` ({serial,key}), the first one goes onto that key. */
function addFiles(paths, target = null) {
  const media = paths.filter((p) => MEDIA_EXT.includes(ext(p)));
  if (media.length < paths.length) toast(`Skipped ${paths.length - media.length} unsupported file(s).`, "info");
  for (const path of media) {
    const n = state.config.buttons.length;
    state.config.buttons.push({
      id: uid(),
      label: basename(path),
      path,
      kind: kindFor(path),
      color: COLORS[n % COLORS.length],
      icon: null,
      volume: 1,
      mode: "restart",
      looped: false,
      cached: false,
      hotkey: null,
      deckKeys: target ? {} : nextFreeDeckKeys(),
    });
    if (target) {
      placeOn(target.serial, target.key, { id: state.config.buttons.at(-1).id });
      target = null;
    }
  }
  if (media.length) {
    renderGrid();
    renderDeck();
    save();
  }
}

// ---------------------------------------------------------------------------
// Hotkey capture fields
// ---------------------------------------------------------------------------

function setupHotkeyInput(input) {
  input.addEventListener("focus", () => {
    state.capturing = true;
    input.classList.add("capturing");
    input.dataset.prev = input.value;
    input.placeholder = "Press keys… (Esc to cancel)";
  });
  input.addEventListener("blur", () => {
    state.capturing = false;
    input.classList.remove("capturing");
    input.placeholder = "Click, then press a key combination";
  });
  input.addEventListener("keydown", (e) => {
    e.preventDefault();
    e.stopPropagation();
    if (e.code === "Escape" && !e.ctrlKey && !e.altKey && !e.shiftKey) {
      input.blur();
      return;
    }
    const accel = accelFromEvent(e);
    if (!accel) return;
    input.dataset.accel = accel;
    input.value = prettyHotkey(accel);
    input.blur();
  });
}

function setHotkeyInput(input, accel) {
  input.dataset.accel = accel || "";
  input.value = prettyHotkey(accel);
}

// ---------------------------------------------------------------------------
// Stream Deck key picker
// ---------------------------------------------------------------------------

/**
 * Renders one clickable picker per connected Stream Deck into `container`.
 * `owner(serial, key)` returns {label,color} of whatever occupies a key (or
 * null), `selected(serial)` the selected key. Calls `onPick(serial, keyOrNull)`.
 */
function renderDeckPickers(container, selected, owner, onPick) {
  container.replaceChildren();
  for (const deck of state.decks) {
    const title = document.createElement("div");
    title.className = "deck-name";
    title.textContent = state.decks.length > 1 ? `${deckName(deck)} · ${deck.serial}` : "";
    title.hidden = state.decks.length < 2;
    const grid = document.createElement("div");
    grid.className = "deck-picker";
    renderDeckPicker(grid, deck, selected(deck.serial), (key) => owner(deck.serial, key), (key) => onPick(deck.serial, key));
    container.append(title, grid);
  }
}

function renderDeckPicker(container, deck, selected, owner, onPick) {
  const cols = deck.columns;
  const rows = deck.rows;
  container.style.gridTemplateColumns = `repeat(${cols}, auto)`;
  for (let key = 0; key < cols * rows; key++) {
    const btn = document.createElement("button");
    btn.type = "button";
    const o = owner(key);
    btn.textContent = o ? o.label : key + 1;
    btn.title = o ? `Key ${key + 1}: ${o.label}` : `Key ${key + 1}`;
    if (o) {
      btn.classList.add("taken");
      btn.style.background = o.color;
    }
    if (key === selected) btn.classList.add("sel");
    btn.addEventListener("click", () => onPick(key === selected ? null : key));
    container.append(btn);
  }
  const none = document.createElement("button");
  none.type = "button";
  none.className = "none" + (selected == null ? " sel" : "");
  none.textContent = "None";
  none.style.gridColumn = `1 / span ${cols}`;
  none.addEventListener("click", () => onPick(null));
  container.append(none);
}

// ---------------------------------------------------------------------------
// Button editor
// ---------------------------------------------------------------------------

const dlgEdit = $("#dlg-edit");
const formEdit = $("#form-edit");
let editing = null; // working copy
let editingIsNew = false;

function renderEditorDeckPicker() {
  editing.deckKeys ??= {};
  const container = $("#deck-pickers");
  renderDeckPickers(
    container,
    (serial) => deckKeyOf(editing, serial),
    (serial, key) => {
      if (key === deckKeyOf(editing, serial)) return { label: formEdit.label.value || "This", color: formEdit.color.value };
      if (key === stopKeyOf(serial)) return { label: "Stop", color: "#b91c1c" };
      const b = state.config.buttons.find((x) => deckKeyOf(x, serial) === key && x.id !== editing.id);
      return b ? { label: b.label, color: b.color } : null;
    },
    (serial, key) => {
      if (key == null) delete editing.deckKeys[serial];
      else editing.deckKeys[serial] = key;
      renderEditorDeckPicker();
    },
  );
  // Keys on decks that aren't plugged in are kept, but can be removed here.
  for (const [serial, key] of Object.entries(editing.deckKeys)) {
    if (state.decks.some((d) => d.serial === serial)) continue;
    const row = document.createElement("div");
    row.className = "row muted";
    row.append(`Key ${key + 1} on a Stream Deck that isn't connected (serial ${serial}) `);
    const rm = document.createElement("button");
    rm.type = "button";
    rm.textContent = "Remove";
    rm.addEventListener("click", () => {
      delete editing.deckKeys[serial];
      renderEditorDeckPicker();
    });
    row.append(rm);
    container.append(row);
  }
  $("#deck-key-hint").textContent = state.decks.length
    ? "(picking a used key moves it here)"
    : "(no device connected)";
}

function renderSwatches(current) {
  const wrap = $("#swatches");
  wrap.querySelectorAll("button").forEach((b) => b.remove());
  for (const c of COLORS) {
    const b = document.createElement("button");
    b.type = "button";
    b.style.background = c;
    b.title = c;
    if (c.toLowerCase() === current.toLowerCase()) b.classList.add("sel");
    b.addEventListener("click", () => {
      formEdit.color.value = c;
      renderSwatches(c);
    });
    wrap.insertBefore(b, formEdit.color);
  }
}

function openEditor(id) {
  const existing = id && state.config.buttons.find((b) => b.id === id);
  editingIsNew = !existing;
  editing = existing
    ? structuredClone(existing)
    : { id: uid(), label: "", path: "", kind: "audio", color: COLORS[state.config.buttons.length % COLORS.length], icon: null, volume: 1, mode: "restart", looped: false, cached: false, hotkey: null, deckKeys: nextFreeDeckKeys() };

  $("#edit-title").textContent = editingIsNew ? "Add button" : "Edit button";
  $('[data-action="delete"]', formEdit).hidden = editingIsNew;
  formEdit.label.value = editing.label;
  formEdit.path.value = editing.path;
  formEdit.kind.value = editing.kind;
  formEdit.mode.value = editing.mode;
  formEdit.volume.value = Math.round(editing.volume * 100);
  $("#vol-val").textContent = `${formEdit.volume.value}%`;
  formEdit.looped.checked = editing.looped;
  formEdit.cached.checked = !!editing.cached;
  updateCachedRow();
  formEdit.color.value = editing.color;
  formEdit.icon.value = editing.icon || "";
  setHotkeyInput(formEdit.hotkey, editing.hotkey);
  renderSwatches(editing.color);
  renderEditorDeckPicker();
  dlgEdit.showModal();
  if (editingIsNew) formEdit.label.focus();
}

function readEditor() {
  const path = formEdit.path.value.trim();
  return {
    ...editing,
    label: formEdit.label.value.trim() || basename(path),
    path,
    kind: formEdit.kind.value,
    mode: formEdit.mode.value,
    volume: Number(formEdit.volume.value) / 100,
    looped: formEdit.looped.checked,
    cached: formEdit.kind.value === "audio" && formEdit.cached.checked,
    color: formEdit.color.value,
    icon: formEdit.icon.value.trim() || null,
    hotkey: formEdit.hotkey.dataset.accel || null,
  };
}

// Caching only applies to audio (videos are streamed from disk).
function updateCachedRow() {
  $("#cached-row").hidden = formEdit.kind.value !== "audio";
}
formEdit.kind.addEventListener("change", updateCachedRow);

formEdit.volume.addEventListener("input", () => ($("#vol-val").textContent = `${formEdit.volume.value}%`));
formEdit.color.addEventListener("input", () => renderSwatches(formEdit.color.value));
formEdit.path.addEventListener("change", () => {
  const p = formEdit.path.value.trim();
  if (p) { formEdit.kind.value = kindFor(p); updateCachedRow(); }
});
setupHotkeyInput(formEdit.hotkey);

formEdit.addEventListener("click", async (e) => {
  const action = e.target.closest("[data-action]")?.dataset.action;
  if (!action) return;
  if (action === "browse-file") {
    const [p] = await invoke("pick_files", { multiple: false, images: false });
    if (p) {
      formEdit.path.value = p;
      formEdit.kind.value = kindFor(p);
      updateCachedRow();
      if (!formEdit.label.value) formEdit.label.value = basename(p);
    }
  } else if (action === "browse-icon") {
    const [p] = await invoke("pick_files", { multiple: false, images: true });
    if (p) formEdit.icon.value = p;
  } else if (action === "clear-hotkey") {
    setHotkeyInput(formEdit.hotkey, null);
  } else if (action === "test") {
    const draft = readEditor();
    if (!draft.path) return toast("Choose a file first.");
    invoke("preview", { button: draft }).catch((err) => toast(String(err)));
  } else if (action === "delete") {
    state.config.buttons = state.config.buttons.filter((b) => b.id !== editing.id);
    dlgEdit.close("deleted");
    renderGrid();
    renderDeck();
    save();
  }
});

dlgEdit.addEventListener("close", () => {
  if (dlgEdit.returnValue !== "save") return;
  const b = readEditor();
  if (!b.path) {
    toast("No file selected — the button was saved but won't play anything.", "info");
  }
  // A Stream Deck key or hotkey belongs to one button only.
  const deckKeys = Object.entries(b.deckKeys || {});
  for (const other of state.config.buttons) {
    if (other.id === b.id) continue;
    for (const [serial, key] of deckKeys) if (deckKeyOf(other, serial) === key) delete other.deckKeys[serial];
    if (b.hotkey && other.hotkey === b.hotkey) {
      other.hotkey = null;
      toast(`Hotkey moved from "${other.label}".`, "info");
    }
  }
  for (const [serial, key] of deckKeys) if (stopKeyOf(serial) === key) delete state.config.settings.deckStopAllKeys[serial];
  const idx = state.config.buttons.findIndex((x) => x.id === b.id);
  if (idx >= 0) state.config.buttons[idx] = b;
  else state.config.buttons.push(b);
  renderGrid();
  renderDeck();
  save();
});

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

const dlgSettings = $("#dlg-settings");
const formSettings = $("#form-settings");
let settingsStopKeys = {};

function fillDeviceSelect(select, devices, value, defaultLabel) {
  select.replaceChildren(new Option(defaultLabel, ""));
  for (const d of devices) select.append(new Option(d.name, d.id));
  if (value && !devices.some((d) => d.id === value)) select.append(new Option(`${value} (unavailable)`, value));
  select.value = value || "";
}

function renderSettingsDeckPicker() {
  renderDeckPickers(
    $("#deck-stop-pickers"),
    (serial) => settingsStopKeys[serial] ?? null,
    (serial, key) => {
      if (key === settingsStopKeys[serial]) return { label: "Stop", color: "#b91c1c" };
      const b = state.config.buttons.find((x) => deckKeyOf(x, serial) === key);
      return b ? { label: b.label, color: b.color } : null;
    },
    (serial, key) => {
      if (key == null) delete settingsStopKeys[serial];
      else settingsStopKeys[serial] = key;
      renderSettingsDeckPicker();
    },
  );
}

async function openSettings() {
  const s = state.config.settings;
  let devices = [];
  try {
    devices = await invoke("list_audio_devices");
  } catch (e) {
    toast(`Could not list audio devices: ${e}`);
  }
  fillDeviceSelect(formSettings.outputDevice, devices, s.outputDevice, "System default");
  fillDeviceSelect(formSettings.monitorDevice, devices, s.monitorDevice, "Off");
  formSettings.monitorVolume.value = Math.round((s.monitorVolume ?? 0.8) * 100);
  $("#mon-val").textContent = `${formSettings.monitorVolume.value}%`;
  setHotkeyInput(formSettings.stopAllHotkey, s.stopAllHotkey);
  formSettings.deckBrightness.value = s.deckBrightness ?? 70;
  $("#bright-val").textContent = `${formSettings.deckBrightness.value}%`;
  formSettings.videoFullscreen.checked = !!s.videoFullscreen;
  formSettings.videoAlwaysOnTop.checked = !!s.videoAlwaysOnTop;
  formSettings.videoCloseOnEnd.checked = !!s.videoCloseOnEnd;
  formSettings.videoPreload.checked = !!s.videoPreload;
  settingsStopKeys = { ...(s.deckStopAllKeys || {}) };
  renderSettingsDeckPicker();

  $("#hotkey-help").textContent = state.wayland
    ? "Wayland: hotkeys go through your desktop's Global Shortcuts portal. The first time, your desktop asks you to confirm them. You can also change them later in its shortcut settings."
    : "Hotkeys work system-wide, even when another app has focus.";
  $("#portal-row").hidden = !(state.wayland && state.hotkeys.active);
  $("#deck-help").textContent = [
    ...state.decks.map((d) => `${deckName(d)}, serial ${d.serial}.`),
    ...(state.deckError ? [state.deckError] : []),
  ].join(" ") || "No Stream Deck connected.";
  dlgSettings.showModal();
}

formSettings.monitorVolume.addEventListener("input", () => ($("#mon-val").textContent = `${formSettings.monitorVolume.value}%`));
formSettings.deckBrightness.addEventListener("input", () => ($("#bright-val").textContent = `${formSettings.deckBrightness.value}%`));
setupHotkeyInput(formSettings.stopAllHotkey);
formSettings.addEventListener("click", (e) => {
  if (e.target.closest('[data-action="clear-stop-hotkey"]')) setHotkeyInput(formSettings.stopAllHotkey, null);
  if (e.target.closest('[data-action="configure-desktop"]')) invoke("configure_desktop_shortcuts").catch((err) => toast(String(err)));
});

dlgSettings.addEventListener("close", () => {
  if (dlgSettings.returnValue !== "save") return;
  const s = state.config.settings;
  s.outputDevice = formSettings.outputDevice.value || null;
  s.monitorDevice = formSettings.monitorDevice.value || null;
  s.monitorVolume = Number(formSettings.monitorVolume.value) / 100;
  s.stopAllHotkey = formSettings.stopAllHotkey.dataset.accel || null;
  s.deckBrightness = Number(formSettings.deckBrightness.value);
  s.videoFullscreen = formSettings.videoFullscreen.checked;
  s.videoAlwaysOnTop = formSettings.videoAlwaysOnTop.checked;
  s.videoCloseOnEnd = formSettings.videoCloseOnEnd.checked;
  s.videoPreload = formSettings.videoPreload.checked;
  s.deckStopAllKeys = settingsStopKeys;
  for (const [serial, key] of Object.entries(settingsStopKeys)) {
    for (const b of state.config.buttons) if (deckKeyOf(b, serial) === key) delete b.deckKeys[serial];
  }
  renderGrid();
  renderDeck();
  save();
});

// ---------------------------------------------------------------------------
// Wiring
// ---------------------------------------------------------------------------

$("#btn-add").addEventListener("click", async () => {
  const paths = await invoke("pick_files", { multiple: true, images: false });
  if (paths.length) addFiles(paths);
});
$("#btn-settings").addEventListener("click", openSettings);
$("#btn-stop").addEventListener("click", () => invoke("stop_all_cmd"));
$("#master").addEventListener("input", (e) => {
  state.config.settings.masterVolume = Number(e.target.value) / 100;
  $("#master-val").textContent = e.target.value;
  save({ debounce: 150 });
});

// In-window hotkeys, used only when system-wide hotkeys are unavailable
// (otherwise the global grab would fire as well and play the sound twice).
window.addEventListener("keydown", (e) => {
  if (state.hotkeys.active || state.capturing || e.repeat) return;
  if (document.querySelector("dialog[open]")) return;
  if (e.target instanceof HTMLInputElement || e.target instanceof HTMLSelectElement) return;
  const accel = accelFromEvent(e);
  if (!accel) return;
  if (accel === state.config.settings.stopAllHotkey) {
    e.preventDefault();
    invoke("stop_all_cmd");
    return;
  }
  const b = state.config.buttons.find((x) => x.hotkey === accel);
  if (b) {
    e.preventDefault();
    invoke("trigger", { id: b.id });
  }
});

// File drag & drop from the OS (Tauri delivers real paths).
// Dropping onto a Stream Deck key puts the (first) new button on that key.
let fileDropKey = null;
getCurrentWebview().onDragDropEvent((event) => {
  const overlay = $("#drop-overlay");
  const { type, position } = event.payload;
  let key = null;
  if (position) {
    // Tauri reports physical pixels.
    const dpr = window.devicePixelRatio || 1;
    key = document.elementFromPoint(position.x / dpr, position.y / dpr)?.closest(".deck-key") ?? null;
  }
  if (key !== fileDropKey) {
    fileDropKey?.classList.remove("drop-ok");
    if (type === "enter" || type === "over") key?.classList.add("drop-ok");
    fileDropKey = key;
  }
  overlay.hidden = !(type === "enter" || type === "over") || !!key;
  if (type === "drop") addFiles(event.payload.paths || [], key && { serial: key.dataset.serial, key: Number(key.dataset.key) });
  if (type !== "enter" && type !== "over") {
    fileDropKey?.classList.remove("drop-ok");
    fileDropKey = null;
  }
});

function flash(id) {
  const tile = document.querySelector(`.tile[data-id="${CSS.escape(id)}"]`);
  if (!tile) return;
  tile.classList.remove("flash");
  void tile.offsetWidth;
  tile.classList.add("flash");
}

async function init() {
  // Subscribe first so no event is lost between the snapshot and the listeners.
  await listen("app-error", (e) => toast(e.payload));
  await listen("triggered", (e) => flash(e.payload));
  await listen("audio-playing", (e) => {
    const before = state.playing;
    state.playing = new Set(e.payload);
    document.querySelectorAll(".tile").forEach((t) => t.classList.toggle("playing", state.playing.has(t.dataset.id)));
    // Only redraw the Deck if a button with a deck key changed state.
    const changed = state.config.buttons.some((b) => Object.keys(b.deckKeys || {}).length && before.has(b.id) !== state.playing.has(b.id));
    if (changed) renderDeck();
  });
  await listen("deck-changed", (e) => {
    state.decks = e.payload;
    deckSent.clear();
    deckViewKey = "";
    renderGrid();
    renderStatus();
    renderDeck();
  });
  // The backend changed the config itself (moving old single-deck key assignments to a deck).
  await listen("config-changed", (e) => {
    state.config = e.payload;
    renderAll();
  });
  await listen("deck-error", (e) => {
    state.deckError = e.payload;
    renderStatus();
  });
  await listen("hotkey-status", (e) => {
    state.hotkeys = e.payload;
    renderStatus();
  });

  const s = await invoke("get_state");
  state.config = s.config;
  state.decks = s.decks;
  state.deckError = s.deckError;
  state.hotkeys = s.hotkeys;
  state.wayland = s.wayland;
  state.platform = s.platform;
  $("#config-path").textContent = s.configPath;
  renderAll();
}

init().catch((e) => toast(`Startup failed: ${e}`));
