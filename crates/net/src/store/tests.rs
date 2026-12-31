use super::*;
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lumora-store-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
    fn store(&self) -> Store {
        Store::new(Some(self.0.clone()))
    }
    fn dm_file(&self) -> PathBuf {
        self.0.join("dm/abc.json")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn msg(id: u64) -> StoredDm {
    StoredDm { id, outgoing: true, text: format!("m{id}"), ts: id, delivered: false }
}

fn ids(v: &[StoredDm]) -> Vec<u64> {
    v.iter().map(|m| m.id).collect()
}

fn on_disk(path: &Path) -> Vec<u64> {
    ids(&read_json::<Vec<StoredDm>>(path).unwrap_or_default())
}

#[test]
fn writes_are_deferred_coalesced_and_readable_meanwhile() {
    let t = TempDir::new("defer");
    let s = t.store();
    s.save_dm("abc", &[msg(1)]);
    s.save_dm("abc", &[msg(1), msg(2)]);
    assert!(!t.dm_file().exists(), "not written per message");
    assert_eq!(ids(&s.load_dm("abc")), [1, 2]);
    s.flush();
    assert_eq!(on_disk(&t.dm_file()), [1, 2]);
    assert!(!t.dm_file().with_extension("json.tmp").exists());
}

#[test]
fn pending_writes_reach_disk_on_their_own() {
    let t = TempDir::new("timer");
    let s = t.store();
    for round in 1..=2 {
        s.save_dm("abc", &[msg(round)]);
        let start = Instant::now();
        while on_disk(&t.dm_file()) != [round] {
            assert!(start.elapsed() < FLUSH_DELAY + Duration::from_secs(5), "never written");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn dropping_the_store_or_flushing_all_loses_nothing() {
    let t = TempDir::new("drop");
    let s = t.store();
    let friend = StoredFriend {
        id: "abc".into(),
        name: "Ada".into(),
        status: StoredStatus::Friend,
        unread: 3,
        nickname: None,
    };
    s.save_friends(vec![friend]);
    drop(s);
    assert_eq!(t.store().load_friends()[0].unread, 3);

    let s = t.store();
    s.save_dm("abc", &[msg(7)]);
    flush_all();
    assert_eq!(on_disk(&t.dm_file()), [7]);
}

#[test]
fn a_failed_write_stays_pending() {
    let t = TempDir::new("fail");
    let s = t.store();
    fs::create_dir_all(&t.0).unwrap();
    // A file where the `dm` directory should be.
    fs::write(t.0.join("dm"), b"").unwrap();
    s.save_dm("abc", &[msg(1)]);
    s.flush();
    assert_eq!(ids(&s.load_dm("abc")), [1]);
    fs::remove_file(t.0.join("dm")).unwrap();
    s.flush();
    assert_eq!(on_disk(&t.dm_file()), [1]);
}

#[test]
fn ephemeral_store_touches_nothing() {
    let s = Store::new(None);
    s.save_dm("abc", &[msg(1)]);
    s.flush();
    assert!(s.load_dm("abc").is_empty());
}
