//! Hover reads the selected frame's locals. Evaluate hands the selected locals
//! to `CodingPad.Kernel.DebugEval` through DAP function evaluation. Roslyn
//! compiles the expression in the paused kernel, runs it once and returns a dump.

use crate::dap::{DapSession, EvaluationGuard};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, time::Duration};

const HELPER: &str = "CodingPad.Kernel.DebugEval";
/// Both adapters give up on a command after 15 seconds.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(20);
const PAGE: u32 = 100;
const MAX_LOCALS: u32 = 1_000;
pub(crate) const MAX_EXPRESSION_BYTES: usize = 4_000;
/// Both adapters abort function evaluation after 5 seconds. For netcoredbg a
/// timeout can look like a missing getter, so use the time spent in the request.
pub(crate) const ABORT_AFTER: Duration = Duration::from_secs(5);
/// dncdbg allows another five seconds for abort to complete.
pub(crate) const SECOND_ABORT_DEADLINE: Duration = Duration::from_secs(11);
const SECOND_ABORT: &str = "A second evaluation took too long, so the debug session was ended.";
pub(crate) const UNAVAILABLE: &str = "The debugger has moved on. Evaluate the expression again.";
const BROKEN: &str = "An evaluation could not be stopped and left the debugger unusable, so the \
     debug session was ended.";
pub(crate) const ENDED_WHILE_EVALUATING: &str =
    "The program ended while evaluating (for example through \
     Environment.Exit or a stack overflow), so the debug session was ended.";
const TIMED_OUT: &str = "The evaluation took too long and was stopped.";
const COMPILE_TIMED_OUT: &str = "Compiling the expression took too long and was stopped, so \
     nothing was run.";
const CANNOT_RUN: &str = "CodingPad can't run code in this frame, so nothing was evaluated.";
const CROSS_THREAD: &str = "This expression waits for another thread (a lock, Task.Result or \
     Parallel), which can't run while the debugger is paused.";

/// Check every reply about a pause: an expression's, or a property getter's in
/// the Variables view. The adapter may get stuck or leave the program unfit to
/// continue, after it fails to abort an evaluation or has to abort a second one.
/// Only ending the session recovers.
pub(crate) fn watch_reply(
    session: &DapSession,
    command: &str,
    reply: Result<Value, String>,
    busy: Duration,
) -> Result<Value, String> {
    if let Err(message) = &reply {
        if matches!(command, "evaluate" | "setExpression")
            && (message.contains("Debug adapter disconnected")
                || message.contains("Debug adapter closed"))
        {
            session.mark_broken(ENDED_WHILE_EVALUATING);
        }
        if message.contains("can't be completed or aborted")
            || message.contains("Command execution timed out")
            || message.contains("timed out handling")
        {
            let reason = if busy >= ABORT_AFTER && session.record_timeout() {
                SECOND_ABORT
            } else {
                BROKEN
            };
            session.mark_broken(reason);
            return reply;
        }
    }
    if busy < ABORT_AFTER {
        return reply;
    }
    // A page of variables can still arrive when the adapter aborts a getter,
    // with "<error>" for it. It can also be slow only because it has many.
    let aborts = match &reply {
        Ok(body) if command == "variables" => body["variables"]
            .as_array()
            .map_or(0, |rows| {
                rows.iter().filter(|row| row["value"] == "<error>").count() as u64
            })
            .min(busy.as_secs() / ABORT_AFTER.as_secs()),
        _ => 1,
    };
    if aborts == 0 {
        return reply;
    }
    if session.record_timeout() || aborts > 1 {
        session.mark_broken(SECOND_ABORT);
    }
    match reply {
        Ok(body) if command == "variables" => Ok(body),
        _ => Err(TIMED_OUT.into()),
    }
}

/// Evaluate `expression` in a script frame of the current pause.
///
/// Returns `{kind: "dump" | "message" | "error", ...}`. A hover returns
/// `{kind: "value", ...}`, or null when it has nothing to show. `Err` means the
/// request no longer applies to the debugger, not that the expression failed.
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
    let mut evaluator = Evaluator::lock(session, generation, frame_id).await?;
    let result = evaluator.roslyn(expression).await;
    session.discard_locals().await;
    result
}

/// The local, parameter or `this` called `name`, or null. Nothing is evaluated.
async fn local_value(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    name: &str,
) -> Result<Value, String> {
    let name = name.strip_prefix('@').unwrap_or(name);
    let row = if session.captures_runtime_type() && !session.locals_outdated(frame_id).await {
        session.cached_local(generation, frame_id, name).await?
    } else {
        locals(session, generation, frame_id, "Locals")
            .await?
            .into_iter()
            .find(|row| row["name"] == name)
    };
    Ok(row.map_or(Value::Null, |row| Value::Object(presented(&row, "value"))))
}

/// The rows of a frame's scope of locals, shared with Variables under dncdbg and
/// CodeLLDB.
pub(crate) async fn locals(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    scope_name: &str,
) -> Result<Vec<Value>, String> {
    let scopes = session.scopes(generation, frame_id).await?;
    let reference = scopes
        .iter()
        .find(|scope| scope["name"] == scope_name)
        .and_then(|scope| scope["variablesReference"].as_i64())
        .unwrap_or(0);
    let mut rows = Vec::new();
    let mut start = 0;
    while reference > 0 && start < MAX_LOCALS {
        let page = session
            .variables(generation, reference, start, PAGE)
            .await?;
        let full = page.len() as u32 == PAGE;
        rows.extend(page);
        if !full {
            break;
        }
        start += PAGE;
    }
    Ok(rows)
}

/// A DAP variable row, which the Variables tree expands.
pub(crate) fn presented(body: &Value, value_key: &str) -> Map<String, Value> {
    let mut result = Map::new();
    result.insert("kind".into(), "value".into());
    result.insert("value".into(), body[value_key].clone());
    for key in [
        "type",
        "variablesReference",
        "namedVariables",
        "indexedVariables",
        "continuationPaging",
    ] {
        if let Some(value) = body.get(key) {
            result.insert(key.into(), value.clone());
        }
    }
    result
}

/// Expand a lazy node or the next page of a dump returned by `evaluate`.
pub(crate) async fn expand(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    handle: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<Value, String> {
    if !(1..=PAGE).contains(&limit) {
        return Err(format!("Request between 1 and {PAGE} items at a time."));
    }
    let mut evaluator = Evaluator::lock(session, generation, frame_id).await?;
    let call = format!(
        "{HELPER}.Current.Expand(\"{}\", {}, {}, {limit})",
        generation,
        encoded_literal(handle),
        encoded_literal(cursor.unwrap_or_default()),
    );
    let result = evaluator.helper(&call).await;
    // Expanding can call getters, which may change what Locals shows.
    session.discard_locals().await;
    result
}

/// A variables reference to `count` items from `start` of the array or `List<T>`
/// at `path`, or 0 if there are none. `None` unless `path` is a local followed by
/// fields alone: reading anything else could run code of the script's again.
pub(crate) async fn page(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    path: &str,
    start: u32,
    count: u32,
) -> Result<Option<i64>, String> {
    let (root, fields) = path.split_once('.').unwrap_or((path, ""));
    let name =
        |part: &str| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_');
    if !name(root) || !(fields.is_empty() || fields.split('.').all(name)) {
        return Ok(None);
    }
    // Boxed because reading variables is what leads here.
    let rows = Box::pin(locals(session, generation, frame_id, "Locals")).await?;
    let Some(row) = rows.iter().find(|row| row["name"] == root) else {
        return Ok(None);
    };
    let type_name = row["type"].as_str().unwrap_or_default();
    let mut evaluator = Evaluator::lock(session, generation, frame_id).await?;
    let begin = format!("{HELPER}.Current.Begin()");
    if evaluator.run(&begin).await?.is_err() || !evaluator.capture(root, type_name).await? {
        return Ok(None);
    }
    let call = format!(
        "{HELPER}.Current.Page({}, {start}, {count})",
        encoded_literal(fields),
    );
    Ok(match evaluator.run(&call).await? {
        Ok(body) if body["result"] != "null" => body["variablesReference"].as_i64(),
        _ => None,
    })
}

struct Evaluator<'a> {
    session: &'a DapSession,
    _lock: EvaluationGuard<'a>,
    generation: u64,
    frame_id: i64,
}

/// The adapter's answer to one request. The outer `Err` ends the evaluation.
type Reply = Result<Result<Value, String>, String>;

impl<'a> Evaluator<'a> {
    async fn lock(session: &'a DapSession, generation: u64, frame_id: i64) -> Result<Self, String> {
        let lock = session.begin_evaluation().await?;
        Ok(Self {
            session,
            _lock: lock,
            generation,
            frame_id,
        })
    }

    async fn request(&mut self, command: &str, arguments: Value) -> Reply {
        let reply = self
            .session
            .frame_request(self.generation, self.frame_id, command, arguments, TIMEOUT)
            .await
            .ok_or(UNAVAILABLE)?;
        if let Some(reason) = *self.session.broken().borrow() {
            return Err(reason.into());
        }
        if !self.session.is_current(self.generation).await {
            return Err(UNAVAILABLE.into());
        }
        Ok(reply)
    }

    async fn run(&mut self, expression: &str) -> Reply {
        let arguments =
            json!({ "expression": expression, "frameId": self.frame_id, "context": "watch" });
        self.request("evaluate", arguments).await
    }

    async fn roslyn(&mut self, expression: &str) -> Result<Value, String> {
        // The first call into the helper. Nothing of the script's has run.
        if let Err(message) = self.run(&format!("{HELPER}.Current.Begin()")).await? {
            return Ok(error(&format!("{CANNOT_RUN}\n{}", describe(&message))));
        }
        let rows = locals(self.session, self.generation, self.frame_id, "Locals").await?;
        // Its class's static members can be written without the class name.
        let frame = self
            .session
            .script_frame_name(self.frame_id)
            .await
            .unwrap_or_default();

        // Each local costs a function evaluation, so pass only the named ones.
        // `this` also serves members written without it.
        let wanted = identifiers(expression);
        let mut seen = HashSet::new();
        let mut locals = Vec::new();
        let mut this_unreadable = false;
        for row in &rows {
            let name = row["name"].as_str().unwrap_or_default();
            if (name != "this" && !wanted.contains(name)) || !seen.insert(name) {
                continue;
            }
            let type_name = row["type"].as_str().unwrap_or_default();
            let was_null = row["value"] == "null";
            // The Variables snapshot may predate a change made by Evaluate.
            let captured = (!was_null || self.session.captures_runtime_type())
                && self.capture(name, type_name).await?;
            if captured || was_null {
                locals.push(json!({ "name": name, "type": type_name, "isNull": !captured }));
            } else {
                // A name in the text need not be a use of the local. The helper
                // refuses only if the compiled expression binds to it.
                locals.push(json!({
                    "name": name, "type": type_name, "isNull": false, "unreadable": true,
                }));
                this_unreadable |= name == "this";
            }
        }
        let call = format!(
            "{HELPER}.Current.Compile(\"{}\", {}, {}, {})",
            self.generation,
            encoded_literal(expression),
            encoded_literal(&Value::Array(locals).to_string()),
            encoded_literal(&frame),
        );
        let message = match self.reply(&call).await? {
            Ok(reply) => {
                let handle = reply["handle"].as_str().unwrap_or_default();
                return self
                    .helper(&format!("{HELPER}.Current.Run(\"{handle}\")"))
                    .await;
            }
            Err(message) if message == TIMED_OUT => COMPILE_TIMED_OUT.into(),
            Err(message) => message,
        };
        // Members written bare need `this`, which the expression does not name.
        // They fail as unknown names (CS0103); the helper already explains a
        // written `this`.
        let bare_member = message.contains("CS0103") && !message.contains("'this'");
        Ok(error(&if this_unreadable && bare_member {
            format!("{message}\nCould not read the local 'this'.")
        } else {
            message
        }))
    }

    /// Hand one local to the helper. netcoredbg matches argument types exactly,
    /// so references go through an extension method and value types are
    /// assigned to a generic static field first.
    async fn capture(&mut self, name: &str, type_name: &str) -> Result<bool, String> {
        let code = if is_keyword(name) {
            format!("@{name}")
        } else {
            name.to_owned()
        };
        let bare = type_name.trim_end_matches('?');
        let boxed = qualified(bare);
        let source = if bare.len() < type_name.len() {
            format!("{code}.GetValueOrDefault()")
        } else {
            code.clone()
        };
        if self.session.captures_runtime_type() {
            // Keep native integers in the same unsupported category on both adapters.
            if matches!(bare, "nint" | "nuint") {
                return Ok(false);
            }
            let value = if bare.len() < type_name.len() {
                format!("{code}.Value")
            } else {
                code.clone()
            };
            if self
                .counted(&format!("{HELPER}.Current.Capture<{value}>({value})"))
                .await?
            {
                return Ok(true);
            }
        }
        if self.session.captures_runtime_type() {
            if self.counted(&format!("{code}.CodingPadCapture()")).await? {
                return Ok(true);
            }
            let prepare = if name == "this" {
                format!(
                    "{HELPER}.Current.PrepareThisSlot({})",
                    encoded_literal(type_name)
                )
            } else {
                format!("{HELPER}.Current.PrepareCaptureSlot<{code}>()")
            };
            if let Ok(body) = self.run(&prepare).await? {
                let slot = body["result"]
                    .as_str()
                    .unwrap_or_default()
                    .trim_matches('"');
                if slot.starts_with("CodingPad.Kernel.CodingPadCaptureSlot")
                    && self.assign_slot(slot, &code).await?
                {
                    return self
                        .counted(&format!("{HELPER}.Current.CaptureSlot(\"{slot}\")"))
                        .await;
                }
            }
        }
        if self
            .counted(&format!("{HELPER}.Current.Stash({code})"))
            .await?
        {
            return Ok(true);
        }
        let boxed = boxed.as_str();
        let mut assigned = self.assign(boxed, &source).await?;
        if !assigned && is_primitive(boxed) {
            if let Ok(body) = self.run(&format!("{code}.ToString()")).await? {
                let text = body["result"]
                    .as_str()
                    .unwrap_or_default()
                    .trim_matches('"');
                let text = if boxed == "bool" {
                    text.to_ascii_lowercase()
                } else {
                    text.to_owned()
                };
                assigned = self.assign(boxed, &text).await?;
            }
        }
        if !assigned {
            return Ok(false);
        }
        self.counted(&format!("{HELPER}.Current.Take<{boxed}>()"))
            .await
    }

    async fn assign(&mut self, type_name: &str, value: &str) -> Result<bool, String> {
        self.assign_slot(&format!("{HELPER}.Box<{type_name}>.Value"), value)
            .await
    }

    async fn assign_slot(&mut self, slot: &str, value: &str) -> Result<bool, String> {
        let arguments = json!({
            "expression": slot,
            "value": value,
            "frameId": self.frame_id,
        });
        Ok(self.request("setExpression", arguments).await?.is_ok())
    }

    /// Run a helper member that answers with the number of captured values.
    async fn counted(&mut self, call: &str) -> Result<bool, String> {
        Ok(self
            .run(call)
            .await?
            .is_ok_and(|body| body["type"] == "int"))
    }

    /// Run a helper member that answers with base64 JSON. The inner `Err` is why
    /// it did not succeed, for the user.
    async fn reply(&mut self, call: &str) -> Result<Result<Value, String>, String> {
        let body =
            match self.run(call).await? {
                Ok(body) => body,
                // How netcoredbg rejects an argument type it can't match.
                Err(message) if bare_code(&message).is_some() => return Ok(Err(
                    "The debugger couldn't run this evaluation. If another thread is busy, step \
                     once and try again."
                        .into(),
                )),
                Err(message) => return Ok(Err(describe(&message))),
            };
        let reply: Option<Value> = body["result"]
            .as_str()
            .and_then(|text| STANDARD.decode(text.trim_matches('"')).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        Ok(match reply {
            Some(reply) if reply["ok"] == true => Ok(reply),
            reply => Err(reply
                .as_ref()
                .and_then(|reply| reply["message"].as_str())
                .unwrap_or("The expression could not be evaluated.")
                .to_owned()),
        })
    }

    /// Run a helper member that answers with a result to show.
    async fn helper(&mut self, call: &str) -> Result<Value, String> {
        Ok(match self.reply(call).await? {
            Ok(mut reply) => match reply["message"].as_str() {
                Some(message) => json!({ "kind": "message", "message": message }),
                None => json!({ "kind": "dump", "node": reply["node"].take() }),
            },
            Err(message) => error(&message),
        })
    }
}

/// A type name netcoredbg reports, as netcoredbg can read it back: it doesn't
/// know `object` or `string` as a type argument unless spelled out.
fn qualified(type_name: &str) -> String {
    let mut result = String::new();
    let mut rest = type_name;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
            .unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        result.push_str(match word {
            "object" => "System.Object",
            "string" => "System.String",
            word => word,
        });
        let mut characters = after.chars();
        result.extend(characters.next());
        rest = characters.as_str();
    }
    result
}

pub(crate) fn error(message: &str) -> Value {
    json!({ "kind": "error", "message": message })
}

/// A bare HRESULT from a failed DAP evaluation.
fn bare_code(message: &str) -> Option<&str> {
    let detail = message.strip_prefix("error: ").unwrap_or(message).trim();
    detail.starts_with("0x").then_some(detail)
}

fn describe(message: &str) -> String {
    if message.contains("requires all threads to run") {
        CROSS_THREAD.into()
    } else {
        let message = message.trim();
        message
            .strip_prefix("error: ")
            .or_else(|| message.strip_prefix("error "))
            .unwrap_or(message)
            .to_owned()
    }
}

/// Encode the payload in an ASCII literal with no escapes for DAP evaluators.
fn encoded_literal(text: &str) -> String {
    format!("\"{}\"", STANDARD.encode(text))
}

fn identifiers(expression: &str) -> HashSet<&str> {
    expression
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .collect()
}

fn is_primitive(type_name: &str) -> bool {
    matches!(
        type_name,
        "bool"
            | "byte"
            | "short"
            | "uint"
            | "int"
            | "ulong"
            | "long"
            | "float"
            | "double"
            | "decimal"
    )
}

/// Reserved words that a local can only be named with an `@`.
fn is_keyword(name: &str) -> bool {
    const KEYWORDS: &str = "abstract as base bool break byte case catch char checked class const \
        continue decimal default delegate do double else enum event explicit extern false finally \
        fixed float for foreach goto if implicit in int interface internal is lock long namespace \
        new null object operator out override params private protected public readonly ref return \
        sbyte sealed short sizeof stackalloc static string struct switch throw true try typeof \
        uint ulong unchecked unsafe ushort using virtual void volatile while";
    KEYWORDS.split_whitespace().any(|keyword| keyword == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names_are_spelled_as_netcoredbg_reads_them() {
        assert_eq!(
            qualified("System.Collections.Generic.KeyValuePair<string, object>"),
            "System.Collections.Generic.KeyValuePair<System.String, System.Object>"
        );
        assert_eq!(qualified("Outer.Pair<int>"), "Outer.Pair<int>");
        assert_eq!(qualified("objects"), "objects");
    }

    #[test]
    fn evaluator_arguments_round_trip_without_escapes() {
        let input = "a\"b\\c\n\u{2028}";
        let literal = encoded_literal(input);
        assert!(!literal.contains('\\'));
        assert_eq!(
            STANDARD.decode(literal.trim_matches('"')).unwrap(),
            input.as_bytes()
        );
    }
}
