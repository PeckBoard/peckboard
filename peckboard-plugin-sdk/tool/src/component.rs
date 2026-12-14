//! Static reading of a component: validation, top-level imports with the
//! functions each instance import uses, and top-level exports with their
//! types. No Wasmtime. Imports and export types are described exactly the
//! way the runtime describes them at load
//! ([`peckboard_plugin_manifest::EffectiveImport`],
//! [`peckboard_plugin_manifest::exports`]), so `check` and the runtime
//! refuse the same components.

use peckboard_plugin_manifest::exports::{render_func, render_result};
use peckboard_plugin_manifest::{EffectiveImport, ExportSig, NOT_AN_INSTANCE};
use wasmparser::component_types::{ComponentDefinedType, ComponentEntityType, ComponentValType};
use wasmparser::types::TypesRef;
use wasmparser::{Encoding, Parser, Payload, PrimitiveValType, Validator};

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
    /// For a function, its type in the text form of
    /// [`peckboard_plugin_manifest::exports`].
    pub signature: Option<String>,
}

impl Export {
    /// The export as the shared export check sees it.
    pub fn sig(&self) -> ExportSig {
        ExportSig {
            name: self.name.clone(),
            func: self.signature.clone(),
        }
    }
}

fn render_val(types: TypesRef<'_>, t: &ComponentValType) -> String {
    match t {
        ComponentValType::Primitive(PrimitiveValType::String) => "string".into(),
        ComponentValType::Primitive(_) => "other".into(),
        ComponentValType::Type(id) => match &types[*id] {
            ComponentDefinedType::Primitive(PrimitiveValType::String) => "string".into(),
            ComponentDefinedType::Result { ok, err, .. } => render_result(
                ok.as_ref().map(|t| render_val(types, t)).as_deref(),
                err.as_ref().map(|t| render_val(types, t)).as_deref(),
            ),
            _ => "other".into(),
        },
    }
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
    // The runtime engine's feature set: a component that passes `check`
    // compiles at install (no threads, shared memories or GC types).
    let types = Validator::new_with_features(peckboard_plugin_manifest::engine_features())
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
            let mut functions = Vec::new();
            let mut other_items = Vec::new();
            match types.component_item_for_import(&name).map(|i| &i.ty) {
                Some(ComponentEntityType::Instance(id)) => {
                    for (n, item) in types[*id].exports.iter() {
                        match item.ty {
                            ComponentEntityType::Func(_) => functions.push(n.to_string()),
                            _ => other_items.push(n.to_string()),
                        }
                    }
                }
                _ => other_items.push(NOT_AN_INSTANCE.to_string()),
            }
            EffectiveImport {
                name,
                functions,
                other_items,
            }
        })
        .collect();
    let exports = export_names
        .into_iter()
        .map(|name| {
            let (kind, signature) = match types.component_item_for_export(&name).map(|i| &i.ty) {
                Some(ComponentEntityType::Func(id)) => {
                    let f = &types[*id];
                    let params: Vec<String> =
                        f.params.iter().map(|(_, t)| render_val(types, t)).collect();
                    let result = f.result.as_ref().map(|t| render_val(types, t));
                    (
                        ExportKind::Func,
                        Some(render_func(f.async_, &params, result.as_deref())),
                    )
                }
                _ => (ExportKind::Other, None),
            };
            Export {
                name,
                kind,
                signature,
            }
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
                kind: ExportKind::Func,
                signature: Some("func()".into()),
            }]
        );
    }

    #[test]
    fn refuses_core_modules_and_garbage() {
        let core = wat::parse_str("(module)").unwrap();
        assert!(analyze(&core).unwrap_err().contains("core module"));
        assert!(analyze(b"nope").unwrap_err().contains("not a WebAssembly"));
    }

    /// A13 follow-up, Nit 2: a shared memory (threads) is refused by the
    /// engine at install, so `check` refuses it too (it used to pass with
    /// the default feature set).
    #[test]
    fn validates_with_the_engine_feature_set() {
        let shared =
            wat::parse_str(r#"(component (core module (memory (export "m") 1 1 shared)))"#)
                .unwrap();
        let err = analyze(&shared).unwrap_err();
        assert!(err.contains("invalid component"), "{err}");
        let plain = wat::parse_str("(component (core module (memory 1)))").unwrap();
        analyze(&plain).unwrap();
    }
}
