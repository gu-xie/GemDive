use crate::state::{ActionKind, EffectKind, InterruptReason, Mode};

/// Result of deterministic Tier-1 local command matching (no model call).
#[derive(Debug, Clone, PartialEq)]
pub enum LocalCommand {
    Interrupt(InterruptReason),
    SetMode(Mode),
    Action {
        label: String,
        action: ActionKind,
        effect: EffectKind,
    },
    /// Open an application via macOS Spotlight (`⌘Space` is handled separately
    /// or `open -a` when explicitly allowlisted by the shell).
    OpenApp(String),
}

fn chord(label: &str, key: &str, mods: &[&str], effect: EffectKind) -> LocalCommand {
    LocalCommand::Action {
        label: label.into(),
        action: ActionKind::KeyChord {
            key: key.into(),
            modifiers: mods.iter().map(|m| (*m).to_string()).collect(),
        },
        effect,
    }
}

fn normalize_command(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    let s = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");

    let command = s
        .strip_prefix("hey gem ")
        .or_else(|| s.strip_prefix("hey jem "))
        .or_else(|| s.strip_prefix("gem "))
        .or_else(|| s.strip_prefix("jem "))
        .unwrap_or(&s);
    let command = command.strip_prefix("please ").unwrap_or(command);
    let command = command.strip_suffix(" please").unwrap_or(command);
    command.to_owned()
}

fn parse_mode_word(s: &str) -> Option<Mode> {
    match s.trim() {
        "talk" | "talk mode" => Some(Mode::Talk),
        "watch" | "watch mode" => Some(Mode::Watch),
        "do" | "do mode" => Some(Mode::Do),
        _ => None,
    }
}

fn parse_mode_switch(command: &str) -> Option<Mode> {
    for banned in ["dont ", "do not ", "never ", "stop ", "what ", "why ", "how ", "is ", "are "] {
        if command.starts_with(banned) {
            return None;
        }
    }
    let mut s = command;
    for _ in 0..3 {
        let next = s
            .strip_prefix("okay ")
            .or_else(|| s.strip_prefix("ok "))
            .or_else(|| s.strip_prefix("alright "))
            .or_else(|| s.strip_prefix("can you "))
            .or_else(|| s.strip_prefix("could you "))
            .or_else(|| s.strip_prefix("would you "))
            .or_else(|| s.strip_prefix("please "));
        match next {
            Some(rest) => s = rest,
            None => break,
        }
    }
    if let Some(mode) = match s {
        "talk mode" => Some(Mode::Talk),
        "watch mode" => Some(Mode::Watch),
        "do mode" => Some(Mode::Do),
        _ => None,
    } {
        return Some(mode);
    }
    for prefix in [
        "switch over to ",
        "switch back to ",
        "switch to ",
        "change over to ",
        "change to ",
        "go back to ",
        "go into ",
        "go to ",
        "back to ",
        "move to ",
        "enter ",
        "enable ",
        "turn on ",
        "put me in ",
        "put it in ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return parse_mode_word(rest);
        }
    }
    for prefix in ["switch from ", "go from ", "change from ", "move from "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            if let Some((from, to)) = rest.split_once(" to ") {
                if parse_mode_word(from).is_some() {
                    return parse_mode_word(to);
                }
            }
        }
    }
    None
}

/// Only complete, unambiguous user utterances can grant permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceControl {
    ApproveOnce,
    ApproveSession,
    ApproveSend,
    Resume,
}

pub fn voice_control(raw: &str) -> Option<VoiceControl> {
    match normalize_command(raw).as_str() {
        "i approve" | "approve" | "approve once" | "approve the plan" | "i approve the plan" => {
            Some(VoiceControl::ApproveOnce)
        }
        "approve for session"
        | "approve for the session"
        | "approve for this session"
        | "i approve for this session"
        | "i approve for the session" => Some(VoiceControl::ApproveSession),
        "approve send" | "approve sending" => Some(VoiceControl::ApproveSend),
        "resume" | "resume the task" | "continue" | "keep going" => Some(VoiceControl::Resume),
        _ => None,
    }
}

/// Parses short deterministic spoken/typed commands without invoking any LLM.
/// Returns `None` for open-ended or ambiguous utterances.
pub fn parse_local_command(raw: &str) -> Option<LocalCommand> {
    let command = normalize_command(raw);
    match command.as_str() {
        "stop" | "stop now" | "cancel" | "abort" | "halt" => {
            Some(LocalCommand::Interrupt(InterruptReason::StopPhrase))
        }
        "wait" | "pause" | "pause now" | "pause the task" | "hold on" | "hang on" => {
            Some(LocalCommand::Interrupt(InterruptReason::PauseButton))
        }
        "scroll down" | "page down" => Some(LocalCommand::Action {
            label: "Scroll down".into(),
            action: ActionKind::Scroll { dx: 0, dy: -420, at: None },
            effect: EffectKind::Navigate,
        }),
        "scroll up" | "page up" => Some(LocalCommand::Action {
            label: "Scroll up".into(),
            action: ActionKind::Scroll { dx: 0, dy: 420, at: None },
            effect: EffectKind::Navigate,
        }),
        "scroll left" => Some(LocalCommand::Action {
            label: "Scroll left".into(),
            action: ActionKind::Scroll { dx: 320, dy: 0, at: None },
            effect: EffectKind::Navigate,
        }),
        "scroll right" => Some(LocalCommand::Action {
            label: "Scroll right".into(),
            action: ActionKind::Scroll { dx: -320, dy: 0, at: None },
            effect: EffectKind::Navigate,
        }),
        "go back" | "back" => Some(chord("Back (⌘[)", "[", &["cmd"], EffectKind::Navigate)),
        "go forward" | "forward" => Some(chord("Forward (⌘])", "]", &["cmd"], EffectKind::Navigate)),
        "new tab" => Some(chord("New tab (⌘T)", "t", &["cmd"], EffectKind::Navigate)),
        "close tab" => Some(chord("Close tab (⌘W)", "w", &["cmd"], EffectKind::Navigate)),
        "new window" | "new document" | "new note" => {
            Some(chord("New (⌘N)", "n", &["cmd"], EffectKind::Navigate))
        }
        "find" | "search page" => Some(chord("Find (⌘F)", "f", &["cmd"], EffectKind::Read)),
        "address bar" | "focus address bar" | "url bar" => {
            Some(chord("Address bar (⌘L)", "l", &["cmd"], EffectKind::Navigate))
        }
        "refresh" | "reload" => Some(chord("Reload (⌘R)", "r", &["cmd"], EffectKind::Navigate)),
        "copy" => Some(chord("Copy (⌘C)", "c", &["cmd"], EffectKind::Read)),
        "paste" => Some(chord("Paste (⌘V)", "v", &["cmd"], EffectKind::Edit)),
        "undo" => Some(chord("Undo (⌘Z)", "z", &["cmd"], EffectKind::Edit)),
        "select all" => Some(chord("Select all (⌘A)", "a", &["cmd"], EffectKind::Read)),
        "press enter" | "press return" | "hit enter" => {
            Some(chord("Return", "return", &[], EffectKind::Edit))
        }
        "tab" | "next field" => Some(chord("Tab", "tab", &[], EffectKind::Navigate)),
        _ => {
            if let Some(mode) = parse_mode_switch(&command) {
                return Some(LocalCommand::SetMode(mode));
            }
            if let Some(rest) = command.strip_prefix("open ") {
                let app = rest.trim();
                if !app.is_empty() && app.len() <= 40 && app.split_whitespace().count() <= 3 {
                    return Some(LocalCommand::OpenApp(app.to_string()));
                }
            }
            None
        }
    }
}

/// Parses unambiguous, single-step routine gestures intended strictly for
/// immediate zero-LLM execution while an approved **Do** task is actively
/// running (`gate_open == true`). Includes short directional/game keys
/// (`"up"`, `"down"`, `"left"`, `"right"`, `"space"`) that are intentionally
/// NOT matched by `parse_local_command` outside an active Do run.
pub fn parse_fast_do_action(raw: &str) -> Option<LocalCommand> {
    if let Some(cmd @ LocalCommand::Action { .. }) = parse_local_command(raw) {
        return Some(cmd);
    }
    let command = normalize_command(raw);
    match command.as_str() {
        "up" | "go up" | "move up" | "press up" | "up arrow" => {
            Some(chord("Up arrow", "up", &[], EffectKind::Navigate))
        }
        "down" | "go down" | "move down" | "press down" | "down arrow" => {
            Some(chord("Down arrow", "down", &[], EffectKind::Navigate))
        }
        "left" | "go left" | "move left" | "press left" | "left arrow" => {
            Some(chord("Left arrow", "left", &[], EffectKind::Navigate))
        }
        "right" | "go right" | "move right" | "press right" | "right arrow" => {
            Some(chord("Right arrow", "right", &[], EffectKind::Navigate))
        }
        "space" | "press space" | "hit space" | "spacebar" => {
            Some(chord("Space", "space", &[], EffectKind::Navigate))
        }
        _ => None,
    }
}

/// Canonical fingerprint for deduplicating a locally dispatched fast-path
/// action against the duplicate `request_step` tool call Gemini Live may emit
/// for the same utterance.
pub fn action_fingerprint(action: &ActionKind) -> String {
    match action {
        ActionKind::KeyChord { key, modifiers } => {
            let mut mods: Vec<String> = modifiers
                .iter()
                .map(|m| match m.trim().to_ascii_lowercase().as_str() {
                    "command" | "meta" | "super" => "cmd".to_string(),
                    "control" => "ctrl".to_string(),
                    "option" | "opt" => "alt".to_string(),
                    other => other.to_string(),
                })
                .collect();
            mods.sort();
            mods.dedup();
            let k = match key.trim().to_ascii_lowercase().as_str() {
                "return" => "enter".to_string(),
                "arrowup" | "up_arrow" => "up".to_string(),
                "arrowdown" | "down_arrow" => "down".to_string(),
                "arrowleft" | "left_arrow" => "left".to_string(),
                "arrowright" | "right_arrow" => "right".to_string(),
                other => other.to_string(),
            };
            if mods.is_empty() {
                format!("key:{k}")
            } else {
                format!("key:{}+{k}", mods.join("+"))
            }
        }
        ActionKind::Scroll { dx, dy, .. } => format!("scroll:{}:{}", dx.signum(), dy.signum()),
        ActionKind::Move { .. } => "move".into(),
        ActionKind::Click { .. } => "click".into(),
        ActionKind::DoubleClick { .. } => "double_click".into(),
        ActionKind::TypeText { text } => format!("type:{}", text.len()),
        ActionKind::Wait { ms } => format!("wait:{ms}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_voice_commands_interrupt() {
        for phrase in [
            "Gem, pause.",
            "Hey Gem, please pause",
            "Pause please!",
            "Hold on",
        ] {
            assert_eq!(
                parse_local_command(phrase),
                Some(LocalCommand::Interrupt(InterruptReason::PauseButton))
            );
        }
        assert_eq!(
            parse_local_command("Gem, stop!"),
            Some(LocalCommand::Interrupt(InterruptReason::StopPhrase))
        );
        for phrase in [
            "keep going",
            "Gem, continue",
            "don't pause",
            "click the pause button",
            "wait for the file",
        ] {
            assert_eq!(parse_local_command(phrase), None);
        }
    }

    #[test]
    fn parses_deterministic_commands_and_skips_ambiguous() {
        assert_eq!(
            parse_local_command("Stop!"),
            Some(LocalCommand::Interrupt(InterruptReason::StopPhrase))
        );
        assert_eq!(
            parse_local_command("  wait... "),
            Some(LocalCommand::Interrupt(InterruptReason::PauseButton))
        );
        assert!(matches!(
            parse_local_command("Scroll down"),
            Some(LocalCommand::Action {
                action: ActionKind::Scroll { dy: -420, .. },
                ..
            })
        ));
        assert_eq!(
            parse_local_command("open TextEdit"),
            Some(LocalCommand::OpenApp("textedit".into()))
        );
        assert_eq!(
            parse_local_command("find the overdue invoices and draft a note"),
            None
        );
    }

    #[test]
    fn only_explicit_phrases_switch_modes() {
        for (phrase, expected) in [
            ("Gem, switch to do mode!", Mode::Do),
            ("Jem switch to do", Mode::Do),
            ("Can you switch over to do mode?", Mode::Do),
            ("switch from watch to do mode", Mode::Do),
            ("go into do mode", Mode::Do),
            ("turn on do mode", Mode::Do),
            ("go to watch mode please", Mode::Watch),
            ("okay, go to watch", Mode::Watch),
            ("switch from talk mode to watch mode", Mode::Watch),
            ("Talk mode.", Mode::Talk),
            ("back to talk", Mode::Talk),
        ] {
            assert_eq!(
                parse_local_command(phrase),
                Some(LocalCommand::SetMode(expected)),
                "expected {expected:?} for {phrase}"
            );
        }
        for phrase in [
            "don't go to do mode",
            "what is watch mode",
            "let's talk",
            "do something",
            "watch this video",
            "can you do something",
            "go to chrome",
            "talk",
            "watch",
            "do",
        ] {
            assert_eq!(parse_local_command(phrase), None, "unexpected match for {phrase}");
        }
    }

    #[test]
    fn parses_fast_do_actions_and_builds_stable_fingerprints() {
        assert_eq!(parse_local_command("up"), None);
        for (phrase, key) in [
            ("up", "up"),
            ("Go up!", "up"),
            ("press up arrow", "up"),
            ("down", "down"),
            ("left", "left"),
            ("right", "right"),
            ("spacebar", "space"),
        ] {
            // "press up arrow" is not in the list; keep explicit variants exact.
            if phrase == "press up arrow" {
                assert_eq!(parse_fast_do_action(phrase), None);
                continue;
            }
            match parse_fast_do_action(phrase) {
                Some(LocalCommand::Action {
                    action: ActionKind::KeyChord { key: k, modifiers },
                    ..
                }) => {
                    assert_eq!(k, key, "for {phrase}");
                    assert!(modifiers.is_empty());
                }
                other => panic!("expected KeyChord({key}) for {phrase}, got {other:?}"),
            }
        }
        for phrase in ["up to you", "don't go up", "turn left at the corner", "upload"] {
            assert_eq!(parse_fast_do_action(phrase), None, "unexpected match for {phrase}");
        }
        assert_eq!(
            action_fingerprint(&ActionKind::KeyChord {
                key: "Return".into(),
                modifiers: vec!["command".into(), "shift".into()],
            }),
            "key:cmd+shift+enter"
        );
        assert_eq!(
            action_fingerprint(&ActionKind::KeyChord {
                key: "enter".into(),
                modifiers: vec!["shift".into(), "cmd".into()],
            }),
            "key:cmd+shift+enter"
        );
        assert_eq!(
            action_fingerprint(&ActionKind::Scroll { dx: 0, dy: -420, at: None }),
            action_fingerprint(&ActionKind::Scroll { dx: 0, dy: -120, at: None })
        );
    }
}
