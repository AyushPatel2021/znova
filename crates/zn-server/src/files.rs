//! `POST /api/v1/files?model=<id>&field=<name>&name=<file name>`: an upload, the raw bytes as the body
//! (docs/decisions.md 7.8 "The upload path"; the work is `zn_files`'). In order:
//!
//! 1. Files configured (`503 ZN-F230`), then the caller's right to write that field, from the caches
//!    with no statement: read and create or update on the model, the field a stored, writable,
//!    non-secret `file` field. Anything else, an unknown model or field included, is one `404
//!    ZN-F246` naming nothing (rule 9), before the body is read.
//! 2. An upload slot within the user's and the tenant's share (`503 ZN-F236`, never queued), no
//!    `Content-Encoding` (`415 ZN-F239`), the name (`400 ZN-F233`), a declared `Content-Length` within
//!    the limit (`413 ZN-F231`), the tenant's uploads per minute (`429 ZN-F249`).
//! 3. The body into the spool under the pace (`408 ZN-F235`): counted (`413 ZN-F231`), the tenant's
//!    bytes per minute (`429 ZN-F249`), the spool's shares (`503 ZN-F237`).
//! 4. The type from the content: the extension's family (`415 ZN-F234`), the field's `mime`
//!    (`415 ZN-F232`), an image's sides and pixels (`422 ZN-F238`).
//! 5. The commit: 1 round trip for bytes the tenant holds already, 2 for new ones (rule 17;
//!    `tests/roundtrips.rs`), a rejected blob `409 ZN-F241`, a store failure `503 ZN-F244`.
//! 6. The spool file goes and the slot comes back before the answer, so a client's next file finds it
//!    free; an upload that ends anywhere else gives both back on its own.
//!
//! Every touch of the spool file runs on the blocking pool under a file step's permit
//! (`503 ZN-F250` when none comes free), so a stalled disk never holds up another request.
//!
//! The answer is `201` with the file as a record read shows it: `{"id", "name", "previews", "size",
//! "state", "type"}`. The route takes no request slot (`inflight.rs`): an upload holds its own slot of
//! `ZN_FILES_UPLOADS`, and it is exempt from `ZN_REQUEST_TIMEOUT_MS` and `ZN_BODY_LIMIT_BYTES`,
//! bounded by `ZN_FILES_UPLOAD_TIMEOUT_MS`, `ZN_FILES_UPLOAD_MIN_RATE` and `ZN_FILES_MAX_BYTES`
//! instead ([`exempt`]).

use std::pin::Pin;
use std::time::Instant;

use axum::Router;
use axum::body::{Body, HttpBody as _};
use axum::extract::{Request, State};
use axum::http::header::{CONTENT_ENCODING, CONTENT_LENGTH};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use axum::routing::post;
use serde_json::json;
use zn_engine::compile::{Access, Compiler};
use zn_engine::manifest::FieldKind;
use zn_engine::registry::{Field, Model, Operation, Storage};
use zn_files::error::code as files_code;
use zn_files::{FilesError, Meta, Pace, name, types};

use crate::caller::Caller;
use crate::error::{ApiError, code};
use crate::state::AppState;

/// The files routes, to nest under `/api/v1`.
pub fn routes() -> Router<AppState> {
    Router::new().route("/files", post(upload))
}

/// Whether `req` is an upload, which [`crate::harden::layer`] leaves to its own bounds.
#[must_use]
pub fn exempt(req: &Request) -> bool {
    req.method() == Method::POST && req.uri().path() == "/api/v1/files"
}

/// The one refusal of an upload to a field the caller cannot write, or that does not exist.
fn no_target() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        files_code::NO_TARGET,
        "no such file field to upload to",
    )
}

/// The answer of a filestore refusal: its status, its code, its message and `Retry-After`.
fn api(e: &FilesError) -> ApiError {
    let status = match e {
        FilesError::NotConfigured
        | FilesError::Busy(_)
        | FilesError::SpoolFull
        | FilesError::Steps { .. }
        | FilesError::Store(_) => StatusCode::SERVICE_UNAVAILABLE,
        FilesError::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        FilesError::TypeNotAllowed { .. } | FilesError::Extension { .. } | FilesError::Encoded => {
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        }
        FilesError::Name(_) => StatusCode::BAD_REQUEST,
        FilesError::TooSlow { .. } => StatusCode::REQUEST_TIMEOUT,
        FilesError::Image { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        FilesError::Rejected { .. } => StatusCode::CONFLICT,
        FilesError::Rate { .. } => StatusCode::TOO_MANY_REQUESTS,
        FilesError::Setting { .. } | FilesError::Mismatch { .. } => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
        FilesError::Db(db) => return ApiError::db(db),
        FilesError::Spool(_) | FilesError::Raced | FilesError::MixedTenants => {
            return ApiError::internal(&format!("upload: {e}"));
        }
    };
    let Some(code) = e.code() else {
        return ApiError::internal(&format!("upload: {e}"));
    };
    if let FilesError::Store(detail) = e {
        tracing::warn!(code, detail = %detail, "the file store failed an upload");
    }
    // `ZN-F248` is logged with its key where the store finds it (`zn_files` store `mismatch`).
    let text = e.to_string();
    let message = text
        .strip_prefix(code)
        .and_then(|t| t.strip_prefix(": "))
        .unwrap_or(&text)
        .to_owned();
    let mut answer = ApiError::new(status, code, message);
    answer.retry_after = e.retry_after();
    answer
}

/// The query's three values, percent-decoded.
#[derive(Debug, Default, PartialEq, Eq)]
struct Query {
    model: String,
    field: String,
    /// `None` when the name's bytes are not UTF-8 (`ZN-F233`).
    name: Option<String>,
}

fn hex(b: u8) -> Option<u8> {
    char::from(b)
        .to_digit(16)
        .and_then(|d| u8::try_from(d).ok())
}

/// `%XX` and `+` (a space, as a form encodes it) decoded; `None` for a broken escape.
fn decode(raw: &str) -> Option<Vec<u8>> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hi = bytes.get(i + 1).copied().and_then(hex)?;
                let lo = bytes.get(i + 2).copied().and_then(hex)?;
                out.push(hi << 4 | lo);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(out)
}

impl Query {
    /// The query string's `model`, `field` and `name`, each exactly once and nothing else.
    fn parse(query: Option<&str>) -> Result<Self, ApiError> {
        let mut got: [Option<Vec<u8>>; 3] = [None, None, None];
        for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let slot = match key {
                "model" => 0,
                "field" => 1,
                "name" => 2,
                _ => {
                    return Err(ApiError::shape(
                        "?",
                        format!("unknown query parameter {key:?}: only model, field and name"),
                    ));
                }
            };
            if got[slot].is_some() {
                return Err(ApiError::shape(
                    format!("?{key}"),
                    format!("{key} is given twice"),
                ));
            }
            let value = decode(value).ok_or_else(|| {
                ApiError::shape(
                    format!("?{key}"),
                    format!("{key} has a broken percent escape"),
                )
            })?;
            got[slot] = Some(value);
        }
        let [model, field, name] = got;
        let text = |v: Option<Vec<u8>>, key: &str| -> Result<String, ApiError> {
            let v =
                v.ok_or_else(|| ApiError::shape(format!("?{key}"), format!("{key} is required")))?;
            String::from_utf8(v).map_err(|_| no_target())
        };
        let model = text(model, "model")?;
        let field = text(field, "field")?;
        let name = name.ok_or_else(|| ApiError::shape("?name", "name is required"))?;
        Ok(Self {
            model,
            field,
            name: String::from_utf8(name).ok(),
        })
    }
}

/// The model and field an upload goes to, when the caller may write it.
fn target<'a>(
    state: &'a AppState,
    caller: &Caller,
    model: &str,
    field: &str,
) -> Result<(&'a Model, &'a Field), ApiError> {
    let model = state.registry().model(model).ok_or_else(no_target)?;
    let field = model
        .field(field)
        .filter(|f| {
            matches!(f.kind, FieldKind::File { .. })
                && !f.secret
                && !f.readonly
                && f.compute.is_none()
                && matches!(f.storage, Storage::Column(_))
        })
        .ok_or_else(no_target)?;
    let mut compiler = Compiler::new(state.registry(), &caller.ctx);
    let mut may = |op| {
        matches!(
            compiler.access(model.handle(), &caller.roles, op),
            Ok(Access::Allow(_))
        )
    };
    if may(Operation::Read) && (may(Operation::Create) || may(Operation::Update)) {
        Ok((model, field))
    } else {
        Err(no_target())
    }
}

/// The declared `Content-Length`, when there is a valid one.
fn declared_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
}

/// Uploads one file; `201` with its metadata.
async fn upload(
    State(state): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Result<Response, ApiError> {
    let files = state
        .files()
        .ok_or_else(|| api(&FilesError::NotConfigured))?;
    let query = Query::parse(uri.query())?;
    let (model, field) = target(&state, &caller, &query.model, &query.field)?;
    let FieldKind::File { max_bytes, mime } = &field.kind else {
        return Err(no_target());
    };
    let user = caller.user.ok_or_else(no_target)?;
    let settings = files.settings();
    let slot = files.admit(caller.tenant(), user)?;
    if headers.contains_key(CONTENT_ENCODING) {
        return Err(api(&FilesError::Encoded));
    }
    let name = query
        .name
        .as_deref()
        .ok_or(FilesError::Name("is not UTF-8"))
        .and_then(|n| name::check(n, settings.name_bytes))?;
    let limit = max_bytes.map_or(settings.max_bytes, |m| m.min(settings.max_bytes));
    if declared_length(&headers).is_some_and(|n| n > limit) {
        return Err(api(&FilesError::TooLarge { limit }));
    }
    let started = Instant::now();
    let mut pace = Pace::new(started, settings);
    let mut upload = by(pace.ends(), files.begin(slot, limit, started)).await?;
    // Making the spool file may have waited for a busy disk, which the client's rate does not pay for.
    pace.opened(Instant::now());
    let mut body = body;
    loop {
        let deadline = tokio::time::Instant::from_std(pace.deadline());
        let frame = tokio::time::timeout_at(
            deadline,
            std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)),
        )
        .await;
        match frame {
            Err(_) => pace.waited(Instant::now())?,
            Ok(None) => break,
            Ok(Some(Err(_))) => {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    code::MALFORMED_JSON,
                    "the body could not be read",
                ));
            }
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    let now = Instant::now();
                    pace.arrived(now, data.len() as u64)?;
                    by(pace.ends(), upload.push(&data, now)).await?;
                }
            }
        }
    }
    let spooled = by(pace.ends(), upload.finish()).await?;
    let served = types::served(&spooled.sniffed, name::extension(&name).as_deref())?;
    types::allowed(&spooled.sniffed, served, mime)?;
    types::image_fits(&spooled.sniffed, settings.image_side, settings.image_pixels)?;
    let key = format!("{}:{}", field.key.declared_by, field.key.stable_id);
    let meta = Meta {
        name: &name,
        served,
        model: &model.id,
        field: &key,
        created_by: user,
    };
    let stored = files.commit(state.db(), &spooled, &meta).await?;
    let size = spooled.len;
    spooled.remove().await;
    let answer = json!({
        "id": stored.file,
        "name": name,
        "previews": [],
        "size": size,
        "state": stored.state,
        "type": served,
    });
    Ok(crate::error::json(StatusCode::CREATED, &answer))
}

/// `step` (the spool file made, a write to it, the sniff) within the request's time: past `ends` it is
/// `408 ZN-F235` like a slow body, so a stalled spool disk never holds an upload slot for longer
/// than `ZN_FILES_UPLOAD_TIMEOUT_MS`. The store's own calls are bounded by
/// `ZN_FILES_STORE_TIMEOUT_MS` inside the commit.
async fn by<T>(
    ends: Instant,
    step: impl Future<Output = Result<T, FilesError>>,
) -> Result<T, FilesError> {
    tokio::time::timeout_at(tokio::time::Instant::from_std(ends), step)
        .await
        .map_err(|_| FilesError::TooSlow {
            setting: "ZN_FILES_UPLOAD_TIMEOUT_MS",
        })?
}

impl From<FilesError> for ApiError {
    fn from(e: FilesError) -> Self {
        api(&e)
    }
}

#[cfg(test)]
mod tests;
