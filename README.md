# il2cpp-analyzer

Collects crashes of Beat Saber on Quest from the
[CrashReporter](https://github.com/darknight1050/CrashReporter) mod, adds
function names and source lines to their stack traces, and makes them
searchable.

- `/crashes` shows and searches crashes.
- `/` analyzes a stack trace that you paste.
- `/uploadDebug` takes `.so` files with debug info, so that crashes in your mod
  show source lines.

## Search

Words are separated by spaces. A crash matches if it has **one or more** of
them. Capital letters do not matter.

| Example | Finds crashes with |
| --- | --- |
| `neko para` | "neko" or "para" |
| `"neko para"` | exactly this text |
| `neko AND para` | both words |
| `neko AND NOT para` | "neko" but not "para" |
| `(neko OR para) AND bsml` | "bsml", and "neko" or "para" |
| `A64Hook*` | a word that starts with "A64Hook" |
| `bettersongsaerch~` | a word like this, with up to two typos |
| `mods.name: "Mod name"` | this mod |
| `mods.version: "1.0.0"` | a mod with this version |
| `_exists_:log` | a log |

Write `AND`, `OR` and `NOT` in capital letters. Use parentheses when you combine
`AND` and `OR`: without them, `a OR b AND c` finds crashes with both b and c.

You can search in one field with `field:`. Without it, the search uses the first
five:

| Field | Contents |
| --- | --- |
| `backtrace` | The functions of the thread that crashed, with build IDs |
| `header` | The first lines, for example the signal and its cause |
| `mods.name`, `mods.version` | The installed mods |
| `log` | The last lines of the log |
| `userId`, `gameVersion` | The same as the filters next to the search |

Crashes with your build ID and a text in the log:

```
backtrace: b86ed6d1d47ebf4a2a19bd477781232a2d32a7dd AND log: "neko para"
```

Crashes with two mods and a log, but without hook crashes and without one crash
that is already fixed:

```
mods.name: "Nya" AND mods.name: BetterSongSearch AND NOT A64HookFunctionV AND _exists_:log AND NOT log:000000000034a464
```

## Run it

You need Docker with Compose.

1. Copy `.env.example` to `.env` and change the password.
2. Run `docker compose up -d`.
3. Open <http://localhost:5000>.

The app is only reachable from the same computer. Use a reverse proxy to make it
public.

It downloads debug files of mods every hour. The first time, this takes long and
needs many GB in `versions/`.

`scripts/deploy.sh` updates a running installation, and goes back to the old
version if the new one does not start.

### Maintenance

The app can keep running during these commands. It updates its search index
within an hour, or when you restart it.

| Command | What it does |
| --- | --- |
| `docker compose run --rm app reanalyze` | Analyzes crashes without a game version or header again |
| `docker compose run --rm app reanalyze --all` | Analyzes all crashes again. Crashes lose names if their debug files are gone |
| `docker compose run --rm app delete-old --days 150` | Deletes crashes that are older than 150 days |
| `docker compose run --rm app reindex` | Builds the search index again |

All crashes are in PostgreSQL. The search index is only a copy. Make a backup and
restore it into an empty database:

```bash
docker compose exec -T postgres pg_dump -U analyzer -Fc analyzer > analyzer.dump
docker compose exec -T postgres pg_restore -U analyzer -d analyzer --clean --if-exists < analyzer.dump
docker compose run --rm app reindex
```

### Import crashes from MongoDB

The old version of this app stored crashes in MongoDB. To move them:

1. Stop the old version **before** you update the code: `docker compose down`
2. Update the code. Add the `POSTGRES_*` settings from `.env.example` to `.env`,
   and keep the `MONGO_*` settings.
3. Start the new version: `docker compose up -d --build`
4. Copy the crashes: `docker compose run --rm --build import-mongodb`
5. Add them to the search: `docker compose restart app`
6. Stop MongoDB: `docker compose stop mongodb`

New crashes are accepted from step 3 on. The import only reads from MongoDB, and
you can run it more than once. At the end it lists crashes that it could not
copy. Without an error, you can delete the old `db/` and `elasticsearch-data/`
directories.

## Development

```bash
docker compose up -d postgres
cargo run -p server
```

`crates/analyzer` reads symbol files and stack traces. It does not need a
database, and also works as a program:

```bash
cargo run --release -p analyzer -- analyze test/stacktraces/stacktrace2.txt
```

`crates/server` has everything else:

| File | Contents |
| --- | --- |
| `web.rs`, `pages/`, `templates/` | The API and the pages |
| `upload.rs` | The format that CrashReporter uploads |
| `crashes.rs` | What happens to a crash after the upload |
| `analysis.rs`, `files.rs`, `downloads.rs` | Running the analyzer, and its symbol files |
| `db.rs`, `migrations/` | All database queries, and the table |
| `search/` | The search index and the search language |
| `remote.rs` | Loading stack traces from links |

The tests of the server need a PostgreSQL server. They create and delete their
own databases there:

```bash
export DATABASE_URL=postgres://analyzer:changeme@127.0.0.1:5432/analyzer
cargo test --workspace
```

`Il2cppAnalyzerScript.java` and `Demangle.java` export the function lists in
`versions/` from Ghidra.
