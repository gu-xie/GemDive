import "./overlay.css";
import cursor32 from "@brand/icons/cursor-32.png";
import cursor64 from "@brand/icons/cursor-64.png";
import { subscribeSnapshot } from "./bridge";
import type { TaskSnapshot } from "./types";

// Approved cursor hotspot is (2, 2) logical pixels from the top left.
const HOTSPOT_X = 2;
const HOTSPOT_Y = 2;

const cursorWrap = document.getElementById("cursorWrap")!;
const cursorImg = document.getElementById("cursorImg") as HTMLImageElement;
const cursorPill = document.getElementById("cursorPill")!;
const targetRing = document.getElementById("targetRing")!;
const typingCaret = document.getElementById("typingCaret")!;

cursorImg.src = cursor32;
cursorImg.srcset = `${cursor32} 1x, ${cursor64} 2x`;

function render(snap: TaskSnapshot): void {
  const ov = snap.overlay;
  const showWrap = ov.cursorVisible || Boolean(ov.pill);

  cursorWrap.classList.toggle("hidden", !showWrap);
  cursorWrap.classList.toggle("no-arrow", !ov.cursorVisible);
  cursorImg.hidden = !ov.cursorVisible;

  const tx = Math.round(ov.x - (ov.cursorVisible ? HOTSPOT_X : 0));
  const ty = Math.round(ov.y - (ov.cursorVisible ? HOTSPOT_Y : 0));
  cursorWrap.style.transform = `translate3d(${tx}px, ${ty}px, 0)`;

  if (ov.pill) {
    cursorPill.hidden = false;
    cursorPill.textContent = ov.pill;
    cursorPill.className = `cursor-pill${ov.pillTone === "cobalt" ? "" : ` ${ov.pillTone}`}`;
    const nearRight = ov.x + cursorPill.offsetWidth + 36 > window.innerWidth;
    const nearBottom = ov.y + 64 > window.innerHeight;
    cursorWrap.classList.toggle("flip-left", nearRight);
    cursorWrap.classList.toggle("flip-up", nearBottom);
  } else {
    cursorPill.hidden = true;
  }

  if (ov.targetRing) {
    targetRing.hidden = false;
    targetRing.style.left = `${ov.targetRing.x}px`;
    targetRing.style.top = `${ov.targetRing.y}px`;
    targetRing.style.width = `${ov.targetRing.width}px`;
    targetRing.style.height = `${ov.targetRing.height}px`;
  } else {
    targetRing.hidden = true;
  }

  if (ov.typingCaret) {
    typingCaret.hidden = false;
    typingCaret.style.left = `${ov.typingCaret.x}px`;
    typingCaret.style.top = `${ov.typingCaret.y - 9}px`;
  } else {
    typingCaret.hidden = true;
  }
}

void subscribeSnapshot(render);
