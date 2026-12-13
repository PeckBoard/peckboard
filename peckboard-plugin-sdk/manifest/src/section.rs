//! Reading and writing the `peckboard-manifest` custom section of a
//! component. Only top-level sections count; sections inside nested core
//! modules or components are ignored.

use std::ops::Range;

use wasmparser::{Parser, Payload};

use crate::manifest::{Manifest, ManifestError};

/// Custom section holding the manifest JSON.
pub const SECTION_NAME: &str = "peckboard-manifest";

/// A component whose manifest section cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SectionError {
    /// Not a parseable WebAssembly binary.
    #[error("not a WebAssembly binary: {0}")]
    Parse(String),
    /// A core module, not a component.
    #[error("not a component (a core module was given)")]
    NotComponent,
    /// No manifest section.
    #[error("component has no '{SECTION_NAME}' custom section")]
    Missing,
    /// More than one manifest section.
    #[error("component has more than one '{SECTION_NAME}' custom section")]
    Duplicate,
    /// The section is not a valid manifest.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
}

fn leb_len(mut v: usize) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

fn push_leb(out: &mut Vec<u8>, mut v: usize) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// A top-level manifest section: its byte range (header included) and data.
type Found = (Range<usize>, Vec<u8>);

/// Every top-level manifest section.
fn find_sections(bytes: &[u8]) -> Result<Vec<Found>, SectionError> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut first = true;
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|e| SectionError::Parse(e.to_string()))?;
        match payload {
            Payload::Version { encoding, .. } if first => {
                if encoding != wasmparser::Encoding::Component {
                    return Err(SectionError::NotComponent);
                }
            }
            Payload::ModuleSection { .. } | Payload::ComponentSection { .. } => depth += 1,
            Payload::End(_) => depth = depth.saturating_sub(1),
            Payload::CustomSection(reader) if depth == 0 && reader.name() == SECTION_NAME => {
                let body = reader.range();
                let (b_start, b_end) = (body.start as usize, body.end as usize);
                let start = b_start - 1 - leb_len(b_end - b_start);
                out.push((start..b_end, reader.data().to_vec()));
            }
            _ => {}
        }
        first = false;
    }
    Ok(out)
}

/// The raw manifest section of a component, if present.
pub fn read_manifest_bytes(component: &[u8]) -> Result<Option<Vec<u8>>, SectionError> {
    let mut found = find_sections(component)?;
    match found.len() {
        0 => Ok(None),
        1 => Ok(Some(found.remove(0).1)),
        _ => Err(SectionError::Duplicate),
    }
}

/// Read and validate the manifest of a component.
pub fn read_manifest(component: &[u8]) -> Result<Manifest, SectionError> {
    let bytes = read_manifest_bytes(component)?.ok_or(SectionError::Missing)?;
    Ok(Manifest::from_json(&bytes)?)
}

/// Return `component` with its manifest section replaced by `manifest`
/// (appended as the last top-level section).
pub fn write_manifest(component: &[u8], manifest: &Manifest) -> Result<Vec<u8>, SectionError> {
    manifest.validate()?;
    let json = manifest.to_json();
    write_manifest_bytes(component, json.as_bytes())
}

/// Like [`write_manifest`] with raw bytes (no validation).
pub fn write_manifest_bytes(component: &[u8], json: &[u8]) -> Result<Vec<u8>, SectionError> {
    let existing = find_sections(component)?;
    let mut out = Vec::with_capacity(component.len() + json.len() + 32);
    let mut pos = 0;
    for (range, _) in &existing {
        out.extend_from_slice(&component[pos..range.start]);
        pos = range.end;
    }
    out.extend_from_slice(&component[pos..]);
    let name = SECTION_NAME.as_bytes();
    let mut body = Vec::with_capacity(json.len() + name.len() + 2);
    push_leb(&mut body, name.len());
    body.extend_from_slice(name);
    body.extend_from_slice(json);
    out.push(0);
    push_leb(&mut out, body.len());
    out.extend_from_slice(&body);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest(id: &str) -> Manifest {
        Manifest::from_json(
            json!({ "id": id, "name": "X", "version": "0.1.0" })
                .to_string()
                .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn round_trip_and_replace() {
        // A nested core module carries its own section of the same name,
        // which must be ignored.
        let wat = r#"(component
            (core module (@custom "peckboard-manifest" "nested"))
        )"#;
        let bytes = wat::parse_str(wat).unwrap();
        assert_eq!(read_manifest_bytes(&bytes).unwrap(), None);
        assert_eq!(read_manifest(&bytes), Err(SectionError::Missing));

        let with = write_manifest(&bytes, &manifest("first")).unwrap();
        assert_eq!(read_manifest(&with).unwrap().id, "first");
        let replaced = write_manifest(&with, &manifest("second")).unwrap();
        assert_eq!(read_manifest(&replaced).unwrap().id, "second");
        assert_eq!(replaced.len(), with.len() + 1);
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
            .validate_all(&replaced)
            .unwrap();

        // `replaced` is `bytes` plus one section; append that section again.
        let mut doubled = replaced.clone();
        doubled.extend_from_slice(&replaced[bytes.len()..]);
        assert_eq!(read_manifest(&doubled), Err(SectionError::Duplicate));
    }

    #[test]
    fn core_module_refused() {
        let bytes = wat::parse_str("(module)").unwrap();
        assert_eq!(read_manifest(&bytes), Err(SectionError::NotComponent));
    }
}
