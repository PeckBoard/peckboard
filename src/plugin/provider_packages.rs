//! Signed native provider releases. Each version directory is published by a single rename.
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const MANIFEST: &str = "provider-release.json";
const SIGNATURE: &str = "provider-release.json.sig";
const EXECUTABLE: &str = if cfg!(windows) {
    "provider.exe"
} else {
    "provider"
};
const MANIFEST_CAP: usize = 256 * 1024;
const SIGNATURE_CAP: usize = 130;
const ARTIFACT_CAP: usize = 128 * 1024 * 1024;
const KEY_ENV: &str = "PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY";

#[derive(Clone)]
pub(crate) struct PackageStore {
    root: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ReleaseSource {
    pub manifest_url: String,
    pub signature_url: String,
}

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct ReleaseInfo {
    pub version: String,
    pub min_peckboard: String,
    pub compatible: bool,
}
#[derive(Clone, Debug)]
pub(crate) struct StagedProvider {
    pub id: String,
    pub version: String,
    pub path: PathBuf,
}

#[derive(Deserialize)]
struct Manifest {
    provider_id: String,
    version: String,
    protocol: u32,
    min_peckboard: String,
    artifacts: BTreeMap<String, Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    url: String,
    sha256: String,
}

fn host_target() -> Result<&'static str> {
    let arch = std::env::consts::ARCH;
    match (std::env::consts::OS, arch) {
        ("linux", "x86_64") if cfg!(target_env = "gnu") => Ok("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") if cfg!(target_env = "gnu") => Ok("aarch64-unknown-linux-gnu"),
        ("macos", "x86_64") => Ok("x86_64-apple-darwin"),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("windows", "x86_64") if cfg!(target_env = "msvc") => Ok("x86_64-pc-windows-msvc"),
        ("windows", "aarch64") if cfg!(target_env = "msvc") => Ok("aarch64-pc-windows-msvc"),
        (os, _) => bail!("unsupported provider package target {arch}/{os}"),
    }
}

fn trust_key() -> Result<(VerifyingKey, bool)> {
    let (value, runtime) = match std::env::var(KEY_ENV) {
        Ok(value) => (value, true),
        Err(std::env::VarError::NotPresent) => (
            option_env!("PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY")
                .with_context(|| format!("missing {KEY_ENV}"))?
                .to_owned(),
            false,
        ),
        Err(e) => return Err(e).context("invalid provider signing public key"),
    };
    let mut bytes = [0; 32];
    hex::decode_to_slice(value, &mut bytes).context("invalid provider signing public key hex")?;
    let key = VerifyingKey::from_bytes(&bytes).context("invalid provider signing public key")?;
    ensure!(!key.is_weak(), "weak provider signing public key");
    Ok((key, runtime))
}

fn validate_id(id: &str) -> Result<()> {
    let reserved = matches!(id, "con" | "prn" | "aux" | "nul")
        || (id.len() == 4
            && (id.starts_with("com") || id.starts_with("lpt"))
            && id.as_bytes()[3].is_ascii_digit());
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && !reserved
            && id.as_bytes()[0].is_ascii_lowercase()
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')),
        "invalid provider ID"
    );
    Ok(())
}

fn validate_version(version: &str) -> Result<()> {
    ensure!(version.len() <= 128, "provider version too long");
    Version::parse(version).context("invalid provider version")?;
    Ok(())
}

fn authenticate(id: &str, bytes: &[u8], signature: &[u8], key: &VerifyingKey) -> Result<Manifest> {
    let signature = signature
        .strip_suffix(b"\r\n")
        .or_else(|| signature.strip_suffix(b"\n"))
        .unwrap_or(signature);
    ensure!(
        signature.len() == 128
            && signature
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)),
        "invalid provider signature encoding"
    );
    let mut raw = [0; 64];
    hex::decode_to_slice(signature, &mut raw)?;
    key.verify_strict(bytes, &Signature::from_bytes(&raw))
        .context("provider manifest signature verification failed")?;
    let manifest: Manifest =
        serde_json::from_slice(bytes).context("invalid signed provider manifest")?;
    ensure!(
        manifest.provider_id == id,
        "signed provider ID does not match {id}"
    );
    validate_version(&manifest.version)?;
    ensure!(
        Version::parse(&manifest.min_peckboard).is_ok(),
        "invalid min_peckboard version"
    );
    Ok(manifest)
}

pub(crate) fn signing_key_configured() -> bool {
    trust_key().is_ok()
}
impl Manifest {
    fn compatible_artifact(&self) -> Result<&Artifact> {
        ensure!(
            self.protocol == peck_provider_protocol::PROTOCOL_VERSION,
            "unsupported provider protocol {}",
            self.protocol
        );
        let minimum = Version::parse(&self.min_peckboard)?;
        let core = Version::parse(super::registry::peckboard_version())?;
        ensure!(
            core.cmp_precedence(&minimum).is_ge(),
            "provider requires Peckboard {minimum} or later"
        );
        let target = host_target()?;
        let artifact = self
            .artifacts
            .get(target)
            .with_context(|| format!("missing provider artifact for target {target}"))?;
        ensure!(
            artifact.sha256.len() == 64 && artifact.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid provider SHA-256"
        );
        Ok(artifact)
    }
}

struct Downloads {
    https: reqwest::Client,
    loopback: Option<reqwest::Client>,
}

impl Downloads {
    fn new(runtime_key: bool) -> Result<Self> {
        let builder = || crate::http_client::builder().timeout(Duration::from_secs(180));
        Ok(Self {
            https: builder().https_only(true).build()?,
            loopback: runtime_key
                .then(|| {
                    builder()
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                })
                .transpose()?,
        })
    }

    fn client(&self, url: &str) -> Result<&reqwest::Client> {
        let parsed = reqwest::Url::parse(url)?;
        if parsed.scheme() == "https" {
            return Ok(&self.https);
        }
        // URL normalization accepts shorthand and integer forms of IPv4. Require an IP literal.
        let literal = url.parse::<axum::http::Uri>().ok().and_then(|uri| {
            let host = uri.host()?;
            host.strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(host)
                .parse::<std::net::IpAddr>()
                .ok()
        });
        if parsed.scheme() == "http"
            && literal.is_some_and(|ip| ip.is_loopback())
            && parsed.host_str().is_some_and(|h| {
                h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok() == literal
            })
        {
            return self
                .loopback
                .as_ref()
                .context("loopback HTTP requires a runtime provider signing key");
        }
        bail!("provider downloads require HTTPS");
    }

    async fn fetch(&self, url: &str, cap: usize) -> Result<Vec<u8>> {
        download(self.client(url)?, url, cap).await
    }

    async fn signed_manifest(
        &self,
        id: &str,
        source: &ReleaseSource,
        key: &VerifyingKey,
    ) -> Result<(Manifest, Vec<u8>, Vec<u8>)> {
        validate_id(id)?;
        let (bytes, signature) = tokio::try_join!(
            self.fetch(&source.manifest_url, MANIFEST_CAP),
            self.fetch(&source.signature_url, SIGNATURE_CAP)
        )?;
        let manifest = authenticate(id, &bytes, &signature, key)?;
        Ok((manifest, bytes, signature))
    }
}
async fn download(client: &reqwest::Client, url: &str, cap: usize) -> Result<Vec<u8>> {
    let mut response = client.get(url).send().await?.error_for_status()?;
    ensure!(
        response.status().is_success(),
        "unexpected provider download status {}",
        response.status()
    );
    ensure!(
        response.content_length().unwrap_or(0) <= cap as u64,
        "provider download exceeds {cap} bytes"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= cap - bytes.len(),
            "provider download exceeds {cap} bytes"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn directory(path: &Path, create: bool) -> Result<()> {
    if create {
        match fs::create_dir(path) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "expected a real directory at {}",
        path.display()
    );
    Ok(())
}

fn open_regular(path: &Path, cap: usize) -> Result<File> {
    let stat = fs::symlink_metadata(path)?;
    ensure!(
        stat.is_file() && stat.len() <= cap as u64,
        "invalid provider file {}",
        path.display()
    );
    Ok(File::open(path)?)
}

fn read_small(path: &Path, cap: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path, cap)?
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= cap,
        "oversized provider file {}",
        path.display()
    );
    Ok(bytes)
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn write_file(path: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(if executable { 0o700 } else { 0o600 });
    }
    #[cfg(not(unix))]
    let _ = executable;
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

impl PackageStore {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("provider-packages"),
        }
    }

    pub(crate) async fn stage(
        &self,
        provider_id: &str,
        source: &ReleaseSource,
    ) -> Result<StagedProvider> {
        let (key, runtime) = trust_key()?;
        self.stage_with(provider_id, source, &Downloads::new(runtime)?, &key)
            .await
    }

    pub(crate) async fn inspect(
        &self,
        provider_id: &str,
        source: &ReleaseSource,
    ) -> Result<ReleaseInfo> {
        let (key, runtime) = trust_key()?;
        let (manifest, _, _) = Downloads::new(runtime)?
            .signed_manifest(provider_id, source, &key)
            .await?;
        let compatible = manifest.compatible_artifact().is_ok();
        Ok(ReleaseInfo {
            version: manifest.version,
            min_peckboard: manifest.min_peckboard,
            compatible,
        })
    }
    async fn stage_with(
        &self,
        id: &str,
        source: &ReleaseSource,
        downloads: &Downloads,
        key: &VerifyingKey,
    ) -> Result<StagedProvider> {
        let (release, manifest, signature) = downloads.signed_manifest(id, source, key).await?;
        let artifact = release.compatible_artifact()?;
        let bytes = downloads
            .fetch(&artifact.url, ARTIFACT_CAP)
            .await
            .context("downloading signed provider artifact")?;
        let digest = artifact.sha256.clone();
        let version = release.version;
        let store = self.clone();
        let id = id.to_owned();
        let key = *key;
        tokio::task::spawn_blocking(move || {
            ensure!(
                !bytes.is_empty()
                    && hex::encode(Sha256::digest(&bytes)).eq_ignore_ascii_case(&digest),
                "provider artifact SHA-256 mismatch or empty artifact"
            );
            let parent = store.root.join(&id);
            directory(&store.root, true)?;
            directory(&parent, true)?;
            let destination = parent.join(&version);
            let existing = || -> Result<StagedProvider> {
                let (staged, existing_digest) = store.read_version(&id, &version, &key)?;
                ensure!(
                    existing_digest.eq_ignore_ascii_case(&digest),
                    "provider version digest conflict for {id} {version}"
                );
                Ok(staged)
            };
            let staged = match fs::symlink_metadata(&destination) {
                Ok(_) => existing()?,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let tmp = parent.join(format!(".staging-{}", uuid::Uuid::new_v4()));
                    fs::create_dir(&tmp)?;
                    let result = (|| {
                        write_file(&tmp.join(MANIFEST), &manifest, false)?;
                        write_file(&tmp.join(SIGNATURE), &signature, false)?;
                        write_file(&tmp.join(EXECUTABLE), &bytes, true)?;
                        sync_directory(&tmp)?;
                        match fs::rename(&tmp, &destination) {
                            Ok(()) => Ok(StagedProvider {
                                id: id.clone(),
                                version: version.clone(),
                                path: destination.join(EXECUTABLE),
                            }),
                            Err(_) if fs::symlink_metadata(&destination).is_ok() => existing(),
                            Err(e) => Err(e.into()),
                        }
                    })();
                    if result.is_err() || tmp.exists() {
                        let _ = fs::remove_dir_all(tmp);
                    }
                    result?
                }
                Err(e) => return Err(e.into()),
            };
            sync_directory(&parent)?;
            sync_directory(&store.root)?;
            sync_directory(
                store
                    .root
                    .parent()
                    .context("provider store has no parent")?,
            )?;
            Ok(staged)
        })
        .await?
    }

    pub(crate) async fn local(&self, provider_id: &str, version: &str) -> Result<StagedProvider> {
        self.local_with(provider_id, version, &trust_key()?.0).await
    }

    async fn local_with(
        &self,
        id: &str,
        version: &str,
        key: &VerifyingKey,
    ) -> Result<StagedProvider> {
        validate_id(id)?;
        validate_version(version)?;
        let (store, id, version, key) = (self.clone(), id.to_owned(), version.to_owned(), *key);
        tokio::task::spawn_blocking(move || {
            store
                .read_version(&id, &version, &key)
                .map(|(staged, _)| staged)
        })
        .await?
    }

    fn read_version(
        &self,
        id: &str,
        version: &str,
        key: &VerifyingKey,
    ) -> Result<(StagedProvider, String)> {
        let parent = self.root.join(id);
        let dir = parent.join(version);
        for path in [&self.root, &parent, &dir] {
            directory(path, false)?;
        }
        let manifest = read_small(&dir.join(MANIFEST), MANIFEST_CAP)?;
        let signature = read_small(&dir.join(SIGNATURE), SIGNATURE_CAP)?;
        let release = authenticate(id, &manifest, &signature, key)?;
        let artifact = release.compatible_artifact()?;
        ensure!(
            release.version == version,
            "local provider version does not match signed version"
        );
        let path = dir.join(EXECUTABLE);
        let file = open_regular(&path, ARTIFACT_CAP)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                file.metadata()?.permissions().mode() & 0o100 != 0,
                "provider file is not executable"
            );
        }
        let mut hash = Sha256::new();
        let mut reader = file.take(ARTIFACT_CAP as u64 + 1);
        let mut buffer = [0u8; 32 * 1024];
        let mut count = 0u64;
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            hash.update(&buffer[..n]);
        }
        ensure!(
            count > 0
                && count <= ARTIFACT_CAP as u64
                && hex::encode(hash.finalize()).eq_ignore_ascii_case(&artifact.sha256),
            "local provider artifact SHA-256 mismatch"
        );
        Ok((
            StagedProvider {
                id: id.to_owned(),
                version: release.version.clone(),
                path,
            },
            artifact.sha256.clone(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    const BYTES: &[u8] = b"signed provider";

    #[derive(Default)]
    struct ServedFiles {
        manifest: Vec<u8>,
        signature: String,
        artifact: Vec<u8>,
    }
    struct Fixture {
        key: SigningKey,
        manifest: serde_json::Value,
        source: ReleaseSource,
        files: std::sync::Arc<std::sync::Mutex<ServedFiles>>,
    }

    impl Fixture {
        async fn new() -> Self {
            let files = std::sync::Arc::new(std::sync::Mutex::new(ServedFiles {
                artifact: BYTES.to_vec(),
                ..Default::default()
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let manifest_files = files.clone();
            let sig_files = files.clone();
            let exe_files = files.clone();
            let app = Router::new()
                .route(
                    "/manifest",
                    get(async move || manifest_files.lock().unwrap().manifest.clone()),
                )
                .route(
                    "/sig",
                    get(async move || sig_files.lock().unwrap().signature.clone()),
                )
                .route(
                    "/exe",
                    get(async move || exe_files.lock().unwrap().artifact.clone()),
                );
            let app = app.route(
                "/redirect",
                get(async || axum::response::Redirect::temporary("/manifest")),
            );
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let manifest = json!({"provider_id":"mock", "version":"1.2.3", "protocol":1, "min_peckboard":"0.0.1", "artifacts":{(host_target().unwrap()):{"url":format!("{base}/exe"), "sha256":hex::encode(Sha256::digest(BYTES))}}});
            let source = ReleaseSource {
                manifest_url: format!("{base}/manifest"),
                signature_url: format!("{base}/sig"),
            };
            let fixture = Self {
                key: SigningKey::from_bytes(&rand::random()),
                manifest,
                source,
                files,
            };
            fixture.sign();
            fixture
        }

        fn sign(&self) {
            let bytes = serde_json::to_vec(&self.manifest).unwrap();
            let signature = hex::encode(self.key.sign(&bytes).to_bytes());
            let mut files = self.files.lock().unwrap();
            files.manifest = bytes;
            files.signature = signature;
        }

        async fn stage(&self, store: &PackageStore) -> anyhow::Result<StagedProvider> {
            store
                .stage_with(
                    "mock",
                    &self.source,
                    &Downloads::new(true)?,
                    &self.key.verifying_key(),
                )
                .await
        }
    }

    #[tokio::test]
    async fn transport_restricts_plain_http_to_explicit_loopback_literals() {
        let pinned = Downloads::new(false).unwrap();
        let runtime = Downloads::new(true).unwrap();
        for url in [
            "http://127.0.0.1:443/a",
            "http://[::1]/a",
            "http://127.8.9.10/a",
        ] {
            assert!(pinned.client(url).is_err(), "{url}");
            assert!(runtime.client(url).is_ok(), "{url}");
        }
        for url in [
            "http://localhost/a",
            "http://127.1/a",
            "http://127.0.0.1.example.org/a",
            "http://10.1.1.1/a",
            "http://[::2]/a",
            "http://127.0.0.1@example.org/a",
        ] {
            assert!(runtime.client(url).is_err(), "{url}");
        }
        assert!(runtime.client("https://example.org").is_ok());
    }

    #[tokio::test]
    async fn process_owner_can_stage_signed_loopback_release() {
        const SEED: &str = "PECKBOARD_PACKAGE_STORE_TEST_SEED";
        let Ok(seed) = std::env::var(SEED) else {
            let seed: [u8; 32] = rand::random();
            // Isolate process-owner configuration from concurrently running tests.
            let test = std::thread::current().name().unwrap().to_owned();
            let output = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test])
                .env(SEED, hex::encode(seed))
                .env(
                    KEY_ENV,
                    hex::encode(SigningKey::from_bytes(&seed).verifying_key().as_bytes()),
                )
                .output()
                .await
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        };
        let mut f = Fixture::new().await;
        f.key = SigningKey::from_bytes(&hex::decode(seed).unwrap().try_into().unwrap());
        f.sign();
        let dir = tempfile::tempdir().unwrap();
        let store = PackageStore::new(dir.path());
        let info = store.inspect("mock", &f.source).await.unwrap();
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.min_peckboard, "0.0.1");
        assert!(info.compatible);
        assert!(!store.root.exists());
        let original = f.manifest.clone();
        for (field, value) in [
            ("protocol", json!(2)),
            ("min_peckboard", json!("9999.0.0")),
            ("artifacts", json!({})),
        ] {
            f.manifest = original.clone();
            f.manifest[field] = value;
            f.sign();
            assert!(!store.inspect("mock", &f.source).await.unwrap().compatible);
            assert!(store.stage("mock", &f.source).await.is_err());
        }
        assert!(store.inspect("other", &f.source).await.is_err());
        f.files.lock().unwrap().manifest.push(b' ');
        assert!(store.inspect("mock", &f.source).await.is_err());
        f.manifest = original;
        f.sign();
        let mut redirect = f.source.clone();
        redirect.manifest_url = redirect.manifest_url.replace("/manifest", "/redirect");
        assert!(
            store
                .inspect("mock", &redirect)
                .await
                .unwrap_err()
                .to_string()
                .contains("307")
        );
        let staged = store.stage("mock", &f.source).await.unwrap();
        assert_eq!(
            store.local("mock", "1.2.3").await.unwrap().path,
            staged.path
        );
    }
    #[tokio::test]
    async fn stages_signed_bytes_and_detects_local_corruption() {
        let f = Fixture::new().await;
        let dir = tempfile::tempdir().unwrap();
        let store = PackageStore::new(dir.path());
        let staged = f.stage(&store).await.unwrap();
        assert_eq!(staged.id, "mock");
        assert_eq!(staged.version, "1.2.3");
        assert_eq!(std::fs::read(&staged.path).unwrap(), BYTES);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                std::fs::metadata(&staged.path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o100,
                0
            );
        }
        assert_eq!(f.stage(&store).await.unwrap().path, staged.path);
        std::fs::write(&staged.path, b"changed").unwrap();
        assert!(
            store
                .local_with("mock", "1.2.3", &f.key.verifying_key())
                .await
                .unwrap_err()
                .to_string()
                .contains("SHA-256")
        );
    }

    #[tokio::test]
    async fn rejects_bad_signatures_incompatible_manifests_and_corrupt_downloads() {
        let mut f = Fixture::new().await;
        let dir = tempfile::tempdir().unwrap();
        let store = PackageStore::new(dir.path());
        f.files.lock().unwrap().manifest.push(b' ');
        assert!(
            f.stage(&store)
                .await
                .unwrap_err()
                .to_string()
                .contains("signature")
        );
        let original = f.manifest.clone();
        for (field, value, error) in [
            ("artifacts", json!({}), "target"),
            ("protocol", json!(2), "protocol"),
            ("min_peckboard", json!("9999.0.0"), "requires"),
            ("provider_id", json!("other"), "provider ID"),
            ("version", json!("../escape"), "version"),
        ] {
            f.manifest = original.clone();
            f.manifest[field] = value;
            f.sign();
            assert!(
                f.stage(&store)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains(error),
                "{field}"
            );
        }
        f.manifest = original;
        f.sign();
        f.files.lock().unwrap().artifact = b"changed".to_vec();
        assert!(
            f.stage(&store)
                .await
                .unwrap_err()
                .to_string()
                .contains("SHA-256")
        );
        assert!(!dir.path().join("provider-packages/mock/1.2.3").exists());
    }

    #[tokio::test]
    async fn conflicting_signed_release_preserves_original_bytes() {
        let mut f = Fixture::new().await;
        let dir = tempfile::tempdir().unwrap();
        let store = PackageStore::new(dir.path());
        let path = f.stage(&store).await.unwrap().path;
        f.files.lock().unwrap().artifact = b"other".to_vec();
        f.manifest["artifacts"][host_target().unwrap()]["sha256"] =
            json!(hex::encode(Sha256::digest(b"other")));
        f.sign();
        assert!(
            f.stage(&store)
                .await
                .unwrap_err()
                .to_string()
                .contains("conflict")
        );
        assert_eq!(std::fs::read(path).unwrap(), BYTES);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refuses_symlinked_executables_and_package_directories() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new().await;
        let dir = tempfile::tempdir().unwrap();
        let store = PackageStore::new(dir.path());
        let staged = f.stage(&store).await.unwrap();
        let outside = dir.path().join("elsewhere");
        std::fs::rename(&staged.path, &outside).unwrap();
        symlink(&outside, &staged.path).unwrap();
        assert!(
            store
                .local_with("mock", "1.2.3", &f.key.verifying_key())
                .await
                .is_err()
        );
        let other = tempfile::tempdir().unwrap();
        symlink(
            store.root.join("mock"),
            other.path().join("provider-packages"),
        )
        .unwrap();
        assert!(f.stage(&PackageStore::new(other.path())).await.is_err());
    }

    #[tokio::test]
    async fn bounds_chunked_downloads_without_content_length() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n").await.unwrap();
        });
        assert!(
            download(&crate::http_client::client(), &url, 5)
                .await
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );
    }
}
