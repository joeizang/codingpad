//! Variables, hover, Evaluate and breakpoint conditions for Python. All of them
//! call `codingpad._debug` in the paused kernel, through DAP `evaluate`.

use crate::dap::{DapSession, DebugBreakpoint, MAX_VARIABLE_PAGE, VARIABLES_UNAVAILABLE};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::time::Duration;

/// `NAME` in `codingpad._debug`.
const HELPER: &str = "__codingpad_debug__";
/// The helper stops an evaluation after 5 seconds, unless it is in a call that
/// can't be interrupted.
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_EXPRESSION_BYTES: usize = 4_000;
const UNAVAILABLE: &str = "The debugger has moved on. Evaluate the expression again.";
const BROKEN: &str =
    "An evaluation could not be stopped, so the debug session was ended. It may have been \
     waiting for another thread, which can't run while the debugger is paused.";
pub(crate) const ENDED_WHILE_EVALUATING: &str =
    "The program ended while evaluating (for example through os._exit), so the debug session was \
     ended.";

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
        } else if message.contains("Debug adapter disconnected")
            || message.contains("Debug adapter closed")
            // debugpy's words when the kernel's connection is reset: the helper
            // answers with the script's own errors, never with a failed request.
            || message.contains("[WinError 10054]")
            || message.contains("[Errno 104]")
        {
            session.mark_broken(ENDED_WHILE_EVALUATING);
        }
    }
    reply
}

/// The condition debugpy checks for a line, given all of its breakpoints. The
/// helper reports a condition that fails, where debugpy would stop at it.
/// `version` tells apart a breakpoint that was removed and then set again, and
/// comes back in the report.
pub(crate) fn line_condition(breakpoints: &[&DebugBreakpoint], version: u64) -> String {
    let payload = json!({ "version": version, "breakpoints": breakpoints });
    format!("{HELPER}.stops('{}')", STANDARD.encode(payload.to_string()))
}

/// Evaluate `expression` in a script frame of the current pause, with the same
/// answers as `csharp_debug_eval::evaluate`.
pub(crate) async fn evaluate(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    expression: &str,
    hover: bool,
) -> Result<Value, String> {
    let expression = expression.trim();
    if hover {
        let mut row = call(
            session,
            generation,
            frame_id,
            json!(["hover", frame_id, expression]),
        )
        .await??;
        if row.is_object() {
            row["kind"] = "value".into();
            session
                .allow_references(generation, frame_id, std::slice::from_ref(&row))
                .await?;
        }
        return Ok(row);
    }
    if expression.is_empty() {
        return Ok(error("Type an expression to evaluate."));
    }
    if expression.len() > MAX_EXPRESSION_BYTES {
        return Ok(error("That expression is too long to evaluate."));
    }
    let arguments = json!(["evaluate", frame_id, expression]);
    Ok(presented(
        call(session, generation, frame_id, arguments).await?,
    ))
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
    if !(1..=MAX_VARIABLE_PAGE).contains(&limit) {
        return Err(format!(
            "Request between 1 and {MAX_VARIABLE_PAGE} items at a time."
        ));
    }
    let arguments = json!(["expand", handle, cursor, limit]);
    Ok(presented(
        call(session, generation, frame_id, arguments).await?,
    ))
}

/// The scopes of a script frame, in the form of a DAP `scopes` response.
pub(crate) async fn scopes(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
) -> Result<Vec<Value>, String> {
    rows(session, generation, frame_id, json!(["scopes", frame_id])).await
}

/// A page of a scope or variable, in the form of a DAP `variables` response.
pub(crate) async fn variables(
    session: &DapSession,
    generation: u64,
    reference: i64,
    start: u32,
    count: u32,
) -> Result<Vec<Value>, String> {
    if !(1..=MAX_VARIABLE_PAGE).contains(&count) {
        return Err(format!(
            "Request between 1 and {MAX_VARIABLE_PAGE} variables at a time."
        ));
    }
    let frame_id = session.reference_frame(generation, reference).await?;
    let arguments = json!(["variables", reference, start, count]);
    rows(session, generation, frame_id, arguments).await
}

async fn rows(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    arguments: Value,
) -> Result<Vec<Value>, String> {
    let reply = call(session, generation, frame_id, arguments)
        .await
        .map_err(|error| {
            if error == UNAVAILABLE {
                VARIABLES_UNAVAILABLE.into()
            } else {
                error
            }
        })?;
    let Value::Array(rows) = reply? else {
        return Err("The debugger returned invalid variables.".into());
    };
    session
        .allow_references(generation, frame_id, &rows)
        .await?;
    Ok(rows)
}

/// Call the helper on the paused thread. The inner `Err` is a failure to show as
/// the result; the outer one means the pause or the session is over.
async fn call(
    session: &DapSession,
    generation: u64,
    frame_id: i64,
    arguments: Value,
) -> Result<Result<Value, String>, String> {
    let _evaluation = session.begin_evaluation().await?;
    let payload = STANDARD.encode(arguments.to_string());
    let reply = session
        .frame_request(
            generation,
            frame_id,
            "evaluate",
            json!({
                "expression": format!("{HELPER}.call('{payload}')"),
                "frameId": frame_id,
                // Only the clipboard gets long strings whole.
                "context": "clipboard",
                "format": { "rawString": true },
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
    let body = match reply {
        Ok(body) => body,
        Err(message) => return Ok(Err(message)),
    };
    let answer: Option<Value> = body["result"]
        .as_str()
        .and_then(|text| STANDARD.decode(text.trim_matches('\'')).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    Ok(match answer {
        Some(mut answer) => match answer["error"].as_str() {
            Some(message) => Err(message.to_owned()),
            None => Ok(answer["result"].take()),
        },
        None => Err("CodingPad can't read this frame.".into()),
    })
}

fn presented(reply: Result<Value, String>) -> Value {
    match reply {
        Ok(mut result) => match result["message"].as_str() {
            Some(message) => json!({ "kind": "message", "message": message }),
            None => json!({ "kind": "dump", "node": result["node"].take() }),
        },
        Err(message) => error(&message),
    }
}

fn error(message: &str) -> Value {
    json!({ "kind": "error", "message": message })
}
