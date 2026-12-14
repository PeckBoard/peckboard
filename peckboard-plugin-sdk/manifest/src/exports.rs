//! The exports of the world `peckboard:plugin@1.0.0` and the one check of
//! them that `peck-plugin check` and the runtime's load both run.
//!
//! Each side renders the type of every top-level export into the text form
//! below (from `wasmparser` types in the tool, from Wasmtime types in the
//! runtime) and calls [`check_exports`], so the two cannot disagree on what
//! a valid component is.
//!
//! Text form: `func(<param>, ...) -> <result>` (no `-> ...` without a
//! result; `async func` for an async function); value types `string`,
//! `result<ok, err>` with `_` for an absent case, anything else `other`.

/// Every required export and its type in the text form.
pub const REQUIRED_EXPORTS: &[(&str, &str)] = &[
    ("setup", "func() -> result<_, string>"),
    ("handle", "func(string, string) -> result<string, string>"),
    ("shutdown", "func()"),
];

/// One top-level export as seen by a checker: its name and, for a
/// function, its type in the text form (`None` for anything else).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportSig {
    /// Export name.
    pub name: String,
    /// The function type in the text form, or `None` for a non-function.
    pub func: Option<String>,
}

/// Render a function type in the text form.
pub fn render_func(is_async: bool, params: &[String], result: Option<&str>) -> String {
    let mut s = format!(
        "{}func({})",
        if is_async { "async " } else { "" },
        params.join(", ")
    );
    if let Some(r) = result {
        s.push_str(" -> ");
        s.push_str(r);
    }
    s
}

/// Render a `result<ok, err>` value type in the text form.
pub fn render_result(ok: Option<&str>, err: Option<&str>) -> String {
    format!("result<{}, {}>", ok.unwrap_or("_"), err.unwrap_or("_"))
}

/// Check the exports: each required one present, a function, and of the
/// contract's type. Returns every problem, one line each.
pub fn check_exports(found: &[ExportSig]) -> Result<(), Vec<String>> {
    let mut problems = Vec::new();
    for (name, want) in REQUIRED_EXPORTS {
        match found.iter().find(|e| e.name == *name) {
            None => problems.push(format!("missing export '{name}'")),
            Some(ExportSig { func: None, .. }) => {
                problems.push(format!("export '{name}' is not a function"))
            }
            Some(ExportSig {
                func: Some(have), ..
            }) if have != want => problems.push(format!(
                "export '{name}' has type `{have}`, expected `{want}`"
            )),
            Some(_) => {}
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(name: &str, func: Option<&str>) -> ExportSig {
        ExportSig {
            name: name.into(),
            func: func.map(String::from),
        }
    }

    #[test]
    fn contract_exports_pass_and_mistyped_ones_fail() {
        let good: Vec<ExportSig> = REQUIRED_EXPORTS
            .iter()
            .map(|(n, t)| sig(n, Some(t)))
            .collect();
        check_exports(&good).unwrap();
        assert_eq!(
            render_func(
                false,
                &["string".into(), "string".into()],
                Some(&render_result(Some("string"), Some("string")))
            ),
            REQUIRED_EXPORTS[1].1
        );
        let bad = vec![
            sig("setup", Some("func()")),
            sig("handle", None),
            sig("other", Some("func()")),
        ];
        let errs = check_exports(&bad).unwrap_err();
        assert_eq!(errs.len(), 3, "{errs:?}");
        assert!(errs[0].contains("setup"));
        assert!(errs[1].contains("not a function"));
        assert!(errs[2].contains("missing export 'shutdown'"));
    }
}
