//! What a paused Rust script's values look like, and what can be asked about them.
//!
//! Hover reads the paused frame's locals. Evaluate and breakpoint conditions go
//! through `codingpad_debug.py`, which CodingPad loads into CodeLLDB: CodeLLDB's
//! own expressions give wrong answers for Rust. None of them runs the script.
use super::debugger::clean_frame_name;
use crate::{
    csharp_debug_eval::{error, locals, presented, MAX_EXPRESSION_BYTES, TIMEOUT, UNAVAILABLE},
    dap::{CollectionItems, ConditionCalls, DapSession, LargeCollection},
};
use serde_json::{json, Value};
use std::{fmt::Write as _, io, ops::Range, path::Path};

const HELPER: &str = "codingpad_debug";
const HELPER_SOURCE: &str = include_str!("codingpad_debug.py");
/// CodeLLDB lists children for 5 seconds and then leaves out the rest.
const LARGE: u64 = 1_000;
const PANIC_GUARD: &str = "__codingpad_panic_guard";
/// CodeLLDB's row for a value without its formatter.
const RAW: &str = "[raw]";

pub(super) const CONDITION_CALLS: ConditionCalls = ConditionCalls {
    on_breakpoint: |condition| call("holds", condition, ""),
    on_stop: |condition| call("condition", condition, ""),
};

/// Write the helper to a directory that lasts as long as the run, and return the
/// LLDB command that loads it.
pub(super) fn install(directory: &Path) -> io::Result<String> {
    let path = directory.join(format!("{HELPER}.py"));
    std::fs::write(&path, HELPER_SOURCE)?;
    let path = path.to_string_lossy();
    let path = path.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("command script import \"{path}\""))
}

/// A Python expression for CodeLLDB that gives Rust code to the helper.
fn call(function: &str, code: &str, arguments: &str) -> String {
    let mut encoded = String::with_capacity(code.len() * 2);
    for byte in code.bytes() {
        let _ = write!(encoded, "{byte:02x}");
    }
    format!("/py {HELPER}.{function}('{encoded}'{arguments})")
}

/// Evaluate `expression` in a script frame of the current pause.
///
/// Returns `{kind: "value" | "error", ...}`, or null for a hover with nothing to
/// show. `Err` means the request no longer applies to the debugger, not that the
/// expression failed.
pub(crate) async fn evaluate(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    expression: &str,
    hover: bool,
) -> Result<Value, String> {
    let expression = expression.trim();
    if hover {
        return local_value(session, generation, frame_id, expression).await;
    }
    if expression.is_empty() {
        return Ok(error("Type an expression to evaluate."));
    }
    if expression.len() > MAX_EXPRESSION_BYTES {
        return Ok(error("That expression is too long to evaluate."));
    }
    let _evaluation = session.begin_evaluation().await?;
    let call = call("evaluate", expression, "");
    let mut row = match request(session, generation, frame_id, &call).await? {
        Ok(row) => row,
        Err(message) => return Ok(error(&message)),
    };
    let items = CollectionItems {
        expression: expression.to_owned(),
        adapter_path: false,
        named: false,
    };
    session
        .adopt_value(generation, frame_id, &mut row, Some(items))
        .await?;
    Ok(Value::Object(presented(&row, "value")))
}

/// The local, parameter or `self` called `name`, or null. Nothing is evaluated.
async fn local_value(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    name: &str,
) -> Result<Value, String> {
    let name = name.strip_prefix("r#").unwrap_or(name);
    let row = match session.cached_local(generation, frame_id, name).await? {
        Some(row) => Some(row),
        // Variables may not have been read yet.
        None => locals(session, generation, frame_id, "Local")
            .await?
            .into_iter()
            .find(|row| row["name"] == name),
    };
    Ok(row.map_or(Value::Null, |row| Value::Object(presented(&row, "value"))))
}

/// Read some of the items of a collection one at a time, as rows of variables.
pub(crate) async fn items(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    items: &CollectionItems,
    range: Range<u32>,
) -> Result<Vec<Value>, String> {
    let CollectionItems {
        expression,
        adapter_path,
        named,
    } = items;
    let _evaluation = session.begin_evaluation().await?;
    let mut rows = Vec::with_capacity(range.len());
    for position in range {
        let python_bool = if *adapter_path { "True" } else { "False" };
        let arguments = format!(", {python_bool}, {position}");
        let read = async |function| {
            let call = call(function, expression, &arguments);
            request(session, generation, frame_id, &call).await?
        };
        let mut row = read("item").await?;
        let name = if *named {
            let name = read("item_name").await?;
            text_literal(&name["value"])
        } else {
            format!("[{position}]")
        };
        // The path the adapter would have given it.
        if *adapter_path && !named {
            row["evaluateName"] = json!(format!("{expression}{name}"));
        }
        row["name"] = json!(name);
        session
            .adopt_value(generation, frame_id, &mut row, None)
            .await?;
        rows.push(row);
    }
    Ok(rows)
}

/// The inner `Err` is why the helper couldn't answer, for the user.
async fn request(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    expression: &str,
) -> Result<Result<Value, String>, String> {
    let arguments = json!({ "expression": expression, "frameId": frame_id, "context": "watch" });
    let reply = session
        .frame_request(generation, frame_id, "evaluate", arguments, TIMEOUT)
        .await
        .ok_or(UNAVAILABLE)?;
    if !session.is_current(generation).await {
        return Err(UNAVAILABLE.into());
    }
    Ok(match reply {
        Ok(mut body) => {
            body["value"] = body["result"].take();
            Ok(body)
        }
        Err(message) if message.contains("timed out handling") => {
            Err("The evaluation took too long.".into())
        }
        Err(message) => Err(message.trim().to_owned()),
    })
}

/// The text of a string the helper returned, which LLDB shows as a C literal.
fn text_literal(value: &Value) -> String {
    let literal = value.as_str().unwrap_or_default();
    serde_json::from_str(literal).unwrap_or_else(|_| literal.trim_matches('"').to_owned())
}

/// How to read a collection's items if it has too many for the adapter to list.
pub(crate) fn large_collection(
    row: &Value,
    items: Option<CollectionItems>,
) -> Option<LargeCollection> {
    let length = row["indexedVariables"]
        .as_u64()
        .filter(|length| *length > LARGE)?;
    let named = row["type"]
        .as_str()
        .is_some_and(|ty| ty.starts_with("BTreeMap<"));
    let items = items.or_else(|| {
        // Not one in another syntax, which starts with a slash and its name.
        let path = row["evaluateName"]
            .as_str()
            .filter(|path| !path.starts_with('/'))?;
        Some(CollectionItems {
            expression: path.to_owned(),
            adapter_path: true,
            named: false,
        })
    });
    Some(LargeCollection {
        length,
        items: items.map(|items| CollectionItems { named, ..items }),
    })
}

/// Leave out what the script's author didn't write, and scopes full of it.
pub(super) fn filter_rows(command: &str, rows: &mut Vec<Value>) {
    if command == "scopes" {
        // The others are machine registers and the globals of every library.
        rows.retain(|scope| scope["name"] == "Local" || scope["name"] == "Static");
        for scope in rows {
            // Show statics on request: there are seldom any of the script's own.
            if scope["name"] == "Static" {
                scope["expensive"] = json!(true);
            }
        }
        return;
    }
    // The toolchain's formatter for RefCell gives a member that can't be read.
    let broken = rows.iter().any(|row| row["name"] == "");
    rows.retain(|row| {
        let name = row["name"].as_str().unwrap_or_default();
        let internal = name == PANIC_GUARD
            || name.ends_with("::{vtable}")
            || name.contains("::__RUST_STD_INTERNAL_");
        !name.is_empty() && !internal && (name != RAW || broken)
    });
}

pub(super) fn format_top_level_variable(row: &mut Value) {
    format_rust_variable(row, true);
}

pub(super) fn format_native_variable(row: &mut Value) {
    format_rust_variable(row, false);
}

/// Give a row its Rust type, its length if it has items, and a string that can be
/// told from other values.
fn format_rust_variable(row: &mut Value, top_level: bool) {
    // A static's full path.
    let name = row["name"].as_str().filter(|name| name.contains("::"));
    if let Some(name) = name.map(|name| clean_frame_name(name, top_level)) {
        row["name"] = json!(name);
    }
    let raw_type = row["type"].as_str().unwrap_or_default().to_owned();
    let value = row["value"].as_str().unwrap_or_default().to_owned();
    if !raw_type.is_empty() {
        row["type"] = json!(rust_type_name(&raw_type, top_level));
    }
    let array = array_length(&raw_type);
    if raw_type.starts_with("char[") && value.starts_with('"') {
        // A string literal given to Evaluate, which the helper returned as JSON.
        // It is ASCII, so LLDB has only escaped its quotes and backslashes.
        let text = serde_json::from_str::<String>(&value)
            .and_then(|literal| serde_json::from_str::<String>(&literal));
        if let Ok(text) = text {
            row["value"] = json!(json!(text).to_string());
        }
        row["type"] = json!("&str");
        row["variablesReference"] = json!(0);
    } else if let Some(length) = array {
        row["indexedVariables"] = json!(length);
        if raw_type.starts_with("unsigned char[") {
            // LLDB takes the bytes for text.
            row["value"] = json!(format!("size={length}"));
        }
    } else if let Some(text) = value.strip_prefix('"') {
        // LLDB doesn't escape the text, and ends it at a NUL.
        let text = match text.strip_suffix('"') {
            Some(text) => text.to_owned(),
            None => format!("{text}…"),
        };
        row["value"] = json!(json!(text).to_string());
        // Its items are bytes.
        row["variablesReference"] = json!(0);
        if raw_type == "unsigned char[]" {
            row["type"] = json!("str");
        }
    } else if let Some(length) = value
        .strip_prefix("size=")
        .and_then(|length| length.parse::<u64>().ok())
    {
        row["indexedVariables"] = json!(length.min(u32::MAX.into()));
    }
}

/// The length of the outer array in one of C's array types, `T[outer][inner]`.
fn array_length(name: &str) -> Option<u32> {
    let mut element = name;
    let mut length = None;
    while let Some((rest, inner)) = element
        .strip_suffix(']')
        .and_then(|rest| rest.rsplit_once('['))
    {
        // `&[u32]` is a slice.
        length = Some(inner.parse().ok()?);
        element = rest;
    }
    length
}

/// How a type is written in Rust. LLDB gives the types that rustc's debug
/// information describes as enums, tuples and slices as rustc wrote them, and
/// makes others up from C's names. Before Rust 1.101 it can't
/// tell `usize` from `u64`.
fn rust_type_name(name: &str, top_level: bool) -> String {
    /// Longest first where one starts another.
    const PRIMITIVES: &[(&str, &str)] = &[
        ("unsigned __int128", "u128"),
        ("__int128", "i128"),
        ("unsigned long long", "u64"),
        ("long long", "i64"),
        ("unsigned long", "u64"),
        ("long", "i64"),
        ("unsigned int", "u32"),
        ("int", "i32"),
        ("unsigned short", "u16"),
        ("short", "i16"),
        ("unsigned char", "u8"),
        ("signed char", "i8"),
        ("char32_t", "char"),
        ("float", "f32"),
        ("double", "f64"),
        ("void", "()"),
    ];
    let in_word = |character: char| character.is_alphanumeric() || matches!(character, '_' | '$');
    let mut name = clean_frame_name(name, top_level);
    for (full, short) in [
        ("alloc::alloc::Global", ""),
        ("std::hash::random::RandomState", ""),
        // Names from Windows debug information.
        ("ref$<str$>", "&str"),
        ("ref_mut$<str$>", "&mut str"),
    ] {
        if short.is_empty() {
            name = name
                .replace(&format!(", {full}"), "")
                .replace(&format!(",{full}"), "");
        } else {
            name = name.replace(full, short);
        }
    }
    // Each pass leaves every other space.
    while name.contains("> >") {
        name = name.replace("> >", ">>");
    }

    let mut result = String::with_capacity(name.len());
    let mut rest = name.as_str();
    // Whether each open bracket is in a name that rustc wrote, where `char` is
    // Rust's rather than C's.
    let mut written_by_rustc = vec![false];
    let mut word = "";
    while let Some(character) = rest.chars().next() {
        if !in_word(character) {
            let inside = *written_by_rustc.last().unwrap_or(&false);
            match character {
                '<' => {
                    written_by_rustc.push(inside || matches!(word, "Option" | "Result" | "Cow"));
                }
                '(' | '[' => written_by_rustc.push(true),
                '>' | ')' | ']' if written_by_rustc.len() > 1 => {
                    written_by_rustc.pop();
                }
                _ => {}
            }
            result.push(character);
            rest = &rest[character.len_utf8()..];
            continue;
        }
        let primitive = PRIMITIVES.iter().find_map(|(c, rust)| {
            let after = rest.strip_prefix(c)?;
            (!after.starts_with(in_word) && !after.starts_with("::")).then_some((*rust, after))
        });
        if let Some((rust, after)) = primitive {
            (word, rest) = (rust, after);
        } else {
            let end = rest
                .find(|character| !in_word(character) && character != ':')
                .unwrap_or(rest.len());
            let (path, after) = rest.split_at(end);
            let library = ["alloc::", "core::", "std::"]
                .iter()
                .any(|library| path.starts_with(library));
            word = match path {
                "char" if written_by_rustc.last() == Some(&false) => "i8",
                _ if library => path.rsplit("::").next().unwrap_or(path),
                _ => path,
            };
            rest = after;
        }
        result.push_str(word);
    }

    // `T[2][3]` is an array of 2 arrays of 3.
    let mut lengths = Vec::new();
    while array_length(&result).is_some() {
        let start = result.rfind('[').unwrap_or_default();
        lengths.push(result[start + 1..result.len() - 1].to_owned());
        result.truncate(start);
    }
    for length in lengths {
        result = format!("[{result}; {length}]");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRATE: &str = "codingpad_0123456789abcdef01234567";

    fn formatted(ty: &str, value: &str) -> Value {
        let mut row = json!({ "name": "x", "type": ty, "value": value, "variablesReference": 7 });
        format_native_variable(&mut row);
        row
    }

    #[test]
    fn types_are_written_as_in_rust() {
        for (lldb, rust) in [
            ("int", "i32"),
            ("char", "i8"),
            ("unsigned char", "u8"),
            ("char32_t", "char"),
            ("unsigned long", "u64"),
            ("unsigned long long", "u64"),
            ("unsigned __int128", "u128"),
            ("double", "f64"),
            ("void", "()"),
            ("bool", "bool"),
            ("&str", "&str"),
            ("alloc::string::String", "String"),
            (
                "alloc::vec::Vec<unsigned int, alloc::alloc::Global>",
                "Vec<u32>",
            ),
            ("alloc::vec::Vec<char, alloc::alloc::Global>", "Vec<i8>"),
            (
                "alloc::vec::Vec<char32_t, alloc::alloc::Global>",
                "Vec<char>",
            ),
            (
                "alloc::vec::Vec<core::option::Option<char>, alloc::alloc::Global>",
                "Vec<Option<char>>",
            ),
            (
                "alloc::vec::Vec<alloc::vec::Vec<int, alloc::alloc::Global>, alloc::alloc::Global>",
                "Vec<Vec<i32>>",
            ),
            (
                "std::collections::hash::map::HashMap<&str, alloc::vec::Vec<int, alloc::alloc::Global>, std::hash::random::RandomState, alloc::alloc::Global>",
                "HashMap<&str, Vec<i32>>",
            ),
            (
                "alloc::collections::btree::map::BTreeMap<int, &str, alloc::alloc::Global>",
                "BTreeMap<i32, &str>",
            ),
            (
                "core::cell::RefCell<alloc::vec::Vec<int, alloc::alloc::Global> >",
                "RefCell<Vec<i32>>",
            ),
            (
                "core::cell::RefCell<core::cell::RefCell<alloc::vec::Vec<int, alloc::alloc::Global> > >",
                "RefCell<RefCell<Vec<i32>>>",
            ),
            (
                "core::cell::Cell<core::cell::Cell<core::cell::Cell<core::cell::Cell<int> > > >",
                "Cell<Cell<Cell<Cell<i32>>>>",
            ),
            (
                "core::result::Result<i32, alloc::string::String>",
                "Result<i32, String>",
            ),
            ("(i32, (char, &str))", "(i32, (char, &str))"),
            ("&[u32]", "&[u32]"),
            ("&mut [i32]", "&mut [i32]"),
            ("unsigned char[3]", "[u8; 3]"),
            ("&str[2][3]", "[[&str; 3]; 2]"),
            ("int *", "i32 *"),
            ("ref$<str$>", "&str"),
            // Not the names of C's types.
            ("interval::Short", "interval::Short"),
            ("int::Kind", "int::Kind"),
        ] {
            assert_eq!(rust_type_name(lldb, false), rust, "{lldb}");
        }
        let point = format!("alloc::vec::Vec<{CRATE}::main::Point, alloc::alloc::Global>");
        assert_eq!(rust_type_name(&point, true), "Vec<Point>");
        assert_eq!(rust_type_name(&point, false), "Vec<main::Point>");
    }

    #[test]
    fn strings_survive_as_json_and_do_not_expand() {
        // LLDB shows the characters as they are, quotes and backslashes too.
        let row = formatted("alloc::string::String", "\"say \"hi\"\n\\n\"");
        assert_eq!(row["value"], r#""say \"hi\"\n\\n""#);
        assert_eq!(row["variablesReference"], 0);
        assert_eq!(formatted("&str", "\"\"")["value"], "\"\"");
        // It stops at a NUL, without the closing quote.
        assert_eq!(formatted("&str", "\"a")["value"], "\"a…\"");
        // A literal in Evaluate arrives as JSON that LLDB has escaped.
        let literal = formatted("char[17]", r#""\"a\\\"\\u0000\\u00e9\"""#);
        assert_eq!(literal["value"], r#""a\"\u0000é""#);
        assert_eq!(literal["type"], "&str");
    }

    #[test]
    fn collections_say_how_many_items_they_have() {
        let vec = "alloc::vec::Vec<int, alloc::alloc::Global>";
        let row = formatted(vec, "size=250");
        assert_eq!(row["indexedVariables"], 250);
        assert_eq!(row["variablesReference"], 7);
        assert_eq!(formatted("int[4]", "{...}")["indexedVariables"], 4);
        let bytes = formatted("unsigned char[2]", "\"\\U00000001a\"");
        assert_eq!(bytes["value"], "size=2");
        assert_eq!(bytes["indexedVariables"], 2);
        assert_eq!(bytes["variablesReference"], 7);
        for (ty, value) in [("shapes::Point", "{size=3}"), ("int", "3")] {
            assert!(formatted(ty, value).get("indexedVariables").is_none());
        }
    }

    #[test]
    fn only_large_collections_are_read_by_item() {
        let row = |length: u32, path: &str| json!({ "type": "Vec<i32>", "indexedVariables": length, "evaluateName": path });
        assert_eq!(large_collection(&row(1_000, "many"), None), None);
        let large = large_collection(&row(1_001, "a.many"), None).unwrap();
        assert_eq!(large.length, 1_001);
        let items = large.items.unwrap();
        assert_eq!(items.expression, "a.many");
        assert!(items.adapter_path && !items.named);
        // CodeLLDB's own syntax can't be given to the helper.
        let unreadable = large_collection(&row(1_001, "/nat x.y"), None).unwrap();
        assert_eq!(unreadable.items, None);
    }

    #[test]
    fn internal_rows_are_left_out() {
        let names = |rows: &[Value]| -> Vec<String> {
            let names = rows.iter().map(|row| row["name"].as_str().unwrap());
            names.map(str::to_owned).collect()
        };
        let filtered = |command: &str, all: &[&str]| {
            let mut rows = all.iter().map(|name| json!({ "name": name })).collect();
            filter_rows(command, &mut rows);
            rows
        };
        let rows = filtered("variables", &[PANIC_GUARD, "count", "[0]", RAW]);
        assert_eq!(names(&rows), ["count", "[0]"]);
        let rows = filtered(
            "variables",
            &[
                "<i32 as core::fmt::Debug>::{vtable}",
                "x::COUNTER",
                "x::T::{K#0}::{closure#1}::__RUST_STD_INTERNAL_VAL",
            ],
        );
        assert_eq!(names(&rows), ["x::COUNTER"]);
        // Without a member that can be read, the unformatted value is all there is.
        assert_eq!(names(&filtered("variables", &["", RAW])), [RAW]);

        let scopes = filtered("scopes", &["Local", "Static", "Global", "Registers"]);
        assert_eq!(names(&scopes), ["Local", "Static"]);
        assert_eq!(scopes[1]["expensive"], true);
        assert_ne!(scopes[0]["expensive"], true);
    }

    #[test]
    fn code_reaches_the_helper_without_characters_codelldb_rewrites() {
        assert_eq!(
            (CONDITION_CALLS.on_stop)("é'$"),
            "/py codingpad_debug.condition('c3a92724')"
        );
        assert_eq!(
            call("item", "v", ", True, 3"),
            "/py codingpad_debug.item('76', True, 3)"
        );
    }

    #[test]
    fn the_helper_is_loaded_from_a_quoted_path() {
        let directory = tempfile::Builder::new()
            .prefix("it's here ")
            .tempdir()
            .unwrap();
        let command = install(directory.path()).unwrap();
        let path = directory.path().join("codingpad_debug.py");
        assert!(path.is_file());
        let path = path.to_str().unwrap().replace('\\', "\\\\");
        assert_eq!(command, format!("command script import \"{path}\""));
    }
}
