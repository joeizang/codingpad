//! Hover and Evaluate for the C# debugger (M9.4).
//!
//! netcoredbg's evaluator is tried first. An expression it cannot run (lambdas,
//! LINQ, ...) is compiled by Roslyn inside the paused kernel instead: the frame's
//! locals are handed to `CodingPad.Kernel.DebugEval` one at a time through
//! netcoredbg function evaluation, and the result comes back as a dump.

use crate::dap::{DapSession, EvaluationState};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, time::Duration};
use tokio::sync::MutexGuard;

const HELPER: &str = "CodingPad.Kernel.DebugEval";
/// netcoredbg gives up on a command after 15 seconds itself.
const TIMEOUT: Duration = Duration::from_secs(20);
const PAGE: u32 = 100;
const MAX_LOCALS: u32 = 1_000;
const MAX_EXPRESSION_BYTES: usize = 4_000;

const UNAVAILABLE: &str = "The debugger has moved on. Evaluate the expression again.";
const BROKEN: &str = "An evaluation could not be stopped and left the debugger unusable, so the \
     debug session was ended.";
pub(crate) const ENDED_WHILE_EVALUATING: &str =
    "The program ended while evaluating (for example through \
     Environment.Exit or a stack overflow), so the debug session was ended.";
const TIMED_OUT: &str = "The evaluation took longer than 5 seconds and was stopped. If another \
     evaluation times out, the debug session has to be ended.";
const CROSS_THREAD: &str = "This expression waits for another thread (a lock, Task.Result or \
     Parallel), which can't run while the debugger is paused.";
const HOVER_AFTER_TIMEOUT: &str =
    "Hovering over members is off after an evaluation timed out. Use the Evaluate box.";

/// netcoredbg is stuck, or left the program unfit to continue, after it failed
/// to abort an evaluation (an expression's, or a property getter's in the
/// Variables view). Only ending the session recovers.
pub(crate) fn end_if_unusable(session: &DapSession, message: &str) {
    if message.contains("can't be completed or aborted")
        || message.contains("Command execution timed out")
        || message.contains("timed out handling")
    {
        session.mark_broken(BROKEN);
    }
}

/// Evaluate `expression` in a script frame of the current pause.
///
/// Returns `{kind: "value" | "dump" | "message" | "error", ...}`. `Err` means the
/// request no longer applies to the debugger, not that the expression failed.
pub(crate) async fn evaluate(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    expression: &str,
    hover: bool,
) -> Result<Value, String> {
    let expression = expression.trim();
    if expression.is_empty() {
        return Ok(error("Type an expression to evaluate."));
    }
    if expression.len() > MAX_EXPRESSION_BYTES {
        return Ok(error("That expression is too long to evaluate."));
    }
    let mut evaluator = Evaluator::lock(session, generation, frame_id).await?;
    // Reading a member can run a property getter, and a second timeout ends the
    // session: that must not happen because the mouse passed over something.
    if hover && evaluator.state.timed_out && expression.contains('.') {
        return Ok(error(HOVER_AFTER_TIMEOUT));
    }
    let context = if hover { "hover" } else { "watch" };
    match evaluator.run(expression, context).await? {
        Ok(body) => evaluator.value(body).await,
        Err(message) if unsupported(&message) => evaluator.roslyn(expression).await,
        Err(message) => Ok(error(&describe(&message))),
    }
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
        "{HELPER}.Current.Expand({}, {}, {}, {limit})",
        literal(&generation.to_string()),
        literal(handle),
        literal(cursor.unwrap_or_default()),
    );
    evaluator.helper(&call).await
}

struct Evaluator<'a> {
    session: &'a DapSession,
    state: MutexGuard<'a, EvaluationState>,
    generation: u64,
    frame_id: i64,
}

impl Drop for Evaluator<'_> {
    fn drop(&mut self) {
        self.session.set_evaluating(false);
    }
}

/// The adapter's answer to one request. The outer `Err` ends the evaluation.
type Reply = Result<Result<Value, String>, String>;

impl<'a> Evaluator<'a> {
    async fn lock(session: &'a DapSession, generation: u64, frame_id: i64) -> Result<Self, String> {
        let state = session.lock_evaluation().await;
        if let Some(reason) = *session.broken().borrow() {
            return Err(reason.into());
        }
        session.set_evaluating(true);
        Ok(Self {
            session,
            state,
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
        // Before the staleness check: these outlive the pause they happened in.
        if let Err(message) = &reply {
            end_if_unusable(self.session, message);
            if message.contains("Debug adapter disconnected")
                || message.contains("Debug adapter closed")
            {
                self.session.mark_broken(ENDED_WHILE_EVALUATING);
            } else if message.contains("Evaluation timed out") {
                self.state.timed_out = true;
            }
        }
        if let Some(reason) = *self.session.broken().borrow() {
            return Err(reason.into());
        }
        if !self.session.is_current(self.generation).await {
            return Err(UNAVAILABLE.into());
        }
        Ok(reply)
    }

    async fn run(&mut self, expression: &str, context: &str) -> Reply {
        let arguments =
            json!({ "expression": expression, "frameId": self.frame_id, "context": context });
        self.request("evaluate", arguments).await
    }

    async fn variables(&mut self, reference: i64, start: u32) -> Result<Vec<Value>, String> {
        let arguments = json!({ "variablesReference": reference, "start": start, "count": PAGE });
        let mut body = self.request("variables", arguments).await??;
        match body.get_mut("variables").map(Value::take) {
            Some(Value::Array(rows)) => Ok(rows),
            _ => Err("Invalid 'variables' response from the debug adapter.".into()),
        }
    }

    /// Present a netcoredbg result, which the Variables adapter can expand.
    async fn value(&mut self, body: Value) -> Result<Value, String> {
        let mut result = Map::new();
        result.insert("kind".into(), "value".into());
        result.insert("value".into(), body["result"].clone());
        for key in [
            "type",
            "variablesReference",
            "namedVariables",
            "indexedVariables",
        ] {
            if let Some(value) = body.get(key) {
                result.insert(key.into(), value.clone());
            }
        }
        let reference = body["variablesReference"].as_i64().unwrap_or(0);
        if reference > 0 {
            self.session
                .allow_variables(self.generation, reference)
                .await;
            // netcoredbg reports a thrown exception as an ordinary result.
            let type_name = body["type"].as_str().unwrap_or_default();
            if type_name.ends_with("Exception") {
                let rows = self.variables(reference, 0).await?;
                let message = rows
                    .iter()
                    .find(|row| row["name"] == "Message")
                    .and_then(|row| row["value"].as_str())
                    .map(|value| value.trim_matches('"'))
                    .unwrap_or_default();
                result.insert("exception".into(), message.into());
            }
        }
        Ok(Value::Object(result))
    }

    async fn roslyn(&mut self, expression: &str) -> Result<Value, String> {
        if let Err(message) = self
            .run(&format!("{HELPER}.Current.Begin()"), "watch")
            .await?
        {
            return Ok(error(&describe(&message)));
        }
        let arguments = json!({ "frameId": self.frame_id });
        let scopes = self.request("scopes", arguments).await??;
        let reference = scopes["scopes"]
            .as_array()
            .and_then(|scopes| scopes.iter().find(|scope| scope["name"] == "Locals"))
            .and_then(|scope| scope["variablesReference"].as_i64())
            .unwrap_or(0);
        let mut rows = Vec::new();
        let mut start = 0;
        while reference > 0 && start < MAX_LOCALS {
            let page = self.variables(reference, start).await?;
            let full = page.len() as u32 == PAGE;
            rows.extend(page);
            if !full {
                break;
            }
            start += PAGE;
        }

        // Each local costs a function evaluation, so pass only the named ones.
        // `this` also serves members written without it.
        let wanted = identifiers(expression);
        let mut seen = HashSet::new();
        let mut locals = Vec::new();
        let mut unreadable = Vec::new();
        for row in &rows {
            let name = row["name"].as_str().unwrap_or_default();
            if (name != "this" && !wanted.contains(name)) || !seen.insert(name) {
                continue;
            }
            let type_name = row["type"].as_str().unwrap_or_default();
            let is_null = row["value"] == "null";
            if is_null || self.capture(name, type_name).await? {
                locals.push(json!({ "name": name, "type": type_name, "isNull": is_null }));
            } else {
                unreadable.push(name);
            }
        }
        let call = format!(
            "{HELPER}.Current.Evaluate({}, {}, {})",
            literal(&self.generation.to_string()),
            literal(expression),
            literal(&Value::Array(locals).to_string()),
        );
        let mut result = self.helper(&call).await?;
        if result["kind"] == "error" && !unreadable.is_empty() {
            let message = format!(
                "{}\nCould not read the local {}. If another thread is busy, step once and try \
                 again.",
                result["message"].as_str().unwrap_or_default(),
                unreadable
                    .iter()
                    .map(|name| format!("'{name}'"))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            result = error(&message);
        }
        Ok(result)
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
        if self
            .counted(&format!("{HELPER}.Current.Stash({code})"))
            .await?
        {
            return Ok(true);
        }
        let boxed = type_name.trim_end_matches('?');
        let source = if boxed.len() < type_name.len() {
            format!("{code}.GetValueOrDefault()")
        } else {
            code.clone()
        };
        let mut assigned = self.assign(boxed, &source).await?;
        if !assigned && is_primitive(boxed) {
            if let Ok(body) = self.run(&format!("{code}.ToString()"), "watch").await? {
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
        let arguments = json!({
            "expression": format!("{HELPER}.Box<{type_name}>.Value"),
            "value": value,
            "frameId": self.frame_id,
        });
        Ok(self.request("setExpression", arguments).await?.is_ok())
    }

    /// Run a helper member that answers with the number of captured values.
    async fn counted(&mut self, call: &str) -> Result<bool, String> {
        Ok(self
            .run(call, "watch")
            .await?
            .is_ok_and(|body| body["type"] == "int"))
    }

    /// Run a helper member that answers with base64 JSON.
    async fn helper(&mut self, call: &str) -> Result<Value, String> {
        let body =
            match self.run(call, "watch").await? {
                Ok(body) => body,
                Err(message) if unsupported(&message) => return Ok(error(
                    "The debugger couldn't run this evaluation. If another thread is busy, step \
                     once and try again.",
                )),
                Err(message) => return Ok(error(&describe(&message))),
            };
        let reply: Option<Value> = body["result"]
            .as_str()
            .and_then(|text| STANDARD.decode(text.trim_matches('"')).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let Some(mut reply) = reply else {
            return Ok(error("The expression could not be evaluated."));
        };
        let message = reply["message"].as_str().map(str::to_owned);
        Ok(match (reply["ok"] == true, message) {
            (true, Some(message)) => json!({ "kind": "message", "message": message }),
            (true, None) => json!({ "kind": "dump", "node": reply["node"].take() }),
            (false, message) => error(
                message
                    .as_deref()
                    .unwrap_or("The expression could not be evaluated."),
            ),
        })
    }
}

fn error(message: &str) -> Value {
    json!({ "kind": "error", "message": message })
}

/// Whether netcoredbg's evaluator, rather than the expression, was at fault.
fn unsupported(message: &str) -> bool {
    let detail = message.strip_prefix("error: ").unwrap_or(message).trim();
    message.contains("NotImplementedException")
        || message.contains("not implemented")
        // E_NOTIMPL, E_FAIL and E_INVALIDARG: typically an overload it can't match.
        || matches!(detail, "0x80004001" | "0x80004005" | "0x80070057")
        // It gives this for a member or extension it can't resolve. A bare
        // unknown name is the user's mistake.
        || detail
            .strip_prefix("The name '")
            .and_then(|rest| rest.split_once('\''))
            .is_some_and(|(name, _)| name.contains('.'))
}

fn describe(message: &str) -> String {
    if message.contains("Evaluation timed out") {
        TIMED_OUT.into()
    } else if message.contains("requires all threads to run") {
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

/// A C# string literal. JSON's escapes are valid C#, but JSON leaves the line
/// separators that C# rejects in a literal.
fn literal(text: &str) -> String {
    Value::from(text)
        .to_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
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
    fn only_evaluator_limits_fall_back_to_roslyn() {
        for message in [
            "NetCoreDbg.Evaluation+SyntaxKindNotImplementedException: Parameter not implemented!",
            "error: 0x80070057",
            "error: The name 'people.Cont' does not exist in the current context",
        ] {
            assert!(unsupported(message), "{message}");
        }
        for message in [
            "error: The name 'nope' does not exist in the current context",
            "error CS1733: Expected expression\n",
            "error: Attempted to divide by zero.",
            "Evaluation timed out.",
        ] {
            assert!(!unsupported(message), "{message}");
        }
    }

    #[test]
    fn literals_survive_csharp_parsing() {
        assert_eq!(literal("a\"b\\c\n\u{2028}"), r#""a\"b\\c\n\u2028""#);
    }
}
