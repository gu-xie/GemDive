# Changelog

All notable changes to GemDive are documented here. The release workflow reads the matching version section to populate both the GitHub Release notes and the in-app auto-updater (`latest.json`).

## [0.1.27]

### Faster automated checks
- Consolidated CI into a single parallel job and sped up the end-to-end suites. No change to app behavior.

## [0.1.26]

### More precise clicks and fewer repeated actions
- Simple navigation requests now skip the multi-step planner. Gem limits repeated clicks and Back shortcuts from a single spoken command.
- For named buttons like “New Game,” Gem checks the current window for a unique match and skips the click if it cannot find one.
- Follow-ups like “click it” keep the previous image in context. Gem distinguishes coordinates in a close-up from coordinates on the full screen and limits inspection retries.
- The island reports actions sent. A delivered click alone no longer reads as a completed task.

## [0.1.25]

### More reliable voice commands and image clicks
- Reduced duplicate key presses when you give directions by voice. Gem now keeps repeated directions in order and can continue a scroll when you say “keep going.”
- Gem checks the image region before clicking and separates scrolling from clicking so it can find the target again after the page moves.
- Asking Gem to highlight an object now shows a preview. In Do mode, the label moves to the island so you can see the highlighted area.
- The island shows the latest action and completed step count. Hover over the action to see the approved plan.

## [0.1.24]

### Cleaner overlay UX, faster web navigation, and snappy keyboard gameplay
- Hid `#1..#N` blue Set-of-Mark element highlight boxes from the user-facing overlay while keeping semantic `list_ui_elements` + `click_element` targeting active in the background, and fixed explicit `preview_target` labels so they anchor directly on the highlighted subject.
- Cut web navigation stalls by steering Gemini Live to open destination URLs directly (`open_url`), deduplicating local voice `OpenApp` commands against Live's `open_app` tool, instructing Hydrogen never to emit non-actionable `screenshot` actions, and fast-handing off `run_goal` on planner no-ops.
- Sped up rapid keyboard actions and games like 2048 by awaiting fresh post-move ScreenCaptureKit frames before `ActionVerified`, returning the latest `observation_id` directly in step/batch/approval tool results, exempting non-consent coordinate-less actions from expired `observation_id` rejections (while keeping fail-closed classification and strict pinning on pointer and consent-gated steps), exposing full step properties in `execute_batch`, and preventing premature mid-game `finish_task` calls.

## [0.1.23]

### Complete elimination of background system-wide AX crashes and richer diagnostics
- Removed all `AXUIElementCreateSystemWide()` calls from `gd_focus()` and `collect_visible_controls()` so macOS HIServices can never synchronously dispatch into GemDive's own `NSApplication`/`WKWebView` on a background thread (`_dispatch_assert_queue_fail` / `SIGTRAP`). Both now resolve the frontmost external normal app PID purely via thread-safe CoreGraphics `CGWindowListCopyWindowInfo` and query `AXUIElementCreateApplication(ext_pid)` directly.
- Added `faultingThreadName` and up to 30 scrubbed `faultingFrames` (with resolved `usedImages` names) directly into exported `gemdive-diagnostics-*.json` bundles so crash reports are self-contained.

## [0.1.22]

### macOS stability and Live navigation reliability
- Fixed macOS `SIGTRAP` (`_dispatch_assert_queue_fail`) and `SIGKILL` (`WebKit::crashDueToApplicationCallingMainThreadOnlyWebKitAPIFromBackgroundThread`) crashes caused by background threads querying Accessibility (`AXUIElementCopyAttributeValue`) on GemDive's own floating dock or window (`gd_focus`, `collect_visible_controls`, and `probe_element_at`).
- Replaced system-wide background AX hit-testing with external-process-only targeting via CoreGraphics window geometry (`AXUIElementCreateApplication`), preserving menu bar items, Dock bar targets, and Finder desktop icons while never touching GemDive's own `WKWebView` from a background thread.
- Fixed a 1 FPS `observation_id` race in `request_step` that caused repeated `"Screen changed"` rejections when the live screen-sharing stream ticked forward during model round-trip time.

## [0.1.21]

### Persistent crash diagnostics and telemetry
- Added a secret-scrubbed disk-backed telemetry flight recorder (`telemetry.jsonl`, auto-rotated at 512 KiB and bounded under 1 MB) that reloads recent events across restarts.
- Added unclean-exit crash detection (`active-session.json`), non-blocking panic-hook flight-recorder capture into rotated/scrubbed `crash.log`, and macOS `DiagnosticReports/*.ips` inspection (including large >256 KiB reports).
- Added a **Save telemetry & crash logs to disk** toggle, **Save Diagnostics…** bundle export, **Open Logs Folder**, and an automatic previous-crash banner in Settings → Telemetry.

### Non-pausing Chrome and speech navigation
- Removed automatic pausing on speech onset and typing while tasks are running so GemDive only pauses when explicitly asked to pause/stop, on double-`Esc`, or on hard security gates.
- Made screen settling tolerant of live browser animations (Chrome spinners, blinking carets) and `focus == 0` on routine keyboard/scroll actions while keeping consent-gated actions strictly focus-pinned.
- Introduced recoverable `Event::ActionFailed` + `Scheduler::fail()` so routine non-consent pre-check mismatches keep the task running and immediately share a fresh frame instead of pausing the session.

### Multimodal Decision 2 verify-and-drive completion loop
- Upgraded `gemini-decision-2` goal execution to inspect live screenshots alongside Accessibility controls and action history (`verify_and_drive_task`), automatically triggering follow-up AX clicks, scroll, Enter, or Hydrogen visual planning until the task is visually verified complete.
- Added automatic post-plan multimodal verification and a non-pausing `finish_task` multimodal pre-check with strict privacy and TOCTOU guards.

## [0.1.20]

### Compound workflows, skills, and workspace memory
- Added atomic multi-step batching (`execute_batch` / `Event::SubmitBatch`) so GemDive can validate and execute 1–8 heterogeneous guarded steps in one turn through the single-writer reducer, pausing mid-batch on sensitive consent sheets and discarding remaining steps on denial, expiry, or `Esc`/mouse takeover.
- Added SQLite-backed persistent workspace memory (`memory`) with deterministic secret/credential rejection (blocking API keys, tokens, private keys, and inline passwords) and reusable parameterized multi-step skills (`skills`, `run_skill`) whose rendered steps always pass through fail-closed risk classification.
- Added connect-time context injection for saved memories and skills, plus direct `open_app` and on-device Apple Vision OCR (`read_screen_text`, disabled in Talk mode and Secure Input).

### Streamable HTTP MCP, Settings UI, and cancellable execution
- Added Streamable HTTP + SSE JSON-RPC 2.0 transport (`url`, `headers`, `Mcp-Session-Id`) alongside stdio in `crates/gemdive-mcp`, and promoted connected MCP tools directly as typed `mcp__<server>__<tool>` Gemini Live declarations.
- Added a **Tools & Skills** tab in Settings to inspect and reload MCP servers and manage saved skills and workspace memories.
- Made guarded shell and MCP execution async and immediately cancellable on `Esc` / `StopLatch` (with Unix process-group cleanup and a 20 s command timeout).

## [0.1.19]

### MCP host and hybrid execution
- Added a built-in stdio JSON-RPC 2.0 MCP (Model Context Protocol) host (`crates/gemdive-mcp`) that auto-loads servers from `~/.config/gemdive/mcp.json` and exposes `list_mcp_tools` and `invoke_mcp_tool` to Gemini Live.
- Added guarded local shell execution (`run_command`), direct browser URL opening (`open_url` with strict `http://`/`https://` validation), and direct clipboard read/write (`clipboard`).
- Added fail-closed risk escalation for shell commands and MCP tools so read-only inspections run immediately while mutating, outbound (`Send`), destructive (`Delete`), and financial (`Pay`) operations automatically require the isolated review sheet (blocking voice approval on `Delete`/`Pay`/`Confirm`).

### Set-of-Mark semantic UI targeting
- Added `list_ui_elements` and `click_element` tools to inspect Accessibility controls and target buttons by semantic ID without pixel coordinate guessing.
- Added numbered Set-of-Mark badges (`#1`, `#2`, …) directly to the overlay while inspecting controls.

## [0.1.18]

### Deterministic simulation and closed-loop verification
- Added seeded Deterministic Simulation Testing (DST) in `gemdive-core` (`arena -- --dst`) checking 12 safety invariants across randomized fault-injected transitions, single-writer serialization, `StopLatch` interrupts, permission loss, consent rules, and session scope limits.
- Added the cross-platform `gemdive-sim` harness wiring the real `LiveSession` WebSocket client (`LiveSession::attach_socket`), `TaskController`, `StopLatch`, and guard checks to an in-process mock Gemini Live server and virtual desktop.
- Added an automated headless browser E2E suite (`npm --prefix ui run test:e2e`) covering the production Vite UI (`dock.html`, `overlay.html`, `consent.html`) and Speed Grid (`docs/arena.html`) with optional MP4 video recording (`test:e2e:record`), and enabled DST + E2E checks in CI.

## [0.1.17]

### Desktop control
- Gem now runs actions in order and checks the target window, screen region or keyboard focus before acting on a model suggestion. Switching displays requires a fresh view.
- Speaking during active work can pause Gem. Review the screen and choose Resume to continue.
- Gem can check whether a task succeeded on a fresh screenshot. If the result is unclear, review it before repeating an action.

### Voice and screen sharing
- Choose Push to talk in Settings to share microphone audio while holding your shortcut. Releasing the shortcut mutes outgoing audio while the session stays open. Watch and Do continue sharing the display.
- Gem can inspect a small area at full resolution and keep temporary notes across pages. Switch to Talk or end the session to clear them.

### Experimental local planning
- Enter an installed Ollama vision model in Settings to try local planning for clicks and scrolling. Each action requires a click or key to approve. Gemini still handles voice, routing and verification.

## [0.1.16]

### Instant onboarding voice previews
- Bundled normalized, silence-trimmed 24 kHz mono AAC preview clips for all 16 voice presets (`ui/public/voices/`, 168.3 KB total) along with a reproducible `scripts/generate-voice-previews.mjs` generator.
- Updated onboarding Step 3 to play previews immediately via `fetch()` and Web Audio `AudioContext.decodeAudioData()` with in-memory caching, instant stop/cancel-on-switch, volume support, and no API key requirement (falling back to the live API only if a clip is missing; Step 4's Test Live still calls Gemini Live).

### Wallpaper-click safety and Show Desktop recovery
- Added pre-click bare-wallpaper detection in both `request_step` and `on_dispatch` when macOS "Click wallpaper to reveal desktop" is enabled (allowing explicit desktop targets, labeled desktop icons, the menu bar, and the Dock). `request_step` returns an immediate `blocked_reason: "wallpaper"` tool error so Gemini can re-aim or switch screens without pausing the task.
- Added post-click window-snapshot detection and automatic Show Desktop recovery (reactivating the previously frontmost app, falling back to a tagged `F11` if windows remain scattered).

### Simultaneous dual-screen awareness
- Mapped visible normal app owner names (never private window titles) to each display in the initial multi-display prompt, `displays_json`, and `propose_task` results.
- Added automatic display following when opening apps on another monitor (voice and local `OpenApp`, plus `propose_task` when `allowed_apps` is only visible on a non-active display), immediately pushing a fresh frame of the switched display on voice `OpenApp`.

### Click alignment and Accessibility hardening
- Configured `SCStream` with exact full-display scaling (`sourceRect`, `scalesToFit = YES`, `preservesAspectRatio = NO`, `includeMenuBar = YES`) so normalized coordinates map 1:1 to display bounds.
- Added fast Accessibility snap-to-center (`snap_point_to_control`) for compact named interactive controls in `request_step`, read back the actual overlay window origin after `set_window_frame_quartz`, and adjusted the cursor tip `HOTSPOT_Y` from `2` to `1`.
- Added `CFGetTypeID` guards and messaging timeouts (80–150 ms) in macOS Accessibility lookups, plus a panic hook writing backtraces to `~/Library/Application Support/com.guxie.gemdive/crash.log`.

## [0.1.15]

### Fast approval gate and instant app launching
- Added instant local app launching for `"open <app>"` voice and typed commands (stripping leading `up`/`a`/`an`/`the`, with aliases for `browser` → Chrome or Safari, `chrome`, `vscode`, and `settings`) directly via `open -a` with no approval prompt required and a `2.5 s` dedup window against Live 1.
- Added a fail-closed **Decision 2** approval gate (`decide_task_risk`, zero output tokens) on `propose_task` that automatically approves strictly safe, reversible tasks (launching/switching apps, navigating, scrolling, reading, searching, games) in ~150 ms when free of sensitive keywords (`conf >= 0.70`, `margin >= 0.35`, `needs_approval <= 0.25`, Accessibility granted). Any risky or uncertain task falls back to the manual approval card, and per-step `Send` / `Pay` / `Delete` consent remains strictly enforced.
- Tuned the Decision 2 `Route → plan` trigger to `(conf >= 0.55 && margin >= 0.25) || needs_planning >= 0.55`.

### Cross-mode approvals, auto Do mode, and voice stop
- Allowed voice and click approvals on ready task briefs regardless of starting mode (`Talk`, `Watch`, or `Do`) and without requiring window focus, automatically promoting to `Do` mode and opening the input gate (when Accessibility is granted). Kept **Approve for session** visible whenever Live is connected and expanded explicit spoken approval phrases (still rejecting bare `"yes"` or negated/quoted phrases).
- Added explicit action-intent detection (`has_explicit_action_intent`) to automatically switch from `Talk` or `Watch` into silent `Do` mode on clear desktop action prompts without bypassing the approval gate.
- Expanded hard-stop and session-ending voice phrases (`end/stop/cancel/quit the/this session`, `stop listening`, `cancel/stop the task`, `stop everything`, `disconnect`, `go to sleep`, `shut down`, `turn off`, `I'm done`, `we're done`, `all done`, `that's enough`, `goodbye`, `bye`, plus `GemDive` prefixes) and wired unambiguous multi-word stop phrases to immediately tear down the Live session even on non-final transcripts.

### Onboarding voice preview loudness
- Added active-speech RMS normalization (`-12.4 dBFS` target, capped at `6×`, soft-knee `tanh` limiting below `0.98` peak, silence untouched) and 1 s pre-buffering to `play_greeting` so quiet voice presets play at a clear, consistent level during onboarding previews without clipping the first syllable or affecting live AEC gain.

## [0.1.14]

### Dual-screen overlay interactivity
- Enforced strict macOS `NSWindowLevel` tiers (`Overlay < Dock < Popover < Consent`), enabled Space-joining and full-screen auxiliary behavior (`CanJoinAllSpaces | IgnoresCycle | FullScreenAuxiliary`), switched `overlay`/`dock` presentation to non-focus-stealing `orderFrontRegardless`, and re-asserted click-through mouse ignoring after display moves and `ScaleFactorChanged`.
- Enabled `accept_first_mouse` on `dock`, `tray`, `consent`, and `perm-helper` so approval and control buttons respond on the first click while another app is active, and enabled `visible_on_all_workspaces` on `consent`.
- Moved the floating dock onto the active display on screen switches and when a task plan enters review (preserving manual placement if already on that display), centered consent and focused windows on the active display, clamped expanding dock sizes inside the containing display seam, and moved/resized frames atomically with AppKit `setFrame:display:`.
- Paused Watch-mode pointer display-switching while a plan or consent review is open, and updated `propose_task` rejection errors to report specific reasons (non-Do mode, cancellation, or superseded revision).

### Silent Do mode, Decision 2 routing, and Settings
- Hard-silenced **Do** mode in code: dropped model audio deltas and `Gem:` dock captions while in Do mode, skipped connect chimes and greetings, and flushed playback / cleared leftover `Gem:` captions on entering Do mode.
- Added **Decision 2** Do-mode intent routing (`execute`, `goal`, `plan`, `ignore`) using `gemini-decision-2` so longer spoken or typed instructions route complex tasks to Gemini 4 Hydrogen, navigation sequences to `run_decision_goal_loop`, and simple actions directly to Live (with concurrent tool-call deduplication).
- Fixed false "issue while making that switch" messages in `set_mode` by accepting trailing `" mode"` suffixes and waiting up to `250 ms` for the reducer snapshot to commit before replying `ok: true`.
- Increased the default **Settings & Telemetry** window size from `640×580` to `760×780` (min `640×560`, clamped to usable work area).
- Also includes the **Decision 2** direct-audio engine and `run_goal` loop from `v0.1.13` (whose CI build timed out waiting for a hosted macOS arm64 runner).

## [0.1.13]

### Gemini Decision 2 engine and goal loop
- Added **Decision 2** as a selectable silent direct-audio engine alongside **Live 1** and **Duplex 1** in **Settings → Voice & AI**. It segments speech locally with `EnergyVad` (`40 ms` onset, `200 ms` hangover, `200 ms` pre-roll) and sends raw 16 kHz WAV audio directly to `gemini-decision-2` with visible Accessibility controls — no WebSocket, no ASR, zero output tokens, and silent by construction.
- Added the `run_goal` tool for **Live 1** and **Duplex 1** (and direct typed-turn execution when **Decision 2** is selected) to run multi-step Accessibility click/scroll loops using batched text-only `gemini-decision-2` calls (`next` + `done` + `is_blocked`), handing back control when `done`, blocked by a dialog, stuck repeating an action, or uncertain.
- Fixed the `POST /v1beta/decisions` request/response schema (`criteria` map instead of `options`, `/usage/total_input_tokens` instead of `/usage/input_tokens`) and switched to a shared keep-alive HTTP client with `TCP_NODELAY`.
- Updated the menu bar popover and engine card to display **Decision 2** (`Silent · VAD`) when active.

## [0.1.12]

### Capture and Do-mode latency
- Added a persistent macOS `ScreenCaptureKit` (`SCStream`) capture bridge that runs event-driven at up to 15 FPS with GPU-side scaling to `1024 px` (encoding to JPEG in ~3.6 ms), `queueDepth = 3`, and `showsCursor = NO`. Switching displays updates the stream filter and configuration in place, and shutdown drains the output queue synchronously before dropping callback state.
- Added `FrameCache::wait_for_new` so post-click verification and `switch_screen` await the next composited `SCStream` frame (~16–33 ms) instead of spawning `/usr/sbin/screencapture`, with automatic fallback to `capture_display` whenever the stream is unavailable. The 1 FPS Live capture loop reuses the latest `SCStream` frame while active.
- Added a fast local Do-mode action path (`parse_fast_do_action`) for short, unambiguous directional and navigation commands (`up`, `down`, `left`, `right`, `space`, plus existing local actions) strictly while an approved Do task is actively running with `gate_open == true`.
- Added an `85 ms` stabilization delay on provisional (non-final) ASR transcript deltas so fast commands dispatch before turn completion while any revised delta (e.g. `"up"` → `"up to you"`) cancels the timer.
- Added canonical `action_fingerprint` deduplication (single-consume `2.5 s` TTL) so a duplicate `request_step` emitted by Gemini Live for an already-executed local fast-path action returns `{ ok: true, silent: true, deduplicated: true }` without double-firing.

## [0.1.11]

### Do-mode latency and responsiveness
- Switched the default Gemini Live 1 thinking depth to **Minimal** (keeping Duplex 1 on **Low**) and added **Minimal** to **Settings → Voice & AI** for substantially faster tool calls on single-step actions.
- Replaced the full-frame RGBA clone and `DynamicImage` resize with a zero-clone fixed-point bilinear RGBA→RGB8 downscaler, per-frame `OnceLock` JPEG and content-hash caches, zero-clone target cropping, `1024 px` long edge at quality `72`, and a `450 ms` frame reuse TTL. Gated background warm capture (`350 ms`) on an active Live connection.
- Made routine gestures (`key_chord`, `scroll`, `type_text`, `move`, `wait`) return immediately with an asynchronous background frame refresh instead of blocking on pre/post captures or pausing when a screen edge or blocked tile does not move. Non-consent clicks take a single post-action capture; consent-gated actions and explicit `target` patches keep strict pre/post pixel verification. Moved SQLite checkpoint writes after `ActionVerified`.
- Split permission checks into single-purpose Accessibility and Screen Recording calls to avoid querying microphone TCC IPC on every step, shortened the single-point Accessibility probe timeout to `80 ms`, tightened visible cursor glide (`60–140 ms`) and click/type delays, set `MOUSE_EVENT_CLICK_STATE` on double-click, attached coordinates to scroll events, and added `home`, `end`, `pageup`, `pagedown`, `forwarddelete`, and punctuation keycodes.
- Reused a shared HTTP client with `TCP_NODELAY` and enabled `disable_nagle` on the Live WebSocket.
- Added a **Dispatch** latency card (alongside encode timings in `tool_call` details) under **Settings → Telemetry**.

### Dual-screen awareness and voice mode switching
- Added multi-display enumeration and capture using Quartz `CGDisplayBounds` (with `screencapture -R` fallback), the `switch_screen` tool, optional `display` parameters on `request_step` and `preview_target`, display lists in `get_status`, and connect-time monitor layout context.
- Kept the transparent overlay pinned to the active display so macOS *Displays have separate Spaces* no longer clips the cursor or glow on a second monitor, warped the cursor cleanly across display boundaries during glides, added optional `x`/`y` (and auto-centering) to `scroll`, fixed secondary-display crop offsets, and updated Watch mode to follow your pointer when crossing displays.
- Added the `set_mode` tool and expanded explicit local mode-switch phrases so Talk/Watch/Do switching works reliably by voice, and tinted the active display border purple in Do mode.
- Tightened silence rules and added `silent: true` to successful tool results so Gem avoids verbal confirmations (`"Going up."`, `"Done."`, `"Okay."`) unless asked a question or blocked.

### Menu bar and onboarding
- Replaced the collapsible **Advanced** toggle in the macOS menu bar popover with a consistent static layout, removed the hardcoded `512 px` resize on open, and re-synced height on focus.
- Prevented the onboarding Step 3 voice spotlight card from collapsing vertically and increased the onboarding window height to `600×670`.

## [0.1.10]

### Modes, cursor, and voice
- Added explicit deterministic voice and typed mode switching (`talk mode`, `watch mode`, `do mode`, plus `switch to` / `go to` / `enter` / `enable` / `change to` prefixes with optional `Hey Gem` / `please`). Ambiguous sentences are ignored.
- Made the floating island orb clickable to pop open and pin the mode picker, and color-coded it by mode (**Talk** blue, **Watch** cyan, **Do** violet) along with the island edge, mode label, and matching pill dots.
- In **Watch** mode, Gem's overlay cursor now smoothly trails your real pointer (with a slight offset so it stays beside your cursor) and uses zero CPU when outside Watch mode.
- Tightened the default system prompt so silence is the default while acting—no dead-air filler or step narration—and Gem no longer refuses routine desktop clicks, typing, or app actions.

### Safety and telemetry
- Removed automatic pauses on mouse movement/clicks, physical key presses, and focus/frontmost-app changes so Do mode keeps running uninterrupted until stopped.
- Changed global cancel from single `Esc` to **double `Esc`** (`Esc ×2` within 450 ms) so pressing `Esc` once continues to dismiss menus and dialogs normally.
- Added **Decision 2** and **Hydrogen** telemetry recording (latency, candidate/action counts, token usage, outcome, and errors) and stat cards in a balanced 4×2 grid under **Settings → Telemetry**.

### Menu bar and settings
- Cleaned up the macOS menu bar popover: it now auto-fits its height to its content (removing extra bottom space and the double inner border), shows a live status dot, highlights the selected mode, collapses permissions to a single row when all three are granted, tucks engines (showing the active Live model), Hydrogen escalation, and usage under **Advanced**, and uses native full-width menu rows.
- Added an **Allow screenshots of GemDive** toggle in **Settings → General** (off by default) to include or exclude the floating dock and cursor overlay from macOS screenshots.

## [0.1.9]

### Do mode and voice
- Fixed desktop tool calling by replacing the untyped `request_step` payload with a flat schema using normalized 0–1000 screen coordinates (matching `preview_target`) while continuing to accept nested payloads, common aliases, and case-insensitive effects with clearer error hints.
- `request_step` now waits off the audio loop for verification, consent, or interruption, sends a fresh post-action screenshot immediately before returning the tool result, and records real durations and content-free details in telemetry.
- Tool results are delivered with async sends so they are not dropped when the outbound socket queue is busy, and unchanged frames resend every 5 seconds so full-duplex sessions do not treat a static screen as stopped video.
- Lowered screen capture overhead by switching the macOS `screencapture` fallback to JPEG, reusing fresh cached frames for non-consent checks, moving JPEG encoding off the async runtime, and easing background warm-capture polling to 400 ms.
- Gem's cursor now appears whenever the Do-mode gate is open (starting at the real pointer), restores after typing, hides during consent prompts, and glides smoothly alongside the macOS pointer while remaining interruptible on every step.
- Switched the default Live model to **Live 1** with **Low** reasoning depth for faster, more reliable tool calling, and tightened Gem's replies to be brief and avoid narrating routine steps.

### Onboarding
- Redesigned the onboarding window with a native macOS translucent title bar and background (`UnderWindowBackground`), adaptive light and dark styling, a segmented stepper, and smoother transitions.
- Added a **Voice** step to onboarding showcasing all 16 Gemini voices with distinct animated color orbs, a live preview spotlight with a 9-bar equalizer, and a Surprise me picker.

## [0.1.8]

### The island
- Gem now appears in a translucent island centred under the menu bar instead of a pill above the macOS Dock. It uses native macOS frosted glass and grows downward only as far as its content needs.
- Status, plan review, task progress and the conversation share one surface. Captions show one turn at a time, labelled You or Gem, trimmed to the latest two lines. Mode, typing and Settings controls appear when you hover over the island.
- A solid status orb, a two-tone edge and a window shadow keep the island distinct over light and dark windows.
- When Watch or Do is sending your screen, the island shows **Screen shared** and a glow frames the captured display.
- Do tasks show the goal and current step in the island. Stop, Pause and Approve are solid buttons that stay readable over any window.

## [0.1.7]

### Voice and desktop control
- Meet Gem. Replies are shorter and the dock shows rolling captions with voice tips that retire after three appearances.
- Ordinary conversation no longer pauses desktop actions. Say “Pause”, “Resume” or “Stop”. Press Esc to stop immediately.
- Say “I approve” for one plan or “Approve for this session” for routine follow-ups within the approved app scope and restrictions. Stop the session to revoke approval.
- Sending still requires separate confirmation. Say “Approve send” for the pending request. Payments and deletions always require a click or key.
- Voice controls use completed transcripts and do not verify who spoke.

### Audio
- Added echo cancellation to reduce feedback from speakers into the microphone.
- GemDive now follows macOS audio device changes during a session, including switching to AirPods.

## [0.1.6]

### Fixed
- GemDive now reads Gemini Live events sent in binary WebSocket frames. Previously it could miss the connection confirmation, time out, or drop spoken replies.
- **Test Live** in onboarding now plays a short Gemini greeting using your selected model and voice. The test uses no microphone or screen data and reports connection, speech, and speaker errors separately.

## [0.1.5]

### Fixed
- Stop now closes the Live session. Releasing a hold shortcut cancels a pending connection so it cannot reopen the microphone later.
- GemDive waits for the server to confirm a connection before playing the chime. Connection errors take priority over old transcripts in the dock.
- Typed corrections leave paused tasks paused. Click Resume to continue. Revised tasks require fresh approval.
- Desktop actions that need a visible result now pause for review if GemDive cannot detect a screen change.
- The dock and overlay avoid repeatedly showing windows that are already visible.

### Privacy
- Response timing telemetry no longer includes transcript snippets or raw WebSocket event previews.

## [0.1.4]

### Fixed
- **Menu bar popover stability:** Activated the macOS accessory app before showing/focusing the popover, added a 400 ms open grace window against transient `Focused(false)` blur events, added a 300 ms close-click debounce, and enabled `visible_on_all_workspaces` so the menu bar popover opens reliably and toggles closed cleanly.
- **Native macOS menu bar styling:** Replaced the hardcoded dark navy popover palette with macOS native vibrancy (`Effect::Popover`), automatic Light/Dark mode support, SF Pro typography, system accent & semantic colors, neutral elevated segmented control, and an adaptive dark/light GemDive wordmark.
- **`⌘K` typed input & Resume:** Stopped unconditionally pausing idle sessions during Duplex 1 → Live 1 handoff, sent the user's typed text as an actual Live 1 turn (instead of silent seed context) so the assistant replies, auto-connected Live 1 when typing while idle, updated `Event::Resume` to cleanly exit Paused back to Idle when no task brief is active, added a close (`×`) button on the typed bar, and always showed **Resume** (plus **Stop**) when paused.
- **Session start chime & greeting:** Played a soft ascending two-note confirmation chime immediately when a Live session connects (respecting mute/volume), switched Duplex 1 quiet keepalive to 100 ms PCM silence chunks, explicitly triggered a greeting turn on turn-based Live 1 when greet-on-connect is enabled, and refreshed UI state right after connecting.

### Added
- **Quick Settings access from the dock:** Added a `⚙` Settings button on the floating dock and bound `⌘,` when the dock is focused.

## [0.1.3]

### Fixed
- **Interactions API `step_list` format:** Fixed `400 Bad Request: When using the steps-based API version, use step_list input format instead of turn_list` by switching Live seeded handoff and Hydrogen inputs from `{ "role": "user" }` to `{ "type": "user_input" }`, and updated Hydrogen response parsing to read `steps` (`model_output`) with concise REST error messages.
- **Global shortcut reliability:** Switched wake/toggle shortcut registration to `tauri-plugin-global-shortcut` (Carbon `RegisterEventHotKey` on macOS — works reliably without stale Accessibility/Input Monitoring TCC grants, supporting both Toggle and Hold modes).
- **Audio output & Live WebSocket attach:** Added `I16` sample format support alongside `F32` for macOS input/output streams (AirPods/Bluetooth/USB audio) and waited up to 5s for `interaction.connected` confirmation so WebSocket attach errors surface immediately instead of stalling silently.

### Added
- **Shortcut picker & status badge** in **Settings → General** (`⌃ Space`, `⌥ Space`, `⌥ G`, `⌘ ⇧ G`) with conflict detection if another app already owns the key.
- **Test speaker button** in **Settings → Voice & AI** (plays a short two-tone chime and reports the active output device/format).
- **Expanded Telemetry:** Logs audio device initialization, WebSocket close/error reasons, and early server event types.

## [0.1.2]

### Added
- **In-app auto-updater with release notes:** Powered by signed `tauri-plugin-updater` manifests (`latest.json`). GemDive checks silently on startup and lets you check manually, inspect formatted release notes, track download progress, and install & restart from **Settings → General**.
- **Menu bar update banner:** Displays a quick banner when a newer release is available.
- **Automated `latest.json` & changelog notes:** Release builds now sign `.app.tar.gz` with Ed25519 and embed matching `CHANGELOG.md` notes automatically.

## [0.1.1]

### Fixed
- Fixed `invalid args 'model'` when connecting to Gemini Live (`duplex-1` / `live-1` serde names).
- Fixed Gemini Live Interactions `400 Bad Request` and wire protocol (`type: "function"` tools, `generation_config`, `interaction.connect`, `event_type`, `input.video.append`, `function_result`, `output.audio.append`, `output.transcript.*`, `output.interrupted`, and `usage_update`).
- Switched `⌃ Space` global shortcut to an active `Session` + `Default` event tap when Accessibility is granted (swallowing `⌃ Space`, ignoring autorepeat, and upgrading a `ListenOnly` tap once granted).
- Wrapped and color-coded menu bar tray error messages instead of truncating.

### Added
- **Settings & Telemetry window** with **General** (Toggle/Hold hotkey, auto-hide dock & overlay), **Voice & AI** (talk-back toggle, volume, 16 preset voices, language, Duplex 1 / Live 1 selector, reasoning depth, greet-on-connect, custom instructions), and **Telemetry** (Last / Avg / P50 / P95 latency cards, live event timeline, Copy JSON).
- **Onboarding drag-to-permissions overlay** with native macOS `GemDive.app` dragging, Reveal in Finder fallback, and automatic grant detection.

### Changed
- Hidden Antigravity ACP from the menu bar and onboarding UI.

## [0.1.0]

### Added
- Initial Developer ID signed, Apple notarized, and stapled macOS (Apple Silicon) release.
- Voice-controlled desktop assistant with `Talk`, `Watch`, and `Do` modes, instant takeover stop latch, isolated consent sheet, macOS Keychain API key storage, and 3-step onboarding wizard.
