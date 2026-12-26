use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use analyzer::Symbols;
use analyzer::stacktrace::{analyze, beat_saber_version, split};

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn sample(number: u32) -> String {
    let path = format!("test/stacktraces/stacktrace{number}.txt");
    fs::read_to_string(repository().join(path)).unwrap()
}

/// The function lists that are part of the repository.
static LIBIL2CPP: LazyLock<Symbols> =
    LazyLock::new(|| Symbols::open(repository().join("versions/libil2cpp")).unwrap());

fn fixtures() -> Symbols {
    Symbols::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")).unwrap()
}

#[test]
fn finds_the_beat_saber_version() {
    assert_eq!(beat_saber_version(&sample(1), &LIBIL2CPP), None);
    assert_eq!(
        beat_saber_version(&sample(2), &LIBIL2CPP).as_deref(),
        Some("1.25.1")
    );
}

#[test]
fn splits_samples() {
    // (sample, text in the backtrace, has a stack)
    let hook = Some("Hook_LivenessState_TraverseGCDescriptor");
    let samples = [
        (1, Some("prop_area::find_property"), false),
        (2, hook, false),
        (3, hook, true),
        (4, None, true),
        (5, None, false),
    ];
    for (number, in_backtrace, has_stack) in samples {
        let sections = split(&sample(number)).unwrap();
        assert!(sections.header.contains("Version '"), "sample {number}");
        assert!(sections.registers.contains("pc"), "sample {number}");
        assert!(
            !sections.registers.contains("/lib/arm64/"),
            "sample {number}"
        );
        assert_eq!(sections.stack.is_some(), has_stack, "sample {number}");
        match (sections.backtrace, in_backtrace) {
            (Some(backtrace), Some(text)) => assert!(backtrace.contains(text)),
            (backtrace, expected) => assert_eq!(backtrace.as_deref(), expected),
        }
    }
}

#[test]
fn split_rejects_incomplete_stacktraces() {
    assert!(split("").unwrap_err().to_string().contains("Header"));
    let no_registers = split("\nVersion '1'\nsignal 11\n").unwrap_err();
    assert!(no_registers.to_string().contains("Registers"));
}

#[test]
fn split_does_not_panic_on_parts_in_the_wrong_order() {
    let parts = [
        "\nVersion '1'",
        "\n    x0 0  pc é",
        "\n\nbacktrace:\n      #00",
        "\nstack:\n",
        "\nFailed to unwind\n",
    ];
    // All orders of up to five parts, with repetition.
    for mut code in 0..5usize.pow(5) {
        let mut text = String::new();
        for _ in 0..5 {
            text.push_str(parts[code % 5]);
            code /= 5;
        }
        let _ = split(&text);
    }
}

#[test]
fn adds_source_lines_below_the_frame() {
    for (library, id) in [("dwarf4", "4".repeat(40)), ("dwarf5", "5".repeat(40))] {
        let frame =
            format!("      #00 pc 00000000000002dc  /lib/{library}.so (crash+0) (BuildId: {id})");
        let indent = " ".repeat(frame.find('(').unwrap());
        let input = format!("{frame}\nnext line");
        let expected = format!(
            "{frame}\n\
             {indent}/project/crash.c:2:12\n\
             {indent}/project/crash.c:6:12\n\
             {indent}/project/crash.c:10:12\n\
             next line\n"
        );
        assert_eq!(analyze(&input, &fixtures()), expected);
    }
}

#[test]
fn adds_the_function_before_the_build_id() {
    // The build ID is in upper case in the JSON file.
    let id = "faef8a5171deb191bbfdf0e23e03330679adf022";
    let list = repository().join("versions/libil2cpp/com.beatgames.beatsaber/1.25.1.json");
    let text = fs::read_to_string(list).unwrap();
    let list: serde_json::Value = serde_json::from_str(&text).unwrap();
    let function = &list["functions"][1000];
    let start = function["ranges"][0][0].as_str().unwrap();
    let start = u64::from_str_radix(&start[2..], 16).unwrap();
    let sig = function["sig"].as_str().unwrap();

    let line = |added: &str| {
        let address = start + 4;
        format!("#07 pc {address:016x}  /lib/libil2cpp.so {added}(BuildId: {id})\n")
    };
    assert_eq!(analyze(&line(""), &LIBIL2CPP), line(&format!("({sig}+4) ")));
}

#[test]
fn accepts_short_build_ids() {
    let symbols = Symbols::open(repository().join("versions/libunity")).unwrap();
    // From 2022.3.33f1.json. LLD makes 8 byte build IDs by default.
    let input = "#00 pc 0000000000648a54  /lib/libunity.so (BuildId: d72b76a21d6560db)\n";
    let expected = "#00 pc 0000000000648a54  /lib/libunity.so \
                    (__on_dlclose(void)+4) (BuildId: d72b76a21d6560db)\n";
    assert_eq!(analyze(input, &symbols), expected);
}

#[test]
fn keeps_unknown_frames() {
    let id = "0".repeat(40);
    let input = format!("#00 pc 0000000000000010  /lib/a.so (BuildId: {id})\n");
    assert_eq!(analyze(&input, &fixtures()), input);
}

/// CrashReporter 0.2.0 and later add the other threads to a full crash report.
#[test]
fn keeps_other_threads_out_of_the_sections() {
    let threads = "\n--- Other thread stacktraces ---\n\n\
        pid: 1, tid: 2, name: UnityGfx\nbacktrace:\n\
        \x20     #00 pc 0000000000001000  /data/app/libother.so (BuildId: 0123456789abcdef)\n";
    for number in 1..=5 {
        let trace = sample(number);
        assert_eq!(
            split(&format!("{trace}{threads}")).unwrap(),
            split(&trace).unwrap(),
            "sample {number}"
        );
    }
}
