<p align="center">
  <img src="assets/brand/png/github-preview.png" alt="GemDive — Your computer, in conversation." width="720" />
</p>

# GemDive

GemDive is a voice-controlled assistant for macOS powered by Gemini. Ask Gem a question, share your screen for guidance, or approve a plan and watch Gem use your mouse and keyboard. No browser extension is required.

**[Download for Mac](https://github.com/gu-xie/GemDive/releases/latest)** · [Website](https://gemdive.app) · [Release notes](CHANGELOG.md) · [MIT license](LICENSE)

## Get started

You’ll need an Apple silicon Mac running macOS 14 or later and a [Gemini API key](https://aistudio.google.com/apikey).

1. Open the `.dmg` from the latest release, drag **GemDive** to **Applications**, and launch it.
2. Paste your API key into **Setup**. GemDive saves it in macOS Keychain.
3. Grant **Microphone** for voice, **Screen Recording** for screen sharing, and **Accessibility** for mouse and keyboard control.
4. Select **Test Live** to hear a sample greeting. This test uses neither your microphone nor your screen.
5. Choose **Start using GemDive**. Press **Control + Space** to start a conversation. Gem appears in a small glass island just below the menu bar.

## Choose a mode

| Mode | What Gem can do | Try saying |
| --- | --- | --- |
| **Talk** | Listen and reply by voice. Your screen stays private. | “Help me plan my afternoon.” |
| **Watch** | See your screen up to once per second and explain what’s there. You control the mouse and keyboard. | “Where do I change the date range?” |
| **Do** | See your screen and use the mouse and keyboard after you approve a plan. | “Find the overdue invoices and show me the list.” |

Live sessions send audio to Gemini. Watch and Do also send screen images. Switch to Talk before opening anything you don’t want to share.

## Desktop execution and voice controls

Choose **Push to talk** in Settings to share speech only while holding your configured shortcut. Releasing it mutes outgoing microphone audio. The microphone stream and session stay open so Gem can finish responding. Watch and Do continue sharing the display until you change mode or stop. **Hold** ends the session when you release the shortcut.

In Watch or Do, Gem can inspect a small region at native resolution and keep temporary notes while reading across pages. Switch to Talk or end the session to clear the working set. Starting a different task clears its predecessor’s notes.

The experimental **Ollama vision model** field replaces Hydrogen planning with an installed local vision model. Leave it blank for the default. The adapter sends a screenshot and goal to the loopback Ollama service and accepts one click or scroll with physical confirmation. Voice, routing and verification still use Gemini.

See [execution and validation](docs/execution.md) for the verification rules, offline replay and interactive benchmark.

## The island

Gem lives in a translucent island centred under the menu bar, out of the way of your apps and the macOS Dock. It follows four rules:

- **One surface, one turn.** Status, plans, progress and the conversation share one frosted-glass card that grows only as tall as it needs to. Captions show only the current turn, labelled **You** or **Gem**, trimmed to its latest two lines.
- **Privacy you can see.** When Watch or Do is sending your screen, the island shows **Screen shared** and a glow frames the display.
- **Controls when you need them.** Mode, typing (**⌘K**) and Settings appear when you hover over the island. A solid status orb and a two-tone edge make the island easy to find over light and dark windows. The edge turns cyan while live, blue while Gem replies, amber when paused and green while a plan waits for approval.
- **Safety stays solid.** Stop, Pause and Approve are solid buttons that stay readable over any window.

<p align="center">
  <img src="site/assets/island-speaking.png" width="80%" alt="The island under the menu bar showing a conversation with Gem in Talk mode" />
</p>
<p align="center">
  <img src="site/assets/island-review.png" width="49%" alt="The island showing a Do plan to approve, with Screen shared visible" />
  <img src="site/assets/island-working.png" width="49%" alt="The island during a Do task, with step progress, Pause and Stop, and the screen-sharing glow" />
</p>

## Stay in control

Press **Esc** to stop immediately. Moving the mouse or pressing a key during desktop actions pauses Gem so you can take over. To type a correction, hover over the island and select **⌘K**, or press **⌘K** while the island is focused.

### Voice commands in Do mode

The dock shows each tip the first three times it applies. Say a command on its own, optionally starting with “Gem”.

| Say | What happens |
| --- | --- |
| “I approve” | Approve the plan currently on screen. |
| “Approve for this session” | Allow routine follow-up plans within the same apps and restrictions. |
| “Pause” / “Resume” | Pause or continue the task. Speaking during active input may pause the task. Resume explicitly after reviewing the screen. |
| “Approve send” | Confirm the specific send request on screen. |
| “Stop” | End the session and revoke session approval. |

**Payments and deletions always require a click or key.** Voice commands rely on a completed transcript and don’t verify who spoke.

## Build from source

Install Xcode Command Line Tools, stable Rust, and Node.js 22 with npm. Run these commands from the repository root.

```sh
cargo install tauri-cli --version "^2" --locked
npm --prefix ui ci
cargo tauri dev
```

For local development, you can set `GEMINI_API_KEY` instead of saving a key in Setup.

### Run checks

```sh
npm --prefix ui run build
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

To build an unsigned debug app without updater artifacts, run

```sh
cargo tauri build --debug --bundles app --no-sign --config '{"bundle":{"createUpdaterArtifacts":false}}'
```

### Explore the project

The [Rust workspace](crates) handles task state, audio, screen capture, desktop input, and Gemini sessions. The [Tauri shell](src-tauri) connects those services to the [TypeScript interface](ui).

- [Architecture and cursor prototype](docs/architecture.html)
- [Interface mockups](docs/brand-mockups.html) and [brand assets](assets/brand/README.md)
- [Opensky latency analysis](docs/opensky-reference.html)

Open the HTML files locally to try the interactive examples.
