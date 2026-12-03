use super::*;

#[test]
fn friends_show_under_my_nickname_in_the_room() {
    let p = |id: &str, name: &str| PeerInfo { id: PeerId(id.into()), name: name.into() };
    let mut st = State::new(
        "t".into(),
        true,
        p("me", "Ben"),
        vec![p("a", "Ali"), p("b", "Bora")],
        FrameSink::new(),
        Settings::default(),
    );
    let f = |status, nick: Option<&str>| RoomFriend { status, nickname: nick.map(Into::into) };
    st.set_friends(HashMap::from([
        (PeerId("a".into()), f(FriendStatus::Friend, Some("Kanka"))),
        // A pending request never shows a nickname.
        (PeerId("b".into()), f(FriendStatus::OutgoingRequest, Some("X"))),
    ]));
    assert_eq!(st.name_of(&PeerId("a".into())), "Kanka");
    assert_eq!(st.name_of(&PeerId("b".into())), "Bora");
    assert_eq!(st.friend_status(&PeerId("b".into())), Some(FriendStatus::OutgoingRequest));
    assert_eq!(st.friend_status(&PeerId("c".into())), None);
    // Clearing the nickname brings their own room name back.
    st.set_friends(HashMap::from([(PeerId("a".into()), f(FriendStatus::Friend, None))]));
    assert_eq!(st.name_of(&PeerId("a".into())), "Ali");
}
use keyboard::{Key, Modifiers};

fn ch(s: &str) -> Key {
    Key::Character(s.into())
}

#[test]
fn f_toggles_fullscreen_unless_typing() {
    assert_eq!(key_action(&ch("f"), Modifiers::empty(), false), Some(KeyAction::Fullscreen));
    assert_eq!(key_action(&ch("F"), Modifiers::SHIFT, false), Some(KeyAction::Fullscreen));
    assert_eq!(key_action(&ch("f"), Modifiers::empty(), true), None);
    assert_eq!(key_action(&ch("f"), Modifiers::CTRL, false), None);
}

#[test]
fn stats_shortcut_and_escape() {
    assert_eq!(key_action(&ch("S"), Modifiers::CTRL | Modifiers::SHIFT, false), Some(KeyAction::Stats));
    assert_eq!(key_action(&ch("s"), Modifiers::CTRL, false), None);
    assert_eq!(
        key_action(&Key::Named(keyboard::key::Named::Escape), Modifiers::empty(), true),
        Some(KeyAction::Escape)
    );
}

#[test]
fn voice_shortcuts() {
    let chord = Modifiers::CTRL | Modifiers::SHIFT;
    assert_eq!(key_action(&ch("M"), chord, false), Some(KeyAction::ToggleMute));
    assert_eq!(key_action(&ch("d"), chord, false), Some(KeyAction::ToggleDeafen));
    assert_eq!(key_action(&ch("m"), chord, true), None); // typing in chat
    assert_eq!(key_action(&ch("m"), Modifiers::CTRL, false), None);
    assert_eq!(key_action(&ch("m"), Modifiers::empty(), false), None);
}

#[test]
fn device_choice_labels() {
    assert_eq!(DeviceChoice(None).to_string(), "Varsayılan");
    let c = device_choices(&["A".into(), "B".into()]);
    assert_eq!(c.len(), 3);
    assert_eq!(c[2].to_string(), "B");
}

#[test]
fn status_and_icons() {
    let mut v = VoiceState::default();
    assert_eq!(voice_status(&v), "Ses bağlı");
    v.toggle_mute();
    assert_eq!(voice_status(&v), "Mikrofon kapalı");
    v.toggle_deafen();
    assert_eq!(voice_status(&v), "Kulaklık kapalı");
    assert_eq!(volume_icon(0.0), Icon::VolumeX);
    assert_eq!(volume_icon(0.3), Icon::Volume1);
    assert_eq!(volume_icon(1.0), Icon::Volume2);
}

#[test]
fn ellipsize_limits_length() {
    assert_eq!(ellipsize("kısa", 10), "kısa");
    let e = ellipsize("movie_night_2160p.mkv - VLC media player", 12);
    assert!(e.chars().count() <= 12 && e.ends_with('…'));
}

#[test]
fn stats_lines_cover_all_fields() {
    let s = StreamStats {
        backend: "NVDEC".into(),
        width: 1920,
        height: 1080,
        fps: 60.0,
        bitrate_kbps: 8000,
        latency_ms: Some(42),
    };
    let l = stats_lines(Some(&s), 59.6).join("\n");
    for needle in ["1920x1080", "60", "60", "8000 kbps", "NVDEC", "42 ms"] {
        assert!(l.contains(needle), "{needle} missing in {l}");
    }
    assert!(stats_lines(None, 0.0).join("").contains("bekleniyor"));
}

#[test]
fn tabs_split_sources() {
    let mk = |t| CaptureSource {
        target: t,
        title: String::new(),
        app_name: String::new(),
        width: 1,
        height: 1,
        is_primary: false,
        thumbnail: None,
    };
    assert!(SourceTab::Apps.matches(&mk(CaptureTarget::Window(1))));
    assert!(!SourceTab::Apps.matches(&mk(CaptureTarget::Monitor(1))));
    assert!(SourceTab::Screens.matches(&mk(CaptureTarget::Monitor(1))));
}
