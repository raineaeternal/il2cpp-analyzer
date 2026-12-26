use std::fs;
use std::path::{Path, PathBuf};

use analyzer::Symbols;
use analyzer::symbols::{Function, Symbol};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// An empty directory for one test.
fn directory(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

const LIST: &str = r#"{"buildID":"ABCDEF","functions":[
    {"name":"split","sig":"split(void)","ranges":[["0x300","0x30f"],["0x100","0x10f"]]},
    {"name":"q","sig":"q(\"text\")","ranges":[["0x110","0x11f"]]}
]}"#;

#[test]
fn json_ranges_include_both_ends() {
    let dir = directory("json_ranges");
    fs::write(dir.join("list.json"), LIST).unwrap();
    let symbols = Symbols::open(&dir).unwrap();
    // Not sorted, with a duplicate.
    let addresses = [0x30f, 0x100, 0x10f, 0x110, 0x100, 0xff, 0x310];
    let found = symbols.lookup("AbCdEf", &addresses).unwrap();
    let names: Vec<_> = found
        .iter()
        .map(|(address, symbol)| match symbol {
            Symbol::Function(Function { name, .. }) => (*address, name.as_str()),
            Symbol::Lines(_) => panic!("unexpected source lines"),
        })
        .collect();
    let expected = [
        (0x100, "split"),
        (0x10f, "split"),
        (0x110, "q"),
        (0x30f, "split"),
    ];
    assert_eq!(names, expected);
    let Symbol::Function(function) = &found[&0x30f] else {
        panic!("expected a function")
    };
    assert_eq!(function.start(), Some(0x100));
}

#[test]
fn json_build_id_can_be_anywhere() {
    let dir = directory("json_build_id");
    fs::write(
        dir.join("a.json"),
        r#"{ "functions": [], "buildID": "AA" }"#,
    )
    .unwrap();
    let symbols = Symbols::open(&dir).unwrap();
    assert!(symbols.contains("aa"));
}

#[test]
fn skips_files_it_cannot_use() {
    let dir = directory("unusable");
    // An empty file marks a download that does not exist.
    fs::write(dir.join("empty.so"), "").unwrap();
    fs::write(dir.join("empty.json"), "").unwrap();
    fs::write(dir.join("broken.so"), "not a library").unwrap();
    fs::write(dir.join("broken.json"), "{").unwrap();
    fs::write(dir.join("notes.txt"), "text").unwrap();
    // The first half of a library, as an interrupted download leaves it.
    let library = fs::read(fixture("dwarf4.so")).unwrap();
    fs::write(dir.join("partial.so"), &library[..library.len() / 2]).unwrap();
    assert_eq!(Symbols::open(&dir).unwrap().names(), Vec::<String>::new());
}

#[test]
fn stripped_library_does_not_hide_debug_info() {
    for names in [["a.so", "b.so"], ["b.so", "a.so"]] {
        let dir = directory("stripped");
        fs::copy(fixture("dwarf4.so"), dir.join(names[0])).unwrap();
        fs::copy(fixture("stripped.so"), dir.join(names[1])).unwrap();
        let symbols = Symbols::open(&dir).unwrap();
        assert_eq!(symbols.lookup(&"4".repeat(40), &[0x2dc]).unwrap().len(), 1);
    }
}

#[test]
fn address_outside_the_code_has_no_symbol() {
    let mut symbols = Symbols::default();
    let id = symbols.add_file(&fixture("dwarf4.so")).unwrap().unwrap();
    assert!(symbols.lookup(&id, &[0, u64::MAX]).unwrap().is_empty());
}
