use super::verify::*;
use super::*;

/// SHA-256 of `abc`.
const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const NAME: &str = "LumoraSetup-9.0.0.exe";
const BASE: &str = "https://github.com/ardayuksel26/Lumora/releases/download/v9.0.0";

fn abc() -> Sha256Sum {
    parse_api_digest(&format!("sha256:{ABC}")).unwrap().unwrap()
}

fn asset(name: &str, digest: Option<&str>) -> Asset {
    Asset {
        name: name.into(),
        browser_download_url: format!("{BASE}/{name}"),
        digest: digest.map(Into::into),
    }
}

fn release(assets: Vec<Asset>) -> Release {
    Release { tag_name: "v9.0.0".into(), assets }
}

#[test]
fn newer_compares_numerically_not_lexically() {
    assert!(is_newer("0.2.0", "0.1.0"));
    assert!(is_newer("0.10.0", "0.9.0"));
    assert!(!is_newer("0.1.0", "0.1.0"));
    assert!(!is_newer("0.1.0", "0.2.0"));
    assert!(is_newer("1.0", "0.9.9"));
}

#[test]
fn picks_installer_and_checksum_assets() {
    let digest = format!("sha256:{ABC}");
    // The checksum asset first: it must not be mistaken for the installer.
    let r = release(vec![asset(&format!("{NAME}.sha256"), None), asset(NAME, Some(&digest))]);
    let u = pick_update(&r, "0.1.4").unwrap().unwrap();
    assert!(u.download_url.ends_with(NAME));
    assert!(u.checksum_url.unwrap().ends_with(".exe.sha256"));
    assert_eq!(u.api_digest, Some(abc()));
    assert!(pick_update(&r, "9.0.0").unwrap().is_none());
}

#[test]
fn the_0_1_4_updater_still_finds_the_installer() {
    let names = [format!("{NAME}.sha256"), NAME.to_string()];
    let old = names.iter().find(|a| a.starts_with("LumoraSetup") && a.ends_with(".exe"));
    assert_eq!(old.map(String::as_str), Some(NAME));
}

#[test]
fn version_is_sanitised() {
    for ok in ["0.1.5", "1.0", "10.20.30.40"] {
        assert!(is_valid_version(ok), "{ok}");
    }
    for bad in ["", "1..0", "1.0-beta", "..\\..\\x", "1.0/..", " 1.0", "+1.0", "1.0.0.0.0", "99999999999"] {
        assert!(!is_valid_version(bad), "{bad}");
    }
    let r = Release { tag_name: "v1/../evil".into(), assets: vec![] };
    assert!(pick_update(&r, "0.1.4").is_err());
}

#[test]
fn missing_digest_is_refused() {
    let u = pick_update(&release(vec![asset(NAME, None)]), "0.1.4").unwrap().unwrap();
    assert!(u.api_digest.is_none() && u.checksum_url.is_none());
    assert!(reconcile(None, None).unwrap_err().contains("SHA-256"));
    // Another algorithm is not a digest we can use.
    assert_eq!(parse_api_digest("sha512:abcd").unwrap(), None);
}

#[test]
fn mismatching_sums_are_refused() {
    let mut other = abc();
    other[0] ^= 1;
    assert!(reconcile(Some(abc()), Some(other)).is_err());
    assert_eq!(reconcile(Some(abc()), Some(abc())), Ok(abc()));
    assert_eq!(reconcile(None, Some(abc())), Ok(abc()));
    assert_eq!(reconcile(Some(abc()), None), Ok(abc()));
}

#[test]
fn parses_checksum_formats() {
    let upper = ABC.to_uppercase();
    for ok in [ABC.to_string(), format!("{upper}  {NAME}\r\n"), format!("\u{feff}{ABC} *{NAME}")] {
        assert_eq!(parse_checksum_file(ok.as_bytes(), NAME), Ok(abc()), "{ok}");
    }
    let bad = ["", "abc", "zz", &format!("{ABC}  other.exe"), &ABC[..63]];
    for b in bad {
        assert!(parse_checksum_file(b.as_bytes(), NAME).is_err(), "{b}");
    }
    assert!(parse_api_digest("sha256:1234").is_err());
}

#[test]
fn only_https_release_urls_of_this_repo() {
    assert!(checked_url(REPO, &format!("{BASE}/{NAME}")).is_ok());
    for bad in [
        "http://github.com/ardayuksel26/Lumora/releases/download/v1/a.exe",
        "https://github.com.evil.test/ardayuksel26/Lumora/releases/download/v1/a.exe",
        "https://evil.test/ardayuksel26/Lumora/releases/download/v1/a.exe",
        "https://user@github.com/ardayuksel26/Lumora/releases/download/v1/a.exe",
        "https://github.com:8443/ardayuksel26/Lumora/releases/download/v1/a.exe",
        "https://github.com/someone/Lumora/releases/download/v1/a.exe",
        "https://github.com/ardayuksel26/Lumora/releases/download/../../../x/y/a.exe",
        "https://github.com/ardayuksel26/Lumora/releases/download/%2e%2e/%2e%2e/%2e%2e/x/a.exe",
        "file:///c:/a.exe",
        "not a url",
    ] {
        assert!(checked_url(REPO, bad).is_err(), "{bad}");
    }
}

#[test]
fn download_is_hashed_and_deleted_unless_kept() {
    let base = std::env::temp_dir().join(format!("lumora-updater-test-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();

    let mut file = TempDownload::create(&base, NAME).unwrap();
    let mut sink = HashingSink::new(3);
    sink.write(&mut file, b"a").unwrap();
    sink.write(&mut file, b"bc").unwrap();
    assert!(sink.write(&mut file, b"d").is_err(), "over the size limit");
    drop(file);
    assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0, "dropped download is removed");

    let mut file = TempDownload::create(&base, NAME).unwrap();
    let mut sink = HashingSink::new(3);
    sink.write(&mut file, b"abc").unwrap();
    assert_eq!(sink.finish(), abc());
    let path = file.close();
    assert_eq!(std::fs::read(&path).unwrap(), b"abc");

    // The next update clears the kept installer and uses a different directory.
    let next = TempDownload::create(&base, NAME).unwrap().close();
    assert!(!path.exists());
    assert_ne!(next.parent(), path.parent());
    std::fs::remove_dir_all(&base).unwrap();
}
