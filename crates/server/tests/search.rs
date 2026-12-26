use std::fs;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use server::db::Searchable;
use server::search::{Filter, Search};
use tempfile::TempDir;

fn date(days: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + Duration::days(days)
}

fn crash(id: &str, days: i64) -> Searchable {
    Searchable {
        crash_id: id.into(),
        user_id: "user".into(),
        upload_date: date(days),
        log: None,
        game_version: None,
        mods: None,
        backtrace: None,
        header: None,
    }
}

fn example() -> Result<(TempDir, Search)> {
    let crashes = [
        Searchable {
            log: Some("I neko: para\nE main: at 000000000034a464".into()),
            mods: Some(json!([{"name": "Nya", "version": "1.0.0"}, {"name": "BetterSongSearch", "version": "2.1.0"}])),
            game_version: Some("1.40.8_7379".into()),
            ..crash("full", 4)
        },
        Searchable {
            backtrace: Some("#00 pc 000000000004ba98  /data/libcustom-types.so (A64HookFunctionV+996) (BuildId: b86ed6d1)".into()),
            mods: Some(json!([{"name": "Nya", "version": "1.2.0"}])),
            ..crash("hook", 3)
        },
        Searchable {
            log: Some("para neko, std::string".into()),
            user_id: "Other-Person".into(),
            ..crash("logs", 2)
        },
        Searchable {
            header: Some("signal 11 (SIGSEGV), fault addr 0x8\nCause: null pointer dereference".into()),
            ..crash("head", 1)
        },
    ];
    let dir = TempDir::new()?;
    let search = Search::create(dir.path())?;
    for crash in &crashes {
        search.add(crash)?;
    }
    search.commit()?;
    Ok((dir, search))
}

fn filter(text: &str) -> Filter {
    Filter {
        search: Some(text.into()),
        limit: 200,
        ..Filter::default()
    }
}

#[test]
fn understands_the_search_language() -> Result<()> {
    let (_dir, search) = example()?;
    let cases: &[(&str, &[&str])] = &[
        // Words and phrases.
        ("neko", &["full", "logs"]),
        ("sigsegv nya", &["full", "hook", "head"]),
        ("\"neko para\"", &["full"]),
        ("\"neko main\"", &[]),
        ("\"neko main\"~3", &["full"]),
        ("libcustom-types.so", &["hook"]),
        ("std::string", &["logs"]),
        ("neko AND ...", &[]),
        ("neko OR ...", &["full", "logs"]),
        ("", &["full", "hook", "logs", "head"]),
        // Fields.
        (
            "mods.name: \"Nya\" AND mods.name: BetterSongSearch",
            &["full"],
        ),
        ("mods.version: \"1.0.0\"", &["full"]),
        ("mods.version: 1.0", &[]),
        ("backtrace: b86ed6d1", &["hook"]),
        ("log:nya", &[]),
        ("log:(para AND main)", &["full"]),
        ("gameVersion:1.40.8_7379", &["full"]),
        ("gameVersion:1.40*", &["full"]),
        ("userId:\"other-person\"", &["logs"]),
        ("_exists_:log", &["full", "logs"]),
        ("log:*", &["full", "logs"]),
        ("*", &["full", "hook", "logs", "head"]),
        // Operators.
        ("neko AND nya", &["full"]),
        ("neko && !nya", &["logs"]),
        ("neko -nya", &["logs"]),
        ("neko OR sigsegv", &["full", "logs", "head"]),
        ("NOT neko", &["hook", "head"]),
        ("nya AND NOT _exists_:log", &["hook"]),
        ("nya AND (NOT neko)", &["hook"]),
        (
            "(sigsegv OR nya) AND NOT A64HookFunctionV",
            &["full", "head"],
        ),
        ("+nya neko", &["full", "hook"]),
        // No precedence, as in Elasticsearch.
        ("sigsegv OR neko AND nya", &["full"]),
        // Wildcards and typos.
        ("A64Hook*", &["hook"]),
        ("*search", &["full"]),
        ("n?a", &["full", "hook"]),
        ("bettersongsaerch~", &["full"]),
        ("nek~1", &["full", "logs"]),
        ("neko^2", &["full", "logs"]),
        (
            "mods.name: \"Nya\" AND mods.name: BetterSongSearch AND NOT A64HookFunctionV  \
             AND _exists_:log AND NOT log:000000000034a464",
            &[],
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(search.find(&filter(text))?, *expected, "{text}");
    }
    Ok(())
}

#[test]
fn explains_mistakes() -> Result<()> {
    let (_dir, search) = example()?;
    let deep = "(".repeat(100_000);
    let cases = [
        ("\"neko", "There is a \" without a second \""),
        ("(neko", "There is a ( without a )"),
        ("neko)", "There is a ) without a ("),
        ("()", "There is nothing between ( and )"),
        ("AND neko", "AND needs a word before it"),
        ("neko AND", "AND needs a word after it"),
        ("neko AND NOT", "NOT needs a word after it"),
        ("log:", "log: needs a word after it"),
        (
            "mod.name:Nya",
            "There is no field mod.name. Put quotes around text that contains a colon",
        ),
        (&deep, "There are too many ( in the query"),
    ];
    for (text, expected) in cases {
        let error = search.find(&filter(text)).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
    Ok(())
}

#[test]
fn filters() -> Result<()> {
    let (_dir, search) = example()?;
    let find = |filter: Filter| {
        search
            .find(&Filter {
                limit: 200,
                ..filter
            })
            .unwrap()
    };
    let user = |id: &str| Filter {
        user_id: Some(id.into()),
        ..Filter::default()
    };
    assert_eq!(find(user("USER")), ["full", "hook", "head"]);
    assert_eq!(find(user("other-person")), ["logs"]);
    let version = Filter {
        game_version: Some("1.40.8_7379".into()),
        ..Filter::default()
    };
    assert_eq!(find(version), ["full"]);
    let recent = Filter {
        uploaded_after: Some(date(3)),
        ..Filter::default()
    };
    assert_eq!(find(recent), ["full", "hook"]);
    assert_eq!(
        search.find(&Filter {
            limit: 1,
            ..Filter::default()
        })?,
        ["full"]
    );
    assert!(search.find(&Filter::default())?.is_empty());
    Ok(())
}

#[test]
fn replaces_and_removes_crashes() -> Result<()> {
    let (_dir, search) = example()?;
    search.add(&crash("logs", 2))?;
    search.commit()?;
    assert_eq!(search.find(&filter("neko"))?, ["full"]);
    search.remove_before(date(3))?;
    assert_eq!(search.find(&filter("*"))?, ["full", "hook"]);
    Ok(())
}

#[test]
fn opens_only_a_usable_index() -> Result<()> {
    let (dir, search) = example()?;
    drop(search);
    let search = Search::open(dir.path())?.unwrap();
    assert_eq!(search.find(&filter("neko"))?, ["full", "logs"]);
    drop(search);

    fs::write(dir.path().join("meta.json"), "{}")?;
    assert!(Search::open(dir.path())?.is_none());
    let search = Search::create(dir.path())?;
    assert!(search.find(&filter("*"))?.is_empty());

    // A wrong path must not delete anything.
    let other = TempDir::new()?;
    fs::write(other.path().join("file"), "text")?;
    assert!(Search::open(other.path())?.is_none());
    Search::create(other.path())?;
    assert!(other.path().join("file").exists());
    Ok(())
}
