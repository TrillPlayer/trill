// Covers are decoded at the cell's size in device pixels, in steps so a
// small resize doesn't re-decode everything, and fetched at 300 or 600 to
// match the tiles elsewhere. Decoded covers share a memory budget, though the
// covers on screen always fit; the canvas is at most 4096 pixels across.
const ART_STEP = 64;
const MAX_ART = 600;
const BITMAP_BUDGET = 48 * 2 ** 20;
const MAX_BITMAPS = 96;
const MAX_CANVAS = 4096;
const ART_REQUESTS = 4;
const ALBUM_BATCH = 72;
const CELL_HISTORY = 300;
const ANGLE = -2 * Math.PI / 180;
const COS = Math.cos(ANGLE);
const SIN = Math.sin(ANGLE);
const seed = () => Math.floor(Math.random() * 2 ** 32);
const cellKey = (x, y) => `${x},${y}`;

// Only album metadata survives a trip to an album page and Back.
export function randomGridSession({ initial = [], seed: initialSeed = seed(), count }) {
  return {
    x: 0, y: 0, cells: new Map(), queue: [...initial], sample: initial,
    seed: initialSeed, offset: initial.length, small: initial.length > 0 && initial.length >= count,
  };
}

function cellSize(width, height) {
  const portrait = width < height * .9;
  const columns = portrait ? 3.35 : width < 960 ? 4.55 : 5.9;
  const rows = portrait ? 5.25 : height < 520 ? 2.65 : 3.4;
  return Math.max(Math.min(width / columns, height / rows), Math.max(width, height) / 8);
}

// Speed is in covers per millisecond. The quadratic term gives quick flicks
// more range while a slow release still settles close to the finger.
function flickDistance(speed) {
  return Math.min(18, speed * (150 + 9000 * speed));
}

async function decodeCover(blob, artSize) {
  if (typeof createImageBitmap === "function") {
    return createImageBitmap(blob, { resizeWidth: artSize, resizeHeight: artSize, resizeQuality: "high" });
  }
  const image = new Image();
  const url = URL.createObjectURL(blob);
  try {
    image.src = url;
    await image.decode();
    return image;
  } finally { URL.revokeObjectURL(url); }
}

function releaseCover(image) {
  if (image.close) image.close();
  else image.removeAttribute("src");
}

export function mountRandomGrid(session, { make, closeIcon, cover, load, close, fullscreen, open, options }) {
  const lifetime = new AbortController();
  const { signal } = lifetime;
  const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)");
  const art = new Map();
  const fetching = new Map();
  const failedArt = new Set();
  let visible = [];
  let needed = new Set();
  let width, height, size, scale;
  let artSize = 256, fetchSize = 300, maxBitmaps = 64;
  let windowKey = "";
  let frame = 0, wheelTimer;
  let gesture, motion;
  let albumRequest = false, failedAlbums = false, emptyAlbums = false;
  let headingAlbum;

  const canvas = make("canvas", {
    tabindex: 0, role: "group", "aria-label": "Random album covers",
    "aria-description": "Drag or swipe to browse. Use arrow keys to move and Enter to open the centred album.",
  });
  const context = canvas.getContext("2d", { alpha: false });
  if (!context) throw new Error("This browser couldn't start the album grid");

  const caption = make("b", {}, "Loading albums…");
  const artist = make("span");
  const live = make("div", { role: "status", class: "random-grid-announcement" });
  const action = make("button", { type: "button", class: "random-grid-caption", disabled: true, onclick: activate }, caption, artist);
  const dismiss = make("button", {
    type: "button", class: "btn random-grid-close", "aria-label": "Close album grid", title: "Close album grid", onclick: close,
  }, closeIcon);
  const dialog = make("dialog", { class: "random-grid-dialog", "aria-label": "Random album grid" },
    canvas, dismiss, action, live);
  dialog.addEventListener("cancel", (event) => { event.preventDefault(); close(); }, { signal });
  dialog.addEventListener("close", unmount, { once: true, signal });
  document.body.append(dialog);
  dialog.showModal();
  fullscreen?.(true);
  canvas.focus({ preventScroll: true });

  function updateCaption() {
    const selected = session.cells.get(cellKey(Math.round(session.x), Math.round(session.y)));
    const status = failedAlbums ? "Couldn't load albums. Try again." : emptyAlbums ? "No albums to browse" : "Loading albums…";
    const title = selected?.album || status;
    if (headingAlbum === selected && caption.textContent === title) return;
    headingAlbum = selected;
    caption.textContent = title;
    artist.textContent = selected?.artist || "";
    action.disabled = !selected && !failedAlbums;
    action.setAttribute("aria-label", selected ? `Open ${title}` : title);
    live.textContent = selected?.artist ? `${title}, ${selected.artist}` : title;
  }

  function activate() {
    if (headingAlbum) open(headingAlbum);
    else if (failedAlbums) {
      failedAlbums = false;
      updateCaption();
      refillAlbums();
    }
  }

  function schedule() {
    if (!frame && !signal.aborted) frame = requestAnimationFrame(render);
  }

  function pumpArt() {
    if (signal.aborted) return;
    for (const src of needed) {
      if (fetching.size >= ART_REQUESTS || art.size + fetching.size >= maxBitmaps) return;
      if (art.has(src) || fetching.has(src) || failedArt.has(src)) continue;
      const request = new AbortController();
      fetching.set(src, request);
      const decodeSize = artSize;
      fetch(src, { signal: request.signal }).then((response) => {
        if (!response.ok) throw new Error("Artwork unavailable");
        return response.blob();
      }).then((blob) => decodeCover(blob, decodeSize)).then((image) => {
        if (signal.aborted || request.signal.aborted || !needed.has(src) || decodeSize !== artSize) releaseCover(image);
        else {
          art.set(src, image);
          schedule();
        }
      }).catch(() => {
        if (!request.signal.aborted && !signal.aborted) {
          failedArt.add(src);
          if (failedArt.size > 128) failedArt.delete(failedArt.values().next().value);
        }
      }).finally(() => {
        fetching.delete(src);
        pumpArt();
      });
    }
  }

  function setArtSources(sources) {
    needed = new Set(sources);
    for (const [src, image] of art) {
      if (needed.has(src)) continue;
      art.delete(src);
      releaseCover(image);
    }
    for (const [src, request] of fetching) {
      if (!needed.has(src)) request.abort();
    }
    pumpArt();
  }

  async function refillAlbums() {
    if (albumRequest || emptyAlbums || failedAlbums || session.small || session.queue.length >= 28 || signal.aborted) return;
    albumRequest = true;
    try {
      const offset = session.offset;
      const reply = await load(offset, ALBUM_BATCH, session.seed, signal);
      if (signal.aborted) return;
      const rows = reply.albums_loop || [];
      if (rows.length) {
        session.queue.push(...rows);
        session.sample = rows;
      } else if (!session.sample.length) {
        emptyAlbums = true;
      }
      const total = Number(reply.count);
      session.small = offset === 0 && rows.length > 0 && rows.length >= total;
      const more = rows.length > 0 && (Number.isFinite(total) ? offset + rows.length < total : rows.length === ALBUM_BATCH);
      session.offset = more ? offset + rows.length : 0;
      if (!more) session.seed = seed();
      windowKey = "";
      schedule();
    } catch {
      if (!signal.aborted) {
        failedAlbums = true;
        updateCaption();
      }
    } finally { albumRequest = false; }
  }

  function layoutTiles() {
    const halfCols = (width * COS + height * Math.abs(SIN)) / (2 * size);
    const halfRows = (height * COS + width * Math.abs(SIN)) / (2 * size);
    const left = Math.floor(session.x - halfCols + .5);
    const right = Math.floor(session.x + halfCols + .5);
    const top = Math.floor(session.y - halfRows + .5);
    const bottom = Math.floor(session.y + halfRows + .5);
    const cx = Math.round(session.x), cy = Math.round(session.y);
    const nextKey = `${left},${right},${top},${bottom},${cx},${cy}`;
    if (windowKey === nextKey) return;
    windowKey = nextKey;

    const tiles = [];
    for (let y = top - 1; y <= bottom + 1; y++) {
      for (let x = left - 1; x <= right + 1; x++) {
        tiles.push({ x, y, key: cellKey(x, y), visible: x >= left && x <= right && y >= top && y <= bottom });
      }
    }
    tiles.sort((a, b) => Number(b.visible) - Number(a.visible)
      || Math.abs(a.x - cx) + Math.abs(a.y - cy) - Math.abs(b.x - cx) - Math.abs(b.y - cy));
    const nearby = new Set(tiles.map(({ key }) => session.cells.get(key)?.id).filter((id) => id != null));
    const sources = new Set();
    visible = [];
    for (const tile of tiles) {
      let album = session.cells.get(tile.key);
      if (!album) {
        const fresh = session.queue.findIndex(({ id }) => !nearby.has(id));
        if (fresh !== -1) album = session.queue.splice(fresh, 1)[0];
        else if (session.small || failedAlbums) {
          const choices = session.sample.filter(({ id }) => !nearby.has(id));
          const options = choices.length ? choices : session.sample;
          album = options[Math.floor(Math.random() * options.length)];
        } else album = session.queue.shift();
      }
      if (album) {
        nearby.add(album.id);
        // Refresh the insertion order so distant cells can be dropped first.
        session.cells.delete(tile.key);
        session.cells.set(tile.key, album);
      }
      const src = album && cover(album, fetchSize);
      if (src && sources.size < maxBitmaps) sources.add(src);
      if (tile.visible) visible.push({ x: tile.x, y: tile.y, src });
    }
    while (session.cells.size > CELL_HISTORY) session.cells.delete(session.cells.keys().next().value);
    setArtSources(sources);
    refillAlbums();
    if (!motion && !gesture) updateCaption();
  }

  function draw() {
    context.setTransform(scale, 0, 0, scale, 0, 0);
    context.fillStyle = "#0A0C0B";
    context.fillRect(0, 0, width, height);
    context.save();
    context.translate(width / 2, height / 2);
    context.rotate(ANGLE);
    context.fillStyle = "#212523";
    for (const tile of visible) {
      const x = (tile.x - session.x - .5) * size;
      const y = (tile.y - session.y - .5) * size;
      const image = art.get(tile.src);
      // A fraction of a pixel of overlap keeps rotated covers flush.
      if (image) context.drawImage(image, x, y, size + .5, size + .5);
      else context.fillRect(x, y, size + .5, size + .5);
    }
    context.strokeStyle = "#7CFFE6";
    context.lineWidth = 3;
    context.strokeRect(-size / 2, -size / 2, size, size);
    context.restore();
  }

  function render(now) {
    frame = 0;
    if (signal.aborted || !size) return;
    if (motion) {
      const t = Math.max(0, Math.min(1, (now - motion.start) / motion.duration));
      const ease = 1 - (1 - t) ** 3;
      session.x = motion.x + (motion.toX - motion.x) * ease;
      session.y = motion.y + (motion.toY - motion.y) * ease;
      if (t >= 1) {
        motion = null;
        updateCaption();
      }
    }
    layoutTiles();
    draw();
    if (motion) schedule();
  }

  function snap(x = Math.round(session.x), y = Math.round(session.y), duration = 180, kind = "snap") {
    if (reducedMotion.matches || Math.hypot(x - session.x, y - session.y) < .005) {
      motion = null;
      session.x = x;
      session.y = y;
      updateCaption();
    } else {
      motion = { kind, duration, x: session.x, y: session.y, toX: x, toY: y, start: performance.now() };
    }
    schedule();
  }

  function localDelta(x, y) {
    return [(x * COS + y * SIN) / size, (y * COS - x * SIN) / size];
  }

  function cellAt(event) {
    const rect = canvas.getBoundingClientRect();
    const [dx, dy] = localDelta(event.clientX - rect.left - width / 2, event.clientY - rect.top - height / 2);
    return [Math.round(session.x + dx), Math.round(session.y + dy)];
  }

  let hold, held = false;
  function showOptions(event) {
    const album = event ? session.cells.get(cellKey(...cellAt(event))) : headingAlbum;
    if (album) options?.(album, canvas, event);
  }
  canvas.addEventListener("contextmenu", event => {
    event.preventDefault();
    if (!held && !gesture?.dragging) showOptions(event);
    held = true;
    clearTimeout(hold);
  }, { signal });
  canvas.addEventListener("touchend", event => {
    if (held && event.cancelable) event.preventDefault();
  }, { signal, passive: false });
  canvas.addEventListener("pointerdown", (event) => {
    held = false;
    if (event.button !== 0 || gesture || !size) return;
    motion = null;
    clearTimeout(wheelTimer);
    canvas.focus({ preventScroll: true });
    canvas.setPointerCapture(event.pointerId);
    if (event.pointerType !== "mouse") hold = setTimeout(() => {
      held = true;
      showOptions(event);
    }, 480);
    gesture = {
      id: event.pointerId, startX: event.clientX, startY: event.clientY, x: event.clientX, y: event.clientY,
      time: event.timeStamp, vx: 0, vy: 0, dragging: false,
    };
  }, { signal });

  canvas.addEventListener("pointermove", (event) => {
    if (gesture?.id !== event.pointerId) return;
    if (held) return;
    if (!gesture.dragging) {
      if (Math.hypot(event.clientX - gesture.startX, event.clientY - gesture.startY) < 6) return;
      clearTimeout(hold);
      gesture.dragging = true;
    }
    const [dx, dy] = localDelta(event.clientX - gesture.x, event.clientY - gesture.y);
    const dt = Math.max(8, event.timeStamp - gesture.time);
    session.x -= dx;
    session.y -= dy;
    gesture.vx = gesture.vx * .35 - dx / dt * .65;
    gesture.vy = gesture.vy * .35 - dy / dt * .65;
    gesture.x = event.clientX;
    gesture.y = event.clientY;
    gesture.time = event.timeStamp;
    schedule();
  }, { signal });

  function endPointer(event) {
    if (gesture?.id !== event.pointerId) return;
    const drag = gesture;
    gesture = null;
    clearTimeout(hold);
    if (held) return;
    if (event.type !== "pointerup") { snap(); return; }
    if (drag.dragging) {
      const speed = Math.hypot(drag.vx, drag.vy);
      if (!reducedMotion.matches && speed > .0018 && event.timeStamp - drag.time < 120) {
        const distance = flickDistance(speed);
        const x = Math.round(session.x + drag.vx / speed * distance);
        const y = Math.round(session.y + drag.vy / speed * distance);
        snap(x, y, 210 + distance * 38, "flick");
      } else snap();
      return;
    }
    const [x, y] = cellAt(event);
    const album = session.cells.get(cellKey(x, y));
    if (album) {
      session.x = x;
      session.y = y;
      open(album);
    } else if (failedAlbums) activate();
    else snap(x, y);
  }

  for (const event of ["pointerup", "pointercancel", "lostpointercapture"]) canvas.addEventListener(event, endPointer, { signal });
  // The wheel follows the grid, not the window: down is the next row of
  // covers along the tilt, and sideways is along the row. A notched mouse
  // wheel steps one cover per notch; a trackpad pans smoothly, held to one
  // axis when the swipe is mostly along it, then settles on the nearest cover.
  let wheelPan = null;
  function stepTo(dx, dy) {
    clearTimeout(wheelTimer);
    const x = motion?.kind === "snap" ? motion.toX : Math.round(session.x);
    const y = motion?.kind === "snap" ? motion.toY : Math.round(session.y);
    snap(x + dx, y + dy);
  }
  function notched(event) {
    if (event.deltaMode !== 0) return true;
    const legacy = event.wheelDeltaY || event.wheelDeltaX || 0;
    if (legacy && legacy % 120 === 0 && !(event.deltaX && event.deltaY)) return true;
    const big = Math.max(Math.abs(event.deltaX), Math.abs(event.deltaY));
    return big >= 50 && Number.isInteger(event.deltaX) && Number.isInteger(event.deltaY) && !(event.deltaX && event.deltaY);
  }
  canvas.addEventListener("wheel", (event) => {
    if (event.ctrlKey || gesture || !size) return;
    event.preventDefault();
    let ddx = event.deltaX, ddy = event.deltaY;
    // Shift turns a plain wheel sideways where the browser hasn't already.
    if (event.shiftKey && !ddx) [ddx, ddy] = [ddy, 0];
    if (notched(event)) {
      wheelPan = null;
      if (Math.abs(ddx) > Math.abs(ddy)) stepTo(Math.sign(ddx), 0);
      else if (ddy) stepTo(0, Math.sign(ddy));
      return;
    }
    motion = null;
    const unit = 1 / size;
    if (!wheelPan) wheelPan = { x: 0, y: 0, axis: null };
    wheelPan.x += ddx;
    wheelPan.y += ddy;
    if (!wheelPan.axis && Math.hypot(wheelPan.x, wheelPan.y) > 6) {
      const ax = Math.abs(wheelPan.x), ay = Math.abs(wheelPan.y);
      wheelPan.axis = ay > ax * 2 ? "y" : ax > ay * 2 ? "x" : "free";
    }
    if (wheelPan.axis !== "y") session.x += ddx * unit;
    if (wheelPan.axis !== "x") session.y += ddy * unit;
    clearTimeout(wheelTimer);
    wheelTimer = setTimeout(() => {
      const pan = wheelPan;
      wheelPan = null;
      // Settle on the cover the swipe was heading for once it's most of the way.
      const lean = (v, d) => Math.round(v + Math.sign(d) * .2);
      snap(pan?.axis === "y" ? Math.round(session.x) : lean(session.x, pan?.x || 0),
        pan?.axis === "x" ? Math.round(session.y) : lean(session.y, pan?.y || 0));
    }, 140);
    schedule();
  }, { passive: false, signal });

  dialog.addEventListener("keydown", (event) => {
    if (event.target !== canvas && event.target !== action) return;
    if (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey)) {
      event.preventDefault();
      showOptions();
      return;
    }
    const arrows = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] };
    const step = arrows[event.key];
    if (step && !event.altKey && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      wheelPan = null;
      stepTo(step[0], step[1]);
    } else if (event.key === "Enter" && event.target === canvas && !event.repeat) {
      event.preventDefault();
      if (!motion && !gesture) activate();
    }
  }, { signal });

  const resize = new ResizeObserver(([entry]) => {
    ({ width, height } = entry.contentRect);
    if (!width || !height) { size = 0; return; }
    size = cellSize(width, height);
    scale = Math.min(devicePixelRatio || 1, 3, MAX_CANVAS / Math.max(width, height));
    canvas.width = Math.round(width * scale);
    canvas.height = Math.round(height * scale);
    sizeArt();
    windowKey = "";
    schedule();
  });
  resize.observe(canvas);

  // The most cells layoutTiles can show at once, then the largest cover size
  // that lets them all fit the bitmap budget.
  function sizeArt() {
    const cols = Math.ceil((width * COS + height * Math.abs(SIN)) / size) + 1;
    const rows = Math.ceil((height * COS + width * Math.abs(SIN)) / size) + 1;
    const onScreen = cols * rows;
    let next = Math.min(MAX_ART, Math.max(ART_STEP, Math.ceil(size * scale / ART_STEP) * ART_STEP));
    while (next > ART_STEP && onScreen * next * next * 4 > BITMAP_BUDGET) next -= ART_STEP;
    fetchSize = next <= 320 ? 300 : 600;
    maxBitmaps = Math.max(onScreen, Math.min(MAX_BITMAPS, Math.floor(BITMAP_BUDGET / (next * next * 4))));
    if (next === artSize) return;
    artSize = next;
    for (const request of fetching.values()) request.abort();
    for (const image of art.values()) releaseCover(image);
    art.clear();
  }

  function unmount() {
    if (signal.aborted) return;
    lifetime.abort();
    clearTimeout(hold);
    fullscreen?.(false);
    resize.disconnect();
    cancelAnimationFrame(frame);
    clearTimeout(wheelTimer);
    for (const request of fetching.values()) request.abort();
    for (const bitmap of art.values()) releaseCover(bitmap);
    art.clear();
    session.x = Math.round(session.x);
    session.y = Math.round(session.y);
    canvas.width = canvas.height = 1;
    if (dialog.open) dialog.close();
    dialog.remove();
  }

  return unmount;
}
