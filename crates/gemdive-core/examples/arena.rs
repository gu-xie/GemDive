//! Replays synthetic planner events against the production reducer, never the OS.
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
    let trace = std::env::args()
        .nth(1)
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
    println!("Offline reducer replay, 1000 runs, {steps} acknowledged steps per trace, p50 {} ns, p95 {} ns",times[499],times[949]);
}
#[test]
fn takeover_and_late_ack() {
    assert_eq!(replay(GRID), 10);
}
