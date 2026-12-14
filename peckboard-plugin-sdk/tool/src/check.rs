//! `peck-plugin check`: every static rule a component must pass before
//! Peckboard installs it.

use peckboard_plugin_manifest::section::read_manifest_bytes;
use peckboard_plugin_manifest::{Manifest, check_effective_imports};

use crate::component::{Analysis, ExportKind, analyze};

/// Exports every plugin component must have (component functions).
pub const REQUIRED_EXPORTS: &[&str] = &["setup", "handle", "shutdown"];

/// Result of checking a component.
#[derive(Debug)]
pub struct Report {
    /// The manifest, when it could be read and validated.
    pub manifest: Option<Manifest>,
    /// The static analysis, when the component is valid.
    pub analysis: Option<Analysis>,
    /// Every problem found; empty means the component passes.
    pub problems: Vec<String>,
}

impl Report {
    /// Whether every check passed.
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Check a component: valid component; manifest section present and valid
/// (including hook → capability rules); effective imports within the
/// linkable set and the requested capabilities, none of a `hooks_only`
/// capability; required exports present.
pub fn check_component(bytes: &[u8]) -> Report {
    let mut problems = Vec::new();
    let analysis = match analyze(bytes) {
        Ok(a) => Some(a),
        Err(e) => {
            problems.push(e);
            None
        }
    };
    let manifest = match read_manifest_bytes(bytes) {
        Ok(Some(json)) => match Manifest::from_json(&json) {
            Ok(m) => Some(m),
            Err(e) => {
                problems.push(e.to_string());
                None
            }
        },
        Ok(None) => {
            problems.push(
                "component has no 'peckboard-manifest' custom section (run `peck-plugin pack`)"
                    .into(),
            );
            None
        }
        Err(e) => {
            if analysis.is_some() {
                problems.push(e.to_string());
            }
            None
        }
    };
    if let (Some(a), Some(m)) = (&analysis, &manifest) {
        for v in check_effective_imports(&a.imports, &m.capabilities, &m.hooks_only) {
            problems.push(v.to_string());
        }
    }
    if let Some(a) = &analysis {
        for name in REQUIRED_EXPORTS {
            match a.exports.iter().find(|e| e.name == *name) {
                None => problems.push(format!("missing export '{name}'")),
                Some(e) if e.kind != ExportKind::Func => {
                    problems.push(format!("export '{name}' is not a function"))
                }
                Some(_) => {}
            }
        }
    }
    Report {
        manifest,
        analysis,
        problems,
    }
}
