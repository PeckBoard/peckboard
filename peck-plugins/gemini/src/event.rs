//! Provider events matching Peckboard's stream wire format.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolImage {
    pub mime_type: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrashKind {
    AuthExpired,
    RateLimit,
    Timeout,
    Interrupted,
    SpawnFailed,
    ResumeFailed,
    ExitedMidTurn,
    NoOutput,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderEvent {
    Started {
        model: String,
        conversation_id: Option<String>,
        #[serde(default)]
        metadata: serde_json::Value,
    },
    Text {
        text: String,
    },
    ToolStart {
        tool_use_id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolEnd {
        tool_use_id: String,
        output: Option<String>,
        error: Option<String>,
        #[serde(default)]
        images: Vec<ToolImage>,
    },
    Usage {
        input_tokens: i64,
        output_tokens: i64,
        cache_read_tokens: i64,
        cache_creation_tokens: i64,
        total_tokens: i64,
        context_tokens: i64,
        model: Option<String>,
        #[serde(default)]
        turn_seq: Option<i32>,
    },
    System {
        text: String,
        subtype: String,
        #[serde(default)]
        detail: serde_json::Value,
    },
    Completed {
        conversation_id: Option<String>,
        #[serde(default)]
        result_meta: serde_json::Value,
    },
    Crashed {
        reason: String,
        #[serde(default)]
        error_kind: CrashKind,
        exit_code: Option<i32>,
        stderr: Option<String>,
    },
}
