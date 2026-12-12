//! Read routes: `list`, `stat`, `text`, `hex`, `archive`, `search`,
//! `grants`, and the JWT-less raw media route.

use std::sync::Arc;

use axum::{
    Extension, Json,
    body::{Body, Bytes},
    extract::{Path, Query, State, rejection::JsonRejection, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::auth::middleware::AuthUser;
use crate::service::folder_files::grants::{self, Disposition, Grant};
use crate::service::folder_files::jail::ValidatedTree;
use crate::service::folder_files::{FileClass, FilesError, discovery, jail, listing};
use crate::state::AppState;

pub const MAX_GRANT_ITEMS: usize = 100;
const DEFAULT_TEXT_LIMIT: usize = 256 * 1024;
const DEFAULT_HEX_LIMIT: usize = 4096;

/// Run blocking jail work off the async runtime.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, FilesError> + Send + 'static,
) -> Result<T, FilesError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| FilesError::Internal(e.to_string()))?
}

fn bad_query(e: QueryRejection) -> FilesError {
    FilesError::BadRequest(e.body_text())
}

fn json_or_error<T: Serialize>(r: Result<T, FilesError>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
pub struct TreePathQuery {
    #[serde(default)]
    tree: String,
    #[serde(default)]
    path: String,
}

async fn tree_for(
    state: &AppState,
    folder_id: &str,
    tree: &str,
) -> Result<ValidatedTree, FilesError> {
    discovery::validate_tree(state, folder_id, tree).await
}

/// GET /api/folders/{id}/files/list?tree&path
pub async fn list(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<TreePathQuery>, QueryRejection>,
) -> Response {
    json_or_error(
        async {
            let Query(q) = q.map_err(bad_query)?;
            let tree = tree_for(&state, &id, &q.tree).await?;
            listing::list(&state, &tree, &q.path).await
        }
        .await,
    )
}

/// GET /api/folders/{id}/files/stat?tree&path
pub async fn stat(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<TreePathQuery>, QueryRejection>,
) -> Response {
    json_or_error(
        async {
            let Query(q) = q.map_err(bad_query)?;
            let tree = tree_for(&state, &id, &q.tree).await?;
            blocking(move || listing::stat(&tree, &q.path)).await
        }
        .await,
    )
}

#[derive(Deserialize)]
pub struct WindowQuery {
    #[serde(default)]
    tree: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    offset: u64,
    limit: Option<usize>,
    generation: Option<String>,
}

/// GET /api/folders/{id}/files/text?tree&path&offset&limit&generation
pub async fn text(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<WindowQuery>, QueryRejection>,
) -> Response {
    json_or_error(
        async {
            let Query(q) = q.map_err(bad_query)?;
            let tree = tree_for(&state, &id, &q.tree).await?;
            blocking(move || {
                listing::text(
                    &tree,
                    &q.path,
                    q.offset,
                    q.limit.unwrap_or(DEFAULT_TEXT_LIMIT),
                    q.generation.as_deref(),
                )
            })
            .await
        }
        .await,
    )
}

/// GET /api/folders/{id}/files/hex?tree&path&offset&limit&generation
pub async fn hex(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<WindowQuery>, QueryRejection>,
) -> Response {
    let page = async {
        let Query(q) = q.map_err(bad_query)?;
        let tree = tree_for(&state, &id, &q.tree).await?;
        blocking(move || {
            listing::hex(
                &tree,
                &q.path,
                q.offset,
                q.limit.unwrap_or(DEFAULT_HEX_LIMIT),
                q.generation.as_deref(),
            )
        })
        .await
    }
    .await;
    let page = match page {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let mut resp = Response::new(Body::from(page.bytes));
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Ok(v) = HeaderValue::from_str(&page.generation) {
        h.insert("x-file-generation", v);
    }
    h.insert("x-file-size", HeaderValue::from(page.size));
    resp
}

/// GET /api/folders/{id}/files/archive?tree&path
pub async fn archive(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<TreePathQuery>, QueryRejection>,
) -> Response {
    json_or_error(
        async {
            let Query(q) = q.map_err(bad_query)?;
            let tree = tree_for(&state, &id, &q.tree).await?;
            blocking(move || listing::archive(&tree, &q.path)).await
        }
        .await,
    )
}

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    tree: String,
    #[serde(default)]
    q: String,
    class: Option<FileClass>,
}

/// GET /api/folders/{id}/files/search?tree&q&class
pub async fn search(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Result<Query<SearchQuery>, QueryRejection>,
) -> Response {
    json_or_error(
        async {
            let Query(q) = q.map_err(bad_query)?;
            let tree = tree_for(&state, &id, &q.tree).await?;
            blocking(move || listing::search(&tree, &q.q, q.class)).await
        }
        .await,
    )
}

#[derive(Deserialize)]
pub struct GrantItem {
    path: String,
    #[serde(default = "default_disposition")]
    disposition: Disposition,
}

fn default_disposition() -> Disposition {
    Disposition::Inline
}

#[derive(Deserialize)]
pub struct GrantsRequest {
    #[serde(default)]
    tree: String,
    items: Vec<GrantItem>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum GrantResult {
    Ok {
        path: String,
        url: String,
        generation: String,
    },
    Err {
        path: String,
        error: String,
    },
}

#[derive(Serialize)]
pub struct GrantsResponse {
    grants: Vec<GrantResult>,
    expires_ms: i64,
}

/// POST /api/folders/{id}/files/grants — media links, batch ≤ 100. A bad
/// item is a per-item `error`, never a request failure.
pub async fn grants(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Extension(user): Extension<AuthUser>,
    body: Result<Json<GrantsRequest>, JsonRejection>,
) -> Response {
    json_or_error(
        async {
            let Json(body) = body.map_err(|e| FilesError::BadRequest(e.body_text()))?;
            if body.items.len() > MAX_GRANT_ITEMS {
                return Err(FilesError::BadRequest(format!(
                    "At most {MAX_GRANT_ITEMS} items per request"
                )));
            }
            let tree = tree_for(&state, &id, &body.tree).await?;
            let session = state
                .db
                .get_auth_session(&user.session_id)
                .await
                .map_err(|e| FilesError::Internal(e.to_string()))?
                .ok_or_else(|| FilesError::Forbidden("Your sign-in has ended".into()))?;
            let expires_ms = grants::expiry_ms(grants::now_ms(), session.expires_at);
            let tree_rel = tree.rel().to_string();
            let items = body.items;
            let resolved = blocking(move || {
                Ok(items
                    .into_iter()
                    .map(|it| {
                        let r = jail::resolve_file(&tree, &it.path).map(|f| f.generation());
                        (it, r)
                    })
                    .collect::<Vec<_>>())
            })
            .await?;
            let grants = resolved
                .into_iter()
                .map(|(it, r)| match r {
                    Ok(generation) => {
                        let gid = grants::issue(Grant {
                            folder_id: id.clone(),
                            tree: tree_rel.clone(),
                            path: it.path.clone(),
                            auth_session_id: user.session_id.clone(),
                            generation: generation.clone(),
                            disposition: it.disposition,
                            expires_ms,
                        });
                        GrantResult::Ok {
                            path: it.path,
                            url: grants::url(&gid),
                            generation,
                        }
                    }
                    Err(e) => GrantResult::Err {
                        path: it.path,
                        error: e.message(),
                    },
                })
                .collect();
            Ok(GrantsResponse { grants, expires_ms })
        }
        .await,
    )
}

/// GET /api/folder-files/raw/{grant} — bytes with single-range support.
/// No JWT: the grant is the credential, and every request (ranges
/// included) repeats the grant, session, admin, jail and generation checks.
pub async fn raw(
    State(state): State<Arc<AppState>>,
    Path(grant_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !cfg!(target_os = "linux") {
        return FilesError::Unsupported.into_response();
    }
    let Some(grant) = grants::lookup(&grant_id) else {
        return FilesError::Forbidden("This media link is no longer valid".into()).into_response();
    };
    if let Err(e) = grants::authorize(&state, &grant).await {
        return e.into_response();
    }
    let tree = match discovery::validate_tree(&state, &grant.folder_id, &grant.tree).await {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let path = grant.path.clone();
    let want = grant.generation.clone();
    let file = match blocking(move || {
        let f = jail::resolve_file(&tree, &path)?;
        if f.generation() != want {
            return Err(FilesError::Changed);
        }
        Ok(f)
    })
    .await
    {
        Ok(f) => f,
        Err(e) => return e.into_response(),
    };
    let size = file.meta().size;
    let name = grant
        .path
        .rsplit('/')
        .find(|p| !p.is_empty())
        .unwrap_or("file")
        .to_string();
    let inline = match grant.disposition {
        Disposition::Inline => crate::routes::shared_files::inline_content_type(
            &crate::service::shared_files::guess_mime(&name),
        ),
        Disposition::Attachment => None,
    };
    let content_type = inline.unwrap_or("application/octet-stream");

    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (start, end, status) = match crate::service::shared_files::parse_range(range, size) {
        Ok(Some((s, e))) => (s, e, StatusCode::PARTIAL_CONTENT),
        Ok(None) => (0, size.saturating_sub(1), StatusCode::OK),
        Err(()) => {
            let mut r = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                r.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            return r;
        }
    };
    let len = if size == 0 { 0 } else { end - start + 1 };
    let mut f = tokio::fs::File::from_std(file.into_file());
    if start > 0
        && let Err(e) = f.seek(std::io::SeekFrom::Start(start)).await
    {
        return FilesError::Internal(e.to_string()).into_response();
    }
    // 64 KiB chunks; `fuse` because hyper may poll once more after the end.
    // A response already streaming finishes even if the session ends.
    let stream = futures_util::stream::unfold(Some(f.take(len)), |r| async move {
        let mut r = r?;
        let mut buf = vec![0u8; 64 * 1024];
        match r.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Bytes::from(buf)), Some(r)))
            }
            Err(e) => Some((Err::<Bytes, _>(e), None)),
        }
    });
    let stream = futures_util::StreamExt::fuse(stream);

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}"))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    if inline.is_none()
        && let Ok(v) =
            HeaderValue::from_str(&crate::routes::attachments::content_disposition(&name))
    {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}
