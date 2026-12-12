//! Read-only file browser over a registered folder (`/folders/<id>/files`).
//!
//! Plan: `design/file-browser/BUILD-PLAN.md`. The protected boundary is the
//! registered folder; anything able to write inside it may plant symlinks,
//! special files, odd names and git configuration, and may rename things
//! while a request runs. So:
//!
//! - every object is reached through [`jail`] — inert `O_PATH` handles, one
//!   component at a time, symlinks never followed (Linux only; other targets
//!   answer 501);
//! - a request names a tree that [`discovery`] found inside the folder (or
//!   `""`, the folder root) — see [`jail::ValidatedTree`];
//! - a path component equal to `.git` (ASCII case-insensitive) is reserved:
//!   omitted from listings and answered with 404.
//!
//! Module map: [`jail`] (handles + proof tokens), [`discovery`] (repos and
//! worktrees, cached per folder), [`listing`] (list / stat / text / hex /
//! archive / search), [`grants`] (opaque media links for `<img>`/`<video>`),
//! [`git`] (status markers, card 2), [`watch`] (live updates, card 3).

pub mod discovery;
pub mod git;
pub mod grants;
pub mod jail;
pub mod listing;
pub mod watch;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

/// Every failure a file-browser route can answer with. Maps to the HTTP
/// codes of the plan's API contract; the JSON body is `{error, code}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesError {
    /// 400 — malformed input, including limits out of range.
    BadRequest(String),
    /// 403 — not an admin, or an unknown / expired / ended media grant.
    Forbidden(String),
    /// 404 `invalid_tree` — the tree is not one discovery found.
    InvalidTree,
    /// 404 `not_found` — a missing, reserved (`.git`) or not-followed path.
    NotFound,
    /// 409 — the file's generation differs from the one the client holds.
    Changed,
    /// 415 — the file is not text.
    NotText,
    /// 501 — the platform has no jail implementation yet.
    Unsupported,
    /// 500 — an unexpected I/O failure on an already-validated object.
    Internal(String),
}

/// Shown verbatim by the page on non-Linux servers.
pub const UNSUPPORTED_MESSAGE: &str = "The file browser is not available on this platform yet";

impl FilesError {
    pub fn status(&self) -> StatusCode {
        match self {
            FilesError::BadRequest(_) => StatusCode::BAD_REQUEST,
            FilesError::Forbidden(_) => StatusCode::FORBIDDEN,
            FilesError::InvalidTree | FilesError::NotFound => StatusCode::NOT_FOUND,
            FilesError::Changed => StatusCode::CONFLICT,
            FilesError::NotText => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            FilesError::Unsupported => StatusCode::NOT_IMPLEMENTED,
            FilesError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Machine-readable code; clients tell a vanished worktree
    /// (`invalid_tree`) from a vanished directory (`not_found`) by it.
    pub fn code(&self) -> &'static str {
        match self {
            FilesError::BadRequest(_) => "bad_request",
            FilesError::Forbidden(_) => "forbidden",
            FilesError::InvalidTree => "invalid_tree",
            FilesError::NotFound => "not_found",
            FilesError::Changed => "changed",
            FilesError::NotText => "not_text",
            FilesError::Unsupported => "unsupported_platform",
            FilesError::Internal(_) => "internal",
        }
    }

    pub fn message(&self) -> String {
        match self {
            FilesError::BadRequest(m) | FilesError::Forbidden(m) | FilesError::Internal(m) => {
                m.clone()
            }
            FilesError::InvalidTree => "That worktree is not available".into(),
            FilesError::NotFound => "Not found".into(),
            FilesError::Changed => "The file changed".into(),
            FilesError::NotText => "The file is not text".into(),
            FilesError::Unsupported => UNSUPPORTED_MESSAGE.into(),
        }
    }
}

impl std::fmt::Display for FilesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for FilesError {}

impl IntoResponse for FilesError {
    fn into_response(self) -> Response {
        (
            self.status(),
            Json(serde_json::json!({ "error": self.message(), "code": self.code() })),
        )
            .into_response()
    }
}

/// What a directory entry is. Only `File` and `Dir` are ever opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Dir,
    /// Listed with a "Link, not followed" note; never entered or opened.
    Symlink,
    /// FIFOs, sockets, devices: listed, never opened.
    Other,
}

/// Git status of one entry (card 2 fills these in). Directories only ever
/// carry `Changed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GitMark {
    Modified,
    Added,
    Untracked,
    Renamed,
    Conflicted,
    Changed,
}

/// Result of [`git::status_for`], keyed by tree-relative path.
#[derive(Debug, Clone)]
pub enum GitStatusView {
    Unavailable { reason: String },
    TooMany,
    Markers(std::sync::Arc<std::collections::HashMap<String, GitMark>>),
}

/// Content class of a file. `class_hint` comes from the extension alone;
/// `stat.class` is authoritative (it also looks at the bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileClass {
    Image,
    Code,
    Markdown,
    Csv,
    Text,
    Pdf,
    Video,
    Audio,
    Archive,
    Binary,
}

/// One row of a listing. `key` is stable across refetches and collision
/// free: `"u:" + name` for a UTF-8 name, `"b:" + hex(raw bytes)` otherwise
/// (then `unsupported: true` and `name` is a lossy display form).
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub name: String,
    pub key: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime_ms: i64,
    pub hidden: bool,
    /// From the extension; `null` for anything that is not a file.
    pub class_hint: Option<FileClass>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unsupported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<GitMark>,
}

/// True when `name` is the reserved `.git` (ASCII case-insensitive).
pub fn is_reserved_name(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b".git")
}

/// Stable, collision-free row key for raw name bytes.
pub fn entry_key(name: &[u8]) -> String {
    match std::str::from_utf8(name) {
        Ok(s) => format!("u:{s}"),
        Err(_) => format!("b:{}", hex::encode(name)),
    }
}

/// Class from the file name's extension alone.
pub fn class_hint(name: &str) -> FileClass {
    let lower = name.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    match base {
        "makefile" | "dockerfile" | "justfile" | "rakefile" | "gemfile" | "procfile"
        | "cmakelists.txt" => return FileClass::Code,
        "license" | "readme" | "changelog" | "authors" | "notice" | "copying" => {
            return FileClass::Text;
        }
        _ => {}
    }
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return FileClass::Binary;
    };
    if stem.is_empty() {
        // Dot-files such as `.gitignore`, `.env`: configuration text.
        return FileClass::Text;
    }
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" | "avif" => {
            FileClass::Image
        }
        "mp4" | "webm" | "mov" | "m4v" | "ogv" | "mkv" => FileClass::Video,
        "mp3" | "wav" | "ogg" | "oga" | "opus" | "flac" | "m4a" | "aac" | "weba" => {
            FileClass::Audio
        }
        "pdf" => FileClass::Pdf,
        "zip" | "jar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" => {
            FileClass::Archive
        }
        "md" | "markdown" | "mdx" => FileClass::Markdown,
        "csv" | "tsv" => FileClass::Csv,
        "txt" | "log" | "rst" | "text" | "out" | "lock" => FileClass::Text,
        "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "java" | "kt"
        | "kts" | "c" | "h" | "cc" | "cpp" | "hpp" | "cxx" | "cs" | "rb" | "php" | "sh"
        | "bash" | "zsh" | "fish" | "ps1" | "toml" | "yaml" | "yml" | "json" | "jsonl" | "html"
        | "htm" | "css" | "scss" | "less" | "sql" | "swift" | "lua" | "pl" | "r" | "scala"
        | "vue" | "svelte" | "xml" | "ini" | "cfg" | "conf" | "gradle" | "proto" | "graphql"
        | "tf" | "nix" | "dart" | "ex" | "exs" | "erl" | "hs" | "ml" | "clj" | "zig" | "env"
        | "mk" | "cmake" | "dockerfile" | "patch" | "diff" => FileClass::Code,
        _ => FileClass::Binary,
    }
}

/// Authoritative class: media kinds keep their extension class; text kinds
/// fall back to `Binary` when the bytes are not text; an unknown extension
/// is `Text` when the bytes are.
pub fn authoritative_class(name: &str, is_text: bool) -> FileClass {
    match class_hint(name) {
        c @ (FileClass::Image
        | FileClass::Video
        | FileClass::Audio
        | FileClass::Pdf
        | FileClass::Archive) => c,
        c @ (FileClass::Code | FileClass::Markdown | FileClass::Csv | FileClass::Text) => {
            if is_text { c } else { FileClass::Binary }
        }
        FileClass::Binary => {
            if is_text {
                FileClass::Text
            } else {
                FileClass::Binary
            }
        }
    }
}

/// `stat.text`: the sample holds no NUL byte and is valid UTF-8 once an
/// incomplete character at the very end of the sample is ignored.
pub fn sniff_text(sample: &[u8]) -> bool {
    if sample.contains(&0) {
        return false;
    }
    match std::str::from_utf8(sample) {
        Ok(_) => true,
        // `error_len() == None`: the input ended inside a character.
        Err(e) => e.error_len().is_none(),
    }
}

#[cfg(test)]
mod tests;
