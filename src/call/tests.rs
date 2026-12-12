use super::*;

fn peer(id: &str) -> PeerInfo {
    PeerInfo { id: PeerId(id.into()), name: id.to_uppercase() }
}

fn s(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

#[test]
fn caller_flow_creates_room_then_rings() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    assert!(c.begin(peer("a"), true, t0));
    assert!(!c.begin(peer("b"), false, t0), "one call at a time");
    assert_eq!(c.outgoing.as_ref().unwrap().phase, Phase::AwaitingRoom);
    assert_eq!(c.room_joined(t0 + s(2)), Some(PeerId("a".into())));
    assert_eq!(c.room_joined(t0 + s(3)), None);
    assert_eq!(c.outgoing_call(&PeerId("a".into()), 7, t0 + s(3)), OutgoingAck::Tracked);
    assert_eq!(c.outgoing.as_ref().unwrap().call_id, Some(7));
}

#[test]
fn answered_when_friend_joins() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), false, t0);
    assert!(!c.peer_joined(&PeerId("x".into())));
    assert!(c.peer_joined(&PeerId("a".into())));
    assert!(c.outgoing.is_none());
    assert!(c.tick(t0 + s(100)).finished.is_none());
}

#[test]
fn decline_finishes_and_ignores_other_ids() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), true, t0);
    c.room_joined(t0);
    c.outgoing_call(&PeerId("a".into()), 5, t0);
    assert!(c.declined(&PeerId("a".into()), 6, false).is_none());
    assert!(c.declined(&PeerId("b".into()), 5, false).is_none());
    let f = c.declined(&PeerId("a".into()), 5, true).unwrap();
    assert_eq!(f.reason, Reason::Declined { busy: true });
    assert!(f.created_room && !f.send_cancel);
    assert!(c.outgoing.is_none());
}

#[test]
fn times_out_after_30s_counted_from_the_invite() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), true, t0);
    // Room creation took 10 s: the ring window starts at `room_joined`.
    c.room_joined(t0 + s(10));
    c.outgoing_call(&PeerId("a".into()), 9, t0 + s(10));
    assert!(c.tick(t0 + s(39)).finished.is_none());
    let f = c.tick(t0 + s(40)).finished.unwrap();
    assert_eq!(f.reason, Reason::TimedOut);
    assert!(f.send_cancel && f.call_id == Some(9) && f.created_room);
}

#[test]
fn cancel_before_id_cancels_when_it_arrives() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), false, t0);
    let f = c.cancel().unwrap();
    assert!(!f.send_cancel && f.call_id.is_none());
    assert_eq!(c.outgoing_call(&PeerId("a".into()), 3, t0), OutgoingAck::CancelNow(3));
    assert_eq!(c.outgoing_call(&PeerId("a".into()), 4, t0), OutgoingAck::Ignored);
}

#[test]
fn cancel_with_id_sends_cancel() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), false, t0);
    c.outgoing_call(&PeerId("a".into()), 3, t0);
    let f = c.cancel().unwrap();
    assert!(f.send_cancel && f.call_id == Some(3) && !f.created_room);
}

#[test]
fn call_failed_only_fails_a_matching_pending_invite() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    assert!(c.call_failed(&PeerId("a".into())).is_none());
    c.begin(peer("a"), false, t0);
    assert!(c.call_failed(&PeerId("b".into())).is_none(), "other friend");
    let f = c.call_failed(&PeerId("a".into())).unwrap();
    assert_eq!(f.reason, Reason::Failed);
    // Once the id is known a failure cannot belong to this call.
    c.begin(peer("a"), false, t0);
    c.outgoing_call(&PeerId("a".into()), 1, t0);
    assert!(c.call_failed(&PeerId("a".into())).is_none());
}

#[test]
fn room_creation_failure_fails_only_while_awaiting_room() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    assert!(c.room_failed().is_none());
    c.begin(peer("a"), true, t0);
    assert!(c.awaiting_room());
    let f = c.room_failed().unwrap();
    assert!(f.created_room && !f.invite_sent && f.reason == Reason::Failed);
    // Ringing already: an unrelated room error is not ours.
    c.begin(peer("a"), true, t0);
    c.room_joined(t0);
    assert!(c.room_failed().is_none() && c.outgoing.is_some());
}

#[test]
fn late_outgoing_call_after_timeout_is_cancelled() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), false, t0);
    assert_eq!(c.tick(t0 + s(30)).finished.unwrap().reason, Reason::TimedOut);
    assert_eq!(c.outgoing_call(&PeerId("a".into()), 11, t0 + s(31)), OutgoingAck::CancelNow(11));
    assert_eq!(c.outgoing_call(&PeerId("a".into()), 12, t0 + s(31)), OutgoingAck::Ignored);
}

#[test]
fn late_outgoing_call_after_room_left_is_cancelled_and_next_call_unaffected() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), false, t0);
    c.room_left().unwrap();
    // A new call to the same friend: the FIRST answer belongs to the abandoned invite.
    c.begin(peer("a"), false, t0);
    assert_eq!(c.outgoing_call(&PeerId("a".into()), 1, t0), OutgoingAck::CancelNow(1));
    assert_eq!(c.outgoing_call(&PeerId("a".into()), 2, t0), OutgoingAck::Tracked);
    assert_eq!(c.outgoing.as_ref().unwrap().call_id, Some(2));
}

#[test]
fn failure_of_an_abandoned_invite_does_not_fail_the_next_call() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), false, t0);
    c.cancel().unwrap();
    c.begin(peer("a"), false, t0);
    assert!(c.call_failed(&PeerId("a".into())).is_none(), "belongs to the cancelled invite");
    assert!(c.outgoing.is_some());
    assert!(c.call_failed(&PeerId("a".into())).is_some());
}

#[test]
fn ring_in_never_outlives_ring_out() {
    assert!(RING_IN <= RING_OUT);
}

#[test]
fn declined_caller_is_auto_declined_for_30s() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    assert_eq!(c.incoming(peer("a"), 1, "t".into(), t0), IncomingVerdict::Ring);
    assert!(c.decline_incoming(t0 + s(2)).is_some());
    assert_eq!(c.incoming(peer("a"), 2, "t".into(), t0 + s(5)), IncomingVerdict::Suppressed);
    assert!(c.incoming.is_none(), "no modal");
    assert_eq!(c.incoming(peer("b"), 3, "t".into(), t0 + s(6)), IncomingVerdict::Ring, "others still ring");
    c.take_incoming();
    assert_eq!(c.incoming(peer("a"), 4, "t".into(), t0 + s(31)), IncomingVerdict::Suppressed);
    assert_eq!(c.incoming(peer("a"), 5, "t".into(), t0 + s(32)), IncomingVerdict::Ring, "block over");
}

#[test]
fn leaving_the_room_ends_the_call_without_auto_leave() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.begin(peer("a"), true, t0);
    c.room_joined(t0);
    c.outgoing_call(&PeerId("a".into()), 1, t0);
    let f = c.room_left().unwrap();
    assert!(!f.created_room && f.send_cancel);
}

#[test]
fn incoming_busy_cancel_and_expiry() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    assert_eq!(c.incoming(peer("a"), 1, "tk".into(), t0), IncomingVerdict::Ring);
    assert_eq!(c.incoming(peer("a"), 1, "tk".into(), t0), IncomingVerdict::Ring, "duplicate");
    assert_eq!(c.incoming(peer("b"), 2, "tk2".into(), t0), IncomingVerdict::Busy);
    assert_eq!(c.incoming.as_ref().unwrap().from.id, PeerId("a".into()));
    assert!(!c.cancelled(&PeerId("b".into()), 2));
    assert!(!c.cancelled(&PeerId("a".into()), 9));
    assert!(c.cancelled(&PeerId("a".into()), 1));
    assert!(c.incoming.is_none());

    c.incoming(peer("a"), 3, "tk".into(), t0);
    assert!(!c.tick(t0 + s(27)).incoming_expired);
    assert!(c.tick(t0 + s(28)).incoming_expired);
    assert!(c.incoming.is_none());
    assert!(!c.is_active());
}

#[test]
fn accept_takes_the_ticket() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.incoming(peer("a"), 1, "tk".into(), t0);
    let i = c.take_incoming().unwrap();
    assert_eq!((i.call_id, i.ticket.as_str()), (1, "tk"));
    assert!(c.take_incoming().is_none());
}

#[test]
fn beat_cycles_per_second() {
    let t0 = Instant::now();
    let mut c = CallState::default();
    c.incoming(peer("a"), 1, "t".into(), t0);
    assert_eq!(c.beat(), 0);
    c.tick(t0 + s(1));
    assert_eq!(c.beat(), 1);
    c.tick(t0 + s(3));
    assert_eq!(c.beat(), 0);
}

#[test]
fn abandoned_room_is_dropped_once_and_only_when_hosted() {
    let t0 = Instant::now();
    let mut r = AbandonedRoom::default();
    assert_eq!(r.on_room_joined(true, t0), None, "nothing abandoned");
    r.abandon(t0);
    assert_eq!(r.on_room_joined(false, t0 + s(1)), None, "a JoinRoom result is never ours");
    assert!(r.is_pending());
    assert_eq!(r.on_room_joined(true, t0 + s(2)), Some(DropAction::Leave));
    assert_eq!(r.on_room_joined(true, t0 + s(3)), None, "consumed: a later room survives");
}

#[test]
fn abandoned_room_claim_expires_and_clears() {
    let t0 = Instant::now();
    let mut r = AbandonedRoom::default();
    r.abandon(t0);
    assert_eq!(r.on_room_joined(true, t0 + s(31)), None, "stale claim must not kill a later room");
    r.abandon(t0);
    r.clear(); // room creation failed
    assert_eq!(r.on_room_joined(true, t0 + s(1)), None);
}

#[test]
fn abandoned_room_is_skipped_when_a_join_supersedes_it() {
    let t0 = Instant::now();
    let mut r = AbandonedRoom::default();
    r.join_sent(); // nothing pending: no-op
    assert!(!r.is_pending());
    r.abandon(t0);
    r.join_sent();
    assert_eq!(r.on_room_joined(true, t0), Some(DropAction::Skip));
}

#[test]
fn auto_leave_only_when_unused_and_empty() {
    assert!(may_auto_leave(true, false));
    assert!(!may_auto_leave(false, false), "somebody joined");
    assert!(!may_auto_leave(true, true), "screen share / camera / code shared");
}
