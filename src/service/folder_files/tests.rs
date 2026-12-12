//! Resolver, decoder, discovery and zip tests (Linux).
#![cfg(target_os = "linux")]

use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use super::discovery::{self, DiscoveryLimits, TreeLocation};
use super::jail::{self, FolderRoot, Resolved, TreeOrigin, ValidatedTree, seam};
use super::listing::{self, ARCHIVE_NOTE};
use super::{EntryKind, FilesError};

fn plain_tree(dir: &Path) -> ValidatedTree {
    let folder = FolderRoot::open(dir).unwrap();
    let root = folder.dir().clone();
    ValidatedTree::from_discovery("test-folder", &folder, "", root, TreeOrigin::Plain)
}

fn read_all(f: &jail::JailedFile) -> String {
    String::from_utf8(f.read_prefix(1 << 20).unwrap()).unwrap()
}

// ── Resolver ────────────────────────────────────────────────────────────

#[test]
fn folder_files_resolver_rejects_parent_and_absolute_paths() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "x").unwrap();
    let t = plain_tree(dir.path());
    for bad in ["../a.txt", "/etc/passwd", "sub/../a.txt", "./a.txt", "a\0b"] {
        assert!(
            matches!(jail::resolve(&t, bad), Err(FilesError::BadRequest(_))),
            "{bad:?} must be rejected"
        );
    }
    assert!(matches!(jail::resolve(&t, "a.txt"), Ok(Resolved::File(_))));
}

#[test]
fn folder_files_resolver_rejects_git_components() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/config"), "[core]").unwrap();
    std::fs::create_dir_all(dir.path().join("sub/.Git")).unwrap();
    std::fs::write(dir.path().join("sub/.Git/x"), "x").unwrap();
    let t = plain_tree(dir.path());
    for p in [".git", ".git/config", ".GIT/config", "sub/.Git/x"] {
        assert_eq!(
            jail::resolve(&t, p).err(),
            Some(FilesError::NotFound),
            "{p}"
        );
    }
    assert_eq!(t.root().child(b".git").err(), Some(FilesError::NotFound));
}

#[test]
fn folder_files_symlinks_are_reported_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("inside.txt"), "in").unwrap();
    std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    std::fs::create_dir(dir.path().join("realdir")).unwrap();
    std::fs::write(dir.path().join("realdir/f.txt"), "f").unwrap();
    std::os::unix::fs::symlink("inside.txt", dir.path().join("in_link")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        dir.path().join("out_link"),
    )
    .unwrap();
    std::os::unix::fs::symlink("realdir", dir.path().join("dir_link")).unwrap();
    let t = plain_tree(dir.path());
    for p in ["in_link", "out_link", "dir_link"] {
        let r = jail::resolve(&t, p).unwrap();
        assert!(matches!(r, Resolved::Symlink(_)), "{p} must be a symlink");
        assert_eq!(r.meta().kind, EntryKind::Symlink);
    }
    // Never entered.
    assert_eq!(
        jail::resolve(&t, "dir_link/f.txt").err(),
        Some(FilesError::NotFound)
    );
    assert_eq!(
        jail::resolve_file(&t, "out_link").err(),
        Some(FilesError::NotFound)
    );
}

#[test]
fn folder_files_fifo_and_socket_are_other_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("pipe");
    let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
    let _sock = std::os::unix::net::UnixListener::bind(dir.path().join("sock")).unwrap();
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let t = plain_tree(&path);
        let kinds: Vec<_> = ["pipe", "sock"]
            .iter()
            .map(|p| match jail::resolve(&t, p) {
                Ok(Resolved::Other(m)) => m.kind,
                _ => EntryKind::File,
            })
            .collect();
        let file = jail::resolve_file(&t, "pipe").err();
        let _ = tx.send((kinds, file));
    });
    let (kinds, file) = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("acquiring a FIFO or socket must not block");
    assert_eq!(kinds, vec![EntryKind::Other, EntryKind::Other]);
    assert_eq!(file, Some(FilesError::NotFound));
}

#[test]
fn folder_files_final_component_swapped_before_reopen_reads_original() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.txt"), "original").unwrap();
    std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    let t = plain_tree(dir.path());
    let (d, o) = (dir.path().to_path_buf(), outside.path().to_path_buf());
    let _g = seam::set(move |p| {
        if *p == seam::Point::BeforeReopen {
            std::fs::rename(d.join("f.txt"), d.join("f.old")).unwrap();
            std::os::unix::fs::symlink(o.join("secret.txt"), d.join("f.txt")).unwrap();
        }
    });
    let f = jail::resolve_file(&t, "f.txt").unwrap();
    assert_eq!(read_all(&f), "original");
    // The path now really is a link to the outside file.
    assert!(
        std::fs::symlink_metadata(dir.path().join("f.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn folder_files_intermediate_swapped_before_acquire_fails() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("a")).unwrap();
    std::fs::write(dir.path().join("a/b.txt"), "inside").unwrap();
    std::fs::write(outside.path().join("b.txt"), "secret").unwrap();
    let t = plain_tree(dir.path());
    let (d, o) = (dir.path().to_path_buf(), outside.path().to_path_buf());
    let _g = seam::set(move |p| {
        if let seam::Point::BeforeComponent { index: 0, .. } = p {
            std::fs::rename(d.join("a"), d.join("a_old")).unwrap();
            std::os::unix::fs::symlink(&o, d.join("a")).unwrap();
        }
    });
    assert_eq!(
        jail::resolve(&t, "a/b.txt").err(),
        Some(FilesError::NotFound)
    );
}

#[test]
fn folder_files_intermediate_swapped_after_acquire_stays_inside() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("a")).unwrap();
    std::fs::write(dir.path().join("a/b.txt"), "inside").unwrap();
    std::fs::write(outside.path().join("b.txt"), "secret").unwrap();
    let t = plain_tree(dir.path());
    let (d, o) = (dir.path().to_path_buf(), outside.path().to_path_buf());
    let _g = seam::set(move |p| {
        if let seam::Point::BeforeComponent { index: 1, .. } = p {
            std::fs::rename(d.join("a"), d.join("a_old")).unwrap();
            std::os::unix::fs::symlink(&o, d.join("a")).unwrap();
        }
    });
    let f = jail::resolve_file(&t, "a/b.txt").unwrap();
    assert_eq!(read_all(&f), "inside");
}

#[test]
fn folder_files_token_built_before_replace_reads_original() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.txt"), "original").unwrap();
    std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    let t = plain_tree(dir.path());
    let f = jail::resolve_file(&t, "f.txt").unwrap();
    std::fs::remove_file(dir.path().join("f.txt")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.txt"), dir.path().join("f.txt"))
        .unwrap();
    assert_eq!(read_all(&f), "original");
}

#[test]
fn folder_files_decoder_small_limit_still_advances() {
    // A limit smaller than one character still yields that character.
    let w = listing::decode_window("é".as_bytes(), 0, 1);
    assert_eq!((w.start, w.end, w.text.as_str()), (0, 2, "é"));
    let w = listing::decode_window("€x".as_bytes(), 0, 1);
    assert_eq!((w.end, w.text.as_str()), (3, "€"));
    // A cut character is left for the next window.
    let w = listing::decode_window("aé".as_bytes(), 0, 2);
    assert_eq!((w.end, w.text.as_str()), (1, "a"));
    // An offset inside a character moves forward to the next boundary.
    let bytes = "é b".as_bytes();
    let w = listing::decode_window(&bytes[1..], 1, 1024);
    assert_eq!((w.start, w.text.as_str()), (2, " b"));
    // Paging with limit 1 walks every character exactly once.
    let s = "aé€😀z";
    let (mut off, mut out) = (0usize, String::new());
    while off < s.len() {
        let w = listing::decode_window(&s.as_bytes()[off..], off as u64, 1);
        assert!(w.end as usize > off, "window must advance");
        out.push_str(&w.text);
        off = w.end as usize;
    }
    assert_eq!(out, s);
}

// ── Discovery ───────────────────────────────────────────────────────────

/// A fake repo: `.git/HEAD` and registered worktrees, no git binary.
fn fake_repo(repo: &Path, branch: &str) {
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join(".git/HEAD"),
        format!("ref: refs/heads/{branch}\n"),
    )
    .unwrap();
}

fn register_worktree(repo: &Path, name: &str, tree: &Path, branch: &str) {
    let admin = repo.join(".git/worktrees").join(name);
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::write(
        admin.join("gitdir"),
        format!("{}\n", tree.join(".git").display()),
    )
    .unwrap();
    std::fs::write(admin.join("HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
    if tree.exists() {
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    }
}

#[test]
fn folder_files_discovery_classifies_worktrees() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("folder");
    let outside = tmp.path().join("outside/wt");
    std::fs::create_dir_all(&outside).unwrap();
    let repo = folder.join("repo");
    fake_repo(&repo, "main");
    let inside = repo.join(".peckboard/worktrees/abcdef12");
    std::fs::create_dir_all(&inside).unwrap();
    register_worktree(&repo, "abcdef12", &inside, "card/abcdef12");
    register_worktree(&repo, "out", &outside, "elsewhere");
    register_worktree(&repo, "gone", &folder.join("deleted"), "gone");

    let root = FolderRoot::open(&folder).unwrap();
    let snap = discovery::scan(&root, &DiscoveryLimits::default());
    assert!(!snap.root_is_repo);
    assert!(!snap.truncated);
    assert_eq!(snap.repos.len(), 1);
    let r = &snap.repos[0];
    assert_eq!((r.path.as_str(), r.name.as_str()), ("repo", "repo"));
    assert_eq!(r.outside_count, 1);
    let summary: Vec<_> = r
        .trees
        .iter()
        .map(|t| (t.path.as_str(), t.main, t.location, t.branch.as_deref()))
        .collect();
    // Main checkout first, then linked trees in path order.
    assert_eq!(
        summary,
        vec![
            ("repo", true, TreeLocation::Inside, Some("main")),
            ("deleted", false, TreeLocation::Missing, Some("gone")),
            (
                "repo/.peckboard/worktrees/abcdef12",
                false,
                TreeLocation::Inside,
                Some("card/abcdef12"),
            ),
        ]
    );
    assert_eq!(r.trees[2].card_id8.as_deref(), Some("abcdef12"));
    assert_eq!(r.trees[0].card_id8, None);
    // The outside tree (path, branch, admin name) is never stored.
    let json = serde_json::to_string(&snap).unwrap();
    for leak in ["outside/wt", "elsewhere", "\"out\""] {
        assert!(!json.contains(leak), "{leak} in {json}");
    }
    assert_eq!(r.trees.len(), 3);
}

#[test]
fn folder_files_discovery_subfolder_of_outer_repo_is_not_a_repo() {
    let tmp = tempfile::tempdir().unwrap();
    fake_repo(tmp.path(), "main");
    let sub = tmp.path().join("sub");
    std::fs::create_dir_all(sub.join("src")).unwrap();
    let root = FolderRoot::open(&sub).unwrap();
    let snap = discovery::scan(&root, &DiscoveryLimits::default());
    assert!(!snap.root_is_repo);
    assert!(snap.repos.is_empty());
}

#[test]
fn folder_files_discovery_small_limits_truncate() {
    let tmp = tempfile::tempdir().unwrap();
    for i in 0..5 {
        let d = tmp.path().join(format!("d{i}"));
        std::fs::create_dir_all(&d).unwrap();
        for j in 0..3 {
            std::fs::write(d.join(format!("f{j}")), "x").unwrap();
        }
    }
    let root = FolderRoot::open(tmp.path()).unwrap();
    let limits = DiscoveryLimits {
        max_dirs: 3,
        max_entries: 10,
        ..DiscoveryLimits::default()
    };
    assert!(discovery::scan(&root, &limits).truncated);
    assert!(!discovery::scan(&root, &DiscoveryLimits::default()).truncated);
}

#[test]
fn folder_files_discovery_non_utf8_names_are_skipped_and_counted() {
    let tmp = tempfile::tempdir().unwrap();
    let odd = tmp.path().join(std::ffi::OsStr::from_bytes(b"bad\xff"));
    std::fs::create_dir_all(&odd).unwrap();
    fake_repo(&odd, "main");
    let root = FolderRoot::open(tmp.path()).unwrap();
    let snap = discovery::scan(&root, &DiscoveryLimits::default());
    assert!(snap.repos.is_empty());
    assert_eq!(snap.skipped_names, 1);
}

async fn state_with_folder(dir: &Path) -> (tempfile::TempDir, Arc<crate::state::AppState>, String) {
    let data = tempfile::tempdir().unwrap();
    let state = crate::auth::middleware::tests::test_state(data.path());
    let id = uuid::Uuid::new_v4().to_string();
    state
        .db
        .create_folder(crate::db::models::NewFolder {
            id: id.clone(),
            name: "f".into(),
            path: dir.to_string_lossy().into_owned(),
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await
        .unwrap();
    (data, state, id)
}

#[tokio::test]
async fn folder_files_concurrent_snapshots_run_one_scan() {
    let dir = tempfile::tempdir().unwrap();
    fake_repo(dir.path(), "main");
    let (_data, state, id) = state_with_folder(dir.path()).await;
    let (a, b) = tokio::join!(
        discovery::snapshot(&state, &id),
        discovery::snapshot(&state, &id)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(Arc::ptr_eq(&a, &b));
    assert!(a.root_is_repo);
    assert_eq!(discovery::scan_count(&id), 1);
    discovery::invalidate(&id);
    discovery::snapshot(&state, &id).await.unwrap();
    assert_eq!(discovery::scan_count(&id), 2);
}

#[tokio::test]
async fn folder_files_git_dirs_refuses_foreign_pointers() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().canonicalize().unwrap().join("folder");
    let outside = tmp.path().canonicalize().unwrap().join("outside");
    let (a, b) = (folder.join("a"), folder.join("b"));
    fake_repo(&a, "main");
    fake_repo(&b, "main");
    let wt = folder.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    register_worktree(&a, "wt", &wt, "feature");
    std::fs::create_dir_all(b.join(".git/worktrees/wt")).unwrap();
    std::fs::create_dir_all(outside.join(".git/worktrees/wt")).unwrap();

    let (_data, state, id) = state_with_folder(&folder).await;
    let main = discovery::validate_tree(&state, &id, "a").await.unwrap();
    let g = discovery::git_dirs(&main).expect("main checkout has git dirs");
    assert_eq!(g.tree_git_dir.meta().ino, g.main_git_dir.meta().ino);

    let linked = discovery::validate_tree(&state, &id, "wt").await.unwrap();
    assert!(linked.git_eligible());
    let g = discovery::git_dirs(&linked).expect("registered worktree has git dirs");
    let own = std::fs::metadata(a.join(".git/worktrees/wt")).unwrap();
    assert_eq!(
        g.tree_git_dir.meta().ino,
        std::os::unix::fs::MetadataExt::ino(&own)
    );

    for target in [
        b.join(".git/worktrees/wt"),
        outside.join(".git/worktrees/wt"),
    ] {
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", target.display())).unwrap();
        assert!(
            discovery::git_dirs(&linked).is_none(),
            "must refuse {}",
            target.display()
        );
    }
    // A plain (non-repo) folder root never has git dirs.
    let plain = tempfile::tempdir().unwrap();
    let (_d2, state2, id2) = state_with_folder(plain.path()).await;
    let root = discovery::validate_tree(&state2, &id2, "").await.unwrap();
    assert!(!root.git_eligible());
    assert!(discovery::git_dirs(&root).is_none());
    // An unknown tree is invalid.
    assert_eq!(
        discovery::validate_tree(&state, &id, "nope").await.err(),
        Some(FilesError::InvalidTree)
    );
}

// ── Zip ─────────────────────────────────────────────────────────────────

fn write_zip(path: &Path) {
    use std::io::Write;
    let file = std::fs::File::create(path).unwrap();
    let mut zw = zip::ZipWriter::new(file);
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zw.add_directory("docs/", opts).unwrap();
    zw.start_file("docs/a.txt", opts).unwrap();
    zw.write_all(b"hello").unwrap();
    zw.start_file("b.bin", opts).unwrap();
    zw.write_all(&[0u8; 100]).unwrap();
    zw.finish().unwrap();
}

/// Offset of the end-of-central-directory record.
fn eocd_offset(bytes: &[u8]) -> usize {
    (0..=bytes.len() - 22)
        .rev()
        .find(|&i| bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .unwrap()
}

#[test]
fn folder_files_zip_lists_entries() {
    let dir = tempfile::tempdir().unwrap();
    write_zip(&dir.path().join("a.zip"));
    let t = plain_tree(dir.path());
    let r = listing::archive(&t, "a.zip").unwrap();
    assert_eq!(r.note, None);
    assert!(!r.truncated);
    let names: Vec<_> = r
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.dir, e.size))
        .collect();
    assert_eq!(
        names,
        vec![
            ("docs/", true, 0),
            ("docs/a.txt", false, 5),
            ("b.bin", false, 100)
        ]
    );
}

#[test]
fn folder_files_zip_unsupported_shapes_get_the_note() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.zip");
    write_zip(&good);
    let bytes = std::fs::read(&good).unwrap();
    let e = eocd_offset(&bytes);

    // Central directory declared larger than 8 MiB.
    let mut big = bytes.clone();
    big[e + 12..e + 16].copy_from_slice(&(9u32 * 1024 * 1024).to_le_bytes());
    std::fs::write(dir.path().join("big.zip"), &big).unwrap();
    // ZIP64 marker in the entry count.
    let mut z64 = bytes.clone();
    z64[e + 8..e + 10].copy_from_slice(&0xFFFFu16.to_le_bytes());
    z64[e + 10..e + 12].copy_from_slice(&0xFFFFu16.to_le_bytes());
    std::fs::write(dir.path().join("z64.zip"), &z64).unwrap();
    // Truncated file: the end record is gone.
    std::fs::write(dir.path().join("cut.zip"), &bytes[..bytes.len() - 30]).unwrap();
    // Not a zip at all.
    std::fs::write(dir.path().join("junk.zip"), "not a zip").unwrap();

    let t = plain_tree(dir.path());
    for name in ["big.zip", "z64.zip", "cut.zip", "junk.zip"] {
        let r = listing::archive(&t, name).unwrap();
        assert!(r.entries.is_empty(), "{name}");
        assert!(r.truncated, "{name}");
        assert_eq!(r.note.as_deref(), Some(ARCHIVE_NOTE), "{name}");
    }
}
