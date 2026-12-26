//! Reads the crashes that the CrashReporter mod uploads.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mod {
    pub name: String,
    pub version: String,
}

/// An uploaded crash. Old versions of the mod send only a user ID and a stack
/// trace, so everything else is optional.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Upload {
    pub user_id: String,
    pub stacktrace: String,
    pub lib_il2cpp_build_id: Option<String>,
    pub game_version: Option<String>,
    pub log: Option<String>,
    pub mods: Vec<Mod>,
}

impl Upload {
    /// Reads the JSON body of an upload. The error is the reply for the client.
    pub fn from_json(body: &[u8]) -> Result<Self, String> {
        // The mod does not check the text it sends, so a log can contain
        // invalid UTF-8. Replace it instead of losing the crash.
        let body = String::from_utf8_lossy(body);
        if body.trim().is_empty() {
            return Err("No body!".into());
        }
        let crash = match serde_json::from_str(&body) {
            Ok(Value::Object(crash)) if !crash.is_empty() => crash,
            Ok(_) => return Err("No body!".into()),
            Err(_) => return Err("Invalid JSON!".into()),
        };
        Ok(Self {
            user_id: required(&crash, "userId")?,
            stacktrace: required(&crash, "stacktrace")?,
            // The mod sends "not_found" if it cannot read the build ID.
            lib_il2cpp_build_id: optional(&crash, "libIl2CppBuildID")?
                .filter(|id| id != "not_found"),
            game_version: optional(&crash, "gameVersion")?
                .map(|version| version.trim().to_owned())
                .filter(|version| !version.is_empty()),
            log: optional(&crash, "log")?,
            mods: mods(&crash)?,
        })
    }
}

/// PostgreSQL cannot store NUL characters in text.
fn clean(text: &str) -> String {
    text.replace('\0', "")
}

fn required(crash: &Map<String, Value>, field: &str) -> Result<String, String> {
    match crash.get(field) {
        None | Some(Value::Null) => Err(format!("No {field}!")),
        Some(Value::String(text)) => Some(clean(text))
            .filter(|text| !text.is_empty())
            .ok_or_else(|| format!("No {field}!")),
        Some(_) => Err(format!("{field} must be a string!")),
    }
}

fn optional(crash: &Map<String, Value>, field: &str) -> Result<Option<String>, String> {
    match crash.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(clean(text))),
        Some(value @ (Value::Number(_) | Value::Bool(_))) => Ok(Some(value.to_string())),
        Some(_) => Err(format!("{field} must be a string!")),
    }
}

/// The mods that have both a name and a version.
fn mods(crash: &Map<String, Value>) -> Result<Vec<Mod>, String> {
    let error = || "mods must be an array of objects!".to_owned();
    let list = match crash.get("mods") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(error()),
    };
    let mut mods = Vec::new();
    for item in list {
        let item = item.as_object().ok_or_else(error)?;
        let text = |field| {
            let text = clean(item.get(field)?.as_str()?);
            (!text.is_empty()).then_some(text)
        };
        if let (Some(name), Some(version)) = (text("name"), text("version")) {
            mods.push(Mod { name, version });
        }
    }
    Ok(mods)
}
