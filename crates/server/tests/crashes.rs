//! These tests need a PostgreSQL server in DATABASE_URL. Each test makes its
//! own temporary database there.

use std::fs;
use std::path::{Path, PathBuf};

use analyzer::Symbols;
use anyhow::Result;
use server::crashes::Crashes;
use server::db::Db;
use server::upload::{Mod, Upload};
use sqlx::PgPool;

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

async fn crashes(pool: PgPool) -> Result<Crashes> {
    let symbols = Symbols::open(repository().join("versions/libil2cpp"))?;
    Ok(Crashes::new(Db::new(pool).await?, symbols))
}

#[sqlx::test(migrations = false)]
async fn saves_first_and_analyzes_later(pool: PgPool) -> Result<()> {
    let crashes = crashes(pool).await?;
    let upload = upload(2);
    let id = crashes.save(&upload).await?;
    assert_eq!(id.len(), 4);

    let saved = crashes.db.get(&id, true).await?.unwrap();
    assert_eq!(saved.original.as_ref(), Some(&upload.stacktrace));
    assert_eq!(saved.stacktrace, None);

    crashes.analyze(&id).await?;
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
    let crashes = crashes(pool).await?;
    let mut upload = upload(2);
    upload.game_version = Some("1.2.3".into());
    let id = crashes.save(&upload).await?;
    crashes.analyze(&id).await?;
    let crash = crashes.db.get(&id, false).await?.unwrap();
    assert_eq!(crash.game_version.as_deref(), Some("1.2.3"));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn stores_a_crash_that_cannot_be_split(pool: PgPool) -> Result<()> {
    let crashes = crashes(pool).await?;
    let mut upload = upload(1);
    upload.stacktrace = "(no native backtrace)".into();
    let id = crashes.save(&upload).await?;
    crashes.analyze(&id).await?;
    let crash = crashes.db.get(&id, false).await?.unwrap();
    assert_eq!(crash.stacktrace.as_deref(), Some("(no native backtrace)\n"));
    assert_eq!(crash.header, None);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn finds_unfinished_crashes(pool: PgPool) -> Result<()> {
    let crashes = crashes(pool.clone()).await?;
    let upload = upload(5);
    let mut ids = Vec::new();
    for age in ["1 minute", "1 hour", "2 hours", "25 hours"] {
        let id = crashes.save(&upload).await?;
        sqlx::query(
            "UPDATE crashes SET upload_date = now() - $2::text::interval WHERE crash_id = $1",
        )
        .bind(&id)
        .bind(age)
        .execute(&pool)
        .await?;
        ids.push(id);
    }
    assert_eq!(crashes.db.unfinished().await?, [&*ids[2], &*ids[1]]);

    crashes.db.set_indexed(&ids[2..3]).await?;
    assert_eq!(crashes.db.unfinished().await?, [&*ids[1]]);

    // A changed crash has to be indexed again.
    crashes.analyze(&ids[2]).await?;
    assert_eq!(crashes.db.unfinished().await?, [&*ids[2], &*ids[1]]);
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
