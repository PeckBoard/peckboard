//! First-use downloads for Kokoro TTS: the ONNX Runtime shared library for
//! this OS/arch and the Kokoro model + voices. Every file lands as
//! `<name>.part`, is verified (size, and sha256 where pinned), then renamed,
//! so an interrupted download never looks complete.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

pub struct Asset {
    pub url: &'static str,
    pub size: u64,
    pub sha256: Option<&'static str>,
}

pub const ORT_VERSION: &str = "1.32.0";

pub const MODEL: Asset = Asset {
    url: "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/kokoro-v1.0.onnx",
    size: 325_532_387,
    sha256: Some("7d5df8ecf7d4b1878015a32686053fd0eebe2bc377234608764cc0ef3636a6c5"),
};
pub const VOICES: Asset = Asset {
    url: "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/voices-v1.0.bin",
    size: 28_214_398,
    sha256: Some("bca610b8308e8d99f32e6fe4197e7ec01679264efed0cac9140fe9c29f1fbf7d"),
};

/// The misaki-rs crate archive from crates.io (immutable; the sha256 is its
/// `Cargo.lock` checksum). Its lexicons and POS-tagger data, ~37 MB of JSON,
/// are what the vendored G2P (`vendor/misaki-rs`) reads at runtime; they
/// used to be compiled into the binary.
pub const MISAKI_VERSION: &str = "0.6.0";
pub const MISAKI: Asset = Asset {
    url: "https://static.crates.io/crates/misaki-rs/misaki-rs-0.6.0.crate",
    size: 8_966_728,
    sha256: Some("e868d9d070425960dc6c40c84caeaa4e6ebfabb1af454c8f4b9fbe6dbc01ff04"),
};

/// (path inside [`MISAKI`], file name the G2P reads it under).
pub const MISAKI_FILES: [(&str, &str); 7] = {
    use misaki_rs::data::*;
    [
        ("misaki-rs-0.6.0/data/us_gold.json", US_GOLD),
        ("misaki-rs-0.6.0/data/us_silver.json", US_SILVER),
        ("misaki-rs-0.6.0/data/gb_gold.json", GB_GOLD),
        ("misaki-rs-0.6.0/data/gb_silver.json", GB_SILVER),
        (
            "misaki-rs-0.6.0/src/resources/tagger/weights.json",
            TAGGER_WEIGHTS,
        ),
        (
            "misaki-rs-0.6.0/src/resources/tagger/classes.txt",
            TAGGER_CLASSES,
        ),
        (
            "misaki-rs-0.6.0/src/resources/tagger/tags.json",
            TAGGER_TAGS,
        ),
    ]
};

/// The official Microsoft NuGet CPU package contains all supported native
/// libraries. GitHub's per-platform release archives are no longer published.
/// The package is immutable at this version; its bytes and SHA-256 were
/// checked against the NuGet flat-container download.
pub const ORT_ARCHIVE: Asset = Asset {
    url: "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.32.0/microsoft.ml.onnxruntime.1.32.0.nupkg",
    size: 184_391_411,
    sha256: Some("a9150bc2992cbbb6722070da9910e1ffa989a8bfc67bdd5bb8e745ca755641db"),
};

/// The exact native library path inside [`ORT_ARCHIVE`] for this host.
pub struct OrtAsset {
    pub archive: Asset,
    pub entry: &'static str,
    pub lib_name: &'static str,
}

pub fn ort_asset() -> Option<OrtAsset> {
    ort_asset_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn ort_asset_for(os: &str, arch: &str) -> Option<OrtAsset> {
    let (entry, lib_name) = match (os, arch) {
        ("linux", "x86_64") => (
            "runtimes/linux-x64/native/libonnxruntime.so",
            "libonnxruntime.so",
        ),
        ("linux", "aarch64") => (
            "runtimes/linux-arm64/native/libonnxruntime.so",
            "libonnxruntime.so",
        ),
        ("macos", "aarch64") => (
            "runtimes/osx-arm64/native/libonnxruntime.dylib",
            "libonnxruntime.dylib",
        ),
        ("windows", "x86_64") => ("runtimes/win-x64/native/onnxruntime.dll", "onnxruntime.dll"),
        ("windows", "aarch64") => (
            "runtimes/win-arm64/native/onnxruntime.dll",
            "onnxruntime.dll",
        ),
        _ => return None,
    };
    Some(OrtAsset {
        archive: ORT_ARCHIVE,
        entry,
        lib_name,
    })
}

fn part_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".part");
    PathBuf::from(p)
}

/// Stream `asset` to `dest` via `dest.part`, reporting bytes as they land.
pub async fn fetch(
    client: &reqwest::Client,
    asset: &Asset,
    dest: &Path,
    on_bytes: &(dyn Fn(u64) + Send + Sync),
) -> anyhow::Result<()> {
    let part = part_path(dest);
    let mut resp = client
        .get(asset.url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .with_context(|| format!("GET {}", asset.url))?;
    let mut file = tokio::fs::File::create(&part).await?;
    let mut hasher = Sha256::new();
    let mut len = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        len += chunk.len() as u64;
        on_bytes(chunk.len() as u64);
    }
    file.flush().await?;
    drop(file);
    let verify = || -> anyhow::Result<()> {
        if len != asset.size {
            bail!("{}: expected {} bytes, got {len}", asset.url, asset.size);
        }
        if let Some(want) = asset.sha256 {
            let got = hex::encode(hasher.finalize());
            if got != want {
                bail!("{}: sha256 mismatch ({got})", asset.url);
            }
        }
        Ok(())
    };
    if let Err(e) = verify() {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    tokio::fs::rename(&part, dest).await?;
    Ok(())
}

/// Pull the ONNX Runtime library out of a downloaded archive.
pub fn extract_lib(archive: &Path, entry: &str, dest: &Path) -> anyhow::Result<()> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
    // zip 9 reports undecodable names as errors; those cannot match.
    let index = (0..zip.len()).find(|&i| {
        zip.name_for_index(i)
            .and_then(Result::ok)
            .is_some_and(|name| name == entry)
    });
    let Some(index) = index else {
        bail!("{entry} not found in {}", archive.display());
    };
    let part = part_path(dest);
    let result = (|| -> anyhow::Result<()> {
        let mut out = std::fs::File::create(&part)?;
        std::io::copy(&mut zip.by_index(index)?, &mut out)?;
        drop(out);
        std::fs::rename(&part, dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// Extract `files` — `(path inside the archive, name to store it under)` —
/// from a `.tar.gz` into `dest_dir`, each via `<name>.part`. Fails, naming
/// the missing entries, unless every one was found.
pub fn extract_files(
    archive: &Path,
    files: &[(&str, &str)],
    dest_dir: &Path,
) -> anyhow::Result<()> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(std::fs::File::open(archive)?));
    let mut found = vec![false; files.len()];
    for e in tar.entries()? {
        let mut e = e?;
        if !e.header().entry_type().is_file() {
            continue;
        }
        let path = e.path()?.to_string_lossy().into_owned();
        let Some(i) = files.iter().position(|(entry, _)| *entry == path) else {
            continue;
        };
        let dest = dest_dir.join(files[i].1);
        let part = part_path(&dest);
        std::io::copy(&mut e, &mut std::fs::File::create(&part)?)?;
        std::fs::rename(&part, &dest)?;
        found[i] = true;
    }
    let missing: Vec<&str> = files
        .iter()
        .zip(&found)
        .filter(|(_, f)| !**f)
        .map(|((entry, _), _)| *entry)
        .collect();
    if !missing.is_empty() {
        bail!("{} missing from {}", missing.join(", "), archive.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tgz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        for (path, data) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            tar.append_data(&mut h, path, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extracts_named_files_and_reports_missing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.crate");
        std::fs::write(
            &archive,
            tgz(&[("pkg/data/a.json", b"{}"), ("pkg/other.txt", b"x")]),
        )
        .unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        extract_files(&archive, &[("pkg/data/a.json", "a.json")], &out).unwrap();
        assert_eq!(std::fs::read(out.join("a.json")).unwrap(), b"{}");
        let err = extract_files(&archive, &[("pkg/data/b.json", "b.json")], &out).unwrap_err();
        assert!(err.to_string().contains("pkg/data/b.json"), "{err}");
    }

    /// Every file the vendored G2P reads has an archive entry.
    #[test]
    fn misaki_files_cover_every_data_file() {
        for name in misaki_rs::data::ALL_FILES {
            assert!(MISAKI_FILES.iter().any(|(_, n)| *n == name), "{name}");
        }
    }

    #[test]
    fn ort_package_maps_all_supported_platforms() {
        let cases = [
            (
                "linux",
                "x86_64",
                "runtimes/linux-x64/native/libonnxruntime.so",
            ),
            (
                "linux",
                "aarch64",
                "runtimes/linux-arm64/native/libonnxruntime.so",
            ),
            (
                "macos",
                "aarch64",
                "runtimes/osx-arm64/native/libonnxruntime.dylib",
            ),
            (
                "windows",
                "x86_64",
                "runtimes/win-x64/native/onnxruntime.dll",
            ),
            (
                "windows",
                "aarch64",
                "runtimes/win-arm64/native/onnxruntime.dll",
            ),
        ];
        for (os, arch, entry) in cases {
            let asset = ort_asset_for(os, arch).unwrap();
            assert_eq!(asset.entry, entry);
            assert_eq!(asset.lib_name, entry.rsplit('/').next().unwrap());
            assert_eq!(asset.archive.url, ORT_ARCHIVE.url);
        }
        assert!(ort_asset_for("macos", "x86_64").is_none());
    }

    #[test]
    fn extracts_exact_native_library_path_from_zip() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive.zip");
        let file = std::fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("runtimes/linux-arm64/native/libonnxruntime.so", options)
            .unwrap();
        zip.write_all(b"wrong architecture").unwrap();
        zip.start_file("runtimes/linux-x64/native/libonnxruntime.so", options)
            .unwrap();
        zip.write_all(b"right architecture").unwrap();
        zip.finish().unwrap();
        let dest = dir.path().join("libonnxruntime.so");
        extract_lib(
            &archive,
            "runtimes/linux-x64/native/libonnxruntime.so",
            &dest,
        )
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"right architecture");
        let missing = extract_lib(
            &archive,
            "runtimes/osx-arm64/native/libonnxruntime.dylib",
            &dest,
        )
        .unwrap_err();
        assert!(missing.to_string().contains("not found"));
    }
}
