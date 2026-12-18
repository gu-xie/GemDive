<p align="center">
  <img src="assets/brand/png/github-preview.png" alt="GemDive — Your computer, in conversation." width="720" />
</p>

<h1 align="center">GemDive</h1>

<p align="center">
  <strong>GemDive is a voice-controlled desktop assistant built in Rust and powered by Gemini.</strong><br />
  Talk through a task, watch it use your mouse and keyboard, and interrupt or redirect it at any time.
</p>

<p align="center">
  <a href="https://gemdive.app"><img alt="Website: gemdive.app" src="https://img.shields.io/badge/web-gemdive.app-43F0F7?labelColor=0A1230" /></a>
  <a href="LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-164BFF" /></a>
  <img alt="Rust + Tauri 2" src="https://img.shields.io/badge/stack-Rust%20%2B%20Tauri%202-0A1230" />
  <img alt="Gemini Live Duplex 1" src="https://img.shields.io/badge/AI-Gemini%20Live%20Duplex%201-43F0F7?labelColor=0A1230" />
  <img alt="Status: v0.1" src="https://img.shields.io/badge/status-v0.1%20macOS-0A1230" />
</p>

---

## Voice controls

Start a Do session and tell Gem what to do. Say a command on its own, optionally starting with “Gem”.

| Say | Effect |
| --- | --- |
| “I approve” | Approve the plan on screen once. |
| “Approve for this session” | Allow routine follow-up plans within the approved app scope and restrictions. Stop the session to revoke access. |
| “Pause” or “Resume” | Pause or continue the current task. Ordinary conversation leaves it running. |
| “Approve send” | Confirm the specific send request on screen. |
| “Stop” | End the session. |

Voice controls depend on a completed Live transcript and do not authenticate the speaker. Press Esc to stop immediately. Payments and deletions always require a click or key.

## Architecture at a glance

GemDive separates continuous conversation, fast verification, deep reasoning, and physical desktop control so you can interrupt or redirect any task immediately:

| Layer | Technology | Role |
| --- | --- | --- |
| **Primary intelligence** | Gemini Live Duplex 1 | Continuous voice + up to 1 FPS screen video, back-and-forth clarification, async tool calls |
| **Fast judgment** | Gemini Decision 2 | Optional multimodal verification, classification, and candidate selection |
| **Deep reasoning** | Gemini 4 Hydrogen | Complex planning, unfamiliar workflows, and difficult visual grounding |
| **Execution & UX** | Rust + Tauri 2 | Pure mouse & keyboard control, distinct cursor UX, local capture, SQLite memory, `<100 ms` local interruption |
| **Delegated coding** | Antigravity ACP | Optional engineering/coding tasks routed to the official Antigravity runtime |

## Design & Brand Artifacts

- **Interactive architecture & cursor UX prototype:** [`docs/architecture.html`](docs/architecture.html)
- **Visual branding & identity mockups:** [`docs/brand-mockups.html`](docs/brand-mockups.html)
- **Reference teardown (Opensky):** [`docs/opensky-reference.html`](docs/opensky-reference.html)
- **Brand kit & usage guide:** [`assets/brand/README.md`](assets/brand/README.md) (SVGs, PNGs, `GemDive.icns`, outlined cursors, and `png/github-preview.png`)

## Workspace layout

- `crates/gemdive-core` — lock-free `StopLatch`, pure task reducer, Tier-1 local command parser, 6-step batch guard validator, and SQLite checkpoint/usage store.
- `crates/gemdive-input` — tagged CoreGraphics `CGEvent` driver (including `KeyChord`), dedicated-thread `CGEventTap` takeover monitor (`Esc`, `⌃ Space`, physical mouse/key), and off-thread Accessibility probe.
- `crates/gemdive-capture` — display capture, 30-frame ring buffer, 180 ms reuse cache, 1 FPS deduplicated JPEG gate, and `patch_matches` luminance verifier.
- `crates/gemdive-audio` — 16 kHz in / 24 kHz out PCM resampling, local energy-based VAD, 20 ms silence chunks, bounded playback queue, and `cpal` CoreAudio streams.
- `crates/gemdive-gemini` — `v1beta` Live Interactions WebSocket (`gemini-live-duplex-1` / `gemini-live-1`), Decisions API (`gemini-decision-2`), and Computer Use escalation (`gemini-4-hydrogen`).
- `crates/gemdive-acp` — stdio JSON-RPC adapter for `agy acp` with workspace isolation, zero desktop input grants, and `session/cancel` quarantine.
- `src-tauri` & `ui/` — Tauri 2 macOS shell and multi-page Vite + vanilla TypeScript UI using the Sapphire Facet tokens.

## Quickstart (macOS 14+)

```bash
npm --prefix ui install
cargo tauri dev
```

Store your Gemini API key in the first-launch Setup window (saved to macOS Keychain under `com.guxie.gemdive`) or export `GEMINI_API_KEY`. Grant **Accessibility** and **Screen Recording** permissions in System Settings when prompted.

### Checks & build

```bash
npm --prefix ui run build
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo tauri build
```

## License

[MIT](LICENSE)
