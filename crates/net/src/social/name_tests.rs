use super::*;

use iroh::PublicKey;
use lumora_proto::FriendStatus;
use std::time::Duration;

fn key() -> PublicKey {
    iroh::SecretKey::generate().public()
}

#[test]
fn call_messages_only_from_friends() {
    assert_eq!(call_gate(None), Gate::Stranger);
    assert_eq!(call_gate(Some(FriendStatus::Friend)), Gate::Allow);
    assert_eq!(call_gate(Some(FriendStatus::IncomingRequest)), Gate::Ignore);
    assert_eq!(call_gate(Some(FriendStatus::OutgoingRequest)), Gate::Ignore);
}

#[test]
fn call_messages_roundtrip_and_append_only() {
    // `Ping` keeps its wire index: new variants were appended after it.
    let ping = postcard::to_stdvec(&SMsg::Ping).unwrap();
    assert_eq!(ping, vec![8]);
    let m = SMsg::CallInvite { call_id: 7, ticket: "t".into() };
    let bytes = postcard::to_stdvec(&m).unwrap();
    assert_eq!(bytes[0], 9);
    assert!(matches!(postcard::from_bytes::<SMsg>(&bytes), Ok(SMsg::CallInvite { call_id: 7, .. })));
}

#[test]
fn clean_name_strips_spoofing_and_control() {
    let k = key();
    assert_eq!(clean_name("  Ali\u{202E}evil\u{200B}\n ", &k), "Alievil");
    assert_eq!(clean_name("a\u{2066}b\u{FEFF}c\u{200F}", &k), "abc");
}

#[test]
fn clean_name_limits_and_falls_back() {
    let k = key();
    assert_eq!(clean_name(&"x".repeat(100), &k).chars().count(), MAX_NAME_CHARS);
    assert_eq!(clean_name(" \u{202E}\u{200B}\t ", &k), k.fmt_short().to_string());
}

#[test]
fn party_limits_survive_until_pruned_by_age() {
    let (mut p, k) = (Party::new(), key());
    for _ in 0..5 {
        assert!(p.allow_typing(k));
    }
    assert!(!p.allow_typing(k));
    assert!(p.allow_countdown(k));
    // fresh entries are not pruned: the limit still applies
    p.prune_stale(PARTY_STALE_AFTER);
    assert!(!p.allow_typing(k));
    assert!(!p.allow_countdown(k));
    // zero max age prunes everything
    p.prune_stale(Duration::ZERO);
    assert!(p.allow_typing(k));
    assert!(p.allow_countdown(k));
}

#[test]
fn party_limits_hello_and_bye() {
    let (mut p, k) = (Party::new(), key());
    for _ in 0..10 {
        assert!(p.allow_hello(k));
    }
    assert!(!p.allow_hello(k));
    assert!(p.allow_hello(key()));
    assert!(p.allow_bye(k));
    assert!(!p.allow_bye(k));
    assert!(p.allow_bye(key()));
}
