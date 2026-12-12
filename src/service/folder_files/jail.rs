//! Path jail for the file browser: every object is reached through inert
//! handles, one path component at a time, and symlinks are never followed.
//!
//! Linux: each component is acquired with
//! `openat(parent, name, O_PATH | O_NOFOLLOW | O_CLOEXEC)`. An `O_PATH` open
//! has no side effects on devices or FIFOs and never blocks. The handle is
//! `fstat`ed: intermediate components must be directories; the final one
//! must be a regular file or a directory, or it is reported as symlink /
//! other without being opened further. Only then is a readable descriptor
//! for that same object obtained by opening `/proc/self/fd/<n>`, and its
//! device and inode are checked against the handle's. A rename between any
//! two steps can therefore never redirect a read: every step is relative to
//! a handle that already names a validated object.
//!
//! Other platforms: the types exist so the crate compiles, but nothing can
//! build them — [`FolderRoot::open`] answers [`FilesError::Unsupported`].

use std::path::{Path, PathBuf};

use super::{EntryKind, FilesError, is_reserved_name};

/// `fstat` facts about one object, captured from its handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub kind: EntryKind,
    pub size: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
    pub dev: u64,
    pub ino: u64,
}

impl Meta {
    pub fn mtime_ms(&self) -> i64 {
        (self.mtime_ns / 1_000_000) as i64
    }

    /// Opaque change detector: device, inode, size, mtime and ctime in
    /// nanoseconds. Detects change at request boundaries; does not pin bytes.
    pub fn generation(&self) -> String {
        format!(
            "{:x}-{:x}-{:x}-{}-{}",
            self.dev, self.ino, self.size, self.mtime_ns, self.ctime_ns
        )
    }
}

/// One raw directory entry: the name exactly as the file system holds it.
#[derive(Debug, Clone)]
pub struct RawEntry {
    pub name: Vec<u8>,
    pub meta: Meta,
}

/// Split a client-supplied tree-relative path into components.
///
/// `""` is the tree root. Absolute paths, `..`, `.` and NUL bytes are 400;
/// a `.git` component (ASCII case-insensitive) is 404, like a missing path,
/// so the reserved name answers exactly as if it did not exist.
pub fn parse_rel(rel: &str) -> Result<Vec<&str>, FilesError> {
    if rel.contains('\0') {
        return Err(FilesError::BadRequest("Invalid path".into()));
    }
    if rel.starts_with('/') || rel.starts_with('\\') {
        return Err(FilesError::BadRequest(
            "Absolute paths are not allowed".into(),
        ));
    }
    let parts: Vec<&str> = rel.split('/').filter(|c| !c.is_empty()).collect();
    if parts.iter().any(|c| *c == ".." || *c == ".") {
        return Err(FilesError::BadRequest(
            "Relative path segments are not allowed".into(),
        ));
    }
    if parts.iter().any(|c| is_reserved_name(c.as_bytes())) {
        return Err(FilesError::NotFound);
    }
    Ok(parts)
}

/// What a path resolved to.
pub enum Resolved {
    Dir(JailedDir),
    File(JailedFile),
    /// Not followed; nothing beyond the link itself was touched.
    Symlink(Meta),
    /// FIFO, socket, device: acquired inertly, never opened.
    Other(Meta),
}

impl Resolved {
    pub fn meta(&self) -> Meta {
        match self {
            Resolved::Dir(d) => d.meta(),
            Resolved::File(f) => f.meta(),
            Resolved::Symlink(m) | Resolved::Other(m) => *m,
        }
    }
}

/// Where a [`ValidatedTree`] came from — decides which git metadata
/// [`super::discovery::git_dirs`] may hand out for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::service::folder_files) enum TreeOrigin {
    /// The folder root of a folder that is not itself a discovered repo:
    /// git is never run for it.
    Plain,
    /// A repo's main checkout at folder-relative `repo`.
    Main { repo: String },
    /// A linked worktree of the repo at `repo`, registered as
    /// `<repo>/.git/worktrees/<name>`.
    Linked { repo: String, name: String },
}

/// Resolve `rel` under the tree's root.
pub fn resolve(tree: &ValidatedTree, rel: &str) -> Result<Resolved, FilesError> {
    tree.root().resolve(rel)
}

/// Resolve `rel` and require a directory (anything else is 404).
pub fn resolve_dir(tree: &ValidatedTree, rel: &str) -> Result<JailedDir, FilesError> {
    match resolve(tree, rel)? {
        Resolved::Dir(d) => Ok(d),
        _ => Err(FilesError::NotFound),
    }
}

/// Resolve `rel` and require a regular file (anything else is 404).
pub fn resolve_file(tree: &ValidatedTree, rel: &str) -> Result<JailedFile, FilesError> {
    match resolve(tree, rel)? {
        Resolved::File(f) => Ok(f),
        _ => Err(FilesError::NotFound),
    }
}

/// Test seams: called before each component is acquired and between
/// "acquire handle" and "reopen for reading", so tests can swap paths at
/// exactly those moments. Thread-local; resolution runs on the caller's
/// thread.
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::RefCell;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Point {
        BeforeComponent { index: usize, name: String },
        BeforeReopen,
    }

    type Hook = Box<dyn FnMut(&Point)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            HOOK.with(|h| *h.borrow_mut() = None);
        }
    }

    pub fn set(f: impl FnMut(&Point) + 'static) -> Guard {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
        Guard
    }

    pub(super) fn hit(p: Point) {
        HOOK.with(|h| {
            if let Some(f) = h.borrow_mut().as_mut() {
                f(&p);
            }
        });
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
    use std::sync::Arc;

    fn last_err() -> io::Error {
        io::Error::last_os_error()
    }

    // `as` casts: `dev_t` / `ino_t` / `time_t` widths differ across targets.
    #[allow(clippy::unnecessary_cast)]
    pub(super) fn meta_from_stat(st: &libc::stat) -> Meta {
        let kind = match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => EntryKind::File,
            libc::S_IFDIR => EntryKind::Dir,
            libc::S_IFLNK => EntryKind::Symlink,
            _ => EntryKind::Other,
        };
        Meta {
            kind,
            size: if kind == EntryKind::File {
                st.st_size as u64
            } else {
                0
            },
            mtime_ns: st.st_mtime as i128 * 1_000_000_000 + st.st_mtime_nsec as i128,
            ctime_ns: st.st_ctime as i128 * 1_000_000_000 + st.st_ctime_nsec as i128,
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
        }
    }

    fn meta_from_std(m: &std::fs::Metadata) -> Meta {
        use std::os::unix::fs::MetadataExt;
        let ft = m.file_type();
        let kind = if ft.is_symlink() {
            EntryKind::Symlink
        } else if ft.is_dir() {
            EntryKind::Dir
        } else if ft.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        Meta {
            kind,
            size: if kind == EntryKind::File { m.size() } else { 0 },
            mtime_ns: m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128,
            ctime_ns: m.ctime() as i128 * 1_000_000_000 + m.ctime_nsec() as i128,
            dev: m.dev(),
            ino: m.ino(),
        }
    }

    fn fstat(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
        // SAFETY: `st` is a plain C struct fully written by a successful
        // `fstat`; `fd` is a live descriptor for the call's duration.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } < 0 {
            return Err(last_err());
        }
        Ok(st)
    }

    /// `openat(dir, name, O_PATH | O_NOFOLLOW | O_CLOEXEC)`: an inert
    /// handle on exactly the entry `name` of `dir` — the link itself when
    /// it is a symlink, never its target.
    fn open_inert(dir: BorrowedFd<'_>, name: &[u8]) -> io::Result<OwnedFd> {
        if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let c = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: valid C string and descriptor; the result is checked.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                c.as_ptr(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(last_err());
        }
        // SAFETY: `fd` is a fresh descriptor we exclusively own.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn proc_path(fd: BorrowedFd<'_>) -> String {
        format!("/proc/self/fd/{}", fd.as_raw_fd())
    }

    /// Readable descriptor for the very object `handle` names, via its
    /// `/proc/self/fd` magic link, checked to be the same device + inode.
    fn reopen(handle: BorrowedFd<'_>, flags: libc::c_int, want: &Meta) -> io::Result<OwnedFd> {
        let c = CString::new(proc_path(handle)).expect("no NUL in a proc path");
        // SAFETY: valid C string; the result is checked.
        let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC | libc::O_NOCTTY) };
        if fd < 0 {
            return Err(last_err());
        }
        // SAFETY: fresh descriptor we exclusively own.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let got = meta_from_stat(&fstat(fd.as_fd())?);
        if got.dev != want.dev || got.ino != want.ino {
            return Err(io::Error::other("object identity changed on reopen"));
        }
        Ok(fd)
    }

    fn resolve_err(e: io::Error) -> FilesError {
        match e.kind() {
            io::ErrorKind::InvalidInput => FilesError::BadRequest("Invalid path".into()),
            _ => FilesError::NotFound,
        }
    }

    /// Registered folder root, acquired per request: the registered path is
    /// canonicalized (symlinks in it are allowed — the admin registered it)
    /// and opened `O_PATH | O_DIRECTORY`.
    pub struct FolderRoot {
        dir: JailedDir,
        path: PathBuf,
    }

    impl FolderRoot {
        pub fn open(registered: &Path) -> Result<Self, FilesError> {
            let path = std::fs::canonicalize(registered).map_err(|_| FilesError::NotFound)?;
            let c = CString::new(path.as_os_str().as_encoded_bytes())
                .map_err(|_| FilesError::NotFound)?;
            // SAFETY: valid C string; the result is checked.
            let fd = unsafe {
                libc::open(
                    c.as_ptr(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(FilesError::NotFound);
            }
            // SAFETY: fresh descriptor we exclusively own.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let meta = meta_from_stat(&fstat(fd.as_fd()).map_err(|_| FilesError::NotFound)?);
            if meta.kind != EntryKind::Dir {
                return Err(FilesError::NotFound);
            }
            Ok(Self {
                dir: JailedDir {
                    fd: Arc::new(fd),
                    meta,
                },
                path,
            })
        }

        /// Canonical absolute path of the folder root (display / git cwd
        /// only — never reopened by name for reads).
        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn dir(&self) -> &JailedDir {
            &self.dir
        }
    }

    // Proof token: the bearer holds an inert handle on the root of a tree
    // that discovery listed as `inside` the folder (or the folder root for
    // `""`), acquired through this jail. Built only by
    // `discovery::validate_tree`. See docs/agent-guides/engineering.md.
    #[derive(Clone)]
    pub struct ValidatedTree {
        pub(super) folder_id: String,
        pub(super) rel: String,
        pub(super) abs: PathBuf,
        pub(super) folder_abs: PathBuf,
        pub(super) folder: JailedDir,
        pub(super) root: JailedDir,
        pub(super) origin: TreeOrigin,
    }

    impl ValidatedTree {
        /// Only `discovery` calls this, after checking `rel` against its
        /// snapshot and resolving `root` through the jail from `folder`.
        pub(in crate::service::folder_files) fn from_discovery(
            folder_id: &str,
            folder: &FolderRoot,
            rel: &str,
            root: JailedDir,
            origin: TreeOrigin,
        ) -> Self {
            let abs = if rel.is_empty() {
                folder.path().to_path_buf()
            } else {
                folder.path().join(rel)
            };
            Self {
                folder_id: folder_id.to_string(),
                rel: rel.to_string(),
                abs,
                folder_abs: folder.path().to_path_buf(),
                folder: folder.dir().clone(),
                root,
                origin,
            }
        }

        pub fn folder_id(&self) -> &str {
            &self.folder_id
        }

        /// Folder-relative tree path; `""` is the folder root.
        pub fn rel(&self) -> &str {
            &self.rel
        }

        /// Absolute path of the tree (git working directory, card 2).
        pub fn abs_path(&self) -> &Path {
            &self.abs
        }

        /// True when discovery found this tree as a checkout of a repo
        /// inside the folder — the only trees git may run in.
        pub fn git_eligible(&self) -> bool {
            self.origin != TreeOrigin::Plain
        }

        pub fn root(&self) -> &JailedDir {
            &self.root
        }

        /// Canonical absolute folder root path.
        pub(in crate::service::folder_files) fn folder_path(&self) -> &Path {
            &self.folder_abs
        }
        pub(in crate::service::folder_files) fn folder_dir(&self) -> &JailedDir {
            &self.folder
        }

        pub(in crate::service::folder_files) fn origin(&self) -> &TreeOrigin {
            &self.origin
        }
    }

    // Proof token: the bearer holds an inert `O_PATH` handle on a directory
    // reached from a validated root one component at a time, never through
    // a symlink. Built only by this resolver.
    #[derive(Clone)]
    pub struct JailedDir {
        fd: Arc<OwnedFd>,
        meta: Meta,
    }

    impl JailedDir {
        pub fn meta(&self) -> Meta {
            self.meta
        }

        /// The inert handle (inotify watches attach to its
        /// `/proc/self/fd/<n>`, card 3).
        pub fn as_fd(&self) -> BorrowedFd<'_> {
            self.fd.as_fd()
        }

        /// Path naming this handle's object through `/proc/self/fd`.
        pub fn proc_path(&self) -> PathBuf {
            PathBuf::from(proc_path(self.fd.as_fd()))
        }

        /// Resolve a tree-relative path below this directory.
        pub fn resolve(&self, rel: &str) -> Result<Resolved, FilesError> {
            let parts = parse_rel(rel)?;
            self.walk(&parts.iter().map(|p| p.as_bytes()).collect::<Vec<_>>())
        }

        /// One entry of this directory by raw name. The reserved `.git` is
        /// 404 here too.
        pub fn child(&self, name: &[u8]) -> Result<Resolved, FilesError> {
            if is_reserved_name(name) {
                return Err(FilesError::NotFound);
            }
            self.walk(&[name])
        }

        /// Private capability of `discovery`: like [`Self::child`] but
        /// allowed to name `.git` (git metadata reads). Never reachable
        /// from a route.
        pub(in crate::service::folder_files) fn git_child(
            &self,
            name: &[u8],
        ) -> Result<Resolved, FilesError> {
            self.walk(&[name])
        }

        fn walk(&self, parts: &[&[u8]]) -> Result<Resolved, FilesError> {
            if parts.is_empty() {
                return Ok(Resolved::Dir(self.clone()));
            }
            let mut cur: Arc<OwnedFd> = self.fd.clone();
            let last = parts.len() - 1;
            for (i, name) in parts.iter().enumerate() {
                #[cfg(test)]
                seam::hit(seam::Point::BeforeComponent {
                    index: i,
                    name: String::from_utf8_lossy(name).into_owned(),
                });
                let fd = open_inert(cur.as_fd(), name).map_err(resolve_err)?;
                let meta = meta_from_stat(&fstat(fd.as_fd()).map_err(resolve_err)?);
                if i < last {
                    if meta.kind != EntryKind::Dir {
                        return Err(FilesError::NotFound);
                    }
                    cur = Arc::new(fd);
                    continue;
                }
                return match meta.kind {
                    EntryKind::Dir => Ok(Resolved::Dir(JailedDir {
                        fd: Arc::new(fd),
                        meta,
                    })),
                    EntryKind::File => JailedFile::from_handle(fd, meta).map(Resolved::File),
                    EntryKind::Symlink => Ok(Resolved::Symlink(meta)),
                    EntryKind::Other => Ok(Resolved::Other(meta)),
                };
            }
            unreachable!("loop returns on the last component")
        }

        /// Read up to `max` entries (the reserved `.git` is omitted and not
        /// counted). Returns the entries and whether more were left. Entry
        /// facts come from `fstatat(dir, name, AT_SYMLINK_NOFOLLOW)` on the
        /// opened directory, so they describe exactly the listed entry.
        pub fn read_entries(&self, max: usize) -> Result<(Vec<RawEntry>, bool), FilesError> {
            use std::os::unix::ffi::OsStrExt;
            let readable = reopen(
                self.fd.as_fd(),
                libc::O_RDONLY | libc::O_DIRECTORY,
                &self.meta,
            )
            .map_err(|_| FilesError::NotFound)?;
            // `read_dir` on the readable descriptor's magic link opens the
            // same directory object again (not a path lookup in the folder).
            let rd = std::fs::read_dir(proc_path(readable.as_fd()))
                .map_err(|e| FilesError::Internal(e.to_string()))?;
            let mut out = Vec::new();
            let mut more = false;
            for entry in rd {
                let Ok(entry) = entry else { continue };
                let name = entry.file_name().as_bytes().to_vec();
                if is_reserved_name(&name) {
                    continue;
                }
                if out.len() >= max {
                    more = true;
                    break;
                }
                // Vanished between readdir and stat: skip it.
                let Ok(m) = entry.metadata() else { continue };
                out.push(RawEntry {
                    name,
                    meta: meta_from_std(&m),
                });
            }
            Ok((out, more))
        }
    }

    // Proof token: the bearer holds a read-only descriptor on a regular file
    // reached through this jail (inert handle first, type checked, then
    // reopened via /proc/self/fd and identity-checked). Built only by this
    // resolver.
    pub struct JailedFile {
        file: std::fs::File,
        meta: Meta,
    }

    impl JailedFile {
        fn from_handle(handle: OwnedFd, meta: Meta) -> Result<Self, FilesError> {
            #[cfg(test)]
            seam::hit(seam::Point::BeforeReopen);
            let fd =
                reopen(handle.as_fd(), libc::O_RDONLY, &meta).map_err(|_| FilesError::NotFound)?;
            let file = std::fs::File::from(fd);
            // Fresh facts from the readable descriptor itself.
            let meta = meta_from_stat(
                &fstat(file.as_fd()).map_err(|e| FilesError::Internal(e.to_string()))?,
            );
            if meta.kind != EntryKind::File {
                return Err(FilesError::NotFound);
            }
            Ok(Self { file, meta })
        }

        pub fn meta(&self) -> Meta {
            self.meta
        }

        pub fn generation(&self) -> String {
            self.meta.generation()
        }

        /// Current generation, re-read from the descriptor.
        pub fn current_generation(&self) -> Result<String, FilesError> {
            fstat(self.file.as_fd())
                .map(|st| meta_from_stat(&st).generation())
                .map_err(|e| FilesError::Internal(e.to_string()))
        }

        /// Fill `buf` from `offset` as far as the file allows; returns the
        /// number of bytes read (short only at end of file).
        pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, FilesError> {
            use std::os::unix::fs::FileExt;
            let mut done = 0;
            while done < buf.len() {
                match self.file.read_at(&mut buf[done..], offset + done as u64) {
                    Ok(0) => break,
                    Ok(n) => done += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(FilesError::Internal(e.to_string())),
                }
            }
            Ok(done)
        }

        /// Up to `max` bytes from the start.
        pub fn read_prefix(&self, max: usize) -> Result<Vec<u8>, FilesError> {
            let len = (self.meta.size as usize).min(max);
            let mut buf = vec![0u8; len];
            let n = self.read_at(0, &mut buf)?;
            buf.truncate(n);
            Ok(buf)
        }

        pub fn file(&self) -> &std::fs::File {
            &self.file
        }

        pub fn into_file(self) -> std::fs::File {
            self.file
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::*;
    use std::convert::Infallible;

    pub struct FolderRoot {
        never: Infallible,
    }

    impl FolderRoot {
        pub fn open(_registered: &Path) -> Result<Self, FilesError> {
            Err(FilesError::Unsupported)
        }
        pub fn path(&self) -> &Path {
            match self.never {}
        }
        pub fn dir(&self) -> &JailedDir {
            match self.never {}
        }
    }

    // Proof token: never constructible on this platform.
    #[derive(Clone)]
    pub struct ValidatedTree {
        never: Infallible,
    }

    impl ValidatedTree {
        pub(in crate::service::folder_files) fn from_discovery(
            _folder_id: &str,
            folder: &FolderRoot,
            _rel: &str,
            _root: JailedDir,
            _origin: TreeOrigin,
        ) -> Self {
            match folder.never {}
        }
        pub fn folder_id(&self) -> &str {
            match self.never {}
        }
        pub fn rel(&self) -> &str {
            match self.never {}
        }
        pub fn abs_path(&self) -> &Path {
            match self.never {}
        }
        pub fn git_eligible(&self) -> bool {
            match self.never {}
        }
        pub fn root(&self) -> &JailedDir {
            match self.never {}
        }
        pub(in crate::service::folder_files) fn folder_path(&self) -> &Path {
            match self.never {}
        }
        pub(in crate::service::folder_files) fn folder_dir(&self) -> &JailedDir {
            match self.never {}
        }
        pub(in crate::service::folder_files) fn origin(&self) -> &TreeOrigin {
            match self.never {}
        }
    }

    // Proof token: never constructible on this platform.
    #[derive(Clone)]
    pub struct JailedDir {
        never: Infallible,
    }

    impl JailedDir {
        pub fn meta(&self) -> Meta {
            match self.never {}
        }
        pub fn proc_path(&self) -> PathBuf {
            match self.never {}
        }
        pub fn resolve(&self, _rel: &str) -> Result<Resolved, FilesError> {
            match self.never {}
        }
        pub fn child(&self, _name: &[u8]) -> Result<Resolved, FilesError> {
            match self.never {}
        }
        pub(in crate::service::folder_files) fn git_child(
            &self,
            _name: &[u8],
        ) -> Result<Resolved, FilesError> {
            match self.never {}
        }
        pub fn read_entries(&self, _max: usize) -> Result<(Vec<RawEntry>, bool), FilesError> {
            match self.never {}
        }
    }

    // Proof token: never constructible on this platform.
    pub struct JailedFile {
        never: Infallible,
    }

    impl JailedFile {
        pub fn meta(&self) -> Meta {
            match self.never {}
        }
        pub fn generation(&self) -> String {
            match self.never {}
        }
        pub fn current_generation(&self) -> Result<String, FilesError> {
            match self.never {}
        }
        pub fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<usize, FilesError> {
            match self.never {}
        }
        pub fn read_prefix(&self, _max: usize) -> Result<Vec<u8>, FilesError> {
            match self.never {}
        }
        pub fn file(&self) -> &std::fs::File {
            match self.never {}
        }
        pub fn into_file(self) -> std::fs::File {
            match self.never {}
        }
    }
}

pub use imp::{FolderRoot, JailedDir, JailedFile, ValidatedTree};
