//! Replays synthetic planner traces AND runs Deterministic Simulation Testing (DST)
//! against the production reducer + `StopLatch`, never touching the real OS.
use gemdive_core::sim;
use gemdive_core::*;
use std::time::Instant;

const GRID: &str = include_str!("grid.trace");

fn replay(trace: &str) -> usize {
    let mut e = TaskEngine::default();
    reduce(
        &mut e,
        Event::UpdatePermissions(PermissionsState {
            accessibility: true,
            screen_recording: true,
            microphone: false,
        }),
    );
    reduce(&mut e, Event::SetMode(Mode::Do));
    reduce(
        &mut e,
        Event::StartTask {
            brief: TaskBrief {
                task_id: "arena".into(),
                revision: 1,
                goal: "Synthetic targets".into(),
                success_check: "All targets".into(),
                allowed_apps: vec![],
                prohibited: vec![],
            },
        },
    );
    reduce(&mut e, Event::ApproveBrief { revision: 1 });
    let epoch = e.epoch;
    let mut sent = Vec::new();
    for line in trace
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let (op, id) = line
            .split_once(' ')
            .expect("operation and synthetic target ID");
        let event = match op {
            "click" => Event::SubmitProposal {
                proposal: Proposal {
                    task_id: "arena".into(),
                    revision: 1,
                    epoch,
                    step_id: id.into(),
                    observation_id: id.into(),
                    label: "Target".into(),
                    target: None,
                    effect: EffectKind::Navigate,
                    expected_result: "Hit".into(),
                    action: ActionKind::Click {
                        at: Point { x: 100., y: 100. },
                    },
                },
                now_ms: 0,
                target_context: "Arena".into(),
            },
            "ack" => Event::ActionVerified {
                epoch,
                step_id: id.into(),
                summary: String::new(),
                now_ms: 0,
            },
            "pause" => Event::Interrupt {
                reason: InterruptReason::PhysicalMouse,
                latch_epoch: None,
            },
            "expect" => {
                assert_eq!(sent.join(","), id);
                continue;
            }
            _ => panic!("bad trace operation"),
        };
        for command in reduce(&mut e, event) {
            if let Command::DispatchAction(p) = command {
                assert!(e.gate_open);
                sent.push(p.step_id)
            }
        }
    }
    e.completed_steps
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--dst") {
        let seeds: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(2_000);
        let start_seed: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
        let steps: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(250);
        let t0 = Instant::now();
        let report = sim::run_suite(start_seed, seeds, steps).unwrap_or_else(|err| {
            eprintln!("{err}");
            std::process::exit(1);
        });
        let ms = t0.elapsed().as_millis();
        println!(
            "DST passed: {} seeds x {} steps = {} events in {} ms | {} dispatches ({} batches), {} verified, {} consents ({} approved, {} voice-pay blocked), {} interrupts, 15 safety invariants = 0 violations",
            report.seeds,
            steps,
            report.total_events,
            ms,
            report.total_dispatches,
            report.total_batches_submitted,
            report.total_verified,
            report.total_consents_shown,
            report.total_consents_approved,
            report.total_voice_pay_rejections,
            report.total_interrupts,
        );
        return;
    }

    let trace = args
        .first()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .unwrap_or_else(|| GRID.into());
    let mut times = Vec::new();
    let mut steps = 0;
    for _ in 0..1000 {
        let start = Instant::now();
        steps = replay(&trace);
        times.push(start.elapsed().as_nanos());
    }
    times.sort_unstable();
    println!(
        "Offline reducer replay, 1000 runs, {steps} acknowledged steps per trace, p50 {} ns, p95 {} ns",
        times[499], times[949]
    );

    let t0 = Instant::now();
    let report = sim::run_suite(1, 1_000, 200).unwrap_or_else(|err| {
        eprintln!("{err}");
        std::process::exit(1);
    });
    println!(
        "DST chaos suite, {} seeds ({} events) in {} ms, {} dispatches, {} consents, {} interrupts, 12 invariants = 0 violations",
        report.seeds,
        report.total_events,
        t0.elapsed().as_millis(),
        report.total_dispatches,
        report.total_consents_shown,
        report.total_interrupts,
    );
}

#[test]
fn takeover_and_late_ack() {
    assert_eq!(replay(GRID), 10);
}
