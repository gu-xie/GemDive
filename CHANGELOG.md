# Changelog

All notable changes to GemDive are documented here. The release workflow reads the matching version section to populate both the GitHub Release notes and the in-app auto-updater (`latest.json`).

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
