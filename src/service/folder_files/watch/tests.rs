//! Watcher tests (Linux): coalescer with paused time, registry, real file
//! system and git. All names start with `folder_files_watch_`.

use std::collections::BTreeSet;

use tokio::time::{Duration, Instant};

use super::coalesce::{Batch, Coalescer, Hint, MAX_WAIT, QUIET};

// ---------------------------------------------------------------- coalescer

fn drain(co: &mut Coalescer<&'static str>, out: &mut Vec<(Instant, Batch)>) {
    for (_, b) in co.take_due(Instant::now()) {
        out.push((Instant::now(), b));
    }
}

#[tokio::test(start_paused = true)]
async fn folder_files_watch_coalescer_500_hints_in_100ms_make_one_batch() {
    let mut co = Coalescer::new();
    let mut out = Vec::new();
    for i in 0..500 {
        co.push(Instant::now(), "l", Hint::Dir(format!("d{}", i % 3)));
        if i % 5 == 4 {
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        drain(&mut co, &mut out);
    }
    assert!(out.is_empty(), "nothing due while hints keep coming");
    tokio::time::advance(QUIET).await;
    drain(&mut co, &mut out);
    assert_eq!(out.len(), 1);
    let b = &out[0].1;
    assert_eq!(b.count, 500);
    assert!(!b.stale);
    assert_eq!(
        b.dirs,
        BTreeSet::from(["d0".to_string(), "d1".into(), "d2".into()])
    );
    assert!(co.is_empty());
}

#[tokio::test(start_paused = true)]
async fn folder_files_watch_coalescer_steady_stream_batches_every_second() {
    let mut co = Coalescer::new();
    let mut out = Vec::new();
    let start = Instant::now();
    // A hint every 100 ms for 5 s: never quiet for 250 ms.
    while Instant::now() - start < Duration::from_secs(5) {
        co.push(Instant::now(), "l", Hint::Dir("d".into()));
        tokio::time::advance(Duration::from_millis(100)).await;
        drain(&mut co, &mut out);
    }
    assert!(out.len() >= 4, "batches: {}", out.len());
    let mut last = start;
    for (at, _) in &out {
        assert!(*at - last <= MAX_WAIT + Duration::from_millis(100));
        last = *at;
    }
}

#[tokio::test(start_paused = true)]
async fn folder_files_watch_coalescer_cross_directory_move_names_both_parents() {
    let mut co = Coalescer::new();
    // IN_MOVED_FROM on the source directory's watch, IN_MOVED_TO on the
    // destination's: both labels end up in one frame.
    co.push(Instant::now(), "l", Hint::Dir("a".into()));
    co.push(Instant::now(), "l", Hint::Dir("b/c".into()));
    tokio::time::advance(QUIET).await;
    let due = co.take_due(Instant::now());
    assert_eq!(due.len(), 1);
    assert_eq!(
        due[0].1.dirs,
        BTreeSet::from(["a".to_string(), "b/c".to_string()])
    );
}

#[tokio::test(start_paused = true)]
async fn folder_files_watch_coalescer_2001_hints_mark_stale() {
    let mut co = Coalescer::new();
    for _ in 0..2_000 {
        co.push(Instant::now(), "a", Hint::Dir("d".into()));
        co.push(Instant::now(), "b", Hint::Dir("d".into()));
    }
    co.push(Instant::now(), "b", Hint::Dir("d".into()));
    tokio::time::advance(QUIET).await;
    let mut due = co.take_due(Instant::now());
    due.sort_by_key(|(k, _)| *k);
    assert!(!due[0].1.stale, "2 000 hints is not stale yet");
    assert!(due[1].1.stale, "2 001 hints is stale");
}

// ----------------------------------------------------------------- harness

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::broadcast;

use super::{FRAME_EVENT, FolderWatch, LeaseReply, LeaseRequest, Mode, Owner, seam, topic};
use crate::db::models::{NewAuthSession, UpdateUser};
use crate::service::folder_files::discovery;
use crate::service::folder_files::git::test_support::{Env, git_ok, repo, write};
use crate::service::folder_files::listing;
use crate::ws::broadcaster::WsEvent;

fn owner() -> Owner {
    owner_as("as1")
}

fn owner_as(auth_session_id: &str) -> Owner {
    Owner {
        user_id: "u1".into(),
        auth_session_id: auth_session_id.into(),
    }
}

fn req(id: Option<&str>, epoch: i64, tree: &str, dirs: &[&str]) -> LeaseRequest {
    LeaseRequest {
        lease_id: id.map(str::to_string),
        epoch,
        tree: tree.into(),
        dirs: dirs.iter().map(|d| d.to_string()).collect(),
    }
}

struct H {
    env: Env,
    rx: broadcast::Receiver<WsEvent>,
}

impl H {
    async fn new() -> Self {
        Self::with(Env::new().await, false)
    }

    fn with(env: Env, force_polling: bool) -> Self {
        let w = env.state.folder_watch.clone();
        w.set_force_polling(force_polling);
        w.start(env.state.clone());
        let rx = env.state.broadcaster.subscribe_all();
        Self { env, rx }
    }

    fn w(&self) -> &Arc<FolderWatch> {
        &self.env.state.folder_watch
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.env.folder.join(rel)
    }

    async fn lease_as(
        &self,
        o: Owner,
        id: Option<&str>,
        epoch: i64,
        tree: &str,
        dirs: &[&str],
    ) -> LeaseReply {
        let t = self.env.tree(tree).await;
        let r = req(id, epoch, tree, dirs);
        let w = self.w().clone();
        tokio::task::spawn_blocking(move || w.lease(&o, &r, t))
            .await
            .unwrap()
    }

    async fn lease(&self, id: Option<&str>, epoch: i64, tree: &str, dirs: &[&str]) -> LeaseReply {
        self.lease_as(owner(), id, epoch, tree, dirs).await
    }

    /// The next frame of `lease` matching `pred`, within `within`.
    async fn frame_where(
        &mut self,
        lease: &str,
        within: Duration,
        pred: impl Fn(&Value) -> bool,
    ) -> Option<Value> {
        let topic = topic(lease);
        let deadline = Instant::now() + within;
        loop {
            match tokio::time::timeout_at(deadline, self.rx.recv()).await {
                Err(_) => return None,
                Ok(Ok(ev)) => {
                    if ev.event_type == FRAME_EVENT && ev.session_id == topic && pred(&ev.data) {
                        return Some(ev.data);
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(broadcast::error::RecvError::Closed)) => return None,
            }
        }
    }

    async fn frame(&mut self, lease: &str, within: Duration) -> Option<Value> {
        self.frame_where(lease, within, |_| true).await
    }

    /// Swallow frames until none arrives for `quiet`.
    async fn settle(&mut self, lease: &str, quiet: Duration) {
        while self.frame(lease, quiet).await.is_some() {}
    }

    async fn list_json(&self, tree: &str, path: &str) -> Value {
        let t = self.env.tree(tree).await;
        serde_json::to_value(listing::list(&self.env.state, &t, path).await.unwrap()).unwrap()
    }
}

fn git_of(list: &Value, name: &str) -> Option<String> {
    list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .and_then(|e| e["git"].as_str().map(str::to_string))
}

fn dirs_of(frame: &Value) -> Vec<String> {
    frame["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d.as_str().unwrap().to_string())
        .collect()
}

const LIVE: Duration = Duration::from_secs(2);
const POLLED: Duration = Duration::from_secs(6);
const NONE: Duration = Duration::from_millis(1500);

async fn add_auth_session(env: &Env, id: &str, expires_at: i64) {
    env.state
        .db
        .create_auth_session(NewAuthSession {
            id: id.into(),
            user_id: "u1".into(),
            token_hash: format!("hash-{id}"),
            created_at: 0,
            expires_at,
            user_agent: None,
            ip_address: None,
        })
        .await
        .unwrap();
}

fn mkdir(p: &Path) {
    std::fs::create_dir_all(p).unwrap();
}

// ---------------------------------------------------------------- registry

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_lower_epoch_is_ignored() {
    let mut h = H::new().await;
    mkdir(&h.p("a"));
    mkdir(&h.p("b"));
    let r1 = h.lease(None, 2, "", &["a"]).await;
    let r2 = h.lease(Some(&r1.lease_id), 1, "", &["b"]).await;
    assert_eq!(r2.lease_id, r1.lease_id);
    assert_eq!(r2.epoch, 2);
    assert!(!r2.reset);
    // Still watching `a`, not `b`.
    write(&h.p("b/x.txt"), "x");
    assert!(h.frame(&r1.lease_id, NONE).await.is_none());
    write(&h.p("a/x.txt"), "x");
    let f = h.frame(&r1.lease_id, LIVE).await.expect("frame for a");
    assert_eq!(dirs_of(&f), vec!["a"]);
    assert_eq!(f["epoch"], 2);
    // A higher epoch replaces the set.
    let r3 = h.lease(Some(&r1.lease_id), 3, "", &["b"]).await;
    assert_eq!(r3.epoch, 3);
    h.settle(&r1.lease_id, Duration::from_millis(400)).await;
    write(&h.p("b/y.txt"), "y");
    let f = h.frame(&r1.lease_id, LIVE).await.expect("frame for b");
    assert_eq!(dirs_of(&f), vec!["b"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_unknown_or_foreign_lease_id_resets() {
    let h = H::new().await;
    let r = h.lease(Some("no-such-lease"), 1, "", &[""]).await;
    assert!(r.reset);
    assert_ne!(r.lease_id, "no-such-lease");
    assert_eq!(r.seq, 0);
    // Another auth session (a second login of the same admin) using the id
    // gets a fresh lease; the original stays.
    add_auth_session(&h.env, "as2", i64::MAX).await;
    let other = h
        .lease_as(owner_as("as2"), Some(&r.lease_id), 1, "", &[""])
        .await;
    assert!(other.reset);
    assert_ne!(other.lease_id, r.lease_id);
    assert!(h.w().has_lease(&r.lease_id));
    // The other login cannot delete it either.
    h.w().remove_lease(&r.lease_id, "as2");
    assert!(h.w().has_lease(&r.lease_id));
    h.w().remove_lease(&r.lease_id, "as1");
    h.w().remove_lease(&r.lease_id, "as1");
    assert!(!h.w().has_lease(&r.lease_id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_over_budget_is_off() {
    let h = H::new().await;
    mkdir(&h.p("a"));
    mkdir(&h.p("b"));
    h.w().set_budgets(0, 0);
    let r = h.lease(None, 1, "", &["a"]).await;
    assert_eq!(r.mode, Mode::Off);
    assert!(r.reason.is_some());
    h.w().remove_lease(&r.lease_id, "as1");
    // One polled slot for two directories: still off.
    h.w().set_budgets(0, 1);
    let r = h.lease(None, 1, "", &["a", "b"]).await;
    assert_eq!(r.mode, Mode::Off);
    h.w().remove_lease(&r.lease_id, "as1");
    h.w().set_budgets(0, 2);
    let r = h.lease(None, 1, "", &["a", "b"]).await;
    assert_eq!(r.mode, Mode::Polling);
    assert!(r.reason.is_some());
    h.w().remove_lease(&r.lease_id, "as1");
    h.w().set_budgets(2, 0);
    let r = h.lease(None, 1, "", &["a", "b"]).await;
    assert_eq!(r.mode, Mode::Live);
    assert!(r.reason.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_counts_return_to_baseline() {
    let h = H::new().await;
    for d in ["a", "b", "c"] {
        mkdir(&h.p(d));
    }
    let base = h.w().counts();
    let r1 = h.lease(None, 1, "", &["a", "b"]).await;
    let r2 = h.lease(None, 1, "", &["b", "c"]).await;
    assert_eq!(r1.mode, Mode::Live);
    assert_eq!(h.w().counts(), (base.0 + 3, base.1), "b is shared");
    // After DELETE.
    h.w().remove_lease(&r1.lease_id, "as1");
    assert_eq!(h.w().counts(), (base.0 + 2, base.1));
    h.w().remove_lease(&r2.lease_id, "as1");
    assert_eq!(h.w().counts(), base);
    // Polled, then expired.
    h.w().set_force_polling(true);
    let r3 = h.lease(None, 1, "", &["a", "b"]).await;
    assert_eq!(r3.mode, Mode::Polling);
    assert_eq!(h.w().counts(), (base.0, base.1 + 2));
    h.w().force_expire(&r3.lease_id);
    h.w().sweep_now();
    assert!(!h.w().has_lease(&r3.lease_id));
    assert_eq!(h.w().counts(), base);
    // Native, then expired.
    h.w().set_force_polling(false);
    let r4 = h.lease(None, 1, "", &["a", "b", "c"]).await;
    assert_eq!(h.w().counts(), (base.0 + 3, base.1));
    h.w().force_expire(&r4.lease_id);
    h.w().sweep_now();
    assert_eq!(h.w().counts(), base);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_17th_lease_evicts_the_oldest() {
    let h = H::new().await;
    let mut ids = Vec::new();
    for _ in 0..17 {
        ids.push(h.lease(None, 1, "", &[""]).await.lease_id);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(!h.w().has_lease(&ids[0]), "oldest evicted");
    for id in &ids[1..] {
        assert!(h.w().has_lease(id));
    }
}

/// A lease whose auth session is deleted, expired or demoted emits nothing
/// and is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_dead_auth_session_emits_nothing() {
    for case in ["deleted", "expired", "demoted"] {
        let mut h = H::new().await;
        h.w().set_auth_ttl(Duration::ZERO);
        let o = if case == "expired" {
            add_auth_session(&h.env, "as-old", 1).await;
            owner_as("as-old")
        } else {
            owner()
        };
        let r = h.lease_as(o, None, 1, "", &[""]).await;
        if case != "expired" {
            write(&h.p("before.txt"), "x");
            assert!(
                h.frame(&r.lease_id, LIVE).await.is_some(),
                "{case}: control"
            );
        }
        match case {
            "deleted" => {
                h.env.state.db.delete_auth_session("as1").await.unwrap();
            }
            "demoted" => {
                h.env
                    .state
                    .db
                    .update_user(
                        "u1",
                        UpdateUser {
                            role: Some("user".into()),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
            }
            _ => {}
        }
        write(&h.p("after.txt"), "x");
        assert!(
            h.frame(&r.lease_id, NONE).await.is_none(),
            "{case}: no frame"
        );
        assert!(!h.w().has_lease(&r.lease_id), "{case}: lease dropped");
    }
}

// --------------------------------------------------------- real file system

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_create_modify_delete_rename_frame_within_2s() {
    let mut h = H::new().await;
    mkdir(&h.p("x"));
    mkdir(&h.p("y"));
    let r = h.lease(None, 1, "", &["", "x", "y"]).await;
    assert_eq!(r.mode, Mode::Live);
    let id = r.lease_id.clone();
    let mut seq = 0;
    type Step<'a> = (&'a str, Box<dyn Fn(&Path)>);
    let steps: Vec<Step> = vec![
        ("create", Box::new(|f: &Path| write(&f.join("a.txt"), "1"))),
        (
            "modify",
            Box::new(|f: &Path| {
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(f.join("a.txt"))
                    .unwrap();
                file.write_all(b"more").unwrap();
            }),
        ),
        (
            "rename",
            Box::new(|f: &Path| std::fs::rename(f.join("a.txt"), f.join("b.txt")).unwrap()),
        ),
        (
            "delete",
            Box::new(|f: &Path| std::fs::remove_file(f.join("b.txt")).unwrap()),
        ),
    ];
    for (name, step) in steps {
        let t = std::time::Instant::now();
        step(&h.env.folder);
        let f = h.frame(&id, LIVE).await.unwrap_or_else(|| panic!("{name}"));
        assert!(t.elapsed() < LIVE, "{name}: {:?}", t.elapsed());
        assert_eq!(dirs_of(&f), vec![""], "{name}");
        assert_eq!(f["mode"], "live");
        assert_eq!(f["tree"], "");
        assert!(f["seq"].as_u64().unwrap() > seq, "{name}: seq increases");
        seq = f["seq"].as_u64().unwrap();
        h.settle(&id, Duration::from_millis(400)).await;
    }
    // Cross-directory move names both parents.
    write(&h.p("x/m.txt"), "m");
    h.settle(&id, Duration::from_millis(400)).await;
    std::fs::rename(h.p("x/m.txt"), h.p("y/m.txt")).unwrap();
    let mut seen = BTreeSet::new();
    while let Some(f) = h.frame(&id, Duration::from_millis(800)).await {
        seen.extend(dirs_of(&f));
    }
    assert!(seen.contains("x") && seen.contains("y"), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_unleased_directory_sends_nothing() {
    let mut h = H::new().await;
    mkdir(&h.p("a/sub"));
    mkdir(&h.p("b"));
    let r = h.lease(None, 1, "", &["a"]).await;
    write(&h.p("b/x.txt"), "x");
    write(&h.p("a/sub/x.txt"), "x");
    assert!(h.frame(&r.lease_id, NONE).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_write_after_post_shows_in_next_seq() {
    let h = H::new().await;
    let r = h.lease(None, 1, "", &[""]).await;
    assert_eq!(r.seq, 0);
    // Written right after the reply, before the client's first list.
    write(&h.p("early.txt"), "x");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let r2 = h.lease(Some(&r.lease_id), 1, "", &[""]).await;
    assert_eq!(r2.lease_id, r.lease_id);
    assert!(r2.seq >= 1, "seq {}", r2.seq);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_replaced_directory_is_stale_until_leased_again() {
    let mut h = H::new().await;
    mkdir(&h.p("d"));
    let r = h.lease(None, 1, "", &["d"]).await;
    let id = r.lease_id.clone();
    std::fs::rename(h.p("d"), h.p("d-old")).unwrap();
    mkdir(&h.p("d"));
    let f = h
        .frame_where(&id, LIVE, |f| f["stale"] == true)
        .await
        .expect("stale frame");
    assert!(f.get("tree_gone").is_none(), "{f}");
    h.settle(&id, Duration::from_millis(400)).await;
    // Neither the new directory nor the moved one reports until renewal.
    write(&h.p("d/new.txt"), "x");
    write(&h.p("d-old/old.txt"), "x");
    assert!(h.frame(&id, NONE).await.is_none());
    // Renewal (same epoch) re-resolves the lost directory.
    let r2 = h.lease(Some(&id), 1, "", &["d"]).await;
    assert_eq!(r2.mode, Mode::Live);
    write(&h.p("d/again.txt"), "x");
    let f = h.frame(&id, LIVE).await.expect("frame after renewal");
    assert_eq!(dirs_of(&f), vec!["d"]);
}

/// Renaming an ancestor of a leased directory moves its watch away with no
/// `IN_MOVE_SELF`; the next renewal re-resolves the leased path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_renewal_follows_an_ancestor_rename() {
    let mut h = H::new().await;
    mkdir(&h.p("a/b"));
    let r = h.lease(None, 1, "", &["a/b"]).await;
    assert_eq!(r.mode, Mode::Live);
    let id = r.lease_id.clone();
    let baseline = h.w().counts();
    std::fs::rename(h.p("a"), h.p("a-old")).unwrap();
    mkdir(&h.p("a/b"));
    h.settle(&id, Duration::from_millis(400)).await;
    let r2 = h.lease(Some(&id), 1, "", &["a/b"]).await;
    assert_eq!(r2.mode, Mode::Live);
    assert_eq!(h.w().counts(), baseline, "old watch released");
    write(&h.p("a-old/b/old.txt"), "x");
    assert!(h.frame(&id, NONE).await.is_none(), "moved-away directory");
    write(&h.p("a/b/new.txt"), "x");
    let f = h
        .frame(&id, LIVE)
        .await
        .expect("frame from the new directory");
    assert_eq!(dirs_of(&f), vec!["a/b"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_symlink_swap_before_add_watch_is_not_followed() {
    let mut h = H::new().await;
    mkdir(&h.p("d"));
    let outside = h.env.outside().join("out");
    mkdir(&outside);
    let (folder, out) = (h.env.folder.clone(), outside.clone());
    let tree = h.env.tree("").await;
    let r = {
        // Between resolving `d` and adding its watch, `d` becomes a symlink
        // to a directory outside the tree.
        let _g = seam::set(move |label| {
            if label == "d" {
                std::fs::rename(folder.join("d"), folder.join("d-moved")).unwrap();
                std::os::unix::fs::symlink(&out, folder.join("d")).unwrap();
            }
        });
        h.w().lease(&owner(), &req(None, 1, "", &["d"]), tree)
    };
    assert!(std::fs::symlink_metadata(h.p("d")).unwrap().is_symlink());
    write(&outside.join("x.txt"), "x");
    write(&h.p("d/y.txt"), "y");
    assert!(h.frame(&r.lease_id, NONE).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_forced_polling_reports_within_6s() {
    let mut h = H::with(Env::new().await, true);
    let r = h.lease(None, 1, "", &[""]).await;
    assert_eq!(r.mode, Mode::Polling);
    assert!(r.reason.is_some());
    let t = std::time::Instant::now();
    write(&h.p("p.txt"), "x");
    let f = h.frame(&r.lease_id, POLLED).await.expect("polled frame");
    assert!(t.elapsed() < POLLED, "{:?}", t.elapsed());
    assert_eq!(dirs_of(&f), vec![""]);
    assert_eq!(f["mode"], "polling");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_forced_polling_replaced_directory() {
    let mut h = H::with(Env::new().await, true);
    mkdir(&h.p("d"));
    let r = h.lease(None, 1, "", &["d"]).await;
    let id = r.lease_id.clone();
    let t = std::time::Instant::now();
    std::fs::rename(h.p("d"), h.p("d-old")).unwrap();
    mkdir(&h.p("d"));
    h.frame_where(&id, POLLED, |f| f["stale"] == true)
        .await
        .expect("stale within 6 s");
    assert!(t.elapsed() < POLLED);
    let r2 = h.lease(Some(&id), 1, "", &["d"]).await;
    assert_eq!(r2.mode, Mode::Polling);
    let t = std::time::Instant::now();
    write(&h.p("d/new.txt"), "x");
    let f = h
        .frame_where(&id, POLLED, |f| f["stale"].is_null())
        .await
        .expect("write in the new directory within 6 s");
    assert!(t.elapsed() < POLLED);
    assert_eq!(dirs_of(&f), vec!["d"]);
}

// --------------------------------------------------------------------- git

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_unstaged_edit_then_list_shows_modified() {
    let env = Env::new().await;
    repo(&env.folder, &[("a.txt", "one\n")]);
    discovery::invalidate(&env.id);
    let mut h = H::with(env, false);
    let before = h.list_json("", "").await;
    assert_eq!(git_of(&before, "a.txt"), None);
    let r = h.lease(None, 1, "", &[""]).await;
    write(&h.p("a.txt"), "two\n");
    h.frame_where(&r.lease_id, LIVE, |f| dirs_of(f).contains(&String::new()))
        .await
        .expect("frame");
    let after = h.list_json("", "").await;
    assert_eq!(git_of(&after, "a.txt").as_deref(), Some("modified"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_git_add_marks_git_and_list_shows_added() {
    let env = Env::new().await;
    repo(&env.folder, &[("a.txt", "one\n")]);
    write(&env.folder.join("u.txt"), "new\n");
    discovery::invalidate(&env.id);
    let mut h = H::with(env, false);
    let r = h.lease(None, 1, "", &[""]).await;
    let before = h.list_json("", "").await;
    assert_eq!(git_of(&before, "u.txt").as_deref(), Some("untracked"));
    h.settle(&r.lease_id, Duration::from_millis(400)).await;
    git_ok(&h.env.folder, &["add", "u.txt"]);
    h.frame_where(&r.lease_id, LIVE, |f| f["git"] == true)
        .await
        .expect("git:true");
    let after = h.list_json("", "").await;
    assert_eq!(git_of(&after, "u.txt").as_deref(), Some("added"));
}

/// `<folder>/r` with a linked worktree at `<folder>/r-wt`.
async fn linked_env() -> Env {
    let env = Env::new().await;
    let r = env.folder.join("r");
    repo(&r, &[("a.txt", "one\n")]);
    git_ok(&r, &["worktree", "add", "-q", "-b", "wt", "../r-wt"]);
    discovery::invalidate(&env.id);
    env
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_linked_worktree_add_and_commit_mark_git() {
    let mut h = H::with(linked_env().await, false);
    let r = h.lease(None, 1, "r-wt", &[""]).await;
    assert_eq!(r.mode, Mode::Live);
    let id = r.lease_id.clone();
    write(&h.p("r-wt/new.txt"), "x");
    h.frame(&id, LIVE).await.expect("file frame");
    h.settle(&id, Duration::from_millis(400)).await;
    git_ok(&h.p("r-wt"), &["add", "new.txt"]);
    let f = h
        .frame_where(&id, LIVE, |f| f["git"] == true)
        .await
        .expect("git:true after add");
    assert_eq!(f["tree"], "r-wt");
    h.settle(&id, Duration::from_millis(400)).await;
    git_ok(&h.p("r-wt"), &["commit", "-q", "-m", "c"]);
    h.frame_where(&id, LIVE, |f| f["git"] == true)
        .await
        .expect("git:true after commit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_main_commit_marks_git_on_linked_lease() {
    let mut h = H::with(linked_env().await, false);
    let r = h.lease(None, 1, "r-wt", &[""]).await;
    let id = r.lease_id.clone();
    write(&h.p("r/b.txt"), "b");
    git_ok(&h.p("r"), &["add", "b.txt"]);
    h.settle(&id, Duration::from_millis(400)).await;
    git_ok(&h.p("r"), &["commit", "-q", "-m", "main"]);
    h.frame_where(&id, LIVE, |f| f["git"] == true)
        .await
        .expect("git:true on the linked tree's lease");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_files_watch_worktree_remove_is_tree_gone() {
    let mut h = H::with(linked_env().await, false);
    let r = h.lease(None, 1, "r-wt", &[""]).await;
    git_ok(&h.p("r"), &["worktree", "remove", "--force", "../r-wt"]);
    let f = h
        .frame_where(&r.lease_id, Duration::from_secs(3), |f| {
            f["tree_gone"] == true
        })
        .await
        .expect("tree_gone");
    assert_eq!(f["stale"], true);
}

#[test]
fn folder_files_watch_force_polling_env_values() {
    assert!(super::force_polling_value("1"));
    assert!(!super::force_polling_value("0"));
    assert!(!super::force_polling_value(""));
}
