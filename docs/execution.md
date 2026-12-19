# Desktop execution and validation

## Input lifecycle

GemDive’s single-writer reducer owns the scheduler. It starts one operation at a time and retains up to seven pending proposals. Every callback carries the task epoch and a step identifier. Only the active step can finish. Changing epochs drops the pending operations. The bounded in-memory history records transitions by identifier and excludes typed text and screen contents.

A delivered input establishes that the driver returned. The Live model can call `finish_task` to close the input gate and request a separate Decision 2 check against the approved goal and success criterion. The verifier reads a fresh image and ignores suggested actions. Failure to establish success pauses the task. Decision 2 navigation also checks a reported goal against a fresh image. These checks can be inconclusive when the result cannot be seen on screen.

Hydrogen plans run through the same reducer. A batch can contain moves and waits leading to an action. Navigation invalidates speculative follow-up steps. When a plan has more steps after a routine click or scroll, the planner may examine a new screen, up to three planning turns in total. Unchanged screens end the loop. Confirmation-required actions end the batch. The tray reports submitted, acknowledged and failed steps separately.

Gemini Live, Decision 2 and Hydrogen share the HTTP connection pool. Live continues using its session socket. Hydrogen parses complete responses. The experimental local adapter reads streamed Ollama JSON records and validates the first complete action before requesting approval. It uses a fixed loopback address, with redirects and proxies disabled. An error or abstention stops that plan without handing the action to another provider. Gemini still handles routing and verification.

## Visual evidence

The working set holds up to four observations, each containing a frame, window geometry and an Accessibility focus stamp. Hydrogen references its planning image. Live exposes a full-frame identifier through `get_status`. Each `request_step` must echo the current identifier for that epoch and display. Changing displays requires a new observation. Pending consent retains its reference separately until dispatch or dismissal. The identifier cannot prove which pixels the model used in its reasoning. Direct Decision 2 navigation uses Accessibility controls with a local visual reference. Local shortcut commands do not have a model observation.

A missing reference, different display, changed window at a click, changed target pixels or unreadable keyboard focus can pause the task. Screen checks cannot guarantee the target remains unchanged after the last check. Native inspection sends a fresh crop of at most half the display width and height. Notes are limited to 600 characters per write and 6,000 characters total. The working set is separate from existing task checkpoints and provider-side processing.

## Reproducible checks

Run from the repository root.

```sh
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p gemdive-core --example arena -- --dst 2000
(cd ui && npm run build && npm run test:e2e)
```

The offline arena runs both the deterministic `grid.trace` benchmark and **Deterministic Simulation Testing (DST)** (`gemdive-core::sim`): thousands of seeded, randomized, fault-injected event streams checked against 12 safety invariants across `reduce()`, `Scheduler`, and `StopLatch` (reproducible by seed, zero OS or network dependency). Pass `--dst <seeds> [start_seed] [steps]` to scale chaos runs, or pass a trace file path to replay a custom trace.

The closed-loop E2E harness (`crates/gemdive-sim` + `ui/e2e/run.mjs`) wires the production `TaskController`, `StopLatch`, `guard::validate_batch`, and `gemdive-gemini::live::LiveSession` WebSocket client to an in-memory mock Gemini Live server and serves the production Vite UI (`dock.html`, `overlay.html`, `consent.html`) alongside [Speed Grid](arena.html) in headless Chrome. It automatically executes and asserts the entire acceptance suite—Speed Grid 10/10 hits with plan approval, physical mouse takeover, window occlusion / target shift blocking, sensitive `Pay` vs `Send` consent rules, `Talk` mode privacy blocking, and unverified `finish_task` pausing. Pass `--record <path.mp4>` (or `npm --prefix ui run test:e2e:record`) to capture video evidence of the run.

For end-to-end measurements, open [Speed Grid](arena.html) locally on a test display and ask Gem to click each green target. Each run has ten targets and nine inter-hit intervals. Record the model, reasoning depth, hit count, misses, median and p95 for each run. Compare three runs under the same conditions. Use Restart between runs. The fixture sends no network requests.

For a live acceptance pass, use an empty test document. Interrupt typing, move a window between planning and approval, switch focus, and change displays. Confirm that old input never resumes on its own. Test voice release during a response and verify that Talk blocks inspection. Use a synthetic goal with a deliberately absent success indicator to check the unverified path. Avoid real sends, purchases and deletions.
