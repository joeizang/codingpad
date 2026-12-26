//! Hover, Evaluate and breakpoint conditions for TypeScript. The debug bridge
//! (`debugBridge.ts`) answers for all of them, as it does for Variables.

use crate::csharp_debug_eval::error;
use crate::dap::{DapSession, DebugBreakpoint};
use serde_json::{json, Value};
use std::time::Duration;

/// Nothing can interrupt JavaScript but ending its process.
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_EXPRESSION_BYTES: usize = 4_000;
const UNAVAILABLE: &str = "The debugger has moved on. Evaluate the expression again.";
const BROKEN: &str =
    "An evaluation took too long and could not be stopped, so the debug session was ended.";
pub(crate) const ENDED_WHILE_EVALUATING: &str =
    "The program ended while evaluating (for example through process.exit), so the debug session \
     was ended.";

/// End the session if an evaluation left the script unable to continue.
pub(crate) fn watch_reply(
    session: &DapSession,
    command: &str,
    reply: Result<Value, String>,
    _busy: Duration,
) -> Result<Value, String> {
    if let (Err(message), "evaluate") = (&reply, command) {
        if message.contains("timed out handling") {
            session.mark_broken(BROKEN);
        } else if message == "The debug kernel has exited."
            || message.contains("Debug adapter disconnected")
            || message.contains("Debug adapter closed")
        {
            session.mark_broken(ENDED_WHILE_EVALUATING);
        }
    }
    reply
}

/// What the bridge needs to check a line's conditions itself, given all of the
/// line's breakpoints. A condition that fails comes back as a `breakpoint_error`
/// with its breakpoint and `version`, as in Python.
pub(crate) fn line_condition(breakpoints: &[&DebugBreakpoint], version: u64) -> String {
    json!({ "version": version, "breakpoints": breakpoints }).to_string()
}

/// Evaluate `expression` in a script frame of the current pause. The answer is a
/// `value`, which expands through `debug_variables`, or an `error`. A hover looks
/// up a variable without running anything, and is null if there is none.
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
    let _evaluation = session.begin_evaluation().await?;
    let reply = session
        .frame_request(
            generation,
            frame_id,
            "evaluate",
            json!({
                "expression": expression,
                "frameId": frame_id,
                "context": if hover { "hover" } else { "watch" },
            }),
            TIMEOUT,
        )
        .await
        .ok_or(UNAVAILABLE)?;
    if let Some(reason) = *session.broken().borrow() {
        return Err(reason.into());
    }
    if !session.is_current(generation).await {
        return Err(UNAVAILABLE.into());
    }
    let mut row = match reply {
        Ok(row) => row,
        Err(message) => return Ok(error(&message)),
    };
    // Only a hover can have found nothing.
    if !row["result"].is_string() {
        return Ok(Value::Null);
    }
    row["kind"] = "value".into();
    row["value"] = row["result"].take();
    if let Some(fields) = row.as_object_mut() {
        fields.remove("result");
        fields.remove("name");
    }
    session
        .allow_references(generation, frame_id, std::slice::from_ref(&row))
        .await?;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_go_to_the_bridge_with_all_of_a_lines_breakpoints() {
        let conditional = DebugBreakpoint {
            line: 3,
            condition: Some("name === \"a\"".into()),
            revision: Some(7),
        };
        let sent = line_condition(&[&conditional, &3.into()], 2);
        assert_eq!(
            serde_json::from_str::<Value>(&sent).unwrap(),
            json!({
                "version": 2,
                "breakpoints": [
                    { "line": 3, "condition": "name === \"a\"", "revision": 7 },
                    { "line": 3 },
                ],
            })
        );
    }
}
