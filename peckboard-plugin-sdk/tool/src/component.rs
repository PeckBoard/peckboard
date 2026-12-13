//! Static reading of a component: validation, top-level imports with the
//! functions each instance import uses, and top-level exports. No Wasmtime.

use peckboard_plugin_manifest::EffectiveImport;
use wasmparser::component_types::ComponentEntityType;
use wasmparser::{Encoding, Parser, Payload, Validator, WasmFeatures};

/// Kind of a top-level export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    /// A component function.
    Func,
    /// Anything else (instance, type, module, component, value).
    Other,
}

/// One top-level export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    /// Export name.
    pub name: String,
    /// Its kind.
    pub kind: ExportKind,
}

/// What the static reader learned about a component.
#[derive(Clone, Debug)]
pub struct Analysis {
    /// Top-level imports, in order, with the functions used from instances.
    pub imports: Vec<EffectiveImport>,
    /// Top-level exports, in order.
    pub exports: Vec<Export>,
}

/// Validate `bytes` as a component and list its imports and exports.
pub fn analyze(bytes: &[u8]) -> Result<Analysis, String> {
    if !Parser::is_component(bytes) {
        return Err(if Parser::is_core_wasm(bytes) {
            "not a component (a core module was given)".to_string()
        } else {
            "not a WebAssembly binary".to_string()
        });
    }
    let types = Validator::new_with_features(WasmFeatures::default())
        .validate_all(bytes)
        .map_err(|e| format!("invalid component: {e}"))?;
    let types = types.as_ref();

    let mut import_names = Vec::new();
    let mut export_names = Vec::new();
    let mut depth = 0usize;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(|e| format!("invalid component: {e}"))? {
            Payload::Version { encoding, .. } if depth == 0 && encoding != Encoding::Component => {
                return Err("not a component".into());
            }
            Payload::ModuleSection { .. } | Payload::ComponentSection { .. } => depth += 1,
            Payload::End(_) => depth = depth.saturating_sub(1),
            Payload::ComponentImportSection(reader) if depth == 0 => {
                for imp in reader {
                    let imp = imp.map_err(|e| format!("invalid import section: {e}"))?;
                    import_names.push(imp.name.name.to_string());
                }
            }
            Payload::ComponentExportSection(reader) if depth == 0 => {
                for exp in reader {
                    let exp = exp.map_err(|e| format!("invalid export section: {e}"))?;
                    export_names.push(exp.name.name.to_string());
                }
            }
            _ => {}
        }
    }

    let imports = import_names
        .into_iter()
        .map(|name| {
            let functions = match types.component_item_for_import(&name).map(|i| &i.ty) {
                Some(ComponentEntityType::Instance(id)) => types[*id]
                    .exports
                    .iter()
                    .filter(|(_, item)| matches!(item.ty, ComponentEntityType::Func(_)))
                    .map(|(n, _)| n.to_string())
                    .collect(),
                _ => Vec::new(),
            };
            EffectiveImport { name, functions }
        })
        .collect();
    let exports = export_names
        .into_iter()
        .map(|name| {
            let kind = match types.component_item_for_export(&name).map(|i| &i.ty) {
                Some(ComponentEntityType::Func(_)) => ExportKind::Func,
                _ => ExportKind::Other,
            };
            Export { name, kind }
        })
        .collect();
    Ok(Analysis { imports, exports })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_instance_functions_and_exports() {
        let bytes = wat::parse_str(
            r#"(component
                (import "peckboard:plugin/store@1.0.0" (instance
                    (export "store-get" (func (param "input" string) (result (result string (error string)))))
                ))
                (import "wasi:cli/stderr@0.2.6" (instance))
                (core module $m (func (export "f")))
                (core instance $i (instantiate $m))
                (func $f (canon lift (core func $i "f")))
                (export "shutdown" (func $f))
            )"#,
        )
        .unwrap();
        let a = analyze(&bytes).unwrap();
        assert_eq!(a.imports.len(), 2);
        assert_eq!(a.imports[0].name, "peckboard:plugin/store@1.0.0");
        assert_eq!(a.imports[0].functions, vec!["store-get".to_string()]);
        assert!(a.imports[1].functions.is_empty());
        assert_eq!(
            a.exports,
            vec![Export {
                name: "shutdown".into(),
                kind: ExportKind::Func
            }]
        );
    }

    #[test]
    fn refuses_core_modules_and_garbage() {
        let core = wat::parse_str("(module)").unwrap();
        assert!(analyze(&core).unwrap_err().contains("core module"));
        assert!(analyze(b"nope").unwrap_err().contains("not a WebAssembly"));
    }
}
