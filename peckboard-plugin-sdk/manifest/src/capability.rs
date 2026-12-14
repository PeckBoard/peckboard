//! The capability vocabulary a manifest requests and an operator grants.

use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

macro_rules! capabilities {
    ($($(#[$doc:meta])* $variant:ident => $name:literal,)*) => {
        /// One capability. Serialized with its manifest name (for example
        /// `"sessions-read"` or `"exec.any"`).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
        pub enum Capability {
            $($(#[$doc])* #[serde(rename = $name)] $variant,)*
        }

        impl Capability {
            /// Every capability, in declaration order.
            pub const ALL: &'static [Capability] = &[$(Capability::$variant,)*];

            /// The manifest name.
            pub const fn as_str(self) -> &'static str {
                match self { $(Capability::$variant => $name,)* }
            }
        }

        impl FromStr for Capability {
            type Err = UnknownCapability;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($name => Ok(Capability::$variant),)*
                    other => Err(UnknownCapability(other.to_string())),
                }
            }
        }
    };
}

capabilities! {
    /// Plugin key/value store.
    Store => "store",
    /// Read own settings; write settings marked `plugin_writable`.
    Settings => "settings",
    /// Read secret settings named under `secrets`.
    Secrets => "secrets",
    /// Brokered HTTP to granted hosts.
    Http => "http",
    /// Run programs named in the grant.
    Exec => "exec",
    /// Run any program.
    ExecAny => "exec.any",
    /// Pass the user's custom environment variables to programs.
    ExecUserEnv => "exec-user-env",
    /// Programs may read the whole home directory.
    ExecHomeRead => "exec-home-read",
    /// Programs get the user's real home directory in `HOME`. Reads are not
    /// widened: they stay limited to system locations, the caller's folder
    /// and granted `paths` (grant `~/.local/share/<app>` to let a program
    /// read its data there).
    ExecRealHome => "exec-real-home",
    /// Programs may run in a Peckboard folder the call names (`folder_id`):
    /// that folder becomes the working directory and is readable (not
    /// writable). Any folder the server knows, picked at run time.
    ExecFolders => "exec-folders",
    /// Programs may open network connections.
    ExecNetwork => "exec-network",
    /// Read files of the caller's folder.
    FilesRead => "files-read",
    /// Write files of the caller's folder.
    FilesWrite => "files-write",
    /// Read, write or list granted path prefixes.
    Paths => "paths",
    /// SSH to granted host patterns.
    Ssh => "ssh",
    /// Use SSH keys from the vault.
    SshKeys => "ssh-keys",
    /// Read sessions (all folders).
    SessionsRead => "sessions-read",
    /// Create sessions and change their metadata.
    SessionsWrite => "sessions-write",
    /// Interrupt, terminate, clear, re-model and message sessions.
    SessionsControl => "sessions-control",
    /// Orchestrate worker sessions.
    SessionsOrchestrate => "sessions-orchestrate",
    /// Ask and answer questions.
    Questions => "questions",
    /// List, create and update cards.
    Cards => "cards",
    /// List projects and folders.
    Projects => "projects",
    /// List models.
    Models => "models",
    /// Read browser runs.
    BrowserRuns => "browser-runs",
    /// Act as the logged-in user on authed routes.
    UserAuthority => "user-authority",
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A capability name that is not in the vocabulary.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown capability '{0}'")]
pub struct UnknownCapability(pub String);

impl Capability {
    /// Capabilities that only refine another one and are meaningless alone.
    pub fn requires(self) -> &'static [&'static [Capability]] {
        use Capability::*;
        match self {
            ExecUserEnv | ExecHomeRead | ExecRealHome | ExecFolders | ExecNetwork => {
                &[&[Exec, ExecAny]]
            }
            SshKeys => &[&[Ssh]],
            Secrets => &[&[Settings]],
            _ => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for cap in Capability::ALL {
            assert_eq!(cap.as_str().parse::<Capability>().unwrap(), *cap);
            let json = serde_json::to_string(cap).unwrap();
            assert_eq!(json, format!("\"{}\"", cap.as_str()));
        }
        assert!("exec_any".parse::<Capability>().is_err());
    }
}
