use super::*;

#[test]
fn camera_choice_labels() {
    assert_eq!(CameraChoice(None).to_string(), "Varsayılan");
    let list = [CameraDevice { id: "a".into(), name: "USB Kamera".into() }];
    let c = camera_choices(&list);
    assert_eq!(c.len(), 2);
    assert_eq!(c[1].to_string(), "USB Kamera");
}

#[test]
fn remote_labels_are_turkish() {
    assert_eq!(remote_label(RemoteAction::PlayPause), "oynat/durdur");
    assert_eq!(remote_label(RemoteAction::SeekBack), "10 sn geri");
}

#[test]
fn reactions_spread_across_the_stage() {
    let xs: Vec<f32> = (1..40).map(reaction_x).collect();
    assert!(xs.iter().all(|x| (0.2..=0.8).contains(x)));
    let (lo, hi) = xs.iter().fold((1.0f32, 0.0f32), |(l, h), &x| (l.min(x), h.max(x)));
    assert!(hi - lo > 0.3, "{lo}..{hi}");
}
