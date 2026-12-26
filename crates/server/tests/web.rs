//! These tests need a PostgreSQL server in DATABASE_URL. Each test makes its
//! own temporary database there.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use reqwest::{Client, Response, redirect};
use serde_json::{Value, json};
use server::analysis::Analyzer;
use server::crashes::Crashes;
use server::db::Db;
use server::downloads::{Downloads, Sources};
use server::files::SymbolFiles;
use server::web;
use sqlx::PgPool;
use tempfile::TempDir;

/// The build ID of the test libraries, and an address in them.
const LIBRARY: &str = "5555555555555555555555555555555555555555";
const LIST: &str = "00000000000000000000000000000000000000aa";

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn library(name: &str) -> Vec<u8> {
    let path = format!("crates/analyzer/tests/fixtures/{name}.so");
    fs::read(repository().join(path)).unwrap()
}

struct Server {
    base: String,
    client: Client,
    versions: TempDir,
    _index: TempDir,
}

impl Server {
    async fn start(pool: PgPool) -> Result<Self> {
        let versions = TempDir::new()?;
        let beat_saber = versions.path().join("libil2cpp/com.beatgames.beatsaber");
        fs::create_dir_all(&beat_saber)?;
        for (version, id) in [("1.9.0_1", "bb"), ("1.40.8_7379", LIST), ("<b>", "cc")] {
            let functions =
                json!([{ "name": "f", "sig": "void f()", "ranges": [["0x10", "0x1f"]] }]);
            let list = json!({ "buildID": id, "functions": functions });
            fs::write(beat_saber.join(format!("{version}.json")), list.to_string())?;
        }

        let index = TempDir::new()?;
        let files = Arc::new(SymbolFiles::open(versions.path())?);
        let downloads = Downloads::new(files.clone(), Sources::default())?;
        let analyzer = Arc::new(Analyzer::new(files, downloads));
        let crashes = Crashes::open(Db::new(pool).await?, analyzer, index.path()).await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let router = web::router(crashes)?;
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self {
            base,
            client: Client::builder()
                .redirect(redirect::Policy::none())
                .build()?,
            versions,
            _index: index,
        })
    }

    async fn get(&self, path: &str) -> Result<Response> {
        Ok(self
            .client
            .get(format!("{}{path}", self.base))
            .send()
            .await?)
    }

    async fn post(&self, path: &str, body: impl Into<reqwest::Body>) -> Result<Response> {
        Ok(self
            .client
            .post(format!("{}{path}", self.base))
            .body(body)
            .send()
            .await?)
    }

    async fn upload_debug(&self, field: &str, file: &[u8]) -> Result<(u16, Value)> {
        let start = format!(
            "--x\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"a.so\"\r\n\r\n"
        );
        let body = [start.as_bytes(), file, b"\r\n--x--\r\n"].concat();
        let response = self
            .client
            .post(format!("{}/api/uploadDebug", self.base))
            .header("Content-Type", "multipart/form-data; boundary=x")
            .body(body)
            .send()
            .await?;
        reply(response).await
    }

    /// Uploads a crash and waits until it can be found.
    async fn upload_crash(&self, body: &Value) -> Result<String> {
        let response = self.post("/api/upload", body.to_string()).await?;
        assert_eq!(response.status(), 200);
        let id = response.text().await?;
        for _ in 0..200 {
            let (_, crashes) = reply(self.get("/api/crashes").await?).await?;
            let mut crashes = crashes.as_array().unwrap().iter();
            if crashes.any(|crash| crash["crashId"] == *id) {
                return Ok(id);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("crash {id} was never indexed");
    }
}

async fn reply(response: Response) -> Result<(u16, Value)> {
    Ok((response.status().as_u16(), response.json().await?))
}

fn crash() -> Value {
    let path = repository().join("test/stacktraces/stacktrace1.txt");
    json!({
        "userId": "<img src=x>",
        "stacktrace": fs::read_to_string(path).unwrap(),
        "gameVersion": "1.40.8_7379",
        "log": "I tag: neko para",
        "mods": [{ "name": "bsml", "version": "0.4.55", "version_long": 0 }],
    })
}

#[sqlx::test(migrations = false)]
async fn stores_and_finds_crashes(pool: PgPool) -> Result<()> {
    let server = Server::start(pool).await?;
    assert_eq!(server.get("/api/crashes/latest").await?.status(), 404);
    let id = server.upload_crash(&crash()).await?;
    assert_eq!(id.len(), 4);

    let (_, found) = reply(server.get(&format!("/api/crashes/{id}")).await?).await?;
    assert_eq!(found["crashId"], *id);
    assert_eq!(found["userId"], "<img src=x>");
    assert_eq!(
        found["mods"],
        json!([{ "name": "bsml", "version": "0.4.55" }])
    );
    assert!(found["header"].as_str().unwrap().contains("Version '"));
    assert!(found.get("original").is_none());
    let path = format!("/api/crashes/{id}?original=TRUE");
    let (_, found) = reply(server.get(&path).await?).await?;
    assert_eq!(found["original"], crash()["stacktrace"]);

    // An older crash with other values.
    server
        .upload_crash(&json!({ "userId": "other", "stacktrace": "trace" }))
        .await?;
    for (query, count) in [
        ("", 2),
        ("?search=&date=0&userId=&limit=&version=all", 2),
        ("?limit=1", 1),
        ("?search=mods.name%3Absml+AND+neko&date=7", 1),
        ("?userId=OTHER", 1),
        ("?version=1.40.8_7379", 1),
        ("?search=nothing", 0),
    ] {
        let (status, crashes) = reply(server.get(&format!("/api/crashes{query}")).await?).await?;
        assert_eq!(status, 200, "{query}");
        assert_eq!(crashes.as_array().unwrap().len(), count, "{query}");
    }
    let (_, newest) = reply(server.get("/api/crashes?version=1.40.8_7379").await?).await?;
    let fields: Vec<_> = newest[0].as_object().unwrap().keys().collect();
    assert_eq!(fields, ["crashId", "gameVersion", "uploadDate", "userId"]);

    let mistake = reply(server.get("/api/crashes?search=(neko").await?).await?;
    let message = json!({ "message": "There is a ( without a )" });
    assert_eq!(mistake, (400, message));
    assert_eq!(server.get("/api/crashes?limit=x").await?.status(), 400);
    assert_eq!(server.get("/api/crashes/none").await?.status(), 404);

    for path in ["/api/crashes/latest", "/crashes/latest"] {
        let response = server.get(path).await?;
        assert_eq!(response.status(), 302);
        let location = response.headers()["location"].to_str()?;
        assert!(location.starts_with("./") && location.len() == 6);
    }
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn rejects_wrong_uploads(pool: PgPool) -> Result<()> {
    let server = Server::start(pool).await?;
    for (body, message) in [
        ("", "No body!"),
        (r#"{"stacktrace":"a"}"#, "No userId!"),
        (r#"{"userId":"a"}"#, "No stacktrace!"),
    ] {
        let response = server.post("/api/upload", body).await?;
        assert_eq!(response.status(), 400);
        assert_eq!(
            response.headers()["content-type"],
            "text/plain; charset=utf-8"
        );
        assert_eq!(response.text().await?, message);
    }
    let response = server.post("/api/upload", vec![b' '; 33 << 20]).await?;
    assert_eq!(response.status(), 413);
    Ok(())
}

/// CrashReporter 0.2.0 and later compress uploads.
#[sqlx::test(migrations = false)]
async fn accepts_compressed_uploads(pool: PgPool) -> Result<()> {
    let server = Server::start(pool).await?;
    let send = async |data: &[u8]| {
        server
            .client
            .post(format!("{}/api/upload", server.base))
            .header("Content-Encoding", "gzip")
            .body(gzip(data))
            .send()
            .await
    };
    let response = send(crash().to_string().as_bytes()).await?;
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await?.len(), 4);
    // Small when compressed, but too large afterwards.
    assert_eq!(send(&vec![b' '; 33 << 20]).await?.status(), 413);
    Ok(())
}

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    writer.write_all(data).unwrap();
    writer.finish().unwrap()
}

#[sqlx::test(migrations = false)]
async fn analyzes_with_uploaded_debug_files(pool: PgPool) -> Result<()> {
    let server = Server::start(pool).await?;
    let error = |text: &str| (400, json!({ "message": text }));
    let upload = async |field: &str, file: &[u8]| server.upload_debug(field, file).await;
    assert_eq!(upload("other", b"a").await?, error("No file!"));
    assert_eq!(upload("debugFile", b"").await?, error("Invalid elf file!"));
    assert_eq!(
        upload("debugFile", b"text").await?,
        error("Invalid elf file!")
    );
    let stripped = library("stripped");
    let expected = error("Can't find debug sections!");
    assert_eq!(upload("debugFile", &stripped).await?, expected);
    let response = server.post("/api/uploadDebug", "text").await?;
    assert_eq!(reply(response).await?, error("No file!"));

    // It is larger than the limit for other requests.
    let mut large = library("dwarf5");
    large.resize(40 << 20, 0);
    let expected = (200, json!({ "buildId": LIBRARY }));
    assert_eq!(upload("debugFile", &large).await?, expected);
    let path = server
        .versions
        .path()
        .join(format!("uploaded/{LIBRARY}.so"));
    assert_eq!(fs::metadata(path)?.len(), 40 << 20);
    large.resize(129 << 20, 0);
    let expected = error("File is too large!");
    assert_eq!(upload("debugFile", &large).await?, expected);

    let (_, versions) = reply(server.get("/api/versions").await?).await?;
    let versions = versions["versions"].as_array().unwrap();
    assert!(versions.contains(&json!(format!("uploaded/{LIBRARY}"))));

    let body = json!({ "buildids": {
        LIBRARY: ["0x2dc", "0xffffff"], LIST: ["0x10", "17", 18, "0x99"], "unknown": ["0x1"],
    }});
    let (status, found) = reply(server.post("/api/analyze", body.to_string()).await?).await?;
    assert_eq!(status, 200);
    let found = &found["result"];
    assert_eq!(found.as_object().unwrap().len(), 2);
    let line = json!({ "file": "/project/crash.c", "line": 2, "column": 12 });
    assert_eq!(found[LIBRARY]["0x2dc"][0], line);
    assert_eq!(found[LIBRARY]["type"], 2);
    assert_eq!(found[LIBRARY].as_object().unwrap().len(), 2);
    for address in ["0x10", "17", "18"] {
        assert_eq!(found[LIST][address]["sig"], "void f()", "{address}");
    }
    assert_eq!(found[LIST]["type"], 1);
    assert_eq!(found[LIST].as_object().unwrap().len(), 4);

    let trace = format!("#00 pc 0000000000000012  /data/liba.so (BuildId: {LIST})");
    let body = json!({ "stacktrace": trace }).to_string();
    let (_, analyzed) = reply(server.post("/api/analyze", body).await?).await?;
    let expected =
        format!("#00 pc 0000000000000012  /data/liba.so (void f()+2) (BuildId: {LIST})\n");
    assert_eq!(analyzed, json!({ "stacktrace": expected }));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn does_not_load_local_links(pool: PgPool) -> Result<()> {
    let server = Server::start(pool).await?;
    let failed = (400, json!({ "error": "Couldn't load url!" }));
    let port = server.base.rsplit(':').next().unwrap();
    for url in [server.base.clone(), format!("http://localhost:{port}/")] {
        let body = json!({ "url": url }).to_string();
        let response = server.post("/api/analyze", body).await?;
        assert_eq!(reply(response).await?, failed);
    }
    let missing = (400, json!({ "error": "No buildids, stacktrace or url!" }));
    let response = server.post("/api/analyze", r#"{"stacktrace":""}"#).await?;
    assert_eq!(reply(response).await?, missing);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn shows_pages(pool: PgPool) -> Result<()> {
    let server = Server::start(pool).await?;
    for path in ["/", "/uploadDebug", "/crashes/abcd", "/crashes/"] {
        let response = server.get(path).await?;
        assert_eq!(response.status(), 200, "{path}");
        assert_eq!(
            response.headers()["content-type"],
            "text/html; charset=utf-8"
        );
    }
    let page = server.get("/crashes?search=a").await?.text().await?;
    let new = page.find(r#"<option value="1.40.8_7379">1.40.8</option>"#);
    let old = page.find(r#"<option value="1.9.0_1">1.9.0</option>"#);
    assert!(new.unwrap() < old.unwrap());
    assert!(!page.contains("<b>"));

    let request = server.client.get(format!("{}/api/versions", server.base));
    let response = request
        .header("Origin", "https://example.com")
        .send()
        .await?;
    assert_eq!(response.headers()["access-control-allow-origin"], "*");
    Ok(())
}
