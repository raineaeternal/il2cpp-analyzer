-- PostgreSQL is the source of truth for crashes. The search index only holds a
-- copy and can be rebuilt from this table.
--
-- scripts/migrateFromMongo.js of the JavaScript app creates the same table
-- without indexed_at. IF NOT EXISTS lets this migration continue with it.
CREATE TABLE IF NOT EXISTS crashes (
    -- "C" sorts by bytes, which is cheaper than the rules of a language.
    crash_id            text COLLATE "C" PRIMARY KEY,
    user_id             text NOT NULL,
    lib_il2cpp_build_id text,
    -- The stack trace as uploaded. The analysis can be repeated from it.
    original            text COMPRESSION lz4 NOT NULL,
    upload_date         timestamptz NOT NULL,
    stacktrace          text COMPRESSION lz4,
    log                 text COMPRESSION lz4,
    game_version        text,
    mods                jsonb,
    backtrace           text COMPRESSION lz4,
    header              text,
    -- Fields of old MongoDB crashes that have no column. New crashes have none.
    extra               jsonb
);

-- When the crash was added to the search index. NULL means it is not finished.
ALTER TABLE crashes ADD COLUMN IF NOT EXISTS indexed_at timestamptz;

CREATE INDEX IF NOT EXISTS crashes_upload_date_idx ON crashes (upload_date, crash_id);

-- Made by the JavaScript app, but no query uses it.
DROP INDEX IF EXISTS crashes_user_id_idx;
