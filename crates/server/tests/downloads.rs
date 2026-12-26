use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use axum::extract::Path as UrlPath;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use reqwest::Url;
use serde_json::json;
use server::downloads::{Downloads, Sources};
use server::files::SymbolFiles;
use tempfile::TempDir;

const BUILD_ID: &str = "5555555555555555555555555555555555555555";

fn library() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../analyzer/tests/fixtures/dwarf5.so");
    fs::read(path).unwrap()
}

/// A server that acts like both sources. `/files/broken.so` works only after
/// `repaired` is set.
async fn sources(repaired: Arc<AtomicBool>) -> Result<Url> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    let details = {
        let base = base.clone();
        async move |UrlPath((_, version)): UrlPath<(String, String)>| {
            let data = match version.as_str() {
                "4.0.0" => json!({ "staticLinking": true, "debugSoLink": "http://unused" }),
                "3.0.0" => json!({}),
                "2.0.0" => json!({ "debugSoLink": format!("{base}files/broken.so") }),
                _ => json!({ "debugSoLink": format!("{base}files/good.so") }),
            };
            Json(json!({ "config": { "info": { "additionalData": data } } }))
        }
    };
    let file = async move |UrlPath(name): UrlPath<String>| match name.as_str() {
        "good.so" => library().into_response(),
        "broken.so" if repaired.load(Ordering::Relaxed) => library().into_response(),
        "broken.so" => StatusCode::BAD_GATEWAY.into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    };
    let so_info = json!({
        BUILD_ID: { format!("{base}files/good.so"): { "stripped": false, "debug": true } },
        "aa": { format!("{base}files/good.so"): { "stripped": true, "debug": true } },
        "bb": { format!("{base}files/gone.so"): { "stripped": false, "debug": true } },
    });
    let versions = ["../../evil", "4.0.0", "3.0.0", "2.0.0", "1.0.0"];
    let versions: Vec<_> = versions.map(|version| json!({ "version": version })).into();
    let router = Router::new()
        .route("/", get(Json(json!(["mod", "missing"]))))
        .route("/mod", get(Json(versions)))
        .route("/{package}/{version}", get(details))
        .route("/files/{name}", get(file))
        .route("/so-info.json", get(Json(so_info)));
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(base)
}

async fn open(directory: &TempDir, repaired: Arc<AtomicBool>) -> Result<Downloads> {
    let base = sources(repaired).await?;
    let files = Arc::new(SymbolFiles::open(directory.path())?);
    let so_info = base.join("so-info.json")?;
    Downloads::new(
        files,
        Sources {
            qpackages: base,
            so_info,
        },
    )
}

/// All files with their size, sorted.
fn list(directory: &Path) -> Vec<(String, u64)> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(directory) else {
        return found;
    };
    for entry in entries {
        let entry = entry.unwrap();
        let size = entry.metadata().unwrap().len();
        found.push((entry.file_name().into_string().unwrap(), size));
    }
    found.sort();
    found
}

#[tokio::test]
async fn downloads_packages() -> Result<()> {
    let directory = TempDir::new()?;
    let repaired = Arc::new(AtomicBool::new(false));
    let downloads = open(&directory, repaired.clone()).await?;
    let size = library().len() as u64;
    let packages = directory.path().join("qpackages/mod");

    // An empty file marks a version without a debug file. A network error
    // leaves nothing, so it is tried again.
    downloads.update_qpackages().await?;
    let mut expected = vec![
        ("1.0.0.so".to_owned(), size),
        ("3.0.0.so".to_owned(), 0),
        ("4.0.0.so".to_owned(), 0),
    ];
    assert_eq!(list(&packages), expected);

    repaired.store(true, Ordering::Relaxed);
    downloads.update_qpackages().await?;
    expected.insert(1, ("2.0.0.so".to_owned(), size));
    assert_eq!(list(&packages), expected);
    // No temporary files, and nothing outside of the directory of the package.
    assert_eq!(list(directory.path()).len(), 1);
    assert_eq!(list(&directory.path().join("qpackages")).len(), 1);
    Ok(())
}

#[tokio::test]
async fn downloads_what_a_crash_needs() -> Result<()> {
    let directory = TempDir::new()?;
    let downloads = open(&directory, Arc::default()).await?;
    let ids = [BUILD_ID, "aa", "bb", "cc"].map(str::to_owned);
    downloads.get_missing(&ids).await;
    assert!(list(directory.path()).is_empty(), "there is no list yet");

    downloads.update_so_info().await?;
    downloads.get_missing(&ids).await;
    let files = list(&directory.path().join("bsquest"));
    assert_eq!(files, [(format!("{BUILD_ID}.so"), library().len() as u64)]);
    Ok(())
}
