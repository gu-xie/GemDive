(() => {
  const desktop = document.getElementById("desktop");
  const sandbox = document.getElementById("sandbox");
  const cursor = document.getElementById("gdCursor");
  const cursorImg = document.getElementById("gdCursorImg");
  const pill = document.getElementById("gdPill");
  const mbLabel = document.getElementById("mbLabel");
  const dockWave = document.getElementById("dockWave");
  const dockMode = document.getElementById("dockMode");
  const dockSub = document.getElementById("dockSub");
  const dockStop = document.getElementById("dockStop");
  const fltOverdue = document.getElementById("fltOverdue");
  const searchBox = document.getElementById("searchBox");
  const searchTxt = document.getElementById("searchTxt");
  const stageHint = document.getElementById("stageHint");
  const autoPlayBtn = document.getElementById("autoPlayBtn");
  const chips = Array.from(document.querySelectorAll(".chip[data-st]"));

  const states = {
    idle: {
      anchor: () => ({ x: 140, y: 150 }),
      hidden: true,
      arrow: false,
      pill: "",
      pillCls: "",
      mb: "Standby",
      wave: "idle",
      mode: "Standby · ⌃ Space",
      sub: "Press ⌃ Space to talk or choose a mode",
      stop: "Ask",
      stopCls: "muted",
      ring: false,
      selected: false,
      typing: false,
    },
    listening: {
      anchor: () => ({ x: 300, y: 180 }),
      hidden: true,
      arrow: false,
      pill: "",
      pillCls: "",
      mb: "Talk",
      wave: "live",
      mode: "Talk · Listening",
      sub: "“Find my overdue December invoices for Acme…”",
      stop: "■ Stop · Esc",
      stopCls: "",
      ring: false,
      selected: false,
      typing: false,
    },
    watching: {
      anchor: () => relCenter(fltOverdue, 10, 56),
      hidden: false,
      arrow: true,
      pill: "Watching · 1 FPS",
      pillCls: "glacier",
      mb: "Watch",
      wave: "live",
      mode: "Watch · Sharing screen",
      sub: "“Two overdue invoices total $3,570. Want me to filter?”",
      stop: "■ Stop · Esc",
      stopCls: "",
      ring: false,
      selected: false,
      typing: false,
    },
    preview: {
      anchor: () => relCenter(fltOverdue, 18, 6),
      hidden: false,
      arrow: true,
      pill: "Click “Overdue”",
      pillCls: "",
      mb: "Do",
      wave: "live",
      mode: "Do · Previewing click",
      sub: "“Filtering to overdue December invoices…”",
      stop: "■ Stop · Esc",
      stopCls: "",
      ring: true,
      selected: false,
      typing: false,
    },
    typing: {
      anchor: () => relCenter(searchBox, -120, 0),
      hidden: false,
      arrow: false,
      pill: "Typing in Safari",
      pillCls: "",
      mb: "Do",
      wave: "live",
      mode: "Do · Typing",
      sub: "“Searching for Northwind Labs…”",
      stop: "■ Stop · Esc",
      stopCls: "",
      ring: false,
      selected: true,
      typing: true,
    },
    paused: {
      anchor: () => relCenter(fltOverdue, 10, 10),
      hidden: false,
      arrow: false,
      pill: "Paused · Your mouse",
      pillCls: "paused",
      mb: "Paused",
      wave: "paused",
      mode: "Paused · Interrupted",
      sub: "“Stopped before clicking. What should I change?”",
      stop: "Resume",
      stopCls: "resume",
      ring: false,
      selected: false,
      typing: false,
    },
  };

  function relCenter(el, dx = 0, dy = 0) {
    const dr = desktop.getBoundingClientRect();
    const er = el.getBoundingClientRect();
    return {
      x: Math.round(er.left - dr.left + er.width / 2 + dx),
      y: Math.round(er.top - dr.top + er.height / 2 + dy),
    };
  }

  let current = "preview";
  let autoTimer = null;
  let moveOrigin = null;

  function applyState(key, customHint) {
    const s = states[key];
    if (!s) return;
    current = key;
    moveOrigin = null;
    chips.forEach((c) => c.setAttribute("aria-pressed", String(c.dataset.st === key)));

    const pos = s.anchor();
    const hx = s.arrow ? 2 : 0;
    const hy = s.arrow ? 2 : 0;
    cursor.style.transform = `translate3d(${pos.x - hx}px, ${pos.y - hy}px, 0)`;
    cursor.classList.toggle("hidden", s.hidden);
    cursor.classList.toggle("no-arrow", !s.arrow);
    cursorImg.hidden = !s.arrow;
    pill.hidden = !s.pill;
    pill.textContent = s.pill;
    pill.className = `gd-pill${s.pillCls ? ` ${s.pillCls}` : ""}`;

    mbLabel.textContent = s.mb;
    dockWave.className = `wave ${s.wave}`;
    dockMode.textContent = s.mode;
    dockMode.classList.toggle("paused", key === "paused");
    dockSub.textContent = s.sub;
    dockStop.textContent = s.stop;
    dockStop.className = `dock-stop${s.stopCls ? ` ${s.stopCls}` : ""}`;
    fltOverdue.classList.toggle("ring", s.ring);
    fltOverdue.classList.toggle("selected", s.selected);
    searchBox.classList.toggle("typing", s.typing);
    searchTxt.innerHTML = s.typing
      ? 'Northwind<span class="caret"></span>'
      : "Filter by client or invoice…";

    if (customHint) {
      stageHint.textContent = customHint;
    }
  }

  function stopAuto() {
    if (autoTimer !== null) {
      clearInterval(autoTimer);
      autoTimer = null;
      autoPlayBtn.textContent = "▶ Auto-play";
    }
  }

  chips.forEach((c) =>
    c.addEventListener("click", () => {
      stopAuto();
      applyState(c.dataset.st);
    }),
  );

  dockStop.addEventListener("click", () => {
    stopAuto();
    if (current === "idle" || current === "paused") {
      applyState("preview", "Resumed — previewing target with fresh pixel check.");
    } else {
      applyState("paused", "Gate closed locally — no further input dispatched.");
    }
  });

  autoPlayBtn.addEventListener("click", () => {
    if (autoTimer !== null) {
      stopAuto();
      return;
    }
    const order = ["listening", "watching", "preview", "typing", "paused"];
    let i = 0;
    autoPlayBtn.textContent = "❚❚ Pause demo";
    applyState(order[0]);
    autoTimer = setInterval(() => {
      i = (i + 1) % order.length;
      applyState(order[i]);
    }, 1800);
  });

  // Real physical mouse takeover while acting in the simulated window.
  sandbox.addEventListener("pointermove", (e) => {
    if (e.pointerType !== "mouse") return;
    if (current !== "preview" && current !== "typing") return;
    if (!moveOrigin) {
      moveOrigin = [e.clientX, e.clientY];
      return;
    }
    if (Math.hypot(e.clientX - moveOrigin[0], e.clientY - moveOrigin[1]) > 14) {
      const t0 = performance.now();
      stopAuto();
      applyState("paused");
      const dt = Math.max(0.1, performance.now() - t0).toFixed(1);
      stageHint.textContent = `Takeover triggered in ${dt} ms — assistant arrow hidden, StopLatch closed locally.`;
    }
  });

  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && (current === "preview" || current === "typing")) {
      stopAuto();
      applyState("paused", "Esc pressed — run paused locally in < 1 ms.");
    }
  });

  window.addEventListener("resize", () => applyState(current));

  // Copy quickstart commands
  const copyBtn = document.getElementById("copyCmd");
  const installCode = document.getElementById("installCode");
  copyBtn.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(installCode.textContent.trim());
      copyBtn.textContent = "Copied!";
      setTimeout(() => (copyBtn.textContent = "Copy"), 1800);
    } catch {
      copyBtn.textContent = "Select & ⌘C";
    }
  });

  requestAnimationFrame(() => applyState("preview"));
})();
