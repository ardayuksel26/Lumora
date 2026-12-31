//! Pure logic of the friends screen: tabs, filtering, code validation, DM merging, toasts.

use super::*;

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use iced::widget::image::Handle as ImageHandle;
use lumora_proto::{DirectMessage, FriendInfo, FriendStatus, PeerInfo};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Online,
    All,
    Pending,
    Add,
}

/// Friends shown for `tab`: online first, then by name. `Pending` lists incoming
/// requests before outgoing ones; `Add` lists nothing.
pub fn filter_friends(list: &[FriendInfo], tab: Tab) -> Vec<&FriendInfo> {
    let mut out: Vec<&FriendInfo> = list
        .iter()
        .filter(|f| match tab {
            Tab::Online => f.status == FriendStatus::Friend && f.online,
            Tab::All => f.status == FriendStatus::Friend,
            Tab::Pending => f.status != FriendStatus::Friend,
            Tab::Add => false,
        })
        .collect();
    out.sort_by_key(|f| {
        let group = match f.status {
            FriendStatus::IncomingRequest => 0,
            FriendStatus::OutgoingRequest => 1,
            FriendStatus::Friend => 2,
        };
        (group, !f.online, fold_tr(f.display_name()))
    });
    out
}

/// Case folding with the Turkish dotted / dotless i: `İ` -> `i`, `I` -> `ı`.
pub fn fold_tr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'İ' => out.push('i'),
            'I' => out.push('ı'),
            // Combining dot above, left over from an already lower-cased "İ".
            '\u{307}' => {}
            _ => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// Whether the friend's name or our nickname for them contains `query` (empty matches all).
pub fn matches_query(f: &FriendInfo, query: &str) -> bool {
    let q = fold_tr(query.trim());
    q.is_empty() || fold_tr(&f.name).contains(&q) || f.nickname.as_deref().is_some_and(|n| fold_tr(n).contains(&q))
}

/// How many characters of about `px_per_char` fit into `px` (never fewer than 6).
pub fn fit_chars(px: f32, px_per_char: f32) -> usize {
    ((px / px_per_char).max(0.0) as usize).max(6)
}

/// Number of requests waiting for our answer.
pub fn incoming_count(list: &[FriendInfo]) -> u32 {
    list.iter().filter(|f| f.status == FriendStatus::IncomingRequest).count() as u32
}

/// Light client-side check of a friend code. Returns the trimmed code.
pub fn validate_code(input: &str, own: Option<&str>) -> Result<String, &'static str> {
    let code = input.trim();
    if code.is_empty() {
        return Err("Lütfen bir arkadaşlık kodu gir.");
    }
    if code.chars().any(char::is_whitespace) {
        return Err("Arkadaşlık kodu boşluk içeremez.");
    }
    if code.chars().count() < 16 {
        return Err("Bu kod çok kısa görünüyor. Kodu eksiksiz kopyaladığından emin ol.");
    }
    if code.chars().count() > 128 {
        return Err("Bu kod çok uzun görünüyor.");
    }
    if own == Some(code) {
        return Err("Bu senin kendi kodun.");
    }
    Ok(code.to_string())
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Decodes raw (JPEG, ...) avatar bytes into an iced image handle. Called only when the
/// bytes actually change (see `State::on_event`), never from `view()`. `None` on a bad/
/// corrupt payload (falls back to the colored-initials avatar).
pub(super) fn decode_avatar(bytes: &[u8]) -> Option<ImageHandle> {
    let img = ::image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = (img.width(), img.height());
    Some(ImageHandle::from_rgba(w, h, img.into_raw()))
}

pub(super) fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Inserts `m` into a conversation. An echoed outgoing message replaces the local
/// placeholder that was added when sending; duplicates are ignored.
pub fn merge_dm(convo: &mut Vec<DirectMessage>, m: DirectMessage) {
    if m.outgoing
        && let Some(slot) = convo.iter_mut().find(|x| x.outgoing && !x.delivered && x.text == m.text)
    {
        *slot = m;
        return;
    }
    if convo.iter().any(|x| x.outgoing == m.outgoing && x.timestamp_ms == m.timestamp_ms && x.text == m.text) {
        return;
    }
    convo.push(m);
}

#[derive(Debug, Clone)]
pub enum ToastKind {
    Invite { from: PeerInfo, ticket: String },
    Request { from: PeerInfo },
    /// Plain one-line information (call results, ...).
    Notice { text: String },
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub created: Instant,
}

/// Drops toasts older than [`TOAST_TTL`].
pub fn prune_toasts(toasts: &mut Vec<Toast>, now: Instant) {
    toasts.retain(|t| now.saturating_duration_since(t.created) < TOAST_TTL);
}

pub(super) fn clean_name(s: &str) -> String {
    s.trim().chars().take(NAME_MAX).collect::<String>().trim().to_string()
}
