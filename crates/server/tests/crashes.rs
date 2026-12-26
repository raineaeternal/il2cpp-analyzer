//! These tests need a PostgreSQL server in DATABASE_URL. Each test makes its
//! own temporary database there.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use server::analysis::Analyzer;
use server::crashes::{self, Crashes};
use server::db::Db;
use server::downloads::{Downloads, Sources};
use server::files::SymbolFiles;
use server::search::Filter;
use server::upload::{Mod, Upload};
use sqlx::PgPool;
use tempfile::TempDir;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn upload(sample: u32) -> Upload {
    let path = format!("test/stacktraces/stacktrace{sample}.txt");
    Upload {
        user_id: "user".into(),
        stacktrace: fs::read_to_string(repository().join(path)).unwrap(),
        log: Some("I tag: text\n".into()),
        mods: vec![Mod {
            name: "bsml".into(),
            version: "0.4.55".into(),
        }],
        ..Upload::default()
    }
}

async fn open(pool: PgPool, index: &Path) -> Result<Crashes> {
    let files = Arc::new(SymbolFiles::open(&repository().join("versions/libil2cpp"))?);
    // Downloads nothing, because it never gets a list.
    let downloads = Downloads::new(files.clone(), Sources::default())?;
    let analyzer = Arc::new(Analyzer::new(files, downloads));
    Crashes::open(Db::new(pool).await?, analyzer, index).await
}

async fn analyze(crashes: &Crashes, id: &str) -> Result<()> {
    crashes::analyze(&crashes.db, &crashes.analyzer, id).await
}

async fn found(crashes: &Crashes, search: &str) -> Result<Vec<String>> {
    let filter = Filter {
        search: Some(search.into()),
        limit: 200,
        ..Filter::default()
    };
    let found = crashes.find(filter).await?;
    Ok(found.into_iter().map(|crash| crash.crash_id).collect())
}

#[sqlx::test(migrations = false)]
async fn saves_first_and_analyzes_later(pool: PgPool) -> Result<()> {
    let index = TempDir::new()?;
    let crashes = open(pool, index.path()).await?;
    let upload = upload(2);
    let id = crashes.db.insert(&upload).await?;
    assert_eq!(id.len(), 4);

    let saved = crashes.db.get(&id, true).await?.unwrap();
    assert_eq!(saved.original.as_ref(), Some(&upload.stacktrace));
    assert_eq!(saved.stacktrace, None);

    analyze(&crashes, &id).await?;
    let analyzed = crashes.db.get(&id, false).await?.unwrap();
    assert_eq!(analyzed.original, None);
    assert_eq!(analyzed.game_version.as_deref(), Some("1.25.1"));
    assert!(analyzed.header.unwrap().contains("Version '"));
    assert!(analyzed.backtrace.unwrap().contains("Hook_"));
    // Function names were added.
    assert!(analyzed.stacktrace.unwrap().len() > upload.stacktrace.len());
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn keeps_the_uploaded_game_version(pool: PgPool) -> Result<()> {
    let index = TempDir::new()?;
    let crashes = open(pool, index.path()).await?;
    let mut upload = upload(2);
    upload.game_version = Some("1.2.3".into());
    let id = crashes.db.insert(&upload).await?;
    analyze(&crashes, &id).await?;
    let crash = crashes.db.get(&id, false).await?.unwrap();
    assert_eq!(crash.game_version.as_deref(), Some("1.2.3"));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn stores_a_crash_that_cannot_be_split(pool: PgPool) -> Result<()> {
    let index = TempDir::new()?;
    let crashes = open(pool, index.path()).await?;
    let mut upload = upload(1);
    upload.stacktrace = "(no native backtrace)".into();
    let id = crashes.db.insert(&upload).await?;
    analyze(&crashes, &id).await?;
    let crash = crashes.db.get(&id, false).await?.unwrap();
    assert_eq!(crash.stacktrace.as_deref(), Some("(no native backtrace)\n"));
    assert_eq!(crash.header, None);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn catches_up_with_unfinished_crashes(pool: PgPool) -> Result<()> {
    let index = TempDir::new()?;
    let crashes = open(pool.clone(), index.path()).await?;
    let mut ids = Vec::new();
    for age in ["1 minute", "1 hour", "2 hours", "25 hours"] {
        let id = crashes.db.insert(&upload(5)).await?;
        sqlx::query(
            "UPDATE crashes SET upload_date = now() - $2::text::interval WHERE crash_id = $1",
        )
        .bind(&id)
        .bind(age)
        .execute(&pool)
        .await?;
        ids.push(id);
    }
    assert!(found(&crashes, "*").await?.is_empty());

    // The first one may still be in progress. The last one is only indexed.
    crashes.catch_up().await?;
    assert_eq!(found(&crashes, "*").await?, ids[1..]);
    let is_analyzed = async |id| {
        anyhow::Ok(
            crashes
                .db
                .get(id, false)
                .await?
                .unwrap()
                .stacktrace
                .is_some(),
        )
    };
    assert!(!is_analyzed(&ids[0]).await?);
    assert!(is_analyzed(&ids[2]).await?);
    assert!(!is_analyzed(&ids[3]).await?);
    assert!(crashes.db.unindexed().await?.is_empty());

    // A new analysis has to be indexed again.
    analyze(&crashes, &ids[0]).await?;
    assert_eq!(crashes.db.unindexed().await?, ids[..1]);
    crashes.index(&ids[..1]).await?;
    assert_eq!(found(&crashes, "*").await?, ids);

    // Deleted crashes disappear at once.
    sqlx::query("DELETE FROM crashes WHERE crash_id = $1")
        .bind(&ids[3])
        .execute(&pool)
        .await?;
    assert_eq!(found(&crashes, "*").await?, ids[..3]);
    crashes.catch_up().await?;
    assert_eq!(found(&crashes, "*").await?, ids[..3]);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn builds_a_lost_index_again(pool: PgPool) -> Result<()> {
    let index = TempDir::new()?;
    let crashes = open(pool.clone(), index.path()).await?;
    let id = crashes.db.insert(&upload(2)).await?;
    analyze(&crashes, &id).await?;
    crashes.index(std::slice::from_ref(&id)).await?;
    let search = "mods.name:bsml AND backtrace:Hook_LivenessState* AND _exists_:log";
    assert_eq!(found(&crashes, search).await?, [&*id]);

    let index = TempDir::new()?;
    let crashes = open(pool, index.path()).await?;
    assert!(found(&crashes, search).await?.is_empty());
    crashes.catch_up().await?;
    assert_eq!(found(&crashes, search).await?, [&*id]);
    Ok(())
}

/// The table as scripts/migrateFromMongo.js creates and fills it.
#[sqlx::test(migrations = false)]
async fn continues_with_a_table_imported_from_mongodb(pool: PgPool) -> Result<()> {
    sqlx::raw_sql(
        r#"CREATE TABLE crashes (crash_id text COLLATE "C" PRIMARY KEY, user_id text NOT NULL,
            lib_il2cpp_build_id text, original text COMPRESSION lz4 NOT NULL,
            upload_date timestamptz NOT NULL, stacktrace text COMPRESSION lz4,
            log text COMPRESSION lz4, game_version text, mods jsonb,
            backtrace text COMPRESSION lz4, header text, extra jsonb);
        CREATE INDEX crashes_upload_date_idx ON crashes (upload_date, crash_id);
        CREATE INDEX crashes_user_id_idx ON crashes (user_id);
        INSERT INTO crashes (crash_id, user_id, original, upload_date, mods, extra) VALUES
            ('abcd', 'user', 'trace', '2023-03-01T20:07:22.5Z', '[{"name":"old"}]', '{"stack":"text"}');"#,
    )
    .execute(&pool)
    .await?;

    let db = Db::new(pool.clone()).await?;
    let crash = db.get("abcd", true).await?.unwrap();
    assert_eq!(
        serde_json::to_value(crash)?,
        serde_json::json!({
            "crashId": "abcd", "userId": "user", "original": "trace",
            "uploadDate": "2023-03-01T20:07:22.500Z", "mods": [{"name": "old"}], "stack": "text",
        })
    );
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'crashes' ORDER BY 1",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(indexes, ["crashes_pkey", "crashes_upload_date_idx"]);
    Db::new(pool).await?; // Starting again changes nothing.
    Ok(())
}
