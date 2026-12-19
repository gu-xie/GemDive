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
        .strip_prefix("hey gemdive ")
        .or_else(|| s.strip_prefix("hey gem dive "))
        .or_else(|| s.strip_prefix("hey gem "))
        .or_else(|| s.strip_prefix("hey jem "))
        .or_else(|| s.strip_prefix("gemdive "))
        .or_else(|| s.strip_prefix("gem dive "))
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
    let norm = normalize_command(raw);
    let stripped = norm
        .strip_prefix("okay ")
        .or_else(|| norm.strip_prefix("ok "))
        .or_else(|| norm.strip_prefix("yes "))
        .or_else(|| norm.strip_prefix("yeah "))
        .unwrap_or(&norm);
    match stripped {
        "i approve"
        | "approve"
        | "approved"
        | "approve it"
        | "approve that"
        | "approve once"
        | "approve the plan"
        | "i approve the plan" => Some(VoiceControl::ApproveOnce),
        "approve for session"
        | "approve for the session"
        | "approve for this session"
        | "i approve for this session"
        | "i approve for the session"
        | "approve session"
        | "approve all" => Some(VoiceControl::ApproveSession),
        "approve send" | "approve sending" => Some(VoiceControl::ApproveSend),
        "resume" | "resume the task" | "continue" | "keep going" => Some(VoiceControl::Resume),
        _ => None,
    }
}

fn strip_filler_prefixes(mut s: &str) -> &str {
    for _ in 0..3 {
        let next = s
            .strip_prefix("okay ")
            .or_else(|| s.strip_prefix("ok "))
            .or_else(|| s.strip_prefix("alright "))
            .or_else(|| s.strip_prefix("all right "))
            .or_else(|| s.strip_prefix("just "))
            .or_else(|| s.strip_prefix("now "))
            .or_else(|| s.strip_prefix("can you "))
            .or_else(|| s.strip_prefix("could you "))
            .or_else(|| s.strip_prefix("would you "))
            .or_else(|| s.strip_prefix("go ahead and "))
            .or_else(|| s.strip_prefix("please "));
        match next {
            Some(rest) => s = rest,
            None => break,
        }
    }
    s
}

/// Returns `true` when `raw` is an unambiguous spoken phrase requesting to
/// stop/end the active session immediately (even safe to match on non-final
/// transcripts when `multi_word_only` is `true`).
pub fn is_hard_stop_phrase(raw: &str, multi_word_only: bool) -> bool {
    let norm = normalize_command(raw);
    let s = strip_filler_prefixes(&norm);
    let multi = matches!(
        s,
        "stop now"
            | "stop it"
            | "stop everything"
            | "stop doing that"
            | "stop the task"
            | "stop this task"
            | "stop task"
            | "stop listening"
            | "stop the session"
            | "stop this session"
            | "stop session"
            | "end the session"
            | "end this session"
            | "end session"
            | "end it"
            | "cancel the session"
            | "cancel this session"
            | "cancel session"
            | "cancel the task"
            | "cancel this task"
            | "cancel task"
            | "cancel everything"
            | "quit the session"
            | "quit this session"
            | "quit session"
            | "exit session"
            | "close session"
            | "shut down"
            | "turn off"
            | "go to sleep"
            | "thats enough"
            | "im done"
            | "were done"
            | "all done"
            | "abort"
            | "halt"
            | "disconnect"
    );
    if multi {
        return true;
    }
    if multi_word_only {
        return false;
    }
    matches!(s, "stop" | "cancel" | "goodbye" | "bye")
}

/// Returns `true` when a spoken/typed prompt outside Do mode clearly instructs
/// Gem to perform a desktop action (used to auto-switch from Talk/Watch to Do
/// mode without bypassing the task approval gate).
pub fn has_explicit_action_intent(raw: &str) -> bool {
    if matches!(
        parse_local_command(raw),
        Some(LocalCommand::Action { .. } | LocalCommand::OpenApp(_))
    ) {
        return true;
    }
    let norm = normalize_command(raw);
    if norm.is_empty() || is_hard_stop_phrase(&norm, false) || parse_mode_switch(&norm).is_some() {
        return false;
    }
    for banned in [
        "dont ",
        "do not ",
        "never ",
        "what ",
        "why ",
        "how ",
        "where ",
        "when ",
        "who ",
        "is ",
        "are ",
        "did ",
        "does ",
        "should i ",
        "explain ",
        "describe ",
        "tell me ",
        "show me what ",
        "show me ",
        "read ",
        "summarize ",
        "look at ",
        "check if ",
        "check whether ",
    ] {
        if norm.starts_with(banned) {
            return false;
        }
    }
    let s = strip_filler_prefixes(&norm);
    if s.starts_with("switch to ") || s.starts_with("switch screen") || s.starts_with("go to talk")
        || s.starts_with("go to watch")
        || s.starts_with("go to do")
        || s.starts_with("go to sleep")
    {
        return false;
    }
    const VERBS: &[&str] = &[
        "click ",
        "double click ",
        "right click ",
        "tap ",
        "press ",
        "hit ",
        "type ",
        "enter ",
        "scroll ",
        "open ",
        "launch ",
        "close ",
        "quit ",
        "minimize ",
        "maximize ",
        "navigate to ",
        "go to ",
        "select ",
        "uncheck ",
        "toggle ",
        "drag ",
        "fill ",
        "search for ",
        "search ",
        "play ",
        "move ",
        "start a new ",
        "create a new ",
        "make a new ",
        "create ",
        "delete ",
        "remove ",
        "send ",
        "reply ",
        "submit ",
        "save ",
        "copy ",
        "paste ",
        "cut ",
        "zoom ",
        "focus ",
    ];
    VERBS.iter().any(|v| s.starts_with(v))
        || matches!(s, "undo" | "redo" | "refresh" | "reload" | "copy" | "paste" | "save")
}

/// Parses short deterministic spoken/typed commands without invoking any LLM.
/// Returns `None` for open-ended or ambiguous utterances.
pub fn parse_local_command(raw: &str) -> Option<LocalCommand> {
    let command = normalize_command(raw);
    if is_hard_stop_phrase(&command, false) {
        return Some(LocalCommand::Interrupt(InterruptReason::StopPhrase));
    }
    match command.as_str() {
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
        "go back" | "back" | "no go back" | "no go go back" | "no go to go back"
        | "nope go back" | "nope that was wrong go back" | "that was wrong go back" => {
            Some(chord("Back (⌘[)", "[", &["cmd"], EffectKind::Navigate))
        }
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
                let mut app = rest.trim();
                for article in ["up ", "a ", "an ", "the "] {
                    if let Some(stripped) = app.strip_prefix(article) {
                        app = stripped.trim();
                    }
                }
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
        "up" | "go up" | "move up" | "press up" | "up arrow" | "press up arrow" => {
            Some(chord("Up arrow", "up", &[], EffectKind::Navigate))
        }
        "down" | "go down" | "move down" | "press down" | "down arrow" | "press down arrow" => {
            Some(chord("Down arrow", "down", &[], EffectKind::Navigate))
        }
        "left" | "go left" | "move left" | "press left" | "left arrow" | "press left arrow" => {
            Some(chord("Left arrow", "left", &[], EffectKind::Navigate))
        }
        "right" | "go right" | "move right" | "press right" | "right arrow" | "press right arrow" => {
            Some(chord("Right arrow", "right", &[], EffectKind::Navigate))
        }
        "space" | "press space" | "hit space" | "spacebar" => {
            Some(chord("Space", "space", &[], EffectKind::Navigate))
        }
        _ => None,
    }
}

/// A final transcript can combine several short utterances. Only split
/// lists made entirely of directions, never part of a longer instruction.
pub fn fast_do_commands(raw: &str, last_scroll: Option<&LocalCommand>) -> Vec<LocalCommand> {
    if let Some(cmd) = parse_fast_do_action(raw) {
        return vec![cmd];
    }
    let text = normalize_command(raw);
    if matches!(
        text.as_str(),
        "keep scrolling" | "keep on scrolling" | "keep going" | "keep on going"
    ) {
        return last_scroll
            .filter(|cmd| {
                matches!(
                    cmd,
                    LocalCommand::Action {
                        action: ActionKind::Scroll { .. },
                        ..
                    }
                )
            })
            .cloned()
            .into_iter()
            .collect();
    }
    let words: Vec<_> = text.split_whitespace().collect();
    if !(2..=crate::guard::MAX_BATCH_STEPS).contains(&words.len())
        || !words
            .iter()
            .all(|w| matches!(*w, "up" | "down" | "left" | "right"))
    {
        return vec![];
    }
    words.into_iter().filter_map(parse_fast_do_action).collect()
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
        ActionKind::OpenUrl { url } => format!("url:{url}"),
        ActionKind::OpenApp { name } => format!("app:{}", name.trim().to_ascii_lowercase()),
        ActionKind::ClipboardWrite { .. } => "clipboard:write".into(),
        ActionKind::RunCommand { command, .. } => format!("cmd:{}", command.trim()),
        ActionKind::InvokeTool { server, tool, .. } => format!("mcp:{server}/{tool}"),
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
            "end the session",
            "stop this session",
            "Gem, stop listening",
            "okay cancel the task",
            "disconnect",
            "go to sleep",
            "I'm done",
        ] {
            assert_eq!(
                parse_local_command(phrase),
                Some(LocalCommand::Interrupt(InterruptReason::StopPhrase)),
                "expected hard stop for {phrase:?}"
            );
        }
        assert_eq!(
            parse_local_command("open a browser"),
            Some(LocalCommand::OpenApp("browser".into()))
        );
        assert_eq!(
            parse_local_command("open up Discord"),
            Some(LocalCommand::OpenApp("discord".into()))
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
    fn detects_explicit_action_intent_without_false_positives() {
        for phrase in [
            "click the login button",
            "can you open Chrome",
            "please scroll down",
            "type hello world",
            "go to play2048.co",
            "search for weather",
            "play 2048",
        ] {
            assert!(has_explicit_action_intent(phrase), "expected action intent: {phrase:?}");
        }
        for phrase in [
            "what is on my screen",
            "how do I open settings",
            "explain this error",
            "don't click that",
            "switch to watch mode",
            "go to sleep",
            "end the session",
            "tell me about 2048",
            "show me the chart",
        ] {
            assert!(!has_explicit_action_intent(phrase), "unexpected action intent: {phrase:?}");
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
    fn demo_followups_preserve_count_and_context() {
        assert_eq!(fast_do_commands("No, go to… go back.", None),
            vec![parse_local_command("go back").unwrap()]);
        assert!(fast_do_commands("No, don't go back", None).is_empty());
        let scroll = parse_local_command("scroll down").unwrap();
        assert_eq!(
            fast_do_commands("Keep on going.", Some(&scroll)),
            vec![scroll]
        );
        assert!(fast_do_commands("keep scrolling", None).is_empty());
        assert!(fast_do_commands("scroll down and click the painting", None).is_empty());
        assert_eq!(
            fast_do_commands("Up. Up. Down.", None),
            ["up", "up", "down"].map(|s| parse_fast_do_action(s).unwrap())
        );
        assert_eq!(
            parse_local_command("Nope, that was wrong. Go back."),
            parse_local_command("back")
        );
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
