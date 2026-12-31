use super::*;
use lumora_proto::PeerInfo;

fn friend(id: &str, name: &str, status: FriendStatus, online: bool) -> FriendInfo {
    FriendInfo {
        id: PeerId(id.into()),
        name: name.into(),
        status,
        online,
        in_room: false,
        unread: 0,
        avatar: None,
        nickname: None,
    }
}

fn sample() -> Vec<FriendInfo> {
    vec![
        friend("a", "Zeynep", FriendStatus::Friend, true),
        friend("b", "Ali", FriendStatus::Friend, false),
        friend("c", "Can", FriendStatus::IncomingRequest, false),
        friend("d", "Deniz", FriendStatus::Friend, true),
        friend("e", "Ela", FriendStatus::OutgoingRequest, false),
    ]
}

fn names(list: Vec<&FriendInfo>) -> Vec<&str> {
    list.into_iter().map(|f| f.name.as_str()).collect()
}

#[test]
fn online_tab_lists_online_friends_by_name() {
    let s = sample();
    assert_eq!(names(filter_friends(&s, Tab::Online)), ["Deniz", "Zeynep"]);
}

#[test]
fn all_tab_puts_online_first() {
    let s = sample();
    assert_eq!(names(filter_friends(&s, Tab::All)), ["Deniz", "Zeynep", "Ali"]);
}

#[test]
fn nickname_is_shown_and_sorted_on() {
    let mut s = sample();
    s[1].nickname = Some("Zz Ali".into());
    assert_eq!(s[1].display_name(), "Zz Ali");
    assert_eq!(s[0].display_name(), "Zeynep");
    // Ali is offline either way; Deniz/Zeynep keep their order.
    let all: Vec<&str> = filter_friends(&s, Tab::All).into_iter().map(|f| f.display_name()).collect();
    assert_eq!(all, ["Deniz", "Zeynep", "Zz Ali"]);
}

#[test]
fn saving_a_nickname_updates_the_list_and_sends_the_command() {
    let mut s = State::default();
    s.friends = sample();
    let id = PeerId("a".into());
    let _ = s.update(Message::EditNickname(id.clone()), None);
    let _ = s.update(Message::NicknameInput("  Zey  ".into()), None);
    let (_, actions) = s.update(Message::SaveNickname, None);
    assert_eq!(s.friend(&id).unwrap().display_name(), "Zey");
    assert!(matches!(
        actions.as_slice(),
        [Action::Command(NetCommand::SetFriendNickname { nickname: Some(n), .. })] if n == "Zey"
    ));
    // Empty clears it.
    let _ = s.update(Message::EditNickname(id.clone()), None);
    let _ = s.update(Message::NicknameInput("   ".into()), None);
    let (_, actions) = s.update(Message::SaveNickname, None);
    assert_eq!(s.friend(&id).unwrap().display_name(), "Zeynep");
    assert!(matches!(actions.as_slice(), [Action::Command(NetCommand::SetFriendNickname { nickname: None, .. })]));
}

#[test]
fn pending_tab_lists_incoming_before_outgoing() {
    let s = sample();
    assert_eq!(names(filter_friends(&s, Tab::Pending)), ["Can", "Ela"]);
    assert_eq!(incoming_count(&s), 1);
    assert!(filter_friends(&s, Tab::Add).is_empty());
}

#[test]
fn code_validation() {
    let ok = "0123456789abcdef0123456789abcdef";
    assert_eq!(validate_code(&format!("  {ok} "), None), Ok(ok.to_string()));
    assert!(validate_code("   ", None).is_err());
    assert!(validate_code("kısa", None).is_err());
    assert!(validate_code("0123456789abcdef 0123456789", None).is_err());
    assert!(validate_code(&"x".repeat(200), None).is_err());
    assert_eq!(validate_code(ok, Some(ok)), Err("Bu senin kendi kodun."));
}

#[test]
fn toasts_expire_after_ttl() {
    let t0 = Instant::now();
    let mk = |id, age: u64| Toast {
        id,
        kind: ToastKind::Request { from: PeerInfo { id: PeerId("x".into()), name: "X".into() } },
        created: t0 - Duration::from_secs(age),
    };
    let mut toasts = vec![mk(1, 20), mk(2, 14), mk(3, 0)];
    prune_toasts(&mut toasts, t0);
    assert_eq!(toasts.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 3]);
}

#[test]
fn toast_stack_is_bounded_and_deduplicated() {
    let mut s = State::default();
    let now = Instant::now();
    let p = |i: usize| PeerInfo { id: PeerId(format!("p{i}")), name: format!("P{i}") };
    for i in 0..6 {
        s.push_toast(ToastKind::Request { from: p(i) }, now);
    }
    assert_eq!(s.toasts.len(), MAX_TOASTS);
    s.push_toast(ToastKind::Request { from: p(5) }, now);
    assert_eq!(s.toasts.len(), MAX_TOASTS);
}

#[test]
fn echoed_message_replaces_placeholder() {
    let with = PeerId("a".into());
    let dm = |text: &str, delivered, ts| DirectMessage {
        with: with.clone(),
        outgoing: true,
        text: text.into(),
        timestamp_ms: ts,
        delivered,
    };
    let mut convo = vec![dm("selam", false, 1)];
    merge_dm(&mut convo, dm("selam", true, 5));
    assert_eq!(convo.len(), 1);
    assert!(convo[0].delivered && convo[0].timestamp_ms == 5);
    merge_dm(&mut convo, dm("selam", true, 5)); // duplicate echo
    assert_eq!(convo.len(), 1);
}

#[test]
fn request_error_is_routed_to_the_form() {
    let mut s = State::default();
    let now = Instant::now();
    assert!(!s.take_error("x", now));
    s.request_sent_at = Some(now);
    assert!(s.take_error("Geçersiz kod", now));
    assert_eq!(s.feedback, Some((false, "Geçersiz kod".into())));
    assert!(!s.take_error("again", now));
}

#[test]
fn name_is_trimmed_and_capped() {
    assert_eq!(clean_name("  Ada  "), "Ada");
    assert_eq!(clean_name(&"a".repeat(40)).chars().count(), NAME_MAX);
    assert_eq!(clean_name("   "), "");
}

#[test]
fn inviting_twice_quickly_sends_one_command() {
    let mut s = State::default();
    let id = PeerId("a".into());
    let (_, first) = s.update(Message::InviteTo(id.clone()), None);
    assert!(matches!(first.as_slice(), [Action::Command(NetCommand::InviteToRoom { .. })]));
    assert!(s.invite_cooldown.is_cooling(&id, Instant::now()));
    let (_, second) = s.update(Message::InviteTo(id), None);
    assert!(second.is_empty());
}

#[test]
fn turkish_case_folding() {
    assert_eq!(fold_tr("İREM IŞIK"), "irem ışık");
    assert_eq!(fold_tr("i̇rem"), "irem");
}

#[test]
fn search_matches_name_and_nickname() {
    let mut f = friend("a", "Işıl İnan", FriendStatus::Friend, true);
    assert!(matches_query(&f, "") && matches_query(&f, "  "));
    assert!(matches_query(&f, "IŞ") && matches_query(&f, "ış") && matches_query(&f, "inan") && matches_query(&f, "İNAN"));
    assert!(!matches_query(&f, "işil"), "dotted and dotless i stay different letters");
    assert!(!matches_query(&f, "kanka"));
    f.nickname = Some("Kanka".into());
    assert!(matches_query(&f, "KAN") && matches_query(&f, "ışıl"), "nickname and own name both match");
}

#[test]
fn leaving_one_row_keeps_the_newly_hovered_one() {
    let mut s = State::default();
    let (a, b) = (PeerId("a".into()), PeerId("b".into()));
    let _ = s.update(Message::Hover(a.clone()), None);
    let _ = s.update(Message::Hover(b.clone()), None);
    let _ = s.update(Message::Unhover(a), None);
    assert_eq!(s.hovered, Some(b.clone()));
    let _ = s.update(Message::Unhover(b), None);
    assert_eq!(s.hovered, None);
}

#[test]
fn calling_from_the_invite_list_closes_it() {
    let mut s = State::default();
    let _ = s.update(Message::OpenInvite, None);
    let (_, actions) = s.update(Message::Call(PeerId("a".into())), None);
    assert!(!s.invite_open);
    assert!(matches!(actions.as_slice(), [Action::Call { .. }]));
}

#[test]
fn fit_chars_has_a_floor() {
    assert_eq!(fit_chars(80.0, 8.0), 10);
    assert_eq!(fit_chars(-20.0, 8.0), 6);
}
