//! Questions to the user (`ask_user`, `get_answer`, `session_questions`,
//! `answer_question`).

use std::sync::Arc;

use serde::Deserialize;

use super::context::{InvocationContext, LiveHost, UserContext};
use super::{error_json, fetch_visible_session};
use crate::db::Db;

// ── Interactive user prompts (ask / read-answer) ──────────────────────
//
// `peckboard_ask_user` emits a single-question prompt to the caller's own
// session (via the `LiveHost` seam, which broadcasts so the UI renders it
// live), carrying an opaque `token`. The worker's turn then ends; when the
// user answers, core resumes the session. On the resumed turn the plugin calls
// `peckboard_get_answer` with the same `token` to read the user's *real* answer
// out of the session's event log — core is the source of truth, so the agent
// can't forge an approval. This is the substrate for the common-tools
// `run_command` per-command approval flow.

#[derive(Deserialize)]
struct AskUserRequest {
    question: String,
    #[serde(default)]
    options: Vec<String>,
    token: String,
    /// Optional explicit target: a session visible to the caller. Defaults
    /// to the caller's own session (the MCP invocation's).
    #[serde(default)]
    session_id: Option<String>,
    /// Optional: session the user's ANSWER should resume (instead of the
    /// session carrying the question). Must be visible to the caller.
    #[serde(default)]
    redirect_session_id: Option<String>,
}

#[derive(Deserialize)]
struct GetAnswerRequest {
    token: String,
    /// Optional explicit target: the session carrying the question — must be
    /// visible to the caller. Defaults to the caller's own session.
    #[serde(default)]
    session_id: Option<String>,
}

/// `peckboard_ask_user` — emit a prompt to the caller's session (or, with an
/// explicit `session_id`, to another session visible to the caller — e.g. the
/// pre-hatcher asking a clarifying question on the chat session it is
/// enriching). Returns `{"ok": true}` (fire-and-forget) or an error if there
/// is no target session / no live host bound (headless).
pub(crate) fn ask_user_impl(
    db: &Db,
    inv: &InvocationContext,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    let req: AskUserRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let session_id = match req.session_id.as_deref() {
        Some(sid) => match fetch_visible_session(db, sid.trim(), inv) {
            Ok(s) => s.id,
            Err(e) => return error_json(e),
        },
        None => match inv.session_id.clone() {
            Some(s) => s,
            None => {
                return error_json(
                    "no caller session; pass session_id or call during an MCP invocation",
                );
            }
        },
    };
    let redirect = match req.redirect_session_id.as_deref() {
        Some(rid) => match fetch_visible_session(db, rid.trim(), inv) {
            Ok(s) => Some(s.id),
            Err(e) => return error_json(e),
        },
        None => None,
    };
    if req.question.trim().is_empty() {
        return error_json("question is required");
    }
    if req.token.trim().is_empty() {
        return error_json("token is required");
    }
    let Some(live) = live else {
        return error_json("interactive prompts unavailable (no live host bound)");
    };
    live.ask_user(session_id, req.question, req.options, req.token, redirect);
    serde_json::json!({ "ok": true }).to_string()
}

/// `peckboard_get_answer` — resolve the answer to a plugin-emitted question
/// carrying `token` in the caller's session (or, with an explicit
/// `session_id`, another session visible to the caller). Returns
/// `{"status": "pending" | "answered" | "unknown", "answer"?, "rejected"?}`.
/// `unknown` means no question with that token exists for that session.
pub(crate) fn get_answer_impl(db: &Db, inv: &InvocationContext, input: &str) -> String {
    let req: GetAnswerRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let session_id = match req.session_id.as_deref() {
        Some(sid) => match fetch_visible_session(db, sid.trim(), inv) {
            Ok(s) => s.id,
            Err(e) => return error_json(e),
        },
        None => match inv.session_id.clone() {
            Some(s) => s,
            None => {
                return error_json(
                    "no caller session; pass session_id or call during an MCP invocation",
                );
            }
        },
    };
    let events = match db.list_events_by_session_blocking(&session_id) {
        Ok(e) => e,
        Err(e) => return error_json(e.to_string()),
    };

    // Find the question event carrying this token (our own, in this session).
    let mut question_id: Option<String> = None;
    for e in &events {
        if e.kind == "question"
            && let Ok(d) = serde_json::from_str::<serde_json::Value>(&e.data)
            && d.get("approval_token").and_then(|v| v.as_str()) == Some(req.token.as_str())
        {
            question_id = Some(e.id.clone());
            break;
        }
    }
    let Some(qid) = question_id else {
        return serde_json::json!({ "status": "unknown" }).to_string();
    };

    // Find its resolution, if the user has answered yet.
    for e in &events {
        if e.kind != "question-resolved" {
            continue;
        }
        let Ok(d) = serde_json::from_str::<serde_json::Value>(&e.data) else {
            continue;
        };
        let resolved_for = d
            .get("question_id")
            .or_else(|| d.get("questionId"))
            .and_then(|v| v.as_str());
        if resolved_for != Some(qid.as_str()) {
            continue;
        }
        let rejected = d.get("rejected").and_then(|v| v.as_bool()).unwrap_or(false);
        // Our prompt is a single question, so the chosen label is answers["0"].
        let answer = d
            .get("answers")
            .and_then(|a| a.get("0"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        return serde_json::json!({
            "status": "answered",
            "rejected": rejected,
            "answer": answer,
        })
        .to_string();
    }
    serde_json::json!({ "status": "pending" }).to_string()
}

/// JSON request for `peckboard_session_questions`.
#[derive(Deserialize)]
struct SessionQuestionsRequest {
    session_id: String,
}

/// `peckboard_session_questions` — the unresolved `question` events of a
/// session visible to the caller, FULL payloads included (question text,
/// options, card context), unlike the deliberately-slim
/// `peckboard_session_events`. Exists so a UI plugin can render a pending
/// question for the user; gated on the dedicated `worker_questions`
/// permission.
pub(crate) fn session_questions_impl(db: &Db, inv: &InvocationContext, input: &str) -> String {
    let req: SessionQuestionsRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let session = match fetch_visible_session(db, req.session_id.trim(), inv) {
        Ok(s) => s,
        Err(e) => return error_json(e),
    };
    let events = match db.list_events_by_session_blocking(&session.id) {
        Ok(e) => e,
        Err(e) => return error_json(e.to_string()),
    };
    let resolved: std::collections::HashSet<String> = events
        .iter()
        .filter(|e| e.kind == "question-resolved")
        .filter_map(|e| serde_json::from_str::<serde_json::Value>(&e.data).ok())
        .filter_map(|d| {
            d.get("question_id")
                .or_else(|| d.get("questionId"))
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .collect();
    let items: Vec<serde_json::Value> = events
        .iter()
        .filter(|e| e.kind == "question" && !resolved.contains(&e.id))
        .map(|e| {
            serde_json::json!({
                "id": e.id,
                "seq": e.seq,
                "ts": e.ts,
                "data": serde_json::from_str::<serde_json::Value>(&e.data).unwrap_or_default(),
            })
        })
        .collect();
    serde_json::json!({ "questions": items }).to_string()
}

/// JSON request for `peckboard_answer_question`.
#[derive(Deserialize)]
struct AnswerQuestionRequest {
    session_id: String,
    question_id: String,
    #[serde(default)]
    answers: serde_json::Value,
    #[serde(default)]
    rejected: bool,
}

/// `peckboard_answer_question` — resolve a pending question on a session
/// visible to the user, as that user. Validates the question exists in the
/// session and is unresolved, then hands off to the [`LiveHost`], which runs
/// the exact resolution flow of core's own answer route (event + broadcast,
/// expert feed, conversation resume). Requires the trusted [`UserContext`] of
/// an authenticated plugin-UI request: a question is a prompt to the *user*,
/// so only a user-driven surface may answer it — an agent-driven MCP
/// invocation may not.
pub(crate) fn answer_question_impl(
    db: &Db,
    input: &str,
    user: &UserContext,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    let req: AnswerQuestionRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let inv = user.as_invocation();
    let session = match fetch_visible_session(db, req.session_id.trim(), &inv) {
        Ok(s) => s,
        Err(e) => return error_json(e),
    };
    let qid = req.question_id.trim().to_string();
    if qid.is_empty() {
        return error_json("question_id is required");
    }
    let events = match db.list_events_by_session_blocking(&session.id) {
        Ok(e) => e,
        Err(e) => return error_json(e.to_string()),
    };
    if !events.iter().any(|e| e.id == qid && e.kind == "question") {
        return error_json("question not found");
    }
    let already = events.iter().any(|e| {
        e.kind == "question-resolved"
            && serde_json::from_str::<serde_json::Value>(&e.data)
                .ok()
                .and_then(|d| {
                    d.get("question_id")
                        .or_else(|| d.get("questionId"))
                        .and_then(|v| v.as_str())
                        .map(String::from)
                })
                .as_deref()
                == Some(qid.as_str())
    });
    if already {
        return error_json("question already resolved");
    }
    let Some(live) = live else {
        return error_json("live host unavailable; answering requires the running app");
    };
    live.answer_question(
        session.id,
        qid,
        req.answers,
        req.rejected,
        user.user_id.clone(),
    );
    serde_json::json!({ "ok": true }).to_string()
}
