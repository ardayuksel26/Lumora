//! Name sanitising (anti-spoofing) and who may send call messages.

use super::*;

use iroh::PublicKey;
use lumora_proto::FriendStatus;

/// Who may send call messages: only mutual friends; non-contacts are told to forget us.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Gate {
    Stranger,
    Allow,
    Ignore,
}

pub(super) fn call_gate(status: Option<FriendStatus>) -> Gate {
    match status {
        None => Gate::Stranger,
        Some(FriendStatus::Friend) => Gate::Allow,
        Some(_) => Gate::Ignore,
    }
}

/// Bidi embedding/override/isolate characters (reorder displayed text, used for spoofing).
pub(crate) fn is_bidi_override(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Bidi overrides plus zero-width characters (names only; chat keeps ZWJ for emoji).
pub(crate) fn is_spoofy(c: char) -> bool {
    is_bidi_override(c) || matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}')
}

pub(crate) fn clean_name(name: &str, fallback: &PublicKey) -> String {
    let n: String = name
        .chars()
        .filter(|c| !c.is_control() && !is_spoofy(*c))
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    if n.is_empty() { fallback.fmt_short().to_string() } else { n }
}

/// Sanitizes a local nickname like a name (empty = no nickname).
pub(crate) fn clean_nickname(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control() && !is_spoofy(*c))
        .collect::<String>()
        .trim()
        .chars()
        .take(lumora_proto::MAX_NICKNAME_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}
