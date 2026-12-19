import "./overlay.css";
import { listen } from "@tauri-apps/api/event";
import cursor32 from "@brand/icons/cursor-32.png";
import cursor64 from "@brand/icons/cursor-64.png";
import { bridge, subscribeSnapshot } from "./bridge";
import type { TaskSnapshot } from "./types";

const CURSOR_EVENT = "gemdive://cursor";
const CAPTURE_RECT_EVENT = "gemdive://capture-rect";

interface CursorUpdate {
  x: number;
  y: number;
  gliding: boolean;
  following?: boolean;
  originX?: number;
  originY?: number;
}

interface CaptureRectUpdate {
  x: number;
  y: number;
  width: number;
  height: number;
  originX: number;
  originY: number;
}

// Cursor PNG tip pixel sits at (2, 0.5..1) logical px from top-left.
const HOTSPOT_X = 2;
const HOTSPOT_Y = 1;

const cursorWrap = document.getElementById("cursorWrap")!;
const cursorImg = document.getElementById("cursorImg") as HTMLImageElement;
const cursorPill = document.getElementById("cursorPill")!;
const targetRing = document.getElementById("targetRing")!;
const somLayer = document.getElementById("somLayer")!;
const typingCaret = document.getElementById("typingCaret")!;
const edgeGlow = document.getElementById("edgeGlow")!;

// The glow frames the display Watch and Do capture. It lives in the same
// content-protected overlay as Gem's cursor.
async function placeEdgeGlow(): Promise<void> {
  const rect = await bridge.overlayCaptureRect().catch(() => null);
  const [x, y, w, h] = rect ?? [0, 0, window.innerWidth, window.innerHeight];
  Object.assign(edgeGlow.style, {
    left: `${x}px`,
    top: `${y}px`,
    width: `${w}px`,
    height: `${h}px`,
  });
}
void placeEdgeGlow();
window.addEventListener("resize", () => void placeEdgeGlow());

cursorImg.src = cursor32;
cursorImg.srcset = `${cursor32} 1x, ${cursor64} 2x`;

let liveCursor: CursorUpdate | null = null;
let originX = 0;
let originY = 0;
let cursorArrowVisible = false;

function positionCursor(
  gx: number,
  gy: number,
  hasPill: boolean,
  gliding: boolean,
  following = false,
): void {
  const lx = gx - originX;
  const ly = gy - originY;
  const tx = Math.round(lx - (cursorArrowVisible ? HOTSPOT_X : 0));
  const ty = Math.round(ly - (cursorArrowVisible ? HOTSPOT_Y : 0));
  cursorWrap.classList.toggle("gliding", gliding);
  cursorWrap.classList.toggle("following", !gliding && following);
  cursorWrap.style.transform = `translate3d(${tx}px, ${ty}px, 0)`;
  if (hasPill) {
    const nearRight = lx + cursorPill.offsetWidth + 44 > window.innerWidth;
    const nearBottom = ly + 112 > window.innerHeight;
    cursorWrap.classList.toggle("flip-left", nearRight);
    cursorWrap.classList.toggle("flip-up", nearBottom);
  }
}

function render(snap: TaskSnapshot): void {
  const ov = snap.overlay;
  const sharing = !snap.standby && snap.liveConnected &&
    (snap.mode === "watch" || snap.mode === "do") && snap.permissions.screenRecording;
  edgeGlow.hidden = !sharing;
  edgeGlow.classList.toggle("paused", snap.phase === "paused");
  edgeGlow.classList.toggle("mode-do", snap.mode === "do" && snap.phase !== "paused");
  const showWrap = ov.cursorVisible || Boolean(ov.pill);

  cursorArrowVisible = ov.cursorVisible;
  originX = ov.originX ?? 0;
  originY = ov.originY ?? 0;

  if (!ov.cursorVisible || (!snap.gateOpen && snap.mode !== "watch")) {
    liveCursor = null;
  }
  if (ov.targetRing && !liveCursor?.gliding) {
    liveCursor = null;
  }

  cursorWrap.classList.toggle("hidden", !showWrap);
  cursorWrap.classList.toggle("no-arrow", !ov.cursorVisible);
  cursorImg.hidden = !ov.cursorVisible;

  if (ov.pill) {
    // Leave the highlighted content unobstructed. The same label remains
    // visible in the Do island while the ring identifies the subject.
    cursorPill.hidden = Boolean(ov.targetRing && snap.mode === "do" && snap.phase === "running");
    cursorPill.textContent = ov.pill;
    cursorPill.className = `cursor-pill${ov.pillTone === "cobalt" ? "" : ` ${ov.pillTone}`}`;
  } else {
    cursorPill.hidden = true;
  }

  const gx = liveCursor ? liveCursor.x : ov.x;
  const gy = liveCursor ? liveCursor.y : ov.y;
  positionCursor(
    gx,
    gy,
    Boolean(ov.pill),
    liveCursor?.gliding ?? false,
    liveCursor?.following ?? false,
  );

  if (ov.targetRing) {
    targetRing.hidden = false;
    targetRing.style.left = `${ov.targetRing.x - originX}px`;
    targetRing.style.top = `${ov.targetRing.y - originY}px`;
    targetRing.style.width = `${ov.targetRing.width}px`;
    targetRing.style.height = `${ov.targetRing.height}px`;
  } else {
    targetRing.hidden = true;
  }

  if (ov.typingCaret) {
    typingCaret.hidden = false;
    typingCaret.style.left = `${ov.typingCaret.x - originX}px`;
    typingCaret.style.top = `${ov.typingCaret.y - originY - 9}px`;
  } else {
    typingCaret.hidden = true;
  }

  const markers = snap.devMode ? (ov.elementMarkers ?? []) : [];
  somLayer.replaceChildren();
  for (const m of markers) {
    const box = document.createElement("div");
    box.className = "som-box";
    box.style.left = `${m.rect.x - originX}px`;
    box.style.top = `${m.rect.y - originY}px`;
    box.style.width = `${m.rect.width}px`;
    box.style.height = `${m.rect.height}px`;
    const tag = document.createElement("span");
    tag.className = "som-tag";
    tag.textContent = `#${m.id}`;
    box.appendChild(tag);
    somLayer.appendChild(box);
  }
}

void listen<CaptureRectUpdate>(CAPTURE_RECT_EVENT, (event) => {
  const { x, y, width, height, originX: ox, originY: oy } = event.payload;
  originX = ox;
  originY = oy;
  Object.assign(edgeGlow.style, {
    left: `${x}px`,
    top: `${y}px`,
    width: `${width}px`,
    height: `${height}px`,
  });
});

void listen<CursorUpdate>(CURSOR_EVENT, (event) => {
  liveCursor = event.payload;
  if (typeof event.payload.originX === "number") originX = event.payload.originX;
  if (typeof event.payload.originY === "number") originY = event.payload.originY;
  positionCursor(
    event.payload.x,
    event.payload.y,
    !cursorPill.hidden,
    event.payload.gliding,
    Boolean(event.payload.following),
  );
});

void subscribeSnapshot(render);
