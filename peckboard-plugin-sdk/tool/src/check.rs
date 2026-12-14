//! `peck-plugin check`: every static rule a component must pass before
//! Peckboard installs it.

use peckboard_plugin_manifest::section::read_manifest_bytes;
use peckboard_plugin_manifest::{Manifest, check_effective_imports, check_exports};

use crate::component::{Analysis, analyze};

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
/// capability, and contract imports holding functions only; required
/// exports present and of the contract's types. Imports and exports are
/// checked by the same functions the runtime runs at load.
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
        let sigs: Vec<_> = a.exports.iter().map(|e| e.sig()).collect();
        if let Err(errs) = check_exports(&sigs) {
            problems.extend(errs);
        }
    }
    Report {
        manifest,
        analysis,
        problems,
    }
}
