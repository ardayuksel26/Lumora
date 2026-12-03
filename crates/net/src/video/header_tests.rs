use super::*;
use iroh::SecretKey;
use lumora_proto::{AudioKind, VideoCodec};

fn hdr(len: u32, w: u32, h: u32) -> [u8; HDR_LEN] {
    let mut b = [0u8; HDR_LEN];
    b[17] = codec_to_u8(VideoCodec::H264);
    b[18..22].copy_from_slice(&w.to_le_bytes());
    b[22..26].copy_from_slice(&h.to_le_bytes());
    b[26..30].copy_from_slice(&len.to_le_bytes());
    b
}

#[test]
fn header_validation() {
    assert_eq!(validate_header(&hdr(1000, 1920, 1080)).unwrap(), 1000);
    assert!(validate_header(&hdr(MAX_PACKET as u32 + 1, 1920, 1080)).is_err());
    assert!(validate_header(&hdr(1, 0, 1080)).is_err());
    assert!(validate_header(&hdr(1, 1920, 0)).is_err());
    assert!(validate_header(&hdr(1, 8193, 1080)).is_err());
    assert!(validate_header(&hdr(1, 1920, 8193)).is_err());
    assert!(validate_header(&hdr(1, 8192, 8192)).is_ok());
}

fn pkt() -> Arc<EncodedPacket> {
    Arc::new(EncodedPacket {
        codec: VideoCodec::H264,
        data: vec![1, 2, 3, 4, 5],
        pts_us: 1234,
        keyframe: true,
        width: 640,
        height: 480,
    })
}

#[test]
fn signature_detects_tampering() {
    const K: Kind = Kind::Screen;
    let sk = SecretKey::generate();
    let pk = sk.public();
    let topic = TopicId::from_bytes([7; 32]);
    let sp = sign_packet(K, &sk, &topic, pkt());
    assert!(verify_packet(K, &pk, &topic, &sp.pkt, &sp.sig));
    // header round trip keeps the signature
    assert_eq!(&encode_header(9, &sp)[30..], &sp.sig[..]);
    let mut t = (*sp.pkt).clone();
    t.data[0] ^= 1;
    assert!(!verify_packet(K, &pk, &topic, &t, &sp.sig));
    let mut t = (*sp.pkt).clone();
    t.pts_us += 1;
    assert!(!verify_packet(K, &pk, &topic, &t, &sp.sig));
    let mut t = (*sp.pkt).clone();
    t.keyframe = false;
    assert!(!verify_packet(K, &pk, &topic, &t, &sp.sig));
    let mut t = (*sp.pkt).clone();
    t.width += 1;
    assert!(!verify_packet(K, &pk, &topic, &t, &sp.sig));
    assert!(!verify_packet(K, &pk, &TopicId::from_bytes([8; 32]), &sp.pkt, &sp.sig));
    let other = SecretKey::generate().public();
    assert!(!verify_packet(K, &other, &topic, &sp.pkt, &sp.sig));
}

#[test]
fn audio_signature_detects_tampering() {
    const K: Kind = Kind::Screen;
    let sk = SecretKey::generate();
    let pk = sk.public();
    let topic = TopicId::from_bytes([7; 32]);
    let a = AudioPacket { kind: AudioKind::Stream, seq: 5, pts_us: 99, data: vec![9; 100] };
    let d = sign_audio(K, &sk, &topic, &a);
    let got = verify_audio(K, &pk, &topic, &d).expect("valid");
    assert_eq!((got.seq, got.pts_us, got.data.len()), (5, 99, 100));
    let mut bad = d.to_vec();
    bad[20] ^= 1;
    assert!(verify_audio(K, &pk, &topic, &bad).is_none());
    let mut bad = d.to_vec();
    bad[1] ^= 1; // seq
    assert!(verify_audio(K, &pk, &topic, &bad).is_none());
    assert!(verify_audio(K, &pk, &TopicId::from_bytes([1; 32]), &d).is_none());
    assert!(verify_audio(K, &pk, &topic, &d[..10]).is_none());
}

#[test]
fn signatures_are_bound_to_hub_kind() {
    let sk = SecretKey::generate();
    let pk = sk.public();
    let topic = TopicId::from_bytes([7; 32]);
    let sp = sign_packet(Kind::Screen, &sk, &topic, pkt());
    assert!(verify_packet(Kind::Screen, &pk, &topic, &sp.pkt, &sp.sig));
    assert!(!verify_packet(Kind::Camera, &pk, &topic, &sp.pkt, &sp.sig));
    let a = AudioPacket { kind: AudioKind::Stream, seq: 5, pts_us: 99, data: vec![9; 100] };
    let d = sign_audio(Kind::Screen, &sk, &topic, &a);
    assert!(verify_audio(Kind::Screen, &pk, &topic, &d).is_some());
    assert!(verify_audio(Kind::Camera, &pk, &topic, &d).is_none());
}

#[test]
fn payload_timeout_scales_and_caps() {
    assert_eq!(payload_timeout(0), Duration::from_secs(2));
    assert_eq!(payload_timeout(256 * 1024), Duration::from_secs(3));
    assert_eq!(payload_timeout(1024 * 1024), Duration::from_secs(6));
    assert_eq!(payload_timeout(MAX_PACKET), Duration::from_secs(20));
}

#[test]
fn report_sanitising() {
    let me = SecretKey::generate().public();
    let child = SecretKey::generate().public();
    let m1 = SecretKey::generate().public();
    let stranger = SecretKey::generate().public();
    let members: HashSet<[u8; 32]> = [*child.as_bytes(), *m1.as_bytes()].into();
    let n = |id: &PublicKey, parent: &PublicKey, depth, free| TreeNode {
        id: *id.as_bytes(),
        parent: *parent.as_bytes(),
        depth,
        free,
        rtt_ms: 1,
    };
    let out = sanitize_report(
        vec![
            n(&child, &child, 0, 200),         // self-parent: rejected
            TreeNode { parent: [0; 32], ..n(&child, &child, 0, 200) }, // ok, clamped
            n(&m1, &child, 1, 255),            // ok, clamped
            n(&m1, &child, 1, 1),              // duplicate
            n(&stranger, &child, 1, 2),        // non member
            n(&me, &child, 1, 2),              // the streamer itself
            n(&m1, &child, MAX_DEPTH, 1),      // too deep (also dup)
        ],
        &me,
        &child,
        &members,
        RELAY_SLOTS as u8,
    );
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|x| x.free as usize <= RELAY_SLOTS));
    assert!(out.iter().any(|x| x.id == *m1.as_bytes()));
}
