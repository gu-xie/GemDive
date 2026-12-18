(() => {
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const systemDarkQuery = window.matchMedia("(prefers-color-scheme: dark)");
  const themeToggle = document.getElementById("themeToggle");
  const THEME_STORAGE_KEY = "gemdive-theme";

  function isDarkTheme() {
    const explicit = document.documentElement.dataset.theme;
    if (explicit === "dark") return true;
    if (explicit === "light") return false;
    return systemDarkQuery.matches;
  }

  function syncThemeUI() {
    if (!themeToggle) return;
    const dark = isDarkTheme();
    const label = dark ? "Switch to light mode" : "Switch to dark mode";
    themeToggle.setAttribute("aria-label", label);
    themeToggle.setAttribute("title", label);
  }

  function setTheme(next) {
    const systemTheme = systemDarkQuery.matches ? "dark" : "light";
    if (next === systemTheme) {
      delete document.documentElement.dataset.theme;
      try {
        localStorage.removeItem(THEME_STORAGE_KEY);
      } catch {}
    } else {
      document.documentElement.dataset.theme = next;
      try {
        localStorage.setItem(THEME_STORAGE_KEY, next);
      } catch {}
    }
    syncThemeUI();
    if (typeof drawSignal === "function") drawSignal(lastSignalTime);
  }

  if (themeToggle) {
    themeToggle.addEventListener("click", () => {
      setTheme(isDarkTheme() ? "light" : "dark");
    });
  }

  systemDarkQuery.addEventListener("change", () => {
    const explicit = document.documentElement.dataset.theme;
    const systemTheme = systemDarkQuery.matches ? "dark" : "light";
    if (explicit === systemTheme) {
      delete document.documentElement.dataset.theme;
      try {
        localStorage.removeItem(THEME_STORAGE_KEY);
      } catch {}
    }
    syncThemeUI();
    if (typeof drawSignal === "function") drawSignal(lastSignalTime);
  });

  syncThemeUI();

  /* ==================== Interactive Desktop Stage ==================== */
  const desktop = document.getElementById("desktop");
  const sandbox = document.getElementById("sandbox");
  const cursor = document.getElementById("gdCursor");
  const trail = document.getElementById("gdTrail");
  const cursorImg = document.getElementById("gdCursorImg");
  const pill = document.getElementById("gdPill");
  const mbLabel = document.getElementById("mbLabel");
  const dockWave = document.getElementById("dockWave");
  const dockMode = document.getElementById("dockMode");
  const dockSub = document.getElementById("dockSub");
  const dockStop = document.getElementById("dockStop");
  const fltOverdue = document.getElementById("fltOverdue");
  const clickRipple = document.getElementById("clickRipple");
  const searchBox = document.getElementById("searchBox");
  const searchTxt = document.getElementById("searchTxt");
  const stageHint = document.getElementById("stageHint");
  const autoPlayBtn = document.getElementById("autoPlayBtn");
  const chips = Array.from(document.querySelectorAll(".chip[data-st]"));
  const invRows = Array.from(document.querySelectorAll(".inv-row[data-status]"));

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
      filter: null,
    },
    listening: {
      anchor: () => ({ x: 320, y: 185 }),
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
      filter: null,
    },
    watching: {
      anchor: () => relCenter(fltOverdue, 10, 58),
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
      filter: "overdue",
    },
    preview: {
      anchor: () => relCenter(fltOverdue, 16, 4),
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
      filter: null,
      ripple: true,
    },
    typing: {
      anchor: () => relCenter(searchBox, -110, 0),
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
      filter: "northwind",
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
      filter: null,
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
  let typeTimer = null;
  let moveOrigin = null;

  function triggerRipple() {
    if (!clickRipple || reducedMotion) return;
    clickRipple.classList.remove("pop");
    void clickRipple.offsetWidth;
    clickRipple.classList.add("pop");
  }

  function startTypingText(target) {
    if (typeTimer !== null) {
      clearInterval(typeTimer);
      typeTimer = null;
    }
    if (reducedMotion) {
      searchTxt.innerHTML = `${target}<span class="caret"></span>`;
      return;
    }
    let idx = 0;
    searchTxt.innerHTML = '<span class="caret"></span>';
    typeTimer = setInterval(() => {
      idx += 1;
      searchTxt.innerHTML = `${target.slice(0, idx)}<span class="caret"></span>`;
      if (idx >= target.length) {
        clearInterval(typeTimer);
        typeTimer = null;
      }
    }, 68);
  }

  function applyState(key, customHint) {
    const s = states[key];
    if (!s) return;
    const prev = current;
    current = key;
    moveOrigin = null;
    chips.forEach((c) => c.setAttribute("aria-pressed", String(c.dataset.st === key)));

    const pos = s.anchor();
    const hx = s.arrow ? 2 : 0;
    const hy = s.arrow ? 2 : 0;
    cursor.style.transform = `translate3d(${pos.x - hx}px, ${pos.y - hy}px, 0)`;
    cursor.classList.toggle("hidden", s.hidden);
    cursor.classList.toggle("no-arrow", !s.arrow);
    trail.style.transform = `translate3d(${pos.x}px, ${pos.y}px, 0)`;
    trail.classList.toggle("hidden", s.hidden || !s.arrow);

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
    // Watch and Do send the screen, so the demo shows the app's edge glow.
    desktop.classList.toggle("sharing", ["watching", "preview", "typing", "paused"].includes(key));
    desktop.classList.toggle("paused", key === "paused");

    fltOverdue.classList.toggle("ring", s.ring);
    fltOverdue.classList.toggle("selected", s.selected);
    if (s.ripple && prev !== "preview") {
      setTimeout(triggerRipple, 320);
    }

    searchBox.classList.toggle("typing", s.typing);
    if (s.typing) {
      startTypingText("Northwind");
    } else {
      if (typeTimer !== null) {
        clearInterval(typeTimer);
        typeTimer = null;
      }
      searchTxt.textContent = "Filter by client or invoice…";
    }

    invRows.forEach((row) => {
      const match =
        !s.filter ||
        row.dataset.status === s.filter ||
        row.dataset.client === s.filter;
      row.classList.toggle("dimmed", Boolean(s.filter) && !match);
      row.classList.toggle("matched", Boolean(s.filter) && match);
    });

    if (customHint) {
      stageHint.textContent = customHint;
    }
  }

  function stopAuto() {
    if (autoTimer !== null) {
      clearInterval(autoTimer);
      autoTimer = null;
      autoPlayBtn.textContent = "▶ Auto-play";
      autoPlayBtn.classList.remove("playing");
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

  function startAuto(startIndex = 0) {
    stopAuto();
    const order = ["listening", "watching", "preview", "typing", "paused"];
    let i = startIndex % order.length;
    autoPlayBtn.textContent = "❚❚ Pause demo";
    autoPlayBtn.classList.add("playing");
    applyState(order[i]);
    autoTimer = setInterval(() => {
      i = (i + 1) % order.length;
      applyState(order[i]);
    }, 2200);
  }

  autoPlayBtn.addEventListener("click", () => {
    if (autoTimer !== null) {
      stopAuto();
      return;
    }
    startAuto(0);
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

  /* ==================== Scroll Progress & Navbar ==================== */
  const navWrap = document.getElementById("navWrap");
  const scrollBar = document.getElementById("scrollBar");

  const links = Array.from(document.querySelectorAll(".nav-links a"));
  const glider = document.querySelector(".nav-glider");
  function positionGlider(link) {
    glider.style.opacity = link ? "1" : "0";
    if (!link) return;
    glider.style.width = link.offsetWidth + 20 + "px";
    glider.style.transform = "translateX(" + link.offsetLeft + "px)";
  }
  let active;
  for (const link of links) {
    link.addEventListener("mouseenter", () => positionGlider(link));
    link.addEventListener("mouseleave", () => positionGlider(active));
  }
  window.addEventListener("resize", () => positionGlider(active));
  function onScroll() {
    const y = window.scrollY;
    navWrap.classList.toggle("scrolled", y > 10);
    const max = document.documentElement.scrollHeight - window.innerHeight;
    const next = y >= max - 2 ? links.at(-1) : links.findLast(
      link => document.querySelector(link.hash).getBoundingClientRect().top <= innerHeight * .38
    );
    if (next !== active) {
      active?.removeAttribute("aria-current");
      active = next;
      active?.setAttribute("aria-current", "location");
      positionGlider(active);
    }
    const pct = max > 0 ? Math.min(100, Math.max(0, (y / max) * 100)) : 0;
    scrollBar.style.width = `${pct}%`;
  }
  window.addEventListener("scroll", onScroll, { passive: true });
  onScroll();

  /* ==================== Scroll Reveals & Metric Count-Up ==================== */
  const revealEls = Array.from(document.querySelectorAll("[data-reveal]"));
  if (!reducedMotion && "IntersectionObserver" in window) {
    const io = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          entry.target.classList.add("is-visible");
          const counter = entry.target.querySelector("[data-count]");
          if (counter && !counter.dataset.counted) {
            counter.dataset.counted = "1";
            animateCount(counter);
          }
          io.unobserve(entry.target);
        }
      },
      { threshold: 0.14, rootMargin: "0px 0px -36px 0px" },
    );
    revealEls.forEach((el) => io.observe(el));
  } else {
    revealEls.forEach((el) => el.classList.add("is-visible"));
  }

  function animateCount(el) {
    const target = Number(el.dataset.count || 0);
    const prefix = el.dataset.prefix || "";
    const suffix = el.dataset.suffix || "";
    const start = performance.now();
    const duration = 700;
    function step(now) {
      const p = Math.min(1, (now - start) / duration);
      const eased = 1 - Math.pow(1 - p, 3);
      el.textContent = `${prefix}${Math.round(target * eased)}${suffix}`;
      if (p < 1) requestAnimationFrame(step);
    }
    requestAnimationFrame(step);
  }

  /* ==================== 3D Card Tilt & Specular Spotlight ==================== */
  if (!reducedMotion) {
    const tiltCards = Array.from(document.querySelectorAll("[data-tilt]"));
    tiltCards.forEach((card) => {
      card.addEventListener("pointermove", (e) => {
        if (e.pointerType !== "mouse") return;
        const r = card.getBoundingClientRect();
        const x = e.clientX - r.left;
        const y = e.clientY - r.top;
        const px = x / r.width - 0.5;
        const py = y / r.height - 0.5;
        card.style.setProperty("--mx", `${x}px`);
        card.style.setProperty("--my", `${y}px`);
        card.style.transform = `perspective(900px) rotateX(${(-py * 5).toFixed(2)}deg) rotateY(${(
          px * 5
        ).toFixed(2)}deg) translateY(-4px)`;
      });
      card.addEventListener("pointerleave", () => {
        card.style.transform = "";
      });
    });

  }

  // Draw a fading ribbon of phase-shifted voice signals behind the cursor.
  const signal = document.getElementById("signal");
  const ctx = signal.getContext("2d");
  let frame;
  let lastSignalTime = 0;
  function drawSignal(time) {
    lastSignalTime = time;
    const w = signal.width;
    const h = signal.height;
    ctx.clearRect(0, 0, w, h);
    const dark = isDarkTheme();
    const ink = ctx.createLinearGradient(0, 0, w, 0);
    ink.addColorStop(0, "transparent");
    ink.addColorStop(.32, dark ? "#3b82f6" : "#237aff");
    ink.addColorStop(.55, dark ? "#43f0f7" : "#05badf");
    ink.addColorStop(.8, dark ? "#6366f1" : "#4751ff");
    ink.addColorStop(1, "transparent");
    ctx.strokeStyle = ink;
    ctx.globalAlpha = dark ? .46 : .36;
    ctx.lineWidth = w / 1050;
    for (let i = 0; i < 38; i++) {
      ctx.beginPath();
      for (let x = 0; x <= 320; x++) {
        const u = x / 320;
        const phase = time / 1500 + i * .065;
        const amplitude = .18 * Math.sin(u * Math.PI);
        const wave = Math.sin(u * 16 + phase) * Math.cos(u * 6 - phase * .6);
        ctx.lineTo(u * w, h * (.52 + amplitude * wave + .002 * (i - 19)));
      }
      ctx.stroke();
    }
  }
  new ResizeObserver(() => {
    signal.width = signal.clientWidth * 2;
    signal.height = signal.clientHeight * 2;
    drawSignal(0);
  }).observe(signal);
  function animateSignal(time) {
    drawSignal(time);
    frame = requestAnimationFrame(animateSignal);
  }
  if (!reducedMotion) {
    const toggle = document.querySelector(".motion-toggle");
    toggle.hidden = false;
    let visible = false;
    let paused = false;
    function updateSignal() {
      cancelAnimationFrame(frame);
      if (visible && !paused) frame = requestAnimationFrame(animateSignal);
    }
    toggle.addEventListener("click", () => {
      paused = !paused;
      toggle.closest(".visual").classList.toggle("still", paused);
      toggle.textContent = paused ? "▶" : "Ⅱ";
      toggle.setAttribute("aria-label", paused ? "Play illustration" : "Pause illustration");
      updateSignal();
    });
    new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      updateSignal();
    }).observe(signal);
  }

  /* ==================== Copy Quickstart Commands ==================== */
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

  requestAnimationFrame(() => {
    if (reducedMotion) {
      applyState("preview");
    } else {
      // Start auto-playing from the preview state so the hero feels alive immediately.
      startAuto(2);
    }
  });
})();
