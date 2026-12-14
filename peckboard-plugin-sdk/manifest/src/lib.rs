//! Peckboard plugin manifest: types, JSON schema and validation; the
//! capability vocabulary; the import table of `peckboard:plugin@1.0.0` and
//! the linkable WASI set; hook rules; operator grants; reading and writing
//! the `peckboard-manifest` custom section.
//!
//! No Wasmtime here: the runtime, the `peck-plugin` tool and the server all
//! use this crate.

mod capability;
pub mod exports;
pub mod features;
pub mod grant;
pub mod hooks;
pub mod imports;
pub mod manifest;
pub mod pattern;
pub mod section;

pub use capability::{Capability, UnknownCapability};
pub use exports::{ExportSig, REQUIRED_EXPORTS, check_exports};
pub use features::engine_features;
pub use grant::{Grant, GrantError, HookDelivery};
pub use imports::{
    EffectiveImport, Import, ImportKind, ImportViolation, LINKABLE_WASI, NOT_AN_INSTANCE,
    check_effective_imports, classify_import, contract_functions, linkable_import_names,
};
pub use manifest::{Manifest, ManifestError, PathMode, PathRequest};
pub use pattern::{HostPattern, Origin};
pub use section::{SECTION_NAME, SectionError, read_manifest, write_manifest};
