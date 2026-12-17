<p align="center">
  <img src="assets/brand/png/github-preview.png" alt="GemDive — Your computer, in conversation." width="720" />
</p>

<h1 align="center">GemDive</h1>

<p align="center">
  <strong>GemDive is a voice-controlled desktop assistant built in Rust and powered by Gemini.</strong><br />
  Talk through a task, watch it use your mouse and keyboard, and interrupt or redirect it at any time.
</p>

<p align="center">
  <a href="LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-164BFF" /></a>
  <img alt="Rust + Tauri 2" src="https://img.shields.io/badge/stack-Rust%20%2B%20Tauri%202-0A1230" />
  <img alt="Gemini Live Duplex 1" src="https://img.shields.io/badge/AI-Gemini%20Live%20Duplex%201-43F0F7?labelColor=0A1230" />
  <img alt="Status: Design" src="https://img.shields.io/badge/status-design%20%26%20prep-0A1230" />
</p>

---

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

## License

[MIT](LICENSE)
