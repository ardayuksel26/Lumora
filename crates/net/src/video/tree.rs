//! Relay-tree bookkeeping: subtree reports, the fan-out of one stream and child placement.

use super::*;

use bytes::Bytes;
use iroh::{PublicKey, endpoint::{Connection, VarInt}};
use std::{collections::{BTreeMap, HashMap, HashSet}, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Instant};
use tokio::sync::{Notify, mpsc};

// ---------------------------------------------------------------------------
// Tree bookkeeping
// ---------------------------------------------------------------------------

/// One node of a reported subtree. `depth` is relative to whoever holds the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TreeNode {
    pub(super) id: [u8; 32],
    pub(super) parent: [u8; 32],
    pub(super) depth: u8,
    pub(super) free: u8,
    pub(super) rtt_ms: u16,
}

pub(super) fn write_report(nodes: &[TreeNode]) -> Vec<u8> {
    let mut v = Vec::with_capacity(3 + nodes.len() * NODE_LEN);
    v.push(OP_REPORT);
    v.extend_from_slice(&(nodes.len() as u16).to_le_bytes());
    for n in nodes {
        v.extend_from_slice(&n.id);
        v.extend_from_slice(&n.parent);
        v.push(n.depth);
        v.push(n.free);
        v.extend_from_slice(&n.rtt_ms.to_le_bytes());
    }
    v
}

pub(super) fn parse_nodes(b: &[u8]) -> Vec<TreeNode> {
    b.as_chunks::<NODE_LEN>()
        .0
        .iter()
        .map(|c| TreeNode {
            id: c[0..32].try_into().unwrap(),
            parent: c[32..64].try_into().unwrap(),
            depth: c[64].min(8),
            free: c[65],
            rtt_ms: u16::from_le_bytes([c[66], c[67]]),
        })
        .collect()
}

/// Sanitises a subtree report received from child `remote` (an untrusted peer): keeps only
/// current room members, clamps `free`, drops duplicates, impossible depths and impostors.
pub(super) fn sanitize_report(
    nodes: Vec<TreeNode>,
    me: &PublicKey,
    remote: &PublicKey,
    members: &HashSet<[u8; 32]>,
    max_free: u8,
) -> Vec<TreeNode> {
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    let mut out = Vec::with_capacity(nodes.len());
    for mut n in nodes {
        if !members.contains(&n.id) || n.id == *me.as_bytes() || n.depth >= MAX_DEPTH {
            continue;
        }
        // Depth 0 is the reporting child itself and nobody else; it cannot appear deeper.
        if (n.depth == 0) != (n.id == *remote.as_bytes()) || n.parent == n.id {
            continue;
        }
        if !seen.insert(n.id) {
            continue;
        }
        n.free = n.free.min(max_free);
        out.push(n);
    }
    out
}

pub(super) struct Child {
    pub(super) session: u64,
    pub(super) tx: mpsc::Sender<SignedPacket>,
    pub(super) overflow: Arc<AtomicBool>,
    pub(super) conn: Connection,
    /// Last subtree report of this child (child itself has depth 0). `None` = none yet.
    pub(super) subtree: Option<Vec<TreeNode>>,
}

pub(super) struct Pending {
    pub(super) relay: [u8; 32],
    pub(super) viewer: PublicKey,
    pub(super) at: Instant,
}

pub(super) enum Admit {
    Accepted(Option<Child>),
    Redirect(PublicKey),
    Reject,
}

/// Distributes one stream to its children (the streamer's own stream or a relay's).
pub(super) struct Fanout {
    pub(super) me: PublicKey,
    pub(super) kind: Kind,
    pub(super) root: bool,
    /// Where keyframe requests from children go (root: the encoder; relay: upstream).
    pub(super) key_tx: mpsc::Sender<()>,
    /// Relay: attached to a parent (accepts children). Root: unused.
    pub(super) active: AtomicBool,
    pub(super) children: Mutex<HashMap<PublicKey, Child>>,
    pub(super) pending: Mutex<Vec<Pending>>,
    /// Signalled on any change of the children / their subtrees.
    pub(super) changed: Notify,
}

/// Debug view of the tree: owner -> its direct children (screen share only).
pub(super) static TREE: Mutex<BTreeMap<String, Vec<String>>> = Mutex::new(BTreeMap::new());

pub fn debug_tree_edges() -> Vec<(String, String)> {
    lock(&TREE)
        .iter()
        .flat_map(|(p, cs)| cs.iter().map(move |c| (p.clone(), c.clone())))
        .collect()
}

impl Fanout {
    pub(super) fn new(me: PublicKey, kind: Kind, root: bool, key_tx: mpsc::Sender<()>) -> Arc<Self> {
        Arc::new(Self {
            me,
            kind,
            root,
            key_tx,
            active: AtomicBool::new(false),
            children: Mutex::new(HashMap::new()),
            pending: Mutex::new(Vec::new()),
            changed: Notify::new(),
        })
    }

    pub(super) fn limit(&self) -> usize {
        if self.root { FANOUT } else { self.kind.relay_slots() }
    }

    pub(super) fn touched(&self) {
        self.changed.notify_one();
        if self.kind == Kind::Screen {
            let ids: Vec<String> = lock(&self.children).keys().map(|k| k.to_string()).collect();
            let mut t = lock(&TREE);
            if ids.is_empty() {
                t.remove(&self.me.to_string());
            } else {
                t.insert(self.me.to_string(), ids);
            }
        }
    }

    pub(super) fn has_children(&self) -> bool {
        !lock(&self.children).is_empty()
    }

    pub(super) fn push(&self, pkt: &SignedPacket) {
        let mut need_key = false;
        for c in lock(&self.children).values() {
            if let Err(mpsc::error::TrySendError::Full(_)) = c.tx.try_send(pkt.clone()) {
                c.overflow.store(true, Ordering::Relaxed);
                need_key = true;
            }
        }
        if need_key {
            let _ = self.key_tx.try_send(());
        }
    }

    pub(super) fn push_audio(&self, bytes: &Bytes) {
        for c in lock(&self.children).values() {
            crate::voice::send_bytes(&c.conn, bytes.clone(), false);
        }
    }

    pub(super) fn close_all(&self, code: u32, msg: &'static [u8]) {
        let all: Vec<Child> = lock(&self.children).drain().map(|(_, c)| c).collect();
        if all.is_empty() {
            return;
        }
        for c in all {
            c.conn.close(VarInt::from_u32(code), msg);
        }
        self.touched();
    }

    /// Closes the children that were removed from the room.
    pub(super) fn evict(&self, banned: &[PublicKey], code: u32, msg: &'static [u8]) {
        let gone: Vec<Child> = {
            let mut ch = lock(&self.children);
            banned.iter().filter_map(|id| ch.remove(id)).collect()
        };
        if gone.is_empty() {
            return;
        }
        for c in gone {
            c.conn.close(VarInt::from_u32(code), msg);
        }
        self.touched();
    }

    pub(super) fn remove_child(&self, id: &PublicKey, session: u64) {
        let removed = {
            let mut ch = lock(&self.children);
            if ch.get(id).is_some_and(|c| c.session == session) {
                ch.remove(id);
                true
            } else {
                false
            }
        };
        if removed {
            self.touched();
        }
    }

    pub(super) fn set_subtree(&self, id: &PublicKey, session: u64, nodes: Vec<TreeNode>) {
        if let Some(c) = lock(&self.children).get_mut(id)
            && c.session == session
        {
            c.subtree = Some(nodes);
        }
        self.touched();
    }

    /// All descendants, depth relative to us (direct children = 1). Children that have not
    /// reported yet appear as leaves with `unreported_free` free slots.
    pub(super) fn collect(&self, ch: &HashMap<PublicKey, Child>, unreported_free: u8) -> Vec<TreeNode> {
        let me = *self.me.as_bytes();
        let mut out = Vec::new();
        for (cid, c) in ch {
            let own = *cid.as_bytes();
            let mut seen_self = false;
            if let Some(v) = &c.subtree {
                for n in v {
                    let mut n = n.clone();
                    n.depth = n.depth.saturating_add(1);
                    if n.id == own {
                        n.parent = me;
                        n.depth = 1;
                        seen_self = true;
                    }
                    out.push(n);
                }
            }
            if !seen_self {
                out.push(TreeNode { id: own, parent: me, depth: 1, free: unreported_free, rtt_ms: 0 });
            }
        }
        out.truncate(MAX_REPORT_NODES);
        out
    }

    /// Number of distinct viewers below us.
    pub(super) fn count(&self) -> u32 {
        let ch = lock(&self.children);
        self.collect(&ch, 0).iter().map(|n| n.id).collect::<HashSet<_>>().len() as u32
    }

    pub(super) fn subtree_ids(&self) -> Vec<PublicKey> {
        let ch = lock(&self.children);
        let ids: HashSet<[u8; 32]> = self.collect(&ch, 0).iter().map(|n| n.id).collect();
        ids.iter().filter_map(|b| PublicKey::from_bytes(b).ok()).take(MAX_EXCLUDE).collect()
    }

    /// Our subtree as reported to the parent (we are depth 0).
    pub(super) fn report(&self, rtt_ms: u16) -> Vec<TreeNode> {
        let ch = lock(&self.children);
        let free = if self.active.load(Ordering::Relaxed) {
            self.limit().saturating_sub(ch.len()).min(255) as u8
        } else {
            0
        };
        let mut v = vec![TreeNode { id: *self.me.as_bytes(), parent: [0; 32], depth: 0, free, rtt_ms }];
        v.extend(self.collect(&ch, 0));
        v.truncate(MAX_REPORT_NODES);
        v
    }

    pub(super) fn shape(&self) -> String {
        let ch = lock(&self.children);
        let nodes = self.collect(&ch, 0);
        fn render(parent: &[u8; 32], nodes: &[TreeNode], out: &mut String, guard: usize) {
            if guard > 8 {
                return;
            }
            let kids: Vec<&TreeNode> = nodes.iter().filter(|n| &n.parent == parent).collect();
            for (i, n) in kids.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(
                    &PublicKey::from_bytes(&n.id).map(|k| k.fmt_short().to_string()).unwrap_or_default(),
                );
                if nodes.iter().any(|m| m.parent == n.id) {
                    out.push_str("->[");
                    render(&n.id, nodes, out, guard + 1);
                    out.push(']');
                }
            }
        }
        let mut s = String::new();
        render(self.me.as_bytes(), &nodes, &mut s, 0);
        format!("{} -> [{s}]", self.me.fmt_short())
    }

    /// Decides what to do with a new child and, if accepted, inserts it atomically.
    pub(super) fn admit(&self, remote: PublicKey, child: Child, exclude: &[PublicKey]) -> Admit {
        if !self.root && !self.active.load(Ordering::Relaxed) {
            return Admit::Reject;
        }
        let mut ch = lock(&self.children);
        let has = ch.contains_key(&remote);
        if self.kind == Kind::Camera || has || ch.len() < self.limit() {
            let old = ch.insert(remote, child);
            drop(ch);
            self.touched();
            return Admit::Accepted(old);
        }
        if !self.root {
            return Admit::Reject;
        }
        // Root and full: find the best relay below us.
        let mut pend = lock(&self.pending);
        let nodes = self.collect(&ch, self.kind.relay_slots().min(255) as u8);
        let known: HashSet<[u8; 32]> = nodes.iter().map(|n| n.id).collect();
        pend.retain(|p| p.at.elapsed() < PENDING_TTL && !known.contains(p.viewer.as_bytes()));
        let mut best: Option<(u8, u16, PublicKey, [u8; 32])> = None;
        for n in &nodes {
            if n.depth >= MAX_DEPTH {
                continue;
            }
            let Ok(id) = PublicKey::from_bytes(&n.id) else { continue };
            if id == remote || exclude.contains(&id) {
                continue;
            }
            let reserved = pend.iter().filter(|p| p.relay == n.id).count();
            if (n.free as usize) <= reserved {
                continue;
            }
            if best.as_ref().is_none_or(|b| (n.depth, n.rtt_ms) < (b.0, b.1)) {
                best = Some((n.depth, n.rtt_ms, id, n.id));
            }
        }
        match best {
            Some((_, _, id, raw)) => {
                pend.push(Pending { relay: raw, viewer: remote, at: Instant::now() });
                Admit::Redirect(id)
            }
            None => {
                tracing::warn!("relay tree full, accepting {} above the fan-out", remote.fmt_short());
                drop(pend);
                let old = ch.insert(remote, child);
                drop(ch);
                self.touched();
                Admit::Accepted(old)
            }
        }
    }
}
