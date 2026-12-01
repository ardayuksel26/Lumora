//! Pure chat/peer helpers (no UI): grouping, initials, time formatting.

use lumora_proto::{PeerId, PeerInfo};

/// Consecutive messages from the same sender within this window share a header.
const GROUP_WINDOW_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatItem {
    Message { from: PeerInfo, text: String, timestamp_ms: u64 },
    System(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Group {
    Messages { from: PeerInfo, timestamp_ms: u64, texts: Vec<String> },
    System(String),
}

/// Appends `item` to `groups`, merging it into the last group when it belongs there.
fn append_to_groups(groups: &mut Vec<Group>, item: &ChatItem) {
    match item {
        ChatItem::System(s) => groups.push(Group::System(s.clone())),
        ChatItem::Message { from, text, timestamp_ms } => {
            if let Some(Group::Messages { from: gf, timestamp_ms: gt, texts }) = groups.last_mut()
                && gf.id == from.id
                && timestamp_ms.saturating_sub(*gt) <= GROUP_WINDOW_MS
            {
                texts.push(text.clone());
                return;
            }
            groups.push(Group::Messages { from: from.clone(), timestamp_ms: *timestamp_ms, texts: vec![text.clone()] });
        }
    }
}

pub fn group_items(items: &[ChatItem]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for item in items {
        append_to_groups(&mut groups, item);
    }
    groups
}

/// Newest chat items kept in memory; older ones are dropped in batches.
pub const MAX_ITEMS: usize = 500;
pub const ITEMS_TRIM_BATCH: usize = 100;

/// Bounded chat history with its grouped form cached, so `view()` never has to
/// regroup (or clone) the messages: grouping happens once per pushed item.
#[derive(Debug, Default)]
pub struct ChatLog {
    items: Vec<ChatItem>,
    groups: Vec<Group>,
}

impl ChatLog {
    /// Adds one item, updating the cached groups incrementally; drops the oldest
    /// items in a batch once the cap (plus slack) is exceeded.
    pub fn push(&mut self, item: ChatItem) {
        append_to_groups(&mut self.groups, &item);
        self.items.push(item);
        if cap_items(&mut self.items) {
            // The oldest group may have lost members: regroup (once per trim batch).
            self.groups = group_items(&self.items);
        }
    }

    #[cfg(test)]
    pub fn items(&self) -> &[ChatItem] {
        &self.items
    }

    /// Grouped messages, ready to draw (borrowed; no per-frame allocation).
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }
}

/// Drops the oldest items once `items` exceeds the cap plus a batch of slack.
/// Returns whether anything was dropped.
fn cap_items(items: &mut Vec<ChatItem>) -> bool {
    if items.len() > MAX_ITEMS + ITEMS_TRIM_BATCH {
        let drop = items.len() - MAX_ITEMS;
        items.drain(..drop);
        true
    } else {
        false
    }
}

fn turkish_upper(c: char) -> String {
    match c {
        'i' => "İ".into(),
        'ı' => "I".into(),
        _ => c.to_uppercase().collect(),
    }
}

/// Up to two initials from the first two words of a name ("?" when empty).
pub fn initials(name: &str) -> String {
    let s: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .map(turkish_upper)
        .collect();
    if s.is_empty() { "?".into() } else { s }
}

/// Stable index into a palette of `n` colors (FNV-1a over the id).
pub fn color_index(id: &PeerId, n: usize) -> usize {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in id.0.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    (h % n.max(1) as u64) as usize
}

/// Local-time `HH:MM` from a unix timestamp in milliseconds.
pub fn format_time(timestamp_ms: u64) -> String {
    use chrono::{DateTime, Local};
    DateTime::from_timestamp_millis(timestamp_ms as i64)
        .map(|dt| dt.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_else(|| "--:--".into())
}

/// Shortens a long room code to `abcdefghij…uvwxyz`.
pub fn truncate_code(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    if chars.len() <= 20 {
        return code.to_string();
    }
    let head: String = chars[..10].iter().collect();
    let tail: String = chars[chars.len() - 6..].iter().collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str) -> PeerInfo {
        PeerInfo { id: PeerId(id.into()), name: id.into() }
    }
    fn msg(id: &str, text: &str, t: u64) -> ChatItem {
        ChatItem::Message { from: peer(id), text: text.into(), timestamp_ms: t }
    }

    #[test]
    fn groups_same_sender() {
        let g = group_items(&[msg("a", "1", 0), msg("a", "2", 1000), msg("b", "3", 2000), msg("a", "4", 3000)]);
        assert_eq!(g.len(), 3);
        match &g[0] {
            Group::Messages { texts, .. } => assert_eq!(texts, &["1", "2"]),
            _ => panic!("expected messages"),
        }
    }

    #[test]
    fn system_breaks_group_and_window_splits() {
        let g = group_items(&[msg("a", "1", 0), ChatItem::System("x".into()), msg("a", "2", 10)]);
        assert_eq!(g.len(), 3);
        let g = group_items(&[msg("a", "1", 0), msg("a", "2", GROUP_WINDOW_MS + 1)]);
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn items_are_capped() {
        let mut v: Vec<ChatItem> = (0..MAX_ITEMS + ITEMS_TRIM_BATCH + 5).map(|i| ChatItem::System(i.to_string())).collect();
        assert!(cap_items(&mut v));
        assert!(v.len() <= MAX_ITEMS);
        assert!(matches!(v.last(), Some(ChatItem::System(t)) if *t == (MAX_ITEMS + ITEMS_TRIM_BATCH + 4).to_string()));
        let mut small = vec![ChatItem::System("a".into())];
        assert!(!cap_items(&mut small));
        assert_eq!(small.len(), 1);
    }

    #[test]
    fn log_cache_matches_regrouping() {
        let mut log = ChatLog::default();
        assert!(log.is_empty());
        let seq = [
            msg("a", "1", 0),
            msg("a", "2", 1000),
            msg("b", "3", 2000),
            ChatItem::System("x".into()),
            msg("b", "4", 3000),
            msg("b", "5", 3000 + GROUP_WINDOW_MS + 1),
        ];
        for (i, it) in seq.iter().enumerate() {
            log.push(it.clone());
            assert_eq!(log.groups(), group_items(log.items()).as_slice(), "after push {i}");
        }
        assert_eq!(log.groups().len(), 5);
    }

    #[test]
    fn log_cache_stays_consistent_across_trim() {
        let mut log = ChatLog::default();
        // Alternating senders, with a long run from one sender to make groups span the trim point.
        for i in 0..(MAX_ITEMS + ITEMS_TRIM_BATCH + 50) {
            let who = if (i / 7) % 2 == 0 { "a" } else { "b" };
            log.push(msg(who, &i.to_string(), i as u64 * 10));
            assert_eq!(log.groups(), group_items(log.items()).as_slice(), "after push {i}");
        }
        assert!(log.len() <= MAX_ITEMS + ITEMS_TRIM_BATCH);
        assert!(log.len() >= MAX_ITEMS);
        let last = format!("{}", MAX_ITEMS + ITEMS_TRIM_BATCH + 49);
        match log.groups().last() {
            Some(Group::Messages { texts, .. }) => assert_eq!(texts.last(), Some(&last)),
            _ => panic!("expected messages"),
        }
    }

    #[test]
    fn initials_work() {
        assert_eq!(initials("deniz yılmaz"), "DY");
        assert_eq!(initials("irem"), "İ");
        assert_eq!(initials("  "), "?");
        assert_eq!(initials("a b c"), "AB");
    }

    #[test]
    fn color_is_stable_and_in_range() {
        let id = PeerId("abc".into());
        assert_eq!(color_index(&id, 8), color_index(&id, 8));
        assert!(color_index(&id, 8) < 8);
    }

    #[test]
    fn truncates_code() {
        assert_eq!(truncate_code("short"), "short");
        let t = truncate_code("lumora1abcd7x9k2m4qpz8r5vtwy3nhjc6efgu");
        assert!(t.contains('…') && t.starts_with("lumora1abc") && t.ends_with("c6efgu"));
    }

    #[test]
    fn time_format_shape() {
        let s = format_time(1_700_000_000_000);
        assert_eq!(s.len(), 5);
        assert_eq!(&s[2..3], ":");
    }
}
