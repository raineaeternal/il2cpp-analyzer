use server::upload::{Mod, Upload};

fn error(body: &str) -> String {
    Upload::from_json(body.as_bytes()).unwrap_err()
}

#[test]
fn reads_an_upload_of_the_newest_mod() {
    let upload = Upload::from_json(
        br#"{"userId":"user","libIl2CppBuildID":"abc","gameVersion":" 1.40.8_7379 ","stacktrace":"trace",
            "log":"I tag: text\n","mods":[{"name":"bsml","version":"0.4.55","version_long":0},
            {"name":"","version":"1.0.0","version_long":0}]}"#,
    )
    .unwrap();
    let expected = Upload {
        user_id: "user".into(),
        stacktrace: "trace".into(),
        lib_il2cpp_build_id: Some("abc".into()),
        game_version: Some("1.40.8_7379".into()),
        log: Some("I tag: text\n".into()),
        mods: vec![Mod {
            name: "bsml".into(),
            version: "0.4.55".into(),
        }],
    };
    assert_eq!(upload, expected);
}

#[test]
fn reads_an_upload_of_the_oldest_mod() {
    let upload = Upload::from_json(br#"{"userId": "user", "stacktrace": "trace"}"#).unwrap();
    let expected = Upload {
        user_id: "user".into(),
        stacktrace: "trace".into(),
        ..Upload::default()
    };
    assert_eq!(upload, expected);
}

#[test]
fn an_unknown_build_id_is_empty() {
    let body = br#"{"userId":"user","stacktrace":"trace","libIl2CppBuildID":"not_found"}"#;
    assert_eq!(Upload::from_json(body).unwrap().lib_il2cpp_build_id, None);
}

#[test]
fn repairs_text_that_cannot_be_stored() {
    let body = b"{\"userId\":\"user\",\"stacktrace\":\"tr\\u0000ace\",\"log\":\"a\xff\xfeb\"}";
    let upload = Upload::from_json(body).unwrap();
    assert_eq!(upload.stacktrace, "trace");
    assert_eq!(upload.log.as_deref(), Some("a\u{fffd}\u{fffd}b"));
}

#[test]
fn rejects_incomplete_uploads() {
    assert_eq!(error(""), "No body!");
    assert_eq!(error("{}"), "No body!");
    assert_eq!(error("{"), "Invalid JSON!");
    assert_eq!(error(r#"{"stacktrace":"trace"}"#), "No userId!");
    assert_eq!(error(r#"{"userId":"","stacktrace":"t"}"#), "No userId!");
    assert_eq!(error(r#"{"userId":"user"}"#), "No stacktrace!");
}

#[test]
fn rejects_wrong_types() {
    let with = |field| error(&format!(r#"{{"userId":"u","stacktrace":"t",{field}}}"#));
    assert_eq!(with(r#""log":["a"]"#), "log must be a string!");
    assert_eq!(with(r#""mods":{}"#), "mods must be an array of objects!");
    assert_eq!(with(r#""mods":["a"]"#), "mods must be an array of objects!");
}
