//! OS layer: kernel change events for jailed directories.
//!
//! Linux: one inotify instance for the server. A watch is always added on
//! `/proc/self/fd/<n>` of the directory's inert jail handle, so it attaches
//! to the validated directory object itself; a later replacement of the
//! path (rename, symlink swap) cannot redirect it. Other platforms: no
//! native watches (the routes answer 501 there anyway).

use std::io;
use std::path::Path;

/// What one raw kernel event means to the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawKind {
    /// An entry of the watched directory changed.
    Change,
    /// The watch is gone or no longer names the leased path
    /// (`IN_IGNORED`, `IN_DELETE_SELF`, `IN_MOVE_SELF`).
    Lost,
    /// The kernel queue overflowed: events were dropped.
    Overflow,
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use inotify::{EventMask, Inotify, WatchMask, Watches};

    pub type NativeId = inotify::WatchDescriptor;
    pub type EventStream = inotify::EventStream<Vec<u8>>;

    /// Handle for adding and removing watches (the event stream is read
    /// by its own task).
    pub struct Native {
        watches: Watches,
    }

    impl Native {
        /// Watch the directory named by `proc_path` (`/proc/self/fd/<n>` of
        /// a jail handle). Never `IN_DONT_FOLLOW`: the magic link must be
        /// followed to reach the handle's own object.
        pub fn add(&mut self, proc_path: &Path) -> io::Result<NativeId> {
            self.watches.add(
                proc_path,
                WatchMask::CREATE
                    | WatchMask::DELETE
                    | WatchMask::MODIFY
                    | WatchMask::ATTRIB
                    | WatchMask::MOVED_FROM
                    | WatchMask::MOVED_TO
                    | WatchMask::DELETE_SELF
                    | WatchMask::MOVE_SELF
                    | WatchMask::ONLYDIR
                    | WatchMask::EXCL_UNLINK,
            )
        }

        /// Remove a watch; an already-gone watch is not an error here.
        pub fn remove(&mut self, id: NativeId) {
            let _ = self.watches.remove(id);
        }
    }

    pub fn init() -> io::Result<(Native, EventStream)> {
        let inotify = Inotify::init()?;
        let watches = inotify.watches();
        let stream = inotify.into_event_stream(vec![0u8; 64 * 1024])?;
        Ok((Native { watches }, stream))
    }

    pub fn classify(mask: EventMask) -> RawKind {
        if mask.contains(EventMask::Q_OVERFLOW) {
            RawKind::Overflow
        } else if mask
            .intersects(EventMask::IGNORED | EventMask::DELETE_SELF | EventMask::MOVE_SELF)
        {
            RawKind::Lost
        } else {
            RawKind::Change
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub struct NativeId(());

    pub struct Native;

    impl Native {
        pub fn add(&mut self, _proc_path: &Path) -> io::Result<NativeId> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        pub fn remove(&mut self, _id: NativeId) {}
    }
}

pub use imp::*;
