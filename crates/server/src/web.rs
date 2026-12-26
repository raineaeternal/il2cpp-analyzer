//! The API and the pages.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use analyzer::symbols::read_so;
use anyhow::{Context, anyhow};
use askama::Template;
use axum::body::Bytes;
use axum::extract::multipart::{Field, MultipartRejection};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tower_http::cors::CorsLayer;
use tower_http::decompression::RequestDecompressionLayer;

use crate::crashes::Crashes;
use crate::remote::Remote;
use crate::search::Filter;
use crate::upload::Upload;

const MEGABYTE: usize = 1024 * 1024;
const MAX_JSON: usize = 32 * MEGABYTE;
const MAX_DEBUG_FILE: usize = 128 * MEGABYTE;

#[derive(Clone)]
struct App {
    crashes: Crashes,
    remote: Arc<Remote>,
}

pub fn router(crashes: Crashes) -> anyhow::Result<Router> {
    let app = App {
        crashes,
        remote: Arc::new(Remote::new()?),
    };
    // A little more than the file, for the rest of the form.
    let debug_file = DefaultBodyLimit::max(MAX_DEBUG_FILE + MEGABYTE);
    Ok(Router::new()
        .route("/", get(Html(include_str!("../pages/index.html"))))
        .route(
            "/uploadDebug",
            get(Html(include_str!("../pages/uploadDebug.html"))),
        )
        .route("/crashes", get(crashes_page))
        .route("/crashes/", get(crashes_page))
        .route("/crashes/latest", get(latest_crash))
        .route(
            "/crashes/{id}",
            get(Html(include_str!("../pages/crash.html"))),
        )
        .route("/api/versions", get(versions))
        .route("/api/analyze", post(analyze))
        .route("/api/crashes", get(find_crashes))
        .route("/api/crashes/latest", get(latest_crash))
        .route("/api/crashes/{id}", get(get_crash))
        .route("/api/upload", post(upload))
        .route("/api/uploadDebug", post(upload_debug).layer(debug_file))
        // The limit is for the size after decompression.
        .layer(DefaultBodyLimit::max(MAX_JSON))
        .layer(RequestDecompressionLayer::new())
        .layer(CorsLayer::permissive())
        .with_state(app))
}

/// An error of the server, not of the visitor. The details are only logged.
struct ServerError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for ServerError {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        eprintln!("{:#}", self.0);
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    }
}

type Result<T = Response> = std::result::Result<T, ServerError>;

fn bad_request(body: Value) -> Response {
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

async fn versions(State(app): State<App>) -> Json<Value> {
    Json(json!({ "versions": app.crashes.analyzer.files.symbols().names() }))
}

/// Analyzes the first of these that is not empty.
#[derive(Default, Deserialize)]
#[serde(default)]
struct AnalyzeRequest {
    buildids: Option<HashMap<String, Vec<Value>>>,
    url: Option<String>,
    stacktrace: Option<String>,
}

async fn analyze(State(app): State<App>, body: Bytes) -> Result {
    if body.is_empty() {
        return Ok(bad_request(json!({ "error": "No body!" })));
    }
    let request: AnalyzeRequest = match serde_json::from_str(&String::from_utf8_lossy(&body)) {
        Ok(request) => request,
        Err(e) => return Ok(bad_request(json!({ "error": e.to_string() }))),
    };
    let analyzer = &app.crashes.analyzer;
    if let Some(addresses) = request.buildids.filter(|ids| !ids.is_empty()) {
        let result = analyzer.lookup(addresses).await?;
        return Ok(Json(json!({ "result": result })).into_response());
    }
    let stacktrace = if let Some(url) = request.url.filter(|url| !url.is_empty()) {
        match app.remote.stacktrace(&url).await {
            Ok(stacktrace) => stacktrace,
            Err(e) => {
                eprintln!("Cannot load a stack trace: {e:#}");
                return Ok(bad_request(json!({ "error": "Couldn't load url!" })));
            }
        }
    } else if let Some(stacktrace) = request.stacktrace.filter(|text| !text.is_empty()) {
        stacktrace
    } else {
        let error = "No buildids, stacktrace or url!";
        return Ok(bad_request(json!({ "error": error })));
    };
    let stacktrace = analyzer.stacktrace(stacktrace).await?;
    Ok(Json(json!({ "stacktrace": stacktrace })).into_response())
}

/// The search form sends all fields, also the empty ones.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CrashesQuery {
    search: Option<String>,
    user_id: Option<String>,
    /// The number of days.
    date: Option<String>,
    version: Option<String>,
    limit: Option<String>,
}

impl CrashesQuery {
    fn filter(self) -> anyhow::Result<Filter> {
        let filled = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
        let days = filled(self.date).and_then(|days| days.trim().parse().ok());
        let limit = match filled(self.limit) {
            Some(limit) => limit.trim().parse().context("limit must be a number")?,
            None => 200,
        };
        Ok(Filter {
            search: filled(self.search),
            user_id: filled(self.user_id),
            game_version: filled(self.version).filter(|version| version != "all"),
            uploaded_after: days
                .filter(|days| (1..=365).contains(days))
                .map(|days| Utc::now() - Duration::days(days)),
            limit,
        })
    }
}

async fn find_crashes(State(app): State<App>, Query(query): Query<CrashesQuery>) -> Response {
    let result = match query.filter() {
        Ok(filter) => app.crashes.find(filter).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(crashes) => Json(crashes).into_response(),
        Err(e) => bad_request(json!({ "message": e.to_string() })),
    }
}

/// Redirects `latest` to the ID of the newest crash.
async fn latest_crash(State(app): State<App>) -> Result {
    let filter = Filter {
        limit: 1,
        ..Filter::default()
    };
    Ok(match app.crashes.find(filter).await?.first() {
        Some(crash) => {
            let location = format!("./{}", crash.crash_id);
            (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    })
}

#[derive(Deserialize)]
struct CrashQuery {
    original: Option<String>,
}

async fn get_crash(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<CrashQuery>,
) -> Result {
    let original = query
        .original
        .is_some_and(|text| text.eq_ignore_ascii_case("true"));
    Ok(match app.crashes.db.get(&id, original).await? {
        Some(crash) => Json(crash).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    })
}

/// The reply is plain text: the ID of the crash, or what is wrong.
async fn upload(State(app): State<App>, body: Bytes) -> Result {
    Ok(match Upload::from_json(&body) {
        Ok(upload) => app.crashes.upload(&upload).await?.into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, message).into_response(),
    })
}

async fn upload_debug(
    State(app): State<App>,
    form: std::result::Result<Multipart, MultipartRejection>,
) -> Result {
    let failed = |message: &str| Ok(bad_request(json!({ "message": message })));
    let Ok(mut form) = form else {
        return failed("No file!");
    };
    let field = loop {
        match form.next_field().await {
            Ok(Some(field)) if field.name() == Some("debugFile") => break field,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return failed("No file!"),
        }
    };

    let files = app.crashes.analyzer.files.clone();
    let file = files.temporary()?;
    let mut writer = tokio::fs::File::from_std(file.reopen()?);
    match copy(field, &mut writer).await {
        Ok(()) => {}
        Err(CopyError::Upload(message)) => return failed(&message),
        Err(CopyError::Disk(e)) => return Err(anyhow!(e).into()),
    }

    let result = tokio::task::spawn_blocking(move || {
        let build_id = match read_so(file.path()) {
            Ok(Some((build_id, true))) => build_id,
            Ok(_) => return Ok(Err("Can't find debug sections!")),
            Err(_) => return Ok(Err("Invalid elf file!")),
        };
        files.store(file, &PathBuf::from(format!("uploaded/{build_id}.so")))?;
        anyhow::Ok(Ok(build_id))
    });
    Ok(match result.await?? {
        Ok(build_id) => {
            println!("Uploaded {build_id}");
            Json(json!({ "buildId": build_id })).into_response()
        }
        Err(message) => bad_request(json!({ "message": message })),
    })
}

enum CopyError {
    Upload(String),
    Disk(std::io::Error),
}

/// Writes an uploaded file to the disk part by part, so it needs little memory.
async fn copy(
    mut field: Field<'_>,
    writer: &mut tokio::fs::File,
) -> std::result::Result<(), CopyError> {
    let mut size = 0;
    loop {
        let part = match field.chunk().await {
            Ok(Some(part)) => part,
            Ok(None) => break,
            Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                return Err(CopyError::Upload("File is too large!".into()));
            }
            Err(e) => return Err(CopyError::Upload(e.body_text())),
        };
        size += part.len();
        if size > MAX_DEBUG_FILE {
            return Err(CopyError::Upload("File is too large!".into()));
        }
        writer.write_all(&part).await.map_err(CopyError::Disk)?;
    }
    writer.flush().await.map_err(CopyError::Disk)
}

#[derive(Template)]
#[template(path = "crashes.html")]
struct CrashesPage {
    /// The full version and its short name, newest first.
    versions: Vec<(String, String)>,
}

async fn crashes_page(State(app): State<App>) -> Result {
    let symbols = app.crashes.analyzer.files.symbols();
    let mut versions: Vec<_> = symbols.beat_saber_versions().into_keys().collect();
    versions.sort_by_cached_key(|version| std::cmp::Reverse(numbers(version)));
    let versions = versions
        .into_iter()
        .map(|version| {
            let name = short_version(&version);
            (version, name)
        })
        .collect();
    Ok(Html(CrashesPage { versions }.render()?).into_response())
}

/// Leaves out the build numbers. `1.40.7_7060 & 1.40.8_7379` becomes
/// `1.40.7 & 1.40.8`.
fn short_version(version: &str) -> String {
    let mut parts = version.split('_');
    let mut short = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        short.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    short
}

/// The numbers in a version, so 1.9 comes before 1.10.
fn numbers(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|number| number.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::short_version;

    #[test]
    fn shortens_versions() {
        assert_eq!(short_version("1.25.1"), "1.25.1");
        assert_eq!(short_version("1.40.6_6407"), "1.40.6");
        let two = "1.40.7_7060 & 1.40.8_7379";
        assert_eq!(short_version(two), "1.40.7 & 1.40.8");
    }
}
