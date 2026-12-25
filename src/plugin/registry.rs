//! The plugin registry client: fetch the static index of installable
//! plugin components and download a chosen one with SHA-256 verification.
//!
//! The registry is a static `registry-v2.json` (`schema_version` 2) in the
//! repository `PeckBoard/plugins`; core never talks to a service. The old
//! `registry.json` (`schema_version` 1, plugins for the retired runtime)
//! stays frozen for older releases and is not installed from: a repository
//! that serves only a v1 index, or a stored v1 URL that 404s, is reported
//! as "old format". `PECKBOARD_PLUGIN_REGISTRY_URL` must point at a v2
//! index too. Core fetches the index, and on install downloads the
//! plugin's `url` and checks the bytes against the index's `sha256` before
//! the [`super::manager::PluginManager`] installs them **pending**: the
//! checksum only guards integrity against the index; what the plugin may do
//! is decided by the operator's grant.
//!
//! A v2 plugin entry: `id`, `name`, `description`, `author`, `homepage`?,
//! `version`, `url`, `sha256`, `min_peckboard`?, `capabilities` (advisory:
//! the manifest in the component is authoritative), `hooks`?, `tags`?,
//! `category`?, `stability`?. Top-level `mcp_servers` rows (MCP server
//! templates) are read from the v2 index only.

pub use super::hooks::PluginStability;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Refuse to buffer a plugin download larger than this. Mirrors the cap in
/// the registry's own validator. Real plugins are well under a megabyte.
const DOWNLOAD_CAP: u64 = 64 * 1024 * 1024;

/// Refuse to buffer a registry index larger than this (the real index is
/// tens of kilobytes).
const INDEX_CAP: u64 = 4 * 1024 * 1024;

/// How often [`fetch_index`] tries before it reports a repository as down:
/// one dropped connection must not show a working registry as "Unreachable".
const INDEX_ATTEMPTS: u32 = 3;

/// Pause before the second attempt; the third waits twice as long.
const INDEX_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// Longest one attempt at the index may take, body included.
const INDEX_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6);

/// Longest a connection to a registry host may take to open. Without it an
/// address that swallows packets (a broken IPv6 route, say) holds the
/// request until the OS gives up, minutes later.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// The HTTP client for registry indexes and plugin downloads.
pub fn client() -> reqwest::Client {
    crate::http_client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .expect("reqwest client with a connect timeout")
}

pub(crate) const PROVIDER_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/PeckBoard/peckboard/provider-catalog/provider-index.json";

pub(crate) fn provider_release_source(url: &str) -> bool {
    url == PROVIDER_CATALOG_URL || env_repository().is_some_and(|(_, source)| source == url)
}

/// An extra registry source injected via `PECKBOARD_PLUGIN_REGISTRY_URL`.
/// Always included in the aggregate alongside the operator's configured
/// repositories, and not removable through the UI — it's a dev/ops
/// override (e.g. pointing at a local registry server). It must serve the
/// v2 format ([`REGISTRY_SCHEMA_VERSION`]). `None` when unset.
pub fn env_repository() -> Option<(String, String)> {
    std::env::var("PECKBOARD_PLUGIN_REGISTRY_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .map(|url| ("(environment)".to_string(), url))
}

/// The `schema_version` of a registry this release installs from.
pub const REGISTRY_SCHEMA_VERSION: u32 = 2;

/// File name of the v2 index in a registry repository.
pub const REGISTRY_FILE: &str = "registry-v2.json";

/// Resolve operator input on the Repositories tab to a `(label, url)`:
/// a bare `owner/repo` slug becomes the GitHub raw `registry-v2.json` on
/// the default branch; an `http(s)://` value is used verbatim. Anything
/// else is rejected. `label` preserves what the operator typed.
pub fn resolve_repo_input(input: &str) -> anyhow::Result<(String, String)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty repository");
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok((trimmed.to_string(), trimmed.to_string()));
    }
    // owner/repo — exactly one slash, each side a safe slug.
    let parts: Vec<&str> = trimmed.split('/').collect();
    let is_slug = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    };
    if parts.len() == 2 && is_slug(parts[0]) && is_slug(parts[1]) {
        let url = format!(
            "https://raw.githubusercontent.com/{}/{}/main/{REGISTRY_FILE}",
            parts[0], parts[1]
        );
        return Ok((trimmed.to_string(), url));
    }
    anyhow::bail!("expected an `owner/repo` slug or an https:// URL")
}

/// Why a repository is listed as "old format": it serves a pre-v2 plugin
/// index, or its stored URL is not a v2 file and answers 404. `None` when
/// the repository is fine (or failed for another reason). A provider-release
/// index (no `schema_version`, `provider_releases` only) is not a plugin
/// index and is never "old format".
pub fn old_format_reason(url: &str, fetched: &anyhow::Result<RegistryIndex>) -> Option<String> {
    match fetched {
        Ok(index) if !index.is_v2() && index.provider_releases.is_empty() => Some(format!(
            "old registry format (schema_version {}): this Peckboard installs from {REGISTRY_FILE}",
            index.schema_version
        )),
        Ok(_) => None,
        Err(e) => {
            let not_found = e
                .downcast_ref::<reqwest::Error>()
                .and_then(|r| r.status())
                .is_some_and(|s| s == reqwest::StatusCode::NOT_FOUND);
            (not_found && !url.ends_with(REGISTRY_FILE))
                .then(|| format!("old registry format: no {REGISTRY_FILE} at this address (404)"))
        }
    }
}
/// [`fetch_index`], following a repository that was added before the v2
/// format to its new file.
///
/// A repository stored as `…/registry.json` (what an `owner/repo` slug
/// resolved to before this release) keeps serving the old index to older
/// Peckboard versions, and publishes `registry-v2.json` next to it. Only
/// the built-in repository row is rewritten at upgrade, so without this an
/// operator-added repository stayed "old format" until it was removed and
/// added again. When the stored address is old format and the sibling
/// `registry-v2.json` is a v2 index, that index is the answer; otherwise
/// the first result stands (so "old format" is still reported for a
/// repository that has no v2 file).
pub async fn fetch_index_following_v2(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<RegistryIndex> {
    let first = fetch_index(client, url).await;
    if old_format_reason(url, &first).is_none() {
        return first;
    }
    let Some(base) = url
        .strip_suffix("registry.json")
        .filter(|b| b.ends_with('/'))
    else {
        return first;
    };
    match fetch_index(client, &format!("{base}{REGISTRY_FILE}")).await {
        Ok(index) if index.is_v2() => Ok(index),
        _ => first,
    }
}

/// A parsed registry index (`registry-v2.json`; older indexes parse too and
/// are recognised by [`RegistryIndex::is_v2`]).
#[derive(Debug, Clone, Deserialize)]
pub struct RegistryIndex {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub plugins: Vec<RegistryEntry>,
    #[serde(default)]
    pub crate_plugins: Vec<CrateRegistryEntry>,
    #[serde(default)]
    pub mcp_servers: Vec<McpRegistryEntry>,
    #[serde(default)]
    pub(crate) provider_releases: Vec<ProviderReleaseEntry>,
}

impl RegistryIndex {
    /// A v2 index: its plugins are components this release installs.
    pub fn is_v2(&self) -> bool {
        self.schema_version >= REGISTRY_SCHEMA_VERSION
    }

    /// The installable plugins and MCP server templates: those of a v2
    /// index; none of an old one.
    pub fn into_v2_listings(self) -> (Vec<RegistryEntry>, Vec<McpRegistryEntry>) {
        if self.is_v2() {
            (self.plugins, self.mcp_servers)
        } else {
            (Vec::new(), Vec::new())
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ProviderReleaseEntry {
    pub id: String,
    pub version: String,
    pub min_peckboard: String,
    #[serde(flatten)]
    pub source: super::provider_packages::ReleaseSource,
}

/// One installable plugin in the index. Mirrors the registry schema; extra
/// fields are ignored so the index can add metadata without breaking older
/// clients.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RegistryEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    #[serde(default)]
    pub homepage: Option<String>,
    /// Hooks the component subscribes to (advisory; optional in v2).
    #[serde(default)]
    pub hooks: Vec<String>,
    pub version: String,
    pub url: String,
    pub sha256: String,
    /// Optional minimum Peckboard version this plugin supports (semver). The
    /// install/upgrade is refused, and the UI gates the button, when the
    /// running Peckboard is older. Absent ⇒ no floor declared ⇒ compatible.
    #[serde(default)]
    pub min_peckboard: Option<String>,
    /// Capabilities the plugin's manifest requests, declared up-front by
    /// the publisher so the registry UI can show the ask *before* the
    /// download (`capabilities` in v2, `permissions` in v1). Advisory: the
    /// authoritative list is the manifest read from the verified component,
    /// which is what the operator grants. Absent ⇒ nothing declared.
    #[serde(default, alias = "capabilities")]
    pub permissions: Vec<String>,
    /// Freeform discovery tags (kebab-case) for registry search.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Curated category (e.g. `dev-tools`, `infrastructure`); optional.
    #[serde(default)]
    pub category: Option<String>,
    /// `experimental` marks a plugin the UI badges as likely to change or
    /// break. Absent (older indexes) or unrecognised ⇒ `stable`.
    #[serde(default)]
    pub stability: PluginStability,
}

/// One key/value row in an MCP server template (env var or header). Secret
/// values ship empty — the editor prompts the user to fill them.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RegistryKv {
    pub key: String,
    #[serde(default)]
    pub value: String,
}

/// One installable MCP server template in the index. Mirrors the
/// A trusted crate plugin in the index. No download URL — it ships in the binary.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CrateRegistryEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    #[serde(default)]
    pub homepage: Option<String>,
    pub version: String,
    #[serde(default)]
    pub hooks: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub category: Option<String>,
}
/// Settings → MCP Servers editor shape so the UI can prefill the add-server
/// modal directly; nothing is downloaded — "installing" just saves a user
/// MCP server. `id` doubles as the suggested `mcpServers` key.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct McpRegistryEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub homepage: Option<String>,
    /// `stdio` | `http` | `sse` — same values the editor accepts.
    pub transport: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<RegistryKv>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: Vec<RegistryKv>,
    /// Preset URL choices (regions/variants) rendered as a dropdown in the
    /// editor (e.g. Datadog sites); picking one sets `url`.
    #[serde(default)]
    pub url_options: Vec<crate::service::mcp_server::user_servers::UrlOption>,
    /// Editor hint shown on add (e.g. where to create the API key).
    #[serde(default)]
    pub setup_note: Option<String>,
    /// OAuth sign-in template (http/sse transports). Present — even empty
    /// `{}` — means the server authenticates with OAuth: the UI offers
    /// "Sign in" instead of a manual Authorization header, and any missing
    /// endpoint/client data is discovered from the server's `.well-known`
    /// metadata at login (see `service::mcp_server::oauth`).
    #[serde(default)]
    pub oauth: Option<crate::service::mcp_server::user_servers::McpOauthConfig>,
    /// Optional human install steps for the host binary, shown when the
    /// `command` is missing on the Peckboard host (stdio transport only).
    #[serde(default)]
    pub install: Vec<String>,
    pub tags: Vec<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub min_peckboard: Option<String>,
}

/// The running Peckboard version — the real release tag (e.g. `0.0.19`),
/// stamped at build time by `build.rs` from `git describe`. NOT
/// `CARGO_PKG_VERSION`: `Cargo.toml` (`0.1.0`) drifted from the git-tag
/// release line (`0.0.x`), and the compatibility check must compare against
/// the version users actually run. See `build.rs::stamp_version`.
pub fn peckboard_version() -> &'static str {
    env!("PECKBOARD_VERSION")
}

/// Whether the running Peckboard satisfies a registry entry's `min_peckboard`
/// floor. No floor (or a blank one) ⇒ always compatible. Fail-open on an
/// unparseable version on *either* side: the floor is advisory metadata, and
/// the sha256 + hook-approval gates are the real guards — a typo in the index
/// must not be able to brick an otherwise-valid install.
pub fn is_compatible(running: &str, min_peckboard: Option<&str>) -> bool {
    let Some(min) = min_peckboard.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    match (semver::Version::parse(running), semver::Version::parse(min)) {
        (Ok(run), Ok(floor)) => run >= floor,
        _ => true,
    }
}

/// Whether `candidate` is a strictly newer semver than `installed` — i.e. an
/// upgrade is on offer. Unparseable on either side ⇒ no upgrade offered.
pub fn is_newer(candidate: &str, installed: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(installed),
    ) {
        (Ok(c), Ok(i)) => c > i,
        _ => false,
    }
}

/// Fetch and parse the registry index from `url`, trying again after a
/// failure that may pass (see [`may_pass`]). The error's text names every
/// underlying cause: reqwest's own text stops at "error sending request".
pub async fn fetch_index(client: &reqwest::Client, url: &str) -> anyhow::Result<RegistryIndex> {
    let mut attempt = 1;
    loop {
        let err = match fetch_index_once(client, url).await {
            Ok(index) => return Ok(index),
            Err(e) => e,
        };
        if attempt < INDEX_ATTEMPTS && may_pass(&err) {
            tokio::time::sleep(INDEX_RETRY_DELAY * attempt).await;
            attempt += 1;
            continue;
        }
        let mut text = format!("{err:#}");
        if attempt > 1 {
            text.push_str(&format!(" (tried {attempt} times)"));
        }
        tracing::warn!("registry index {url}: {text}");
        // `context` keeps the reqwest error reachable for `old_format_reason`.
        return Err(err.context(text));
    }
}

/// Whether a second attempt can succeed: the connection failed, timed out
/// or broke off, or the server answered 408 or 5xx. Any other status, and an
/// index that does not parse or is too large, stays as it is.
fn may_pass(err: &anyhow::Error) -> bool {
    let Some(e) = err.downcast_ref::<reqwest::Error>() else {
        return false;
    };
    match e.status() {
        Some(s) => s.is_server_error() || s == reqwest::StatusCode::REQUEST_TIMEOUT,
        None => !e.is_builder() && !e.is_redirect(),
    }
}

/// One attempt of [`fetch_index`]. The body is read in chunks and refused as
/// soon as it passes [`INDEX_CAP`]. The URL is left out of the error: the
/// callers that show it name the repository themselves.
async fn fetch_index_once(client: &reqwest::Client, url: &str) -> anyhow::Result<RegistryIndex> {
    let resp = client
        .get(url)
        .timeout(INDEX_TIMEOUT)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.without_url())?;
    let body = read_capped(resp, INDEX_CAP, "registry index").await?;
    let index: RegistryIndex = serde_json::from_slice(&body)?;
    Ok(index)
}

/// Read `resp`'s body chunk by chunk, failing as soon as the running total
/// passes `cap` (an advertised `content-length` over `cap` fails before any
/// of the body is read). A chunked body never gets buffered past the cap.
async fn read_capped(mut resp: reqwest::Response, cap: u64, what: &str) -> anyhow::Result<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > cap
    {
        anyhow::bail!("{what} is {len} bytes, over the {cap}-byte cap");
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if (body.len() + chunk.len()) as u64 > cap {
            anyhow::bail!("{what} is over the {cap}-byte cap");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Whether `bytes` hash to `expected` (case-insensitive hex). This is an
/// integrity check, not an authentication check, so a plain compare is
/// fine — there is no secret to leak via timing.
pub fn checksum_matches(bytes: &[u8], expected: &str) -> bool {
    sha256_hex(bytes).eq_ignore_ascii_case(expected.trim())
}

/// Download `url` and verify it against `expected_sha256`. Rejects a
/// download whose advertised or actual size exceeds [`DOWNLOAD_CAP`] (read
/// with a running cap, so an oversized chunked body stops at the cap), or
/// whose checksum doesn't match. Returns the verified bytes.
pub async fn download_and_verify(
    client: &reqwest::Client,
    url: &str,
    expected_sha256: &str,
) -> anyhow::Result<Vec<u8>> {
    let resp = client.get(url).send().await?.error_for_status()?;
    let bytes = read_capped(resp, DOWNLOAD_CAP, "plugin download").await?;
    if !checksum_matches(&bytes, expected_sha256) {
        anyhow::bail!(
            "checksum mismatch: expected {expected_sha256}, got {}",
            sha256_hex(&bytes)
        );
    }
    Ok(bytes)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_matches_is_case_insensitive_and_exact() {
        // sha256("hello") = 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824
        let bytes = b"hello";
        let upper = "2CF24DBA5FB0A30E26E83B2AC5B9E29E1B161E5C1FA7425E73043362938B9824";
        assert!(checksum_matches(bytes, &sha256_hex(bytes)));
        assert!(checksum_matches(bytes, upper)); // case-insensitive
        assert!(!checksum_matches(bytes, "deadbeef")); // wrong
        assert!(!checksum_matches(b"world", &sha256_hex(bytes))); // wrong bytes
    }

    #[test]
    fn peckboard_version_is_stamped_not_blank() {
        // build.rs stamps PECKBOARD_VERSION from the exact release tag or,
        // since 0.0.192, the maintained Cargo.toml version. It must never be
        // empty (env! would fail to compile) and must never regress to the
        // old drifted "0.1.0" — the 0.0.191 binaries shipped stamped 0.1.0,
        // which compares newer than every release and killed self-update.
        let v = peckboard_version();
        assert!(!v.is_empty());
        assert_ne!(
            v, "0.1.0",
            "peckboard_version must come from the git tag, not Cargo.toml"
        );
    }

    #[test]
    fn is_compatible_respects_min_floor_and_fails_open() {
        // No floor declared → always compatible.
        assert!(is_compatible("0.1.0", None));
        assert!(is_compatible("0.1.0", Some("   ")));
        // Running meets or exceeds the floor.
        assert!(is_compatible("0.2.0", Some("0.2.0")));
        assert!(is_compatible("0.3.0", Some("0.2.0")));
        // Running is below the floor → incompatible.
        assert!(!is_compatible("0.1.0", Some("0.2.0")));
        // Fail-open: an unparseable floor (or running version) is ignored
        // rather than bricking an otherwise-valid install.
        assert!(is_compatible("0.1.0", Some("not-a-version")));
        assert!(is_compatible("dev", Some("0.2.0")));
    }

    #[test]
    fn is_newer_only_on_strict_semver_increase() {
        assert!(is_newer("0.2.1", "0.2.0"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("0.2.0", "0.2.0")); // same version → no upgrade
        assert!(!is_newer("0.1.0", "0.2.0")); // older → no downgrade offer
        assert!(!is_newer("garbage", "0.2.0")); // unparseable → no offer
    }

    #[test]
    fn min_peckboard_is_optional_in_the_index() {
        // An entry without `min_peckboard` parses (backward compatible) and
        // reads as `None`; a present value round-trips.
        let without: RegistryEntry = serde_json::from_value(serde_json::json!({
            "id": "x", "name": "X", "description": "d", "author": "a",
            "version": "1.0.0", "hooks": ["h"], "url": "https://e/x.wasm",
            "sha256": "00",
        }))
        .unwrap();
        assert_eq!(without.min_peckboard, None);

        let with: RegistryEntry = serde_json::from_value(serde_json::json!({
            "id": "x", "name": "X", "description": "d", "author": "a",
            "version": "1.0.0", "hooks": ["h"], "url": "https://e/x.wasm",
            "sha256": "00", "min_peckboard": "0.2.0",
        }))
        .unwrap();
        assert_eq!(with.min_peckboard.as_deref(), Some("0.2.0"));
    }

    #[test]
    fn resolve_repo_input_handles_slug_and_url() {
        // owner/repo slug → GitHub raw registry-v2.json on default branch.
        let (label, url) = resolve_repo_input("PeckBoard/plugins").unwrap();
        assert_eq!(label, "PeckBoard/plugins");
        assert_eq!(
            url,
            "https://raw.githubusercontent.com/PeckBoard/plugins/main/registry-v2.json"
        );

        // Full URL used verbatim (http allowed for local dev servers).
        let (label, url) = resolve_repo_input("  https://example.com/r.json  ").unwrap();
        assert_eq!(label, "https://example.com/r.json");
        assert_eq!(url, "https://example.com/r.json");
        assert_eq!(
            resolve_repo_input("http://127.0.0.1:3398/registry.json")
                .unwrap()
                .1,
            "http://127.0.0.1:3398/registry.json"
        );

        // Rejected: empty, bare word, too many path parts, ftp scheme.
        assert!(resolve_repo_input("").is_err());
        assert!(resolve_repo_input("notaslug").is_err());
        assert!(resolve_repo_input("a/b/c").is_err());
        assert!(resolve_repo_input("ftp://x/y").is_err());
    }

    #[test]
    fn index_parse_ignores_unknown_fields() {
        let json = r#"{
            "schema_version": 1,
            "extra_top": true,
            "plugins": [{
                "id": "api", "name": "API", "description": "d", "author": "PeckBoard",
                "version": "0.2.0", "hooks": ["http.request.before"],
                "url": "https://example.com/api.wasm",
                "sha256": "4ecb2ee49c3d85c323556f191f6d7fa3a5a0ec8ea9371daa952f17d577c86df2",
                "future_field": "ignored"
            }]
        }"#;
        let index: RegistryIndex = serde_json::from_str(json).unwrap();
        assert_eq!(index.schema_version, 1);
        assert_eq!(index.plugins.len(), 1);
        let e = &index.plugins[0];
        assert_eq!(e.id, "api");
        assert_eq!(e.hooks, vec!["http.request.before"]);
        assert!(e.homepage.is_none());
        // An entry that declares no permissions parses as "none declared".
        assert!(e.permissions.is_empty());
    }

    #[test]
    fn permissions_parse_from_the_index() {
        let json = r#"{
            "schema_version": 1,
            "plugins": [{
                "id": "api", "name": "API", "description": "d", "author": "PeckBoard",
                "version": "0.2.0", "hooks": [], "url": "https://e/a.wasm", "sha256": "00",
                "permissions": ["http_request", "data_store"]
            }]
        }"#;
        let index: RegistryIndex = serde_json::from_str(json).unwrap();
        assert_eq!(
            index.plugins[0].permissions,
            vec!["http_request", "data_store"]
        );
    }

    #[test]
    fn mcp_servers_and_tags_parse_and_default() {
        let json = r#"{
            "schema_version": 1,
            "plugins": [{
                "id": "api", "name": "API", "description": "d", "author": "PeckBoard",
                "version": "0.2.0", "hooks": [], "url": "https://e/a.wasm", "sha256": "00",
                "tags": ["http-api", "integrations"], "category": "integrations"
            }],
            "mcp_servers": [{
                "id": "playwright", "name": "Playwright", "description": "Browser automation",
                "transport": "stdio", "command": "npx",
                "args": ["-y", "@playwright/mcp@latest"],
                "tags": ["browser", "testing"], "category": "dev-tools"
            }]
        }"#;
        let index: RegistryIndex = serde_json::from_str(json).unwrap();
        assert_eq!(index.plugins[0].tags, vec!["http-api", "integrations"]);
        assert_eq!(index.plugins[0].category.as_deref(), Some("integrations"));
        let m = &index.mcp_servers[0];
        assert_eq!(m.id, "playwright");
        assert_eq!(m.transport, "stdio");
        assert_eq!(m.command, "npx");
        assert_eq!(m.args[1], "@playwright/mcp@latest");
        assert!(m.env.is_empty() && m.headers.is_empty());
        assert_eq!(m.category.as_deref(), Some("dev-tools"));

        // An index without the new fields still parses (older registries).
        let bare: RegistryIndex =
            serde_json::from_str(r#"{"schema_version":1,"plugins":[]}"#).unwrap();
        assert!(bare.mcp_servers.is_empty());
    }

    #[test]
    fn crate_plugins_parse_without_url() {
        let json = r#"{
            "schema_version": 1,
            "plugins": [],
            "crate_plugins": [{
                "id": "claude", "name": "Claude", "description": "d",
                "author": "PeckBoard", "version": "0.1.12",
                "hooks": ["provider.register"], "permissions": ["register_provider"]
            }]
        }"#;
        let index: RegistryIndex = serde_json::from_str(json).unwrap();
        assert_eq!(index.crate_plugins.len(), 1);
        assert_eq!(index.crate_plugins[0].id, "claude");
        assert!(index.plugins.is_empty());
    }

    #[test]
    fn v2_entries_take_capabilities_and_optional_hooks() {
        let index: RegistryIndex = serde_json::from_str(
            r#"{
            "schema_version": 2,
            "plugins": [{
                "id": "notifier", "name": "Notifier", "description": "d", "author": "PeckBoard",
                "version": "1.0.0", "url": "https://e/notifier.wasm", "sha256": "00",
                "min_peckboard": "0.2.0", "capabilities": ["http", "cards"]
            }],
            "mcp_servers": [{
                "id": "playwright", "name": "Playwright", "description": "d",
                "transport": "stdio", "command": "npx", "tags": []
            }]
        }"#,
        )
        .unwrap();
        assert!(index.is_v2());
        let (plugins, mcp) = index.into_v2_listings();
        assert_eq!(plugins[0].permissions, vec!["http", "cards"]);
        assert!(plugins[0].hooks.is_empty());
        assert_eq!(mcp.len(), 1);
    }

    #[test]
    fn an_old_index_lists_nothing_and_is_old_format() {
        let json = r#"{
            "schema_version": 1,
            "plugins": [{
                "id": "api", "name": "API", "description": "d", "author": "PeckBoard",
                "version": "0.2.0", "hooks": [], "url": "https://e/a.wasm", "sha256": "00"
            }],
            "mcp_servers": [{
                "id": "playwright", "name": "Playwright", "description": "d",
                "transport": "stdio", "command": "npx", "tags": []
            }]
        }"#;
        let index: RegistryIndex = serde_json::from_str(json).unwrap();
        assert!(!index.is_v2());
        let url = "https://raw.githubusercontent.com/acme/plugins/main/registry.json";
        let reason = old_format_reason(url, &Ok(index.clone())).unwrap();
        assert!(reason.contains("old registry format"), "{reason}");
        let (plugins, mcp) = index.into_v2_listings();
        assert!(plugins.is_empty() && mcp.is_empty());
        // Another failure (not a 404) is not "old format".
        assert!(old_format_reason(url, &Err(anyhow::anyhow!("connection refused"))).is_none());
    }

    /// A stored v1 URL that 404s is "old format"; a v2 URL that 404s is
    /// just unreachable.
    #[tokio::test]
    async fn a_v1_url_that_404s_is_old_format() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
            }
        });
        let client = crate::http_client::client();
        let v1 = format!("http://{addr}/registry.json");
        let fetched = fetch_index(&client, &v1).await;
        assert!(old_format_reason(&v1, &fetched).is_some());
        let v2 = format!("http://{addr}/{REGISTRY_FILE}");
        let fetched = fetch_index(&client, &v2).await;
        assert!(fetched.is_err());
        assert!(old_format_reason(&v2, &fetched).is_none());
    }

    /// A server that answers every request with a chunked body that never
    /// ends (64 KiB chunks until the client hangs up). Returns its address
    /// and the number of body bytes it has written so far.
    async fn endless_chunked_server() -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::atomic::AtomicU64>,
    ) {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counter = sent.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let counter = counter.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = s.read(&mut buf).await;
                    let head = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n";
                    if s.write_all(head).await.is_err() {
                        return;
                    }
                    let chunk = vec![b' '; 64 * 1024];
                    let frame =
                        [format!("{:x}\r\n", chunk.len()).as_bytes(), &chunk, b"\r\n"].concat();
                    while s.write_all(&frame).await.is_ok() {
                        counter.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                    }
                });
            }
        });
        (addr, sent)
    }

    /// A server that answers its n-th request with `answers[n]` (the last one
    /// from then on; an empty answer closes the connection). Returns its
    /// address and the number of requests so far.
    async fn scripted_server(
        answers: Vec<String>,
    ) -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let answer = &answers[n.min(answers.len() - 1)];
                let _ = s.write_all(answer.as_bytes()).await;
            }
        });
        (addr, hits)
    }

    fn http_answer(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// A dropped connection and a 503 are tried again, so a passing failure
    /// never reaches the page.
    #[tokio::test]
    async fn a_passing_failure_is_tried_again() {
        use std::sync::atomic::Ordering;
        let (addr, hits) = scripted_server(vec![
            String::new(),
            http_answer("503 Service Unavailable", ""),
            http_answer("200 OK", r#"{"schema_version":2,"plugins":[]}"#),
        ])
        .await;
        let index = fetch_index(&client(), &format!("http://{addr}/{REGISTRY_FILE}"))
            .await
            .unwrap();
        assert!(index.is_v2());
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    /// A lasting failure says why and how often it was tried; an answer that
    /// will not change (404, not an index) is asked for once.
    #[tokio::test]
    async fn a_lasting_failure_names_its_cause() {
        use std::sync::atomic::Ordering;
        // A port nobody listens on.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = closed.local_addr().unwrap();
        drop(closed);
        let err = fetch_index(&client(), &format!("http://{addr}/{REGISTRY_FILE}"))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.to_lowercase().contains("refused"), "{err}");
        assert!(err.ends_with("(tried 3 times)"), "{err}");

        for (answer, want) in [
            (http_answer("404 Not Found", ""), "404"),
            (http_answer("200 OK", "<html>"), "expected value"),
        ] {
            let (addr, hits) = scripted_server(vec![answer]).await;
            let err = fetch_index(&client(), &format!("http://{addr}/{REGISTRY_FILE}"))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(want), "{err}");
            assert!(!err.contains("tried"), "{err}");
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }
    }

    /// An index served chunked without end is refused once it passes the
    /// index cap, not buffered until memory runs out.
    #[tokio::test]
    async fn an_endless_chunked_index_stops_at_the_cap() {
        let (addr, sent) = endless_chunked_server().await;
        let client = crate::http_client::client();
        let url = format!("http://{addr}/{REGISTRY_FILE}");
        let got = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            fetch_index(&client, &url),
        )
        .await
        .expect("the index read did not stop at the cap");
        let err = got.unwrap_err().to_string();
        assert!(
            err.contains("registry index") && err.contains("cap"),
            "{err}"
        );
        // It stopped near the cap: far less than the server could send.
        let n = sent.load(std::sync::atomic::Ordering::Relaxed);
        assert!(n < INDEX_CAP * 4, "{n} bytes were sent");
    }

    /// A component download served chunked without end (no
    /// `content-length`) is refused once it passes [`DOWNLOAD_CAP`].
    #[tokio::test]
    async fn an_endless_chunked_download_stops_at_the_cap() {
        let (addr, _) = endless_chunked_server().await;
        let client = crate::http_client::client();
        let url = format!("http://{addr}/plugin.wasm");
        let got = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            download_and_verify(&client, &url, &"0".repeat(64)),
        )
        .await
        .expect("the download did not stop at the cap");
        let err = got.unwrap_err().to_string();
        assert!(
            err.contains("plugin download") && err.contains("cap"),
            "{err}"
        );
    }

    /// A body within the cap still reads whole.
    #[tokio::test]
    async fn a_small_chunked_index_reads_whole() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let body = br#"{"schema_version":2,"plugins":[]}"#;
                let msg = [
                    b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n"
                        .as_slice(),
                    format!("{:x}\r\n", body.len()).as_bytes(),
                    body,
                    b"\r\n0\r\n\r\n",
                ]
                .concat();
                let _ = s.write_all(&msg).await;
            }
        });
        let client = crate::http_client::client();
        let index = fetch_index(&client, &format!("http://{addr}/{REGISTRY_FILE}"))
            .await
            .unwrap();
        assert!(index.is_v2());
    }

    #[test]
    fn stability_parses_and_defaults_to_stable() {
        let entry = |extra: &str| {
            format!(
                r#"{{"schema_version":1,"plugins":[{{
                    "id":"x","name":"X","description":"d","author":"a",
                    "version":"1.0.0","hooks":[],"url":"https://e/x.wasm","sha256":"00"{extra}
                }}]}}"#
            )
        };
        let parse = |extra: &str| {
            serde_json::from_str::<RegistryIndex>(&entry(extra))
                .unwrap()
                .plugins[0]
                .stability
        };
        assert_eq!(parse(""), PluginStability::Stable);
        assert_eq!(
            parse(r#","stability":"experimental""#),
            PluginStability::Experimental
        );
        assert_eq!(parse(r#","stability":"stable""#), PluginStability::Stable);
        // An unknown future level must not break parsing of the whole index.
        assert_eq!(parse(r#","stability":"beta""#), PluginStability::Stable);
        assert!(parse(r#","stability":"experimental""#).is_experimental());
    }

    /// A repository added before the v2 format (stored as `…/registry.json`)
    /// is followed to its `registry-v2.json`; one without a v2 file stays
    /// old format.
    #[tokio::test]
    async fn a_stored_v1_address_is_followed_to_the_v2_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn serve(with_v2: bool) -> std::net::SocketAddr {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let body = if path.ends_with("/registry.json") {
                        Some(r#"{"schema_version":1,"plugins":[],"mcp_servers":[]}"#.to_string())
                    } else if with_v2 && path.ends_with("/registry-v2.json") {
                        Some(
                            r#"{"schema_version":2,"plugins":[{"id":"story","name":"Story","description":"d","author":"a","version":"1.0.0","url":"https://e/s.wasm","sha256":"00"}],"mcp_servers":[]}"#
                                .to_string(),
                        )
                    } else {
                        None
                    };
                    let resp = match body {
                        Some(b) => format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}",
                            b.len()
                        ),
                        None => "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
                    };
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            });
            addr
        }
        let client = reqwest::Client::new();

        let addr = serve(true).await;
        let stored = format!("http://{addr}/acme/plugins/main/registry.json");
        let fetched = fetch_index_following_v2(&client, &stored).await;
        assert!(old_format_reason(&stored, &fetched).is_none());
        let (plugins, _) = fetched.unwrap().into_v2_listings();
        assert_eq!(plugins[0].id, "story");

        let addr = serve(false).await;
        let stored = format!("http://{addr}/acme/plugins/main/registry.json");
        let fetched = fetch_index_following_v2(&client, &stored).await;
        assert!(old_format_reason(&stored, &fetched).is_some());
    }
}
