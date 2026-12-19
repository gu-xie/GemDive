//! Validation shared by spoken and typed Live turns. All points below are
//! global macOS display points unless a normalized region is explicitly used.
use super::{is_execution_tool, VoiceTurn};
use gemdive_core::{Point, Rect};
use gemdive_input::{AxControl, AxIdentity};
use serde_json::{json, Value};

/// Accept oversized regions without expanding the requested field of view.
/// The returned region, including any clipping, goes back to the model.
pub(super) fn inspection_region(r: Rect) -> Option<Rect> {
    fn axis(start: f64, size: f64) -> Option<(f64, f64)> {
        if !start.is_finite() || !size.is_finite() || size <= 0. || size > 1000. {
            return None;
        }
        let lo = start.max(0.);
        let hi = (start + size).min(1000.);
        let span = (hi - lo).min(500.);
        (span >= 1.).then_some(((lo + hi - span) / 2., span))
    }
    let (x, width) = axis(r.x, r.width)?;
    let (y, height) = axis(r.y, r.height)?;
    Some(Rect {
        x,
        y,
        width,
        height,
    })
}

pub(super) fn image_hit(identity: Option<&AxIdentity>, inspected: bool) -> bool {
    match identity.and_then(|a| a.role.as_deref()) {
        Some("AXImage") => true,
        Some(
            "AXButton" | "AXTextField" | "AXComboBox" | "AXTab" | "AXMenuItem" | "AXStaticText",
        ) => false,
        _ => inspected,
    }
}

// Some web buttons expose a keyboard hint such as "N or R New Game".
// Never match arbitrary suffixes ("Delete New Game" is a different action).
fn button_matches(title: &str, wanted: &str) -> bool {
    let title = title.trim().to_lowercase();
    if title == wanted {
        return true;
    }
    let mut parts = title.splitn(4, ' ');
    matches!((parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(a), Some("or"), Some(b), Some(rest))
            if a.len() == 1 && b.len() == 1 && rest == wanted)
}

pub(super) fn named_button<'a>(
    controls: &'a [AxControl],
    wanted: &str,
    display: Rect,
) -> Option<&'a AxControl> {
    let mut matches = controls.iter().filter(|c| {
        matches!(c.role.as_str(), "AXButton" | "AXLink")
            && display.contains(c.rect.center())
            && button_matches(&c.title, wanted)
    });
    let candidate = matches.next()?;
    matches.next().is_none().then_some(candidate)
}

/// Limit a direct instruction to one submission, including while its result
/// is in flight. A follow-up utterance gets a new budget. Never retry an
/// uncertain delivery on a timeout or a failed finish check.
#[derive(Default)]
pub(super) struct Progress {
    sent: bool,
    scrolled: bool,
    failed_attempts: u8,
    inspections: u8,
}

impl Progress {
    pub(super) fn guard(&self, turn: &VoiceTurn, name: &str, args: &Value) -> Option<Value> {
        let direct = matches!(
            turn,
            VoiceTurn::Back
                | VoiceTurn::Click
                | VoiceTurn::Image { .. }
                | VoiceTurn::Navigation
                | VoiceTurn::Button(_)
        );
        if !direct && !matches!(turn, VoiceTurn::Preview) {
            return None;
        }
        if name == "finish_task" {
            return Some(
                json!({"ok":true,"silent":true,"verified":false,"do_not_repeat":true,
                "instruction":"Do not close the approved plan for an interactive command. Wait for new input."}),
            );
        }
        if !direct || !(is_execution_tool(name) || name == "inspect") {
            return None;
        }
        if self.sent || self.failed_attempts >= 3 {
            return Some(
                json!({"ok":false,"silent":true,"deduplicated":true,"do_not_repeat":true,
                "instruction":"No further attempts for this instruction. Wait for the user."}),
            );
        }
        if name == "inspect" && self.inspections >= 2 {
            return Some(
                json!({"ok":false,"do_not_repeat":true,"instruction":"Use the last inspected region or wait for a new instruction."}),
            );
        }
        if matches!(name, "propose_task" | "inspect") {
            return None;
        }
        let action = args.get("action").filter(|v| v.is_object()).unwrap_or(args);
        let kind = ["action_type", "type", "kind"]
            .iter()
            .find_map(|k| action[*k].as_str())
            .unwrap_or_default();
        let allowed = match turn {
            VoiceTurn::Back => {
                name == "request_step"
                    && kind == "key_chord"
                    && action["key"] == "["
                    && action["modifiers"] == json!(["cmd"])
            }
            VoiceTurn::Navigation => {
                matches!(name, "open_url" | "click_element")
                    || (name == "request_step" && kind == "click")
            }
            VoiceTurn::Image { scroll } => {
                name == "request_step"
                    && (kind == "click" || (*scroll && !self.scrolled && kind == "scroll"))
            }
            _ => name == "click_element" || (name == "request_step" && kind == "click"),
        };
        (!allowed).then(|| json!({"ok":false,"error":"Use one matching direct action. Do not batch, send keys, or repeat the action."}))
    }

    pub(super) fn inspected(&mut self) {
        self.inspections = self.inspections.saturating_add(1);
    }

    pub(super) fn submitted(&mut self, name: &str, args: &Value) {
        let action = args.get("action").filter(|v| v.is_object()).unwrap_or(args);
        if name == "request_step"
            && ["action_type", "type", "kind"]
                .iter()
                .find_map(|k| action[*k].as_str())
                == Some("scroll")
        {
            self.scrolled = true;
        } else {
            self.sent = true;
        }
    }

    pub(super) fn rejected(&mut self) {
        self.failed_attempts = self.failed_attempts.saturating_add(1);
    }
}

pub(super) fn preview_rect(at: Point, width: f64, height: f64, display: Rect) -> Rect {
    let width = width.min(display.width);
    let height = height.min(display.height);
    Rect {
        x: (at.x - width / 2.).clamp(display.x, display.x + (display.width - width)),
        y: (at.y - height / 2.).clamp(display.y, display.y + (display.height - height)),
        width,
        height,
    }
}

pub(super) fn wrong_field(hit: &AxIdentity, label: &str) -> bool {
    if !matches!(
        hit.role.as_deref(),
        Some("AXTextField" | "AXComboBox" | "AXSearchField")
    ) {
        return false;
    }
    let lower = label.to_lowercase();
    ![
        "address bar",
        "search bar",
        "field",
        "input",
        "text box",
        "omnibox",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_bridge::{parse_action, Inspection};
    use gemdive_core::ActionKind;

    #[test]
    fn followups_keep_image_context_and_do_not_replay_clicks() {
        let mut turn = VoiceTurn::General;
        for text in [
            "Click on the painting",
            "Click it.",
            "Open the painting for me",
            "Open the painting again.",
        ] {
            turn = turn.next(text);
            assert_eq!(turn, VoiceTurn::Image { scroll: false });
            let mut progress = Progress::default();
            let args = json!({"action_type":"click"});
            assert!(progress.guard(&turn, "request_step", &args).is_none());
            progress.submitted("request_step", &args);
            for name in [
                "request_step",
                "execute_batch",
                "click_element",
                "run_goal",
                "inspect",
            ] {
                assert_eq!(
                    progress.guard(&turn, name, &args).unwrap()["do_not_repeat"],
                    true
                );
            }
            assert_eq!(
                progress.guard(&turn, "finish_task", &args).unwrap()["verified"],
                false
            );
        }
        assert_eq!(turn.next("Select the boat"), VoiceTurn::Preview);
        let mut progress = Progress::default();
        progress.inspected();
        progress.inspected();
        assert!(progress.guard(&turn, "inspect", &json!({})).is_some());
        assert!(progress
            .guard(&turn, "request_step", &json!({"action_type":"click"}))
            .is_none());
        for _ in 0..3 {
            progress.rejected();
        }
        assert!(progress
            .guard(&turn, "request_step", &json!({"action_type":"click"}))
            .is_some());
    }

    #[test]
    fn one_back_per_correction_and_one_scroll_before_click() {
        let mut progress = Progress::default();
        let back = VoiceTurn::from_text("No, go to ... go back.");
        assert_eq!(back, VoiceTurn::Back);
        let args = json!({"action_type":"key_chord","key":"[","modifiers":["cmd"]});
        assert!(progress.guard(&back, "request_step", &args).is_none());
        progress.submitted("request_step", &args);
        assert!(progress.guard(&back, "request_step", &args).is_some());
        let mut next = Progress::default();
        let turn = VoiceTurn::from_text("Scroll and click the painting");
        let scroll = json!({"action":{"type":"scroll","dy":-420}});
        assert!(next.guard(&turn, "request_step", &scroll).is_none());
        next.submitted("request_step", &scroll);
        assert!(next.guard(&turn, "request_step", &scroll).is_some());
        assert!(next
            .guard(&turn, "request_step", &json!({"action_type":"click"}))
            .is_none());
    }

    #[test]
    fn crop_points_map_to_the_original_screen_without_guessing() {
        let r = inspection_region(Rect {
            x: 200.,
            y: 400.,
            width: 600.,
            height: 700.,
        })
        .unwrap();
        assert_eq!(
            r,
            Rect {
                x: 250.,
                y: 450.,
                width: 500.,
                height: 500.
            }
        );
        let inspection = Inspection::default();
        let region = Rect {
            x: -1400.,
            y: 380.,
            width: 400.,
            height: 250.,
        };
        *inspection.target.lock().unwrap() = Some(("current".into(), region));
        let action = parse_action(
            &json!({"type":"click","x":750,"y":400}),
            inspection.bounds("current"),
        )
        .unwrap();
        assert_eq!(
            action,
            ActionKind::Click {
                at: Point { x: -1100., y: 480. }
            }
        );
        assert!(inspection.bounds("stale").is_none());
        assert!(parse_action(&json!({"type":"click","x":3000,"y":20}), Some(region)).is_err());
        let image = AxIdentity {
            role: Some("AXImage".into()),
            title: None,
        };
        assert!(image_hit(Some(&image), false));
        assert!(!image_hit(None, false));
        assert!(image_hit(None, true));
    }

    #[test]
    fn missed_button_never_falls_back_to_chrome_address_field() {
        let display = Rect {
            x: 0.,
            y: 0.,
            width: 2048.,
            height: 1152.,
        };
        let field = AxIdentity {
            role: Some("AXTextField".into()),
            title: Some("Address and search bar".into()),
        };
        assert!(wrong_field(&field, "Click New Game button"));
        assert!(!image_hit(Some(&field), true));
        let button = AxControl {
            role: "AXButton".into(),
            title: "N or R New Game".into(),
            rect: Rect {
                x: 1540.,
                y: 119.,
                width: 90.,
                height: 32.,
            },
        };
        let name = VoiceTurn::from_text("Start a new game.");
        let VoiceTurn::Button(wanted) = name else {
            panic!("Expected a named control")
        };
        assert_eq!(
            named_button(std::slice::from_ref(&button), &wanted, display)
                .unwrap()
                .rect
                .center(),
            Point { x: 1585., y: 135. }
        );
        assert!(named_button(&[button.clone(), button], &wanted, display).is_none());
        assert!(!button_matches("Delete New Game", &wanted));
        let preview = preview_rect(Point { x: 2010., y: 14. }, 120., 48., display);
        assert_eq!((preview.x, preview.y), (1928., 0.));
    }
}
