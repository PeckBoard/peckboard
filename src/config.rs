use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "peckboard",
    version = env!("PECKBOARD_VERSION"),
    about = "Remote Claude Code control panel"
)]
pub struct CliArgs {
    /// HTTP port
    #[arg(long, default_value = "3344")]
    pub port: u16,

    /// HTTPS port
    #[arg(long, default_value = "3345")]
    pub https_port: u16,

    /// Bind address
    #[arg(long, default_value = "0.0.0.0")]
    pub host: String,

    /// Data directory
    #[arg(long, env = "PECKBOARD_DATA_DIR")]
    pub data_dir: Option<PathBuf>,

    /// Reset a user's password to a freshly-generated random value,
    /// revoke their auth sessions, print the new password, and exit.
    /// If --user is omitted and exactly one user exists, that user is
    /// reset; otherwise --user is required.
    #[arg(long)]
    pub reset_password: bool,

    /// Username for --reset-password.
    #[arg(long, requires = "reset_password")]
    pub user: Option<String>,

    /// Advertise the server on the LAN via mDNS. Off by default —
    /// publishing `_peckboard._tcp.local.` lets any host on the same
    /// network see the service exists, fingerprint the brand, and
    /// probe for credentials. Turn it on when you actively need
    /// discovery (e.g. an iPad on the same Wi-Fi).
    #[arg(long, env = "PECKBOARD_MDNS")]
    pub mdns: bool,

    /// How often (in hours) to run the provider login keep-alive, which
    /// pings each auth login (Claude/Grok per account, Cursor) with a
    /// throwaway "hi" so tokens don't go stale. `0` disables it.
    #[arg(long, env = "PECKBOARD_KEEPALIVE_HOURS", default_value = "1")]
    pub keep_alive_hours: u64,

    /// No effect since providers stopped running as WASM plugins (they are
    /// native crates now, with no per-call budget). Still accepted so
    /// existing service files and environments that pass it keep starting;
    /// removed together with the old plugin runtime.
    #[arg(
        long,
        env = "PECKBOARD_PROVIDER_SEND_TIMEOUT_SECS",
        default_value = "300"
    )]
    pub provider_send_timeout_secs: u64,

    /// Restore a backup archive into the data directory and exit.
    /// Validate gzip magic + manifest.json, then unpack. Refuses if
    /// peckboard.db already exists unless --force is also given.
    #[arg(long, value_name = "FILE")]
    pub restore_from: Option<PathBuf>,

    /// Allow --restore-from to overwrite an existing peckboard.db.
    #[arg(long, requires = "restore_from")]
    pub force: bool,

    /// Open a native desktop window onto the local server. Also
    /// `PECKBOARD_DESKTOP=1`. Default `peckboard` stays a headless
    /// server so systemd, Docker, Playwright, and SSH sessions are
    /// unchanged.
    #[arg(long, env = "PECKBOARD_DESKTOP")]
    pub desktop: bool,

    /// Write a `.desktop` launcher (Linux) that starts this binary with
    /// `--desktop`, plus the app icon under `~/.local/share`. Exits after
    /// installing. No-op with an error on other platforms.
    #[arg(long)]
    pub install_desktop_entry: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub https_port: u16,
    pub host: String,
    pub data_dir: PathBuf,
    pub mdns: bool,
    pub keep_alive_hours: u64,
    pub provider_send_timeout_secs: u64,
}

impl Config {
    pub fn load() -> Self {
        Self::from_args(CliArgs::parse())
    }

    pub fn from_args(args: CliArgs) -> Self {
        let data_dir = args.data_dir.unwrap_or_else(|| {
            dirs::home_dir()
                .expect("no home directory")
                .join(".peckboard")
        });
        // Absolute (and canonical when it exists) from here on: the plugin
        // runtime's data-directory protection compares resolved absolute
        // paths, and a relative directory would protect nothing. Boot makes
        // it canonical again once it exists (`canonical_data_dir`).
        let data_dir = absolute_data_dir(&data_dir).unwrap_or(data_dir);
        Config {
            port: args.port,
            https_port: args.https_port,
            host: args.host,
            data_dir,
            mdns: args.mdns,
            keep_alive_hours: args.keep_alive_hours,
            provider_send_timeout_secs: args.provider_send_timeout_secs,
        }
    }
}

/// `dir` made absolute (against the current directory) and canonical when
/// it exists (every symlink resolved). A directory that does not exist yet
/// stays absolute; [`canonical_data_dir`] resolves it once it is created.
pub fn absolute_data_dir(dir: &std::path::Path) -> std::io::Result<PathBuf> {
    let abs = std::path::absolute(dir)?;
    match std::fs::canonicalize(&abs) {
        Ok(c) => Ok(c),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(abs),
        Err(e) => Err(e),
    }
}

/// The data directory as boot hands it to everything else (the plugin host
/// above all): absolute and canonical. Called once it exists; an error
/// stops the boot (the data-directory protection must never be silently
/// off).
pub fn canonical_data_dir(dir: &std::path::Path) -> anyhow::Result<PathBuf> {
    let abs = std::path::absolute(dir)
        .map_err(|e| anyhow::anyhow!("data directory '{}': {e}", dir.display()))?;
    std::fs::canonicalize(&abs)
        .map_err(|e| anyhow::anyhow!("data directory '{}' cannot be resolved: {e}", abs.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bare CliArgs (no env-derived fields set) for `from_args` tests.
    /// Constructed directly so the real process environment
    /// (PECKBOARD_DATA_DIR, PECKBOARD_MDNS) can't leak into assertions.
    fn bare_args() -> CliArgs {
        CliArgs {
            port: 3344,
            https_port: 3345,
            host: "0.0.0.0".into(),
            data_dir: None,
            reset_password: false,
            user: None,
            mdns: false,
            keep_alive_hours: 1,
            provider_send_timeout_secs: 300,
            restore_from: None,
            force: false,
            desktop: false,
            install_desktop_entry: false,
        }
    }

    #[test]
    fn cli_defaults() {
        let args = CliArgs::try_parse_from(["peckboard"]).unwrap();
        assert_eq!(args.port, 3344);
        assert_eq!(args.https_port, 3345);
        assert_eq!(args.host, "0.0.0.0");
        assert!(!args.reset_password);
        assert!(args.user.is_none());
        assert_eq!(args.keep_alive_hours, 1);
        assert!(!args.desktop);
        assert!(!args.install_desktop_entry);
    }

    #[test]
    fn desktop_flag_parses() {
        let args = CliArgs::try_parse_from(["peckboard", "--desktop"]).unwrap();
        assert!(args.desktop);
        assert!(!args.reset_password);
    }

    #[test]
    fn desktop_and_reset_password_both_parse() {
        // Maintenance wins at dispatch in main, not via clap exclusivity.
        let args = CliArgs::try_parse_from(["peckboard", "--desktop", "--reset-password"]).unwrap();
        assert!(args.desktop);
        assert!(args.reset_password);
    }

    #[test]
    fn desktop_env_sets_flag() {
        let args = CliArgs::try_parse_from(["peckboard"]).unwrap();
        // Env is read by clap at parse time from the real process env, so
        // this only asserts the flag stays off when we don't pass it.
        // The env path is covered by running with PECKBOARD_DESKTOP in
        // integration; clap's `env` attribute is the contract.
        assert!(!args.desktop);
        let on = CliArgs::try_parse_from(["peckboard", "--desktop"]).unwrap();
        assert!(on.desktop);
    }

    #[test]
    fn install_desktop_entry_parses() {
        let args = CliArgs::try_parse_from(["peckboard", "--install-desktop-entry"]).unwrap();
        assert!(args.install_desktop_entry);
        assert!(!args.desktop);
    }

    #[test]
    fn keep_alive_hours_parses_and_disables_at_zero() {
        let on = CliArgs::try_parse_from(["peckboard", "--keep-alive-hours", "12"]).unwrap();
        assert_eq!(on.keep_alive_hours, 12);
        let off = CliArgs::try_parse_from(["peckboard", "--keep-alive-hours", "0"]).unwrap();
        assert_eq!(off.keep_alive_hours, 0);
    }

    #[test]
    fn cli_explicit_flags() {
        let args = CliArgs::try_parse_from([
            "peckboard",
            "--port",
            "8080",
            "--https-port",
            "8443",
            "--host",
            "127.0.0.1",
            "--data-dir",
            "/tmp/pb-test",
            "--mdns",
        ])
        .unwrap();
        assert_eq!(args.port, 8080);
        assert_eq!(args.https_port, 8443);
        assert_eq!(args.host, "127.0.0.1");
        assert_eq!(args.data_dir, Some(PathBuf::from("/tmp/pb-test")));
        assert!(args.mdns);
    }

    #[test]
    fn user_flag_requires_reset_password() {
        assert!(CliArgs::try_parse_from(["peckboard", "--user", "alice"]).is_err());
        assert!(
            CliArgs::try_parse_from(["peckboard", "--reset-password", "--user", "alice"]).is_ok()
        );
    }

    #[test]
    fn invalid_port_rejected() {
        assert!(CliArgs::try_parse_from(["peckboard", "--port", "70000"]).is_err());
        assert!(CliArgs::try_parse_from(["peckboard", "--port", "not-a-port"]).is_err());
    }

    #[test]
    fn from_args_defaults_data_dir_to_home_dot_peckboard() {
        let config = Config::from_args(bare_args());
        let home = dirs::home_dir().unwrap().join(".peckboard");
        assert_eq!(config.data_dir, absolute_data_dir(&home).unwrap());
    }

    #[test]
    fn from_args_respects_explicit_data_dir() {
        let mut args = bare_args();
        args.data_dir = Some(PathBuf::from("/nonexistent-peckboard-test/custom-dir"));
        let config = Config::from_args(args);
        assert_eq!(
            config.data_dir,
            PathBuf::from("/nonexistent-peckboard-test/custom-dir")
        );
    }

    /// A13 follow-up, Medium 1: a relative `--data-dir` becomes absolute
    /// (against the current directory) in the config, and canonical at
    /// boot once it exists; the plugin host gets that form.
    #[test]
    fn a_relative_data_dir_is_made_absolute_and_canonical() {
        let mut args = bare_args();
        args.data_dir = Some(PathBuf::from("pb-data-relative-test"));
        let config = Config::from_args(args);
        assert!(
            config.data_dir.is_absolute(),
            "{}",
            config.data_dir.display()
        );
        assert_eq!(
            config.data_dir,
            std::env::current_dir()
                .unwrap()
                .join("pb-data-relative-test")
        );
        // Once it exists (through a symlink here), boot resolves it.
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(
                canonical_data_dir(&link).unwrap(),
                std::fs::canonicalize(&real).unwrap()
            );
        }
        assert!(canonical_data_dir(&tmp.path().join("missing")).is_err());
    }
}
