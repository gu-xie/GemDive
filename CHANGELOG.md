# Changelog

All notable changes to GemDive are documented here. The release workflow reads the matching version section to populate both the GitHub Release notes and the in-app auto-updater (`latest.json`).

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
