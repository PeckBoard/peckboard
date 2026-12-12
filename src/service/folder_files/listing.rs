//! Directory listing, stat, text windows, hex pages, zip listings and name
//! search — all over [`super::jail`] handles. Everything here except
//! [`list`] is blocking; routes run it on `spawn_blocking`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

use super::jail::{JailedDir, JailedFile, Meta, RawEntry, Resolved, ValidatedTree};
use super::{
    Entry, EntryKind, FileClass, FilesError, GitStatusView, authoritative_class, class_hint,
    entry_key, sniff_text,
};
use crate::state::AppState;

pub const LIST_CAP: usize = 5_000;
pub const SNIFF_BYTES: usize = 8 * 1024;
pub const TEXT_MIN_LIMIT: usize = 1024;
pub const TEXT_MAX_LIMIT: usize = 1024 * 1024;
pub const HEX_MAX_LIMIT: usize = 64 * 1024;
pub const ARCHIVE_CAP: usize = 5_000;
pub const ARCHIVE_MAX_FILE: u64 = 512 * 1024 * 1024;
pub const ARCHIVE_MAX_CD: u64 = 8 * 1024 * 1024;
pub const SEARCH_MAX_MATCHES: usize = 500;
pub const SEARCH_MAX_VISITED: usize = 20_000;
pub const SEARCH_BUDGET: Duration = Duration::from_secs(3);
pub const GIT_WAIT: Duration = Duration::from_secs(3);
pub const ARCHIVE_NOTE: &str = "Archive too large or unsupported to list";

/// Build a listing row from a raw entry. `git` is filled in by the caller.
pub fn entry_from_raw(name: &[u8], meta: &Meta) -> Entry {
    let utf8 = std::str::from_utf8(name).ok();
    let display = String::from_utf8_lossy(name).into_owned();
    Entry {
        key: entry_key(name),
        kind: meta.kind,
        size: meta.size,
        mtime_ms: meta.mtime_ms(),
        hidden: name.first() == Some(&b'.'),
        class_hint: (meta.kind == EntryKind::File).then(|| class_hint(&display)),
        unsupported: utf8.is_none(),
        git: None,
        name: display,
    }
}

fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        let dir = |e: &Entry| e.kind != EntryKind::Dir;
        dir(a)
            .cmp(&dir(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.key.cmp(&b.key))
    });
}

/// Normalized tree-relative directory path (`""` for the root) — the
/// prefix of every git-marker key below it.
fn norm_dir(path: &str) -> String {
    path.split('/')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

// ── list ────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct ListResponse {
    pub entries: Vec<Entry>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_note: Option<String>,
}

/// Blocking part of `list`: one directory, not recursive, capped.
pub fn read_dir_entries(
    tree: &ValidatedTree,
    path: &str,
) -> Result<(Vec<Entry>, bool), FilesError> {
    let dir = super::jail::resolve_dir(tree, path)?;
    let (raw, more) = dir.read_entries(LIST_CAP)?;
    let mut entries: Vec<Entry> = raw
        .iter()
        .map(|r: &RawEntry| entry_from_raw(&r.name, &r.meta))
        .collect();
    sort_entries(&mut entries);
    Ok((entries, more))
}

/// `GET .../list`: the directory's entries plus git markers. Git status is
/// awaited for at most 3 s; on timeout the listing answers without markers
/// and `git_note: "Git status is still loading"`.
pub async fn list(
    state: &AppState,
    tree: &ValidatedTree,
    path: &str,
) -> Result<ListResponse, FilesError> {
    let (t, p) = (tree.clone(), path.to_string());
    let read = tokio::task::spawn_blocking(move || read_dir_entries(&t, &p));
    let status = tokio::time::timeout(
        GIT_WAIT,
        super::git::status_for(state, tree.folder_id(), tree),
    );
    let (read, status) = tokio::join!(read, status);
    let (mut entries, truncated) = read.map_err(|e| FilesError::Internal(e.to_string()))??;
    let git_note = match status {
        Err(_) => Some("Git status is still loading".to_string()),
        Ok(GitStatusView::TooMany) => Some("Too many changes to mark".to_string()),
        Ok(GitStatusView::Unavailable { .. }) => None,
        Ok(GitStatusView::Markers(markers)) => {
            let dir = norm_dir(path);
            for e in entries.iter_mut().filter(|e| !e.unsupported) {
                let key = if dir.is_empty() {
                    e.name.clone()
                } else {
                    format!("{dir}/{}", e.name)
                };
                e.git = markers.get(&key).copied();
            }
            None
        }
    };
    Ok(ListResponse {
        entries,
        truncated,
        git_note,
    })
}

// ── stat ────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct StatResponse {
    pub entry: Entry,
    pub mime: String,
    /// Authoritative class; `null` for a directory.
    pub class: Option<FileClass>,
    pub text: bool,
    pub generation: String,
}

fn last_name(path: &str) -> &str {
    path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("")
}

fn sniff(file: &JailedFile) -> Result<bool, FilesError> {
    Ok(sniff_text(&file.read_prefix(SNIFF_BYTES)?))
}

/// `GET .../stat`: one entry with its authoritative type. Symlinks and
/// special files are not followed or opened: 404.
pub fn stat(tree: &ValidatedTree, path: &str) -> Result<StatResponse, FilesError> {
    let name = last_name(path).to_string();
    match super::jail::resolve(tree, path)? {
        Resolved::Dir(d) => {
            let meta = d.meta();
            Ok(StatResponse {
                entry: entry_from_raw(name.as_bytes(), &meta),
                mime: "inode/directory".into(),
                class: None,
                text: false,
                generation: meta.generation(),
            })
        }
        Resolved::File(f) => {
            let meta = f.meta();
            let text = sniff(&f)?;
            Ok(StatResponse {
                entry: entry_from_raw(name.as_bytes(), &meta),
                mime: crate::service::shared_files::guess_mime(&name),
                class: Some(authoritative_class(&name, text)),
                text,
                generation: meta.generation(),
            })
        }
        Resolved::Symlink(_) | Resolved::Other(_) => Err(FilesError::NotFound),
    }
}

fn check_generation(file: &JailedFile, want: Option<&str>) -> Result<(), FilesError> {
    match want {
        Some(g) if !g.is_empty() && g != file.generation() => Err(FilesError::Changed),
        _ => Ok(()),
    }
}

// ── text ────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct TextResponse {
    pub text: String,
    pub offset: u64,
    pub next_offset: Option<u64>,
    pub size: u64,
    pub generation: String,
    pub lossy: bool,
}

/// One decoded window of a text file.
#[derive(Debug, PartialEq, Eq)]
pub struct Window {
    pub start: u64,
    pub end: u64,
    pub text: String,
    pub lossy: bool,
}

fn is_cont(b: u8) -> bool {
    b & 0xC0 == 0x80
}

/// Decode a window. `buf` holds the file's bytes from `offset`: at least
/// `limit + 4` of them, or everything to the end of the file.
///
/// The window starts at `offset` moved forward to the next character
/// boundary and ends at the last complete character at or before
/// `offset + limit` — except that a window always holds at least one
/// character, so a limit smaller than one character still advances.
/// Invalid bytes become U+FFFD and set `lossy`.
pub fn decode_window(buf: &[u8], offset: u64, limit: usize) -> Window {
    let skip = if offset == 0 {
        0
    } else {
        buf.iter().take(3).take_while(|b| is_cont(**b)).count()
    };
    let body = &buf[skip.min(buf.len())..];
    let start = offset + skip as u64;
    let cap = limit.min(body.len());
    let mut end = cap;
    if end < body.len() && is_cont(body[end]) {
        // The limit cuts a character: back off to its first byte.
        let mut p = end;
        while p > 0 && end - p < 3 && is_cont(body[p]) {
            p -= 1;
        }
        if !is_cont(body[p]) && p > 0 {
            end = p;
        } else if !is_cont(body[p]) {
            // Not even one character fits: take that one whole character.
            end = cap;
            while end < body.len() && end - cap < 3 && is_cont(body[end]) {
                end += 1;
            }
        }
        // Otherwise a run of stray continuation bytes: cut at the limit.
    }
    let slice = &body[..end];
    let cow = String::from_utf8_lossy(slice);
    let lossy = matches!(cow, std::borrow::Cow::Owned(_));
    Window {
        start,
        end: start + end as u64,
        text: cow.into_owned(),
        lossy,
    }
}

/// `GET .../text`: a window of a text file.
pub fn text(
    tree: &ValidatedTree,
    path: &str,
    offset: u64,
    limit: usize,
    generation: Option<&str>,
) -> Result<TextResponse, FilesError> {
    if !(TEXT_MIN_LIMIT..=TEXT_MAX_LIMIT).contains(&limit) {
        return Err(FilesError::BadRequest(format!(
            "limit must be between {TEXT_MIN_LIMIT} and {TEXT_MAX_LIMIT}"
        )));
    }
    let file = super::jail::resolve_file(tree, path)?;
    check_generation(&file, generation)?;
    if !sniff(&file)? {
        return Err(FilesError::NotText);
    }
    let size = file.meta().size;
    if offset > size {
        return Err(FilesError::BadRequest("offset is past the end".into()));
    }
    let want = ((size - offset) as usize).min(limit + 4);
    let mut buf = vec![0u8; want];
    let n = file.read_at(offset, &mut buf)?;
    buf.truncate(n);
    let w = decode_window(&buf, offset, limit);
    Ok(TextResponse {
        text: w.text,
        offset: w.start,
        next_offset: (w.end < size).then_some(w.end),
        size,
        generation: file.generation(),
        lossy: w.lossy,
    })
}

// ── hex ─────────────────────────────────────────────────────────────────

pub struct HexPage {
    pub bytes: Vec<u8>,
    pub generation: String,
    pub size: u64,
}

/// `GET .../hex`: raw bytes for the hex view.
pub fn hex(
    tree: &ValidatedTree,
    path: &str,
    offset: u64,
    limit: usize,
    generation: Option<&str>,
) -> Result<HexPage, FilesError> {
    if limit == 0 || limit > HEX_MAX_LIMIT {
        return Err(FilesError::BadRequest(format!(
            "limit must be between 1 and {HEX_MAX_LIMIT}"
        )));
    }
    let file = super::jail::resolve_file(tree, path)?;
    check_generation(&file, generation)?;
    let size = file.meta().size;
    let len = size.saturating_sub(offset).min(limit as u64) as usize;
    let mut bytes = vec![0u8; len];
    let n = file.read_at(offset, &mut bytes)?;
    bytes.truncate(n);
    Ok(HexPage {
        bytes,
        generation: file.generation(),
        size,
    })
}

// ── archive ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub compressed: u64,
    pub dir: bool,
}

#[derive(Debug, Serialize)]
pub struct ArchiveResponse {
    pub entries: Vec<ArchiveEntry>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn u16_at(b: &[u8], i: usize) -> u64 {
    u16::from_le_bytes([b[i], b[i + 1]]) as u64
}

fn u32_at(b: &[u8], i: usize) -> u64 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as u64
}

/// Accept only single-disk, non-ZIP64 archives ≤ 512 MiB whose
/// end-of-central-directory record declares ≤ 65 535 entries and a central
/// directory ≤ 8 MiB lying inside the file.
fn zip_shape_ok(file: &JailedFile) -> bool {
    const EOCD: usize = 22;
    let size = file.meta().size;
    if size > ARCHIVE_MAX_FILE || size < EOCD as u64 {
        return false;
    }
    let tail_len = size.min(EOCD as u64 + 65_535 + 20) as usize;
    let tail_start = size - tail_len as u64;
    let mut tail = vec![0u8; tail_len];
    match file.read_at(tail_start, &mut tail) {
        Ok(n) if n == tail_len => {}
        _ => return false,
    }
    // Last EOCD signature whose comment length reaches exactly the end.
    let Some(pos) = (0..=tail_len - EOCD).rev().find(|&i| {
        tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]
            && i + EOCD + u16_at(&tail, i + 20) as usize == tail_len
    }) else {
        return false;
    };
    let e = &tail[pos..];
    let (disk, cd_disk) = (u16_at(e, 4), u16_at(e, 6));
    let (on_disk, total) = (u16_at(e, 8), u16_at(e, 10));
    let (cd_size, cd_offset) = (u32_at(e, 12), u32_at(e, 16));
    if disk != 0 || cd_disk != 0 || on_disk != total {
        return false;
    }
    // 0xFFFF / 0xFFFFFFFF are ZIP64 markers.
    if total == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        return false;
    }
    // A ZIP64 end-of-central-directory locator right before the record.
    if pos >= 20 && tail[pos - 20..pos - 16] == [0x50, 0x4b, 0x06, 0x07] {
        return false;
    }
    let eocd_at = tail_start + pos as u64;
    cd_size <= ARCHIVE_MAX_CD && cd_offset.saturating_add(cd_size) <= eocd_at
}

fn zip_entries(file: &JailedFile) -> Option<(Vec<ArchiveEntry>, bool)> {
    if !zip_shape_ok(file) {
        return None;
    }
    let mut zip = zip::ZipArchive::new(file.file()).ok()?;
    let mut out = Vec::new();
    for i in 0..zip.len().min(ARCHIVE_CAP) {
        let f = zip.by_index_raw(i).ok()?;
        out.push(ArchiveEntry {
            // zip 9 reports an undecodable name as an error: show a
            // placeholder rather than refusing the whole listing.
            path: f
                .name()
                .map(|n| n.into_owned())
                .unwrap_or_else(|_| "(unreadable name)".into()),
            size: f.size(),
            compressed: f.compressed_size(),
            dir: f.is_dir(),
        });
    }
    Some((out, zip.len() > ARCHIVE_CAP))
}

/// `GET .../archive`: a zip's entry list. Entry paths are display text;
/// nothing opens or extracts them.
pub fn archive(tree: &ValidatedTree, path: &str) -> Result<ArchiveResponse, FilesError> {
    let file = super::jail::resolve_file(tree, path)?;
    Ok(match zip_entries(&file) {
        Some((entries, truncated)) => ArchiveResponse {
            entries,
            truncated,
            note: None,
        },
        None => ArchiveResponse {
            entries: Vec::new(),
            truncated: true,
            note: Some(ARCHIVE_NOTE.into()),
        },
    })
}

// ── search ──────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct SearchMatch {
    #[serde(flatten)]
    pub entry: Entry,
    /// Tree-relative path; the row identity in search results.
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct SearchResponse {
    pub matches: Vec<SearchMatch>,
    pub truncated: bool,
    pub skipped_names: usize,
}

/// `GET .../search`: name search under the whole tree. Never enters `.git`
/// or symlinks. A match is returned only when every component of its path
/// is valid UTF-8; others are counted in `skipped_names`.
pub fn search(
    tree: &ValidatedTree,
    q: &str,
    class: Option<FileClass>,
) -> Result<SearchResponse, FilesError> {
    let needle = q.trim().to_lowercase();
    if needle.is_empty() && class.is_none() {
        return Err(FilesError::BadRequest("Enter a name to search for".into()));
    }
    let deadline = Instant::now() + SEARCH_BUDGET;
    let mut queue: VecDeque<(JailedDir, String, bool)> = VecDeque::new();
    queue.push_back((tree.root().clone(), String::new(), true));
    let mut matches = Vec::new();
    let mut visited = 0usize;
    let mut skipped = 0usize;
    let mut truncated = false;
    'walk: while let Some((dir, rel, valid)) = queue.pop_front() {
        let room = SEARCH_MAX_VISITED - visited;
        let Ok((entries, more)) = dir.read_entries(room) else {
            continue;
        };
        if more {
            truncated = true;
        }
        for raw in entries {
            visited += 1;
            if Instant::now() > deadline {
                truncated = true;
                break 'walk;
            }
            let entry = entry_from_raw(&raw.name, &raw.meta);
            let name_ok = !entry.unsupported;
            let path = if rel.is_empty() {
                entry.name.clone()
            } else {
                format!("{rel}/{}", entry.name)
            };
            let hit = (needle.is_empty() || entry.name.to_lowercase().contains(&needle))
                && class.is_none_or(|c| entry.class_hint == Some(c));
            if hit {
                if valid && name_ok {
                    if matches.len() >= SEARCH_MAX_MATCHES {
                        truncated = true;
                        break 'walk;
                    }
                    matches.push(SearchMatch {
                        entry: entry.clone(),
                        path: path.clone(),
                    });
                } else {
                    skipped += 1;
                }
            }
            if raw.meta.kind == EntryKind::Dir
                && let Ok(Resolved::Dir(child)) = dir.child(&raw.name)
            {
                queue.push_back((child, path, valid && name_ok));
            }
        }
        if visited >= SEARCH_MAX_VISITED {
            truncated = truncated || !queue.is_empty();
            break;
        }
    }
    Ok(SearchResponse {
        matches,
        truncated,
        skipped_names: skipped,
    })
}
