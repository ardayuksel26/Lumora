//! Kick, room-code rotation and the bookkeeping around them (see [`crate::roomctl`]).
//!
//! There is no server, so "moving" means: the host picks a fresh random topic and tells every
//! member it keeps, one by one over authenticated connections. A removed peer is simply not
//! told and stays alone on the old topic.

use super::*;

use crate::{roomctl::RoomCtl, skew::SkewDetector, ticket::Ticket, wire};
use bytes::Bytes;
use lumora_proto::{NetEvent, PeerId};

/// A lost neighbour is removed only after this long without a message from it (longer than the
/// hello interval, so a peer that is still there is never dropped and its video stays up).
pub(super) const DOWN_GRACE: Duration = Duration::from_secs(7);
/// After a move, how long our chat messages are re-sent to members that show up late.
const MOVE_WINDOW: Duration = Duration::from_secs(20);
const MAX_KEPT_CHATS: usize = 32;
/// Extra time members get to show up on the new topic before they time out.
const MOVE_PEER_SLACK: Duration = Duration::from_secs(6);
/// How long a member waits for its first neighbour on the new topic.
const MOVE_JOIN_WAIT: Duration = Duration::from_secs(3);
const ROTATE_MIN_INTERVAL: Duration = Duration::from_secs(2);
/// A banned peer that shows up again is told at most this often.
const TURN_AWAY_EVERY: Duration = Duration::from_secs(5);
/// Room control messages accepted from the host per [`CTL_PERIOD`].
const CTL_MAX: u32 = 20;
const CTL_PERIOD: Duration = Duration::from_secs(10);
const KICKED_REASON: &str = "Oda sahibi seni odadan çıkardı";

/// A move in progress.
struct Window {
    since: Instant,
    /// Members not yet seen on the new topic.
    expected: HashSet<iroh::PublicKey>,
    /// Our chat messages sent since the move (exact bytes, so receivers deduplicate).
    chats: Vec<Bytes>,
}

/// Per-room moderation state.
#[derive(Default)]
pub(super) struct Guard {
    banned: Vec<iroh::PublicKey>,
    /// Earlier topics of this room, newest last.
    retired: Vec<[u8; 32]>,
    window: Option<Window>,
    /// Neighbours gossip lost, waiting out [`DOWN_GRACE`].
    pub(super) down: HashMap<iroh::PublicKey, Instant>,
    pub(super) skew: SkewDetector,
    turned_away: HashMap<iroh::PublicKey, Instant>,
    last_rotate: Option<Instant>,
    ctl_window: Option<(Instant, u32)>,
}

impl Guard {
    fn ban(&mut self, key: iroh::PublicKey) {
        if !self.banned.contains(&key) {
            self.banned.push(key);
            if self.banned.len() > roomctl::MAX_BANNED {
                self.banned.remove(0);
            }
        }
    }

    fn set_banned(&mut self, list: &[[u8; 32]]) {
        self.banned = list.iter().filter_map(|b| iroh::PublicKey::from_bytes(b).ok()).collect();
    }

    pub(super) fn banned(&self) -> &[iroh::PublicKey] {
        &self.banned
    }

    fn banned_bytes(&self) -> Vec<[u8; 32]> {
        self.banned.iter().map(|k| *k.as_bytes()).collect()
    }

    fn allow_ctl(&mut self) -> bool {
        let w = self.ctl_window.get_or_insert((Instant::now(), 0));
        if w.0.elapsed() >= CTL_PERIOD {
            *w = (Instant::now(), 0);
        }
        w.1 += 1;
        w.1 <= CTL_MAX
    }
}

enum Verdict {
    Apply(Ticket),
    /// We already are where it wants us (a retry).
    Done,
    Reject,
}

/// Validates a move sent by `from`, the authenticated host of our room, whose topic is
/// `current`: the new code must name the sender as its host and apply to our topic.
fn check_move(current: &[u8; 32], from: &iroh::PublicKey, prev: &[[u8; 32]], code: &str) -> Verdict {
    match Ticket::decode(code) {
        Some(t) if t.host.id != *from => Verdict::Reject,
        Some(t) if t.topic.as_bytes() == current => Verdict::Done,
        // Never back to an earlier topic, and only from a topic the move names.
        Some(t) if prev.contains(current) && !prev.contains(t.topic.as_bytes()) => Verdict::Apply(t),
        _ => Verdict::Reject,
    }
}

/// Who a move removes, and whether each needs its own `PeerLeft`. `RoomMoved` names only
/// `kicked`; anyone else on the list (banned by a move we missed) must be announced.
fn evictions(banned: &[iroh::PublicKey], kicked: Option<iroh::PublicKey>) -> Vec<(iroh::PublicKey, bool)> {
    let others = banned.iter().filter(|k| Some(**k) != kicked).map(|k| (*k, true));
    others.chain(kicked.map(|k| (k, false))).collect()
}

/// Room control messages being delivered. Leaving a room does not cancel them: a removed peer
/// must still learn about it. Each one gives up by itself after `roomctl::DELIVERY_WINDOW`.
#[derive(Default)]
pub(super) struct Deliveries {
    tasks: tokio::task::JoinSet<()>,
    /// Those of the latest room move, superseded by the next one.
    moves: Vec<tokio::task::AbortHandle>,
}

impl Deliveries {
    fn spawn(&mut self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        self.tasks.spawn(task);
    }

    fn spawn_move(&mut self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        self.moves.push(self.tasks.spawn(task));
    }

    fn supersede_moves(&mut self) {
        self.moves.drain(..).for_each(|h| h.abort());
    }

    /// The room is gone: what is in flight stays in flight, whatever the next room does.
    pub(super) fn detach_room(&mut self) {
        self.moves.clear();
    }

    fn reap(&mut self) {
        while self.tasks.try_join_next().is_some() {}
    }

    /// Shutdown: waits at most `limit` for what is still in flight.
    pub(super) async fn finish(&mut self, limit: Duration) {
        let _ = tokio::time::timeout(limit, async { while self.tasks.join_next().await.is_some() {} }).await;
    }
}

impl Node {
    pub(super) fn reap_deliveries(&mut self) {
        self.deliveries.reap();
    }

    pub(super) fn is_banned(&self, key: &iroh::PublicKey) -> bool {
        self.room.as_ref().is_some_and(|r| r.guard.banned.contains(key))
    }

    pub(super) fn is_banned_id(&self, peer: &PeerId) -> bool {
        peer.0.parse::<iroh::PublicKey>().is_ok_and(|k| self.is_banned(&k))
    }

    /// The room, if we host it; otherwise tells the user why not.
    fn hosted_room(&self) -> Option<&Room> {
        match &self.room {
            None => self.err("Bir odada değilsiniz"),
            Some(r) if r.host != self.me => self.err("Bunu yalnızca oda sahibi yapabilir"),
            Some(r) => return Some(r),
        }
        None
    }

    pub(super) async fn kick_peer(&mut self, peer: PeerId) {
        let Some(room) = self.hosted_room() else { return };
        let key = peer.0.parse::<iroh::PublicKey>().ok();
        match key {
            Some(k) if k == self.me => self.err("Kendinizi odadan çıkaramazsınız"),
            Some(k) if room.peers.contains_key(&k) => self.move_room(Some(k)).await,
            _ => self.err("Bu kişi odada değil"),
        }
    }

    pub(super) async fn rotate_code(&mut self) {
        let Some(room) = self.hosted_room() else { return };
        if room.guard.last_rotate.is_some_and(|t| t.elapsed() < ROTATE_MIN_INTERVAL) {
            self.err("Oda kodu az önce yenilendi, biraz bekleyin");
            return;
        }
        self.move_room(None).await;
    }

    /// Host: switches to a new topic and hands the new code to every member it keeps.
    async fn move_room(&mut self, kicked: Option<iroh::PublicKey>) {
        let topic = TopicId::from_bytes(rand::random());
        let mut removed = None;
        if let Some(k) = kicked {
            // Cut it off first: the ban holds even if the move fails.
            if let Some(room) = &mut self.room {
                room.guard.ban(k);
            }
            removed = self.forget_peer(&k);
            self.sync_allowed();
        }
        if !self.switch_topic(topic, vec![], false).await {
            // No `RoomMoved` will tell the UI, so say that they are gone.
            if let Some(k) = kicked
                && removed.is_some_and(|p| p.name.is_some())
            {
                self.emit(NetEvent::PeerLeft(pid(&k)));
            }
            self.err("Oda kodu yenilenemedi");
            return;
        }
        self.sync_allowed();
        let ticket = Ticket { topic, host: self.endpoint.addr() }.encode();
        let Some(room) = &mut self.room else { return };
        room.guard.last_rotate = Some(Instant::now());
        let msg = RoomCtl::Move {
            prev: room.guard.retired.clone(),
            ticket: ticket.clone(),
            banned: room.guard.banned_bytes(),
            kicked: kicked.map(|k| *k.as_bytes()),
        };
        // Older moves are covered by `prev`.
        self.deliveries.supersede_moves();
        for member in room.peers.keys() {
            self.deliveries.spawn_move(roomctl::deliver(self.endpoint.clone(), *member, msg.clone()));
        }
        if let Some(k) = kicked {
            let notice = RoomCtl::Kicked { topics: room.guard.retired.clone() };
            self.deliveries.spawn(roomctl::deliver(self.endpoint.clone(), k, notice));
        }
        self.emit(NetEvent::RoomMoved { ticket, kicked: kicked.as_ref().map(pid) });
    }

    /// Replaces the gossip subscription while keeping members, streams and grants.
    async fn switch_topic(&mut self, topic: TopicId, bootstrap: Vec<iroh::PublicKey>, wait: bool) -> bool {
        let mut handle = match self.gossip.subscribe(topic, bootstrap).await {
            Ok(h) => h,
            Err(e) => {
                tracing::error!("move room: {e}");
                return false;
            }
        };
        if wait {
            // Without a neighbour our first messages would go nowhere; carry on regardless.
            let _ = tokio::time::timeout(MOVE_JOIN_WAIT, handle.joined()).await;
        }
        let Some(room) = &mut self.room else { return false };
        let (sender, receiver) = handle.split();
        // No `Bye`: dropping the old handles leaves the old topic silently.
        room.sender = sender;
        room.receiver = receiver;
        room.guard.retired.push(*room.topic.as_bytes());
        if room.guard.retired.len() > roomctl::MAX_PREV_TOPICS {
            room.guard.retired.remove(0);
        }
        room.topic = topic;
        room.replay = wire::ReplayCache::default();
        room.guard.skew = SkewDetector::default();
        room.guard.down.clear();
        let later = Instant::now() + MOVE_PEER_SLACK;
        for p in room.peers.values_mut() {
            p.last_seen = later;
        }
        room.guard.window = Some(Window {
            since: Instant::now(),
            expected: room.peers.keys().copied().collect(),
            chats: Vec::new(),
        });
        true
    }

    /// Keeps a just-sent chat message for members that have not followed the move yet.
    pub(super) fn keep_for_latecomers(&mut self, bytes: Bytes) {
        if let Some(w) = self.room.as_mut().and_then(|r| r.guard.window.as_mut())
            && w.since.elapsed() < MOVE_WINDOW
            && !w.expected.is_empty()
            && w.chats.len() < MAX_KEPT_CHATS
        {
            w.chats.push(bytes);
        }
    }

    /// `key` is on the current topic.
    pub(super) async fn arrived(&mut self, key: iroh::PublicKey) {
        let Some(room) = &mut self.room else { return };
        let Some(w) = &mut room.guard.window else { return };
        if w.since.elapsed() >= MOVE_WINDOW {
            room.guard.window = None;
        } else if w.expected.remove(&key) {
            for bytes in &w.chats {
                if let Err(e) = room.sender.broadcast(bytes.clone()).await {
                    tracing::warn!("re-send after move failed: {e}");
                }
            }
        }
    }

    /// Host: a banned identity is on the current topic (it got the new code somehow).
    pub(super) fn turn_away(&mut self, key: iroh::PublicKey) {
        let Some(room) = &mut self.room else { return };
        if room.host != self.me || room.guard.turned_away.get(&key).is_some_and(|t| t.elapsed() < TURN_AWAY_EVERY) {
            return;
        }
        room.guard.turned_away.insert(key, Instant::now());
        let mut topics = room.guard.retired.clone();
        topics.push(*room.topic.as_bytes());
        let notice = RoomCtl::Kicked { topics };
        self.deliveries.spawn(roomctl::deliver(self.endpoint.clone(), key, notice));
    }

    /// Host: tells a newly seen member who is banned.
    pub(super) fn share_bans(&mut self, to: iroh::PublicKey) {
        let Some(room) = &self.room else { return };
        if room.host != self.me || room.guard.banned.is_empty() {
            return;
        }
        let msg = RoomCtl::Bans { topic: *room.topic.as_bytes(), banned: room.guard.banned_bytes() };
        self.deliveries.spawn(roomctl::deliver(self.endpoint.clone(), to, msg));
    }

    pub(super) fn note_skew(&mut self, from: iroh::PublicKey, ts_ms: u64) {
        if from == self.me || self.is_banned(&from) {
            return;
        }
        let Some(room) = &mut self.room else { return };
        if let Some(ahead_secs) = room.guard.skew.rejected(from, ts_ms, wire::now_ms(), Instant::now()) {
            self.emit(NetEvent::ClockSkew { peer: pid(&from), ahead_secs });
        }
    }

    /// We were removed: leave without a `Bye`.
    fn removed(&mut self) {
        self.room = None;
        self.reset_room_state();
        self.emit(NetEvent::RoomLeft { reason: Some(KICKED_REASON.into()) });
    }

    /// A message from the room control plane. `true` = applied (or already applied).
    pub(super) async fn handle_ctl(&mut self, from: iroh::PublicKey, msg: RoomCtl) -> bool {
        let Some(room) = &mut self.room else { return false };
        // Only the host of THIS room, never ourselves.
        if from != room.host || from == self.me || !room.guard.allow_ctl() {
            return false;
        }
        let current = *room.topic.as_bytes();
        match msg {
            RoomCtl::Kicked { topics } => {
                if !topics.contains(&current) {
                    return false;
                }
                self.removed();
            }
            RoomCtl::Bans { topic, banned } => {
                if topic != current {
                    return false;
                }
                room.guard.set_banned(&banned);
                if room.guard.banned.contains(&self.me) {
                    self.removed();
                    return true;
                }
                let gone: Vec<_> = room.guard.banned.iter().filter(|k| room.peers.contains_key(*k)).copied().collect();
                for k in gone {
                    self.peer_gone(&k);
                }
            }
            RoomCtl::Move { prev, ticket: code, banned, kicked } => {
                let ticket = match check_move(&current, &from, &prev, &code) {
                    Verdict::Apply(t) => t,
                    Verdict::Done => return true,
                    Verdict::Reject => return false,
                };
                room.guard.set_banned(&banned);
                if room.guard.banned.contains(&self.me) {
                    self.removed();
                    return true;
                }
                let kicked = kicked.and_then(|k| iroh::PublicKey::from_bytes(&k).ok());
                let gone = evictions(&room.guard.banned, kicked);
                for (k, announce) in gone {
                    if announce {
                        self.peer_gone(&k);
                    } else {
                        self.forget_peer(&k);
                    }
                }
                self.sync_allowed();
                self.lookup.add_endpoint_info(ticket.host.clone());
                if !self.switch_topic(ticket.topic, vec![from], true).await {
                    return false;
                }
                self.sync_allowed();
                self.emit(NetEvent::RoomMoved { ticket: code, kicked: kicked.as_ref().map(pid) });
                self.send_hello().await;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_must_name_our_topic_and_the_sender() {
        let host = SecretKey::generate().public();
        let code = |h: iroh::PublicKey, t: u8| {
            Ticket { topic: TopicId::from_bytes([t; 32]), host: iroh::EndpointAddr::new(h) }.encode()
        };
        let check = |current: u8, prev: &[[u8; 32]], code: &str| check_move(&[current; 32], &host, prev, code);
        let good = code(host, 2);
        assert!(matches!(check(1, &[[1; 32]], &good), Verdict::Apply(_)));
        // a member that missed an earlier move still follows
        assert!(matches!(check(1, &[[1; 32], [3; 32]], &good), Verdict::Apply(_)));
        // retry of an applied move
        assert!(matches!(check(2, &[[1; 32]], &good), Verdict::Done));
        // for another room / a topic we are not on
        assert!(matches!(check(9, &[[1; 32]], &good), Verdict::Reject));
        // the code's host is not the sender
        let other = code(SecretKey::generate().public(), 2);
        assert!(matches!(check(1, &[[1; 32]], &other), Verdict::Reject));
        // never back to a retired topic
        assert!(matches!(check(3, &[[2; 32], [3; 32]], &good), Verdict::Reject));
        assert!(matches!(check(1, &[[1; 32]], "nonsense"), Verdict::Reject));
    }

    #[test]
    fn a_missed_ban_is_announced_and_the_kicked_one_is_not() {
        let key = || SecretKey::generate().public();
        let (a, b) = (key(), key());
        assert_eq!(evictions(&[a, b], Some(b)), vec![(a, true), (b, false)]);
        assert_eq!(evictions(&[a], None), vec![(a, true)]);
    }

    #[tokio::test]
    async fn leaving_keeps_deliveries_and_shutdown_waits_a_bounded_time() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let done = Arc::new(AtomicUsize::new(0));
        let task = |ms: u64| {
            let done = done.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                done.fetch_add(1, Ordering::SeqCst);
            }
        };
        let mut d = Deliveries::default();
        d.spawn_move(task(100));
        d.spawn(task(100));
        d.detach_room();
        // A move in the next room does not cancel the old room's messages.
        d.supersede_moves();
        d.finish(Duration::from_secs(5)).await;
        assert_eq!(done.load(Ordering::SeqCst), 2);
        // Within one room the next move does supersede.
        d.spawn_move(task(100));
        d.supersede_moves();
        d.spawn(task(60_000));
        let started = Instant::now();
        d.finish(Duration::from_millis(200)).await;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(done.load(Ordering::SeqCst), 2);
    }
}
