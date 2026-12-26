//! All database queries.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::types::Json;

use crate::upload::{Mod, Upload};

/// A crash as the API returns it. Empty fields are left out.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Crash {
    pub crash_id: String,
    pub user_id: String,
    #[serde(rename = "libIl2CppBuildID", skip_serializing_if = "Option::is_none")]
    pub lib_il2cpp_build_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    #[serde(serialize_with = "javascript_date")]
    pub upload_date: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stacktrace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_version: Option<String>,
    /// Not `Vec<Mod>`, because crashes from MongoDB can have incomplete mods.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mods: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backtrace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(flatten)]
    pub extra: Option<Json<Map<String, Value>>>,
}

/// The same format as `JSON.stringify(new Date())`.
fn javascript_date<S: Serializer>(date: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// What the analysis of a crash needs.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Unanalyzed {
    pub original: String,
    pub lib_il2cpp_build_id: Option<String>,
    pub game_version: Option<String>,
}

/// What the search index needs.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Searchable {
    pub crash_id: String,
    pub user_id: String,
    pub upload_date: DateTime<Utc>,
    pub log: Option<String>,
    pub game_version: Option<String>,
    pub mods: Option<Value>,
    pub backtrace: Option<String>,
    pub header: Option<String>,
}

/// A crash in the list of crashes.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub user_id: String,
    pub crash_id: String,
    #[serde(serialize_with = "javascript_date")]
    pub upload_date: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_version: Option<String>,
}

/// What the analysis of a crash found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Analysis {
    pub stacktrace: String,
    pub game_version: Option<String>,
    pub header: Option<String>,
    pub backtrace: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Db {
    pool: PgPool,
}

impl Db {
    /// Connects and brings the tables up to date.
    pub async fn connect(uri: &str) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect(uri)
            .await
            .context("Cannot connect to PostgreSQL")?;
        Self::new(pool).await
    }

    pub async fn new(pool: PgPool) -> Result<Self> {
        sqlx::migrate!()
            .run(&pool)
            .await
            .context("Cannot update the database tables")?;
        Ok(Self { pool })
    }

    /// Stores an uploaded crash and returns its new ID.
    pub async fn insert(&self, upload: &Upload) -> Result<String> {
        self.insert_with(upload, || {
            std::iter::repeat_with(fastrand::alphanumeric)
                .take(4)
                .collect()
        })
        .await
    }

    async fn insert_with(
        &self,
        upload: &Upload,
        mut new_id: impl FnMut() -> String,
    ) -> Result<String> {
        let mods: Option<Json<&[Mod]>> = (!upload.mods.is_empty()).then_some(Json(&upload.mods));
        for _ in 0..100 {
            let id = new_id();
            let result = sqlx::query(
                "INSERT INTO crashes (crash_id, user_id, lib_il2cpp_build_id, original,
                     upload_date, log, game_version, mods)
                 VALUES ($1, $2, $3, $4, now(), $5, $6, $7)
                 ON CONFLICT (crash_id) DO NOTHING",
            )
            .bind(&id)
            .bind(&upload.user_id)
            .bind(&upload.lib_il2cpp_build_id)
            .bind(&upload.stacktrace)
            .bind(&upload.log)
            .bind(&upload.game_version)
            .bind(mods)
            .execute(&self.pool)
            .await?;
            if result.rows_affected() == 1 {
                return Ok(id);
            }
        }
        bail!("Cannot find a free crash ID")
    }

    /// The whole crash. `original` is large, so it is only read when needed.
    pub async fn get(&self, id: &str, with_original: bool) -> Result<Option<Crash>> {
        Ok(sqlx::query_as(
            "SELECT crash_id, user_id, lib_il2cpp_build_id,
                 CASE WHEN $2 THEN original END AS original,
                 upload_date, stacktrace, log, game_version, mods, backtrace, header, extra
             FROM crashes WHERE crash_id = $1",
        )
        .bind(id)
        .bind(with_original)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn unanalyzed(&self, id: &str) -> Result<Option<Unanalyzed>> {
        Ok(sqlx::query_as(
            "SELECT original, lib_il2cpp_build_id, game_version FROM crashes WHERE crash_id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Stores an analysis. The crash has to be indexed again afterwards.
    pub async fn set_analysis(&self, id: &str, analysis: &Analysis) -> Result<()> {
        sqlx::query(
            "UPDATE crashes
             SET stacktrace = $2, game_version = $3, header = $4, backtrace = $5, indexed_at = NULL
             WHERE crash_id = $1",
        )
        .bind(id)
        .bind(&analysis.stacktrace)
        .bind(&analysis.game_version)
        .bind(&analysis.header)
        .bind(&analysis.backtrace)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_indexed(&self, ids: &[String]) -> Result<()> {
        sqlx::query("UPDATE crashes SET indexed_at = now() WHERE crash_id = ANY($1)")
            .bind(ids)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Marks all crashes as missing in the search index.
    pub async fn clear_indexed(&self) -> Result<()> {
        sqlx::query("UPDATE crashes SET indexed_at = NULL WHERE indexed_at IS NOT NULL")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Crashes whose analysis was interrupted, oldest first. Newer ones may
    /// still be in progress. Older ones failed many times already.
    pub async fn interrupted(&self) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT crash_id FROM crashes
             WHERE stacktrace IS NULL AND indexed_at IS NULL
               AND upload_date BETWEEN now() - interval '24 hours' AND now() - interval '10 minutes'
             ORDER BY upload_date, crash_id",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Crashes that are missing in the search index, newest first. The ones
    /// that wait for their analysis are left out.
    pub async fn unindexed(&self) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT crash_id FROM crashes
             WHERE indexed_at IS NULL
               AND (stacktrace IS NOT NULL OR upload_date < now() - interval '24 hours')
             ORDER BY upload_date DESC, crash_id",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn searchable(&self, id: &str) -> Result<Option<Searchable>> {
        Ok(sqlx::query_as(
            "SELECT crash_id, user_id, upload_date, log, game_version, mods, backtrace, header
             FROM crashes WHERE crash_id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// These crashes, newest first.
    pub async fn summaries(&self, ids: &[String]) -> Result<Vec<Summary>> {
        Ok(sqlx::query_as(
            "SELECT user_id, crash_id, upload_date, game_version
             FROM crashes WHERE crash_id = ANY($1)
             ORDER BY upload_date DESC, crash_id",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn oldest_upload_date(&self) -> Result<Option<DateTime<Utc>>> {
        Ok(sqlx::query_scalar("SELECT min(upload_date) FROM crashes")
            .fetch_one(&self.pool)
            .await?)
    }

    /// All crashes, or only those without a game version or header.
    pub async fn ids(&self, only_incomplete: bool) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT crash_id FROM crashes
             WHERE NOT $1 OR game_version IS NULL OR header IS NULL
             ORDER BY crash_id",
        )
        .bind(only_incomplete)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Deletes crashes that are older than this and returns how many.
    pub async fn delete_older_than(&self, days: u32) -> Result<u64> {
        let result = sqlx::query(
            "DELETE FROM crashes WHERE upload_date < now() - $1::bigint * interval '1 day'",
        )
        .bind(i64::from(days))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = false)]
    async fn takes_another_id_if_one_is_used(pool: PgPool) -> Result<()> {
        let db = Db::new(pool).await?;
        let upload = Upload {
            user_id: "user".into(),
            stacktrace: "trace".into(),
            ..Upload::default()
        };
        let mut ids = ["AAAA", "AAAA", "BBBB"].into_iter().map(String::from);
        let mut next = || ids.next().unwrap();
        assert_eq!(db.insert_with(&upload, &mut next).await?, "AAAA");
        assert_eq!(db.insert_with(&upload, &mut next).await?, "BBBB");
        Ok(())
    }
}
