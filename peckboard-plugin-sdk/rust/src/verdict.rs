//! The verdict a plugin returns for hooks that let it allow, change or
//! cancel an operation. Serialized as `{"verdict": "allow" | "cancel" |
//! "skip", …}`, the shape Peckboard reads.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A hook verdict.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// Let the operation proceed, optionally with a changed payload.
    Allow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
    },
    /// Cancel the operation with a reason and optional data for the caller.
    Cancel {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    /// No opinion: pass through unchanged.
    Skip,
}

impl Verdict {
    /// Allow unchanged.
    pub fn allow() -> Verdict {
        Verdict::Allow { payload: None }
    }

    /// Allow with a changed payload.
    pub fn allow_with(payload: Value) -> Verdict {
        Verdict::Allow {
            payload: Some(payload),
        }
    }

    /// Cancel with a reason.
    pub fn cancel(reason: impl Into<String>) -> Verdict {
        Verdict::Cancel {
            reason: reason.into(),
            data: None,
        }
    }

    /// Cancel with a reason and data.
    pub fn cancel_with(reason: impl Into<String>, data: Value) -> Verdict {
        Verdict::Cancel {
            reason: reason.into(),
            data: Some(data),
        }
    }

    /// No opinion.
    pub fn skip() -> Verdict {
        Verdict::Skip
    }

    /// The JSON `handle` returns.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("verdict serializes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_shape() {
        assert_eq!(Verdict::skip().to_json(), r#"{"verdict":"skip"}"#);
        assert_eq!(Verdict::allow().to_json(), r#"{"verdict":"allow"}"#);
        assert_eq!(
            Verdict::allow_with(json!({"a": 1})).to_json(),
            r#"{"verdict":"allow","payload":{"a":1}}"#
        );
        assert_eq!(
            Verdict::cancel_with("no", json!(2)).to_json(),
            r#"{"verdict":"cancel","reason":"no","data":2}"#
        );
        let v: Verdict = serde_json::from_str(r#"{"verdict":"cancel","reason":"x"}"#).unwrap();
        assert_eq!(v, Verdict::cancel("x"));
    }
}
