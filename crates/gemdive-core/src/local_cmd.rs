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
        .or_else(|| s.strip_prefix("gem "))
        .unwrap_or(&s);
    let command = command.strip_prefix("please ").unwrap_or(command);
    let command = command.strip_suffix(" please").unwrap_or(command);
    command.to_owned()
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
        "talk mode"
        | "switch to talk mode"
        | "go to talk mode"
        | "enter talk mode"
        | "enable talk mode"
        | "change to talk mode" => Some(LocalCommand::SetMode(Mode::Talk)),
        "watch mode"
        | "switch to watch mode"
        | "go to watch mode"
        | "enter watch mode"
        | "enable watch mode"
        | "change to watch mode" => Some(LocalCommand::SetMode(Mode::Watch)),
        "do mode"
        | "switch to do mode"
        | "go to do mode"
        | "enter do mode"
        | "enable do mode"
        | "change to do mode" => Some(LocalCommand::SetMode(Mode::Do)),
        "scroll down" | "page down" => Some(LocalCommand::Action {
            label: "Scroll down".into(),
            action: ActionKind::Scroll { dx: 0, dy: -420 },
            effect: EffectKind::Navigate,
        }),
        "scroll up" | "page up" => Some(LocalCommand::Action {
            label: "Scroll up".into(),
            action: ActionKind::Scroll { dx: 0, dy: 420 },
            effect: EffectKind::Navigate,
        }),
        "scroll left" => Some(LocalCommand::Action {
            label: "Scroll left".into(),
            action: ActionKind::Scroll { dx: 320, dy: 0 },
            effect: EffectKind::Navigate,
        }),
        "scroll right" => Some(LocalCommand::Action {
            label: "Scroll right".into(),
            action: ActionKind::Scroll { dx: -320, dy: 0 },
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
        assert_eq!(parse_local_command("Gem, switch to do mode!"), Some(LocalCommand::SetMode(Mode::Do)));
        assert_eq!(parse_local_command("go to watch mode please"), Some(LocalCommand::SetMode(Mode::Watch)));
        assert_eq!(parse_local_command("Talk mode."), Some(LocalCommand::SetMode(Mode::Talk)));
        for phrase in [
            "don't go to do mode",
            "what is watch mode",
            "let's talk",
            "do something",
            "watch this video",
        ] {
            assert_eq!(parse_local_command(phrase), None, "unexpected match for {phrase}");
        }
    }
}
