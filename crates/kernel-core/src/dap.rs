//! Generic Debug Adapter Protocol (DAP) client and session plumbing.
//!
//! This module is intentionally language-agnostic so Python (debugpy), Rust
//! (LLDB), and TypeScript (Bun) can reuse it alongside C#.
//! Language-specific adapter discovery and launch configuration live in their
//! own modules.

#[cfg(windows)]
use crate::windows_job::Job;
use crate::{kill_process_tree, KernelEvent};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader,
    },
    process::{Child, Command},
    sync::{mpsc, oneshot, watch, Mutex},
    time::timeout,
};

const MAX_DAP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const DAP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DAP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const DAP_DISCONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const DAP_GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_millis(800);
const DAP_KILL_TIMEOUT: Duration = Duration::from_millis(500);
const STACK_TRACE_MAX_LEVELS: u32 = 64;
pub(crate) const MAX_VARIABLE_PAGE: u32 = 100;
pub(crate) const VARIABLES_UNAVAILABLE: &str = "Variables are not available for this pause.";
// A delayed request can reach a replacement session for the same script.
static NEXT_PAUSE_GENERATION: AtomicU64 = AtomicU64::new(1);
const MAX_JMC_AUTO_STEPS: u32 = 64;
const MAX_EXCEPTION_CAUSES: usize = 5;
const JMC_EXTERNAL_PAUSE_NOTE: &str = "Stepped over code outside your script";
const CORDBG_E_BAD_THREAD_STATE: &str = "0x8013132d";
const E_FAIL: &str = "0x80004005";
const NO_STEP_FROM_EXCEPTION: &str =
    "The debugger can't step from this exception. Continue instead, \
     after setting a breakpoint where you want to pause next.";
/// How long a resume keeps draining thread exits before reporting the failure.
const THREAD_EXIT_DRAIN_LIMIT: Duration = Duration::from_secs(5);

/// Keeps Python from writing `__pycache__` folders.
pub(crate) const NO_PYTHON_BYTECODE: &str = "PYTHONDONTWRITEBYTECODE";

/// Language-agnostic launch description for starting a DAP debug adapter.
#[derive(Clone, Debug)]
pub struct DapAdapterLaunch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub adapter_id: String,
    pub launch_arguments: Value,
    /// Optional language-specific formatter for script call stack frame names
    /// (e.g. cleaning Roslyn compiler-generated names for C# top-level scripts).
    pub format_script_frame_name: Option<fn(&str) -> String>,
    pub(crate) continuation_paging: bool,
    pub(crate) evaluate_conditions_on_stop: bool,
    /// For an adapter whose debuggee checks conditions itself: the condition to
    /// send for a line, given all of its breakpoints and their set's version.
    pub(crate) line_condition: Option<LineCondition>,
    /// For an adapter that needs conditions rewritten before it can evaluate them.
    pub(crate) condition_calls: Option<ConditionCalls>,
    pub(crate) capture_runtime_type: bool,
    pub(crate) format_variable: Option<fn(&mut Value)>,
    /// Drops what the user shouldn't see from all the rows of a reply, given the
    /// command it answers, before they are divided into pages.
    pub(crate) filter_rows: Option<fn(&str, &mut Vec<Value>)>,
    /// For an adapter that can't resume while a thread's exit is still
    /// unreported: an expression that runs the debuggee, but none of the user's
    /// code, when evaluated.
    pub(crate) thread_exit_drain: Option<&'static str>,
    /// Sees every reply about a pause before its caller does.
    pub(crate) watch_reply: Option<ReplyWatcher>,
    /// For an adapter that debugs a generated copy of the script.
    pub(crate) line_map: Option<Arc<LineMap>>,
    /// The adapter debugs machine code, as LLDB does. A source line can then
    /// have several breakpoint locations, signals stop the debuggee, and the
    /// debuggee is outside the adapter's process group.
    pub(crate) native_code: bool,
}

/// Turns a breakpoint's condition into expressions for the adapter.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConditionCalls {
    /// Set on the breakpoint, so that the debuggee doesn't stop while the
    /// condition is false. It is true if the condition can't be evaluated.
    pub(crate) on_breakpoint: fn(&str) -> String,
    /// Evaluated once the debuggee has stopped. It fails, saying why, if the
    /// condition can't be evaluated.
    pub(crate) on_stop: fn(&str) -> String,
}

/// A collection whose items are too many for the adapter to list in the time it
/// allows itself, so that a page of them has to be read item by item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LargeCollection {
    pub(crate) length: u64,
    /// How to read its items, if there is a way.
    pub(crate) items: Option<CollectionItems>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CollectionItems {
    /// An expression for the collection.
    pub(crate) expression: String,
    /// Whether the adapter wrote the expression, rather than the user. It
    /// numbers the entries of a map, where the user gives a key.
    pub(crate) adapter_path: bool,
    /// Whether the items have names other than their positions.
    pub(crate) named: bool,
}

/// How lines in the editor correspond to lines in the source file the adapter
/// sees. Lines count from 1. Everything outside this module uses editor lines.
#[derive(Debug)]
pub(crate) struct LineMap {
    to_adapter: Vec<Option<u32>>,
    to_editor: Vec<Option<u32>>,
    pub(crate) inline: Option<InlineCode>,
}

/// Generated code that shares its line with the user's, which it follows.
#[derive(Debug)]
pub(crate) struct InlineCode {
    /// The line in the adapter's source, and byte columns counting from 1.
    pub(crate) line: u32,
    pub(crate) columns: std::ops::Range<u32>,
    /// Whether the user's part of the line has no statements.
    pub(crate) alone: bool,
}

impl LineMap {
    /// Build the map from the editor line behind each line of the adapter's
    /// source, or `None` for a generated line.
    pub(crate) fn new(to_editor: Vec<Option<u32>>) -> Self {
        let mut to_adapter =
            vec![None; to_editor.iter().flatten().max().map_or(0, |&n| n as usize)];
        for (index, line) in to_editor.iter().enumerate() {
            // When a line was split around generated code, its statements are
            // in the last part. Only crate attributes come before the wrapper.
            if let Some(slot) = line.and_then(|line| to_adapter.get_mut(line as usize - 1)) {
                *slot = u32::try_from(index + 1).ok();
            }
        }
        Self {
            to_adapter,
            to_editor,
            inline: None,
        }
    }

    pub(crate) fn to_adapter(&self, line: u32) -> Option<u32> {
        Self::look_up(&self.to_adapter, line)
    }

    pub(crate) fn to_editor(&self, line: u32) -> Option<u32> {
        Self::look_up(&self.to_editor, line)
    }

    /// Whether a position in the adapter's source is in generated code. Windows
    /// debug information has no columns.
    fn is_generated(&self, line: u32, column: Option<u32>) -> bool {
        self.to_editor(line).is_none()
            || self.inline.as_ref().is_some_and(|inline| {
                inline.line == line
                    && column.map_or(inline.alone, |column| inline.columns.contains(&column))
            })
    }

    fn look_up(lines: &[Option<u32>], line: u32) -> Option<u32> {
        *lines.get(usize::try_from(line).ok()?.checked_sub(1)?)?
    }
}

/// Given the command, the adapter's reply and how long it was busy with the
/// request, returns the reply the caller should get.
pub(crate) type ReplyWatcher =
    fn(&DapSession, &str, Result<Value, String>, Duration) -> Result<Value, String>;

pub(crate) type LineCondition = fn(&[&DebugBreakpoint], u64) -> String;

/// One frame from a paused debug thread's call stack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugStackFrame {
    pub id: i64,
    pub name: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub source: Option<String>,
    pub script: bool,
}

/// Stepping command supported by a DAP debug session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepAction {
    Over,
    Into,
    Out,
}

/// Outcome of processing a DAP `stopped` event with Just My Code filtering.
// One is made for each stop and taken apart at once, so its size is no matter.
#[allow(clippy::large_enum_variant)]
pub(crate) enum StoppedOutcome {
    /// Pause the UI at a frame inside the user's script (with an optional
    /// short diagnostic note for run output).
    Paused {
        event: DebugEvent,
        note: Option<String>,
    },
    /// The stop landed outside the user's script and was automatically resumed
    /// (`stepOut` back into the script, or `continue` when leaving the script).
    AutoResumed,
    ResumedAfterConditionError,
}

/// A source breakpoint requested by the editor. The revision identifies an edit
/// when the editor receives an asynchronous error for this breakpoint.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DebugBreakpoint {
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

impl From<u32> for DebugBreakpoint {
    fn from(line: u32) -> Self {
        Self {
            line,
            condition: None,
            revision: None,
        }
    }
}

/// The exception a debug run is paused on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugExceptionInfo {
    /// What was thrown, such as the exception's type.
    pub id: String,
    pub description: String,
    /// The exceptions behind this one, a line for each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

impl DebugExceptionInfo {
    /// Read a `stopped` event, which says little and sometimes nothing.
    pub(crate) fn from_stopped(body: &Value) -> Option<Self> {
        let text = |key: &str| body[key].as_str().filter(|text| !text.is_empty());
        Some(Self {
            id: "Exception".into(),
            description: text("description").or_else(|| text("text"))?.into(),
            details: None,
        })
    }

    /// Read an `exceptionInfo` response.
    fn from_response(body: &Value) -> Option<Self> {
        let id = body["exceptionId"].as_str()?;
        // CodeLLDB breaks on panics with a breakpoint, and describes only that.
        if id == "Breakpoint" {
            return None;
        }
        let details = &body["details"];
        let message = details["message"].as_str().filter(|text| !text.is_empty());
        let mut causes = Vec::new();
        let mut inner = &details["innerException"];
        while let Some(cause) = inner.get(0).filter(|_| causes.len() < MAX_EXCEPTION_CAUSES) {
            let name = cause["fullTypeName"].as_str().unwrap_or("Exception");
            let message = cause["message"].as_str().unwrap_or_default();
            causes.push(format!("{name}: {message}"));
            inner = &cause["innerException"];
        }
        Some(Self {
            id: details["fullTypeName"]
                .as_str()
                .unwrap_or_else(|| id.strip_prefix("CLR/").unwrap_or(id))
                .into(),
            description: message
                .or_else(|| body["description"].as_str())
                .unwrap_or_default()
                .into(),
            details: (!causes.is_empty()).then(|| causes.join("\n")),
        })
    }
}

/// Events streamed from an active debug run to the desktop UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DebugEvent {
    /// Normal kernel output, dump, diagnostic, or run_finished notification.
    Kernel { event: KernelEvent },
    /// The debugger paused execution (location and call stack resolved via DAP `stackTrace`).
    Paused {
        #[serde(rename = "threadId")]
        thread_id: i64,
        generation: u64,
        line: Option<u32>,
        source: Option<String>,
        reason: String,
        /// Call stack frames belonging to the user's script (default view, D79).
        #[serde(default)]
        frames: Vec<DebugStackFrame>,
        /// Full call stack including external (.NET, package, kernel, helper) frames.
        #[serde(default, rename = "allFrames")]
        all_frames: Vec<DebugStackFrame>,
        /// Set if `reason` is `exception` and the adapter could describe it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exception: Option<DebugExceptionInfo>,
    },
    /// A condition failed in the adapter and this breakpoint is disabled for this run.
    BreakpointError {
        breakpoint: DebugBreakpoint,
        message: String,
    },
    /// The debugger resumed execution.
    Continued {
        #[serde(rename = "threadId")]
        thread_id: Option<i64>,
    },
    /// Raw DAP event forwarded from the adapter (for extensibility in M9.2+).
    Dap { event: String, body: Value },
}

/// Write one DAP `Content-Length`-framed JSON message.
pub(crate) async fn write_dap_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> Result<(), String> {
    let body = serde_json::to_vec(message).map_err(|error| error.to_string())?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer
        .write_all(header.as_bytes())
        .await
        .map_err(|error| format!("Could not write DAP header: {error}"))?;
    writer
        .write_all(&body)
        .await
        .map_err(|error| format!("Could not write DAP body: {error}"))?;
    writer
        .flush()
        .await
        .map_err(|error| format!("Could not flush DAP stream: {error}"))
}

/// Read one DAP `Content-Length`-framed JSON message. Returns `Ok(None)` on clean EOF.
pub(crate) async fn read_dap_message<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, String> {
    let mut content_length: Option<usize> = None;
    let mut saw_header = false;
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader
            .read_line(&mut line)
            .await
            .map_err(|error| format!("Could not read DAP header: {error}"))?;
        if bytes == 0 {
            if !saw_header {
                return Ok(None);
            }
            return Err("Debug adapter closed the stream mid-header".into());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if !saw_header {
                continue;
            }
            break;
        }
        saw_header = true;
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                let parsed = value
                    .trim()
                    .parse::<usize>()
                    .map_err(|error| format!("Invalid DAP Content-Length header: {error}"))?;
                if parsed > MAX_DAP_MESSAGE_BYTES {
                    return Err(format!(
                        "DAP message size ({parsed} bytes) exceeds limit ({MAX_DAP_MESSAGE_BYTES})"
                    ));
                }
                content_length = Some(parsed);
            }
        }
    }
    let length = content_length.ok_or_else(|| "Missing DAP Content-Length header".to_owned())?;
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|error| format!("Could not read DAP message body: {error}"))?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|error| format!("Invalid DAP JSON payload: {error}"))
}

/// A response, and how long the adapter was busy with its request. Adapters take
/// one request at a time, so that starts when the previous response arrived.
type DapReply = (Result<Value, String>, Duration);
type PendingRequests = Arc<Mutex<HashMap<u64, (Instant, oneshot::Sender<DapReply>)>>>;

/// Sorts current `continued` events from stale ones. Adapters send one for a
/// resume that succeeded, ahead of its response, but dncdbg can send the next
/// stop even earlier.
#[derive(Default)]
struct Resumes {
    /// A stop has arrived and no resume has succeeded since.
    stopped: bool,
    /// The resume command awaiting its response.
    pending: Option<PendingResume>,
}

struct PendingResume {
    seq: u64,
    stopped: bool,
    /// Held until the response says the debuggee did resume.
    continued: Option<Value>,
}

impl Resumes {
    fn sent(&mut self, seq: u64) {
        self.pending = Some(PendingResume {
            seq,
            stopped: false,
            continued: None,
        });
    }

    /// The events to forward now that `message` has arrived.
    fn event(&mut self, message: Value) -> impl Iterator<Item = Value> {
        let events = match message.get("event").and_then(Value::as_str) {
            Some("stopped") => {
                self.stopped = true;
                let held = self.pending.as_mut().and_then(|pending| {
                    pending.stopped = true;
                    pending.continued.take()
                });
                [held, Some(message)]
            }
            Some("continued") => match &mut self.pending {
                Some(pending) if !pending.stopped => {
                    pending.continued = Some(message);
                    [None, None]
                }
                Some(_) => [None, None],
                None => [None, (!self.stopped).then_some(message)],
            },
            _ => [None, Some(message)],
        };
        events.into_iter().flatten()
    }

    /// The held `continued` to forward, now that request `seq` has a response.
    fn answered(&mut self, seq: u64, succeeded: bool) -> Option<Value> {
        let pending = self.pending.take_if(|pending| pending.seq == seq)?;
        if !succeeded {
            return None;
        }
        self.stopped = pending.stopped;
        pending.continued
    }
}

/// Low-level multiplexed DAP client over any `AsyncRead` / `AsyncWrite` transport.
pub(crate) struct DapClient {
    tx: mpsc::UnboundedSender<Value>,
    writer_task: tokio::task::AbortHandle,
    evaluate_conditions_on_stop: bool,
    line_condition: Option<LineCondition>,
    condition_calls: Option<ConditionCalls>,
    thread_exit_drain: Option<&'static str>,
    line_map: Option<Arc<LineMap>>,
    native_code: bool,
    /// The names of the exception filters that the adapter has.
    exception_filters: Vec<String>,
    supports_exception_info: bool,
    next_seq: AtomicU64,
    pending: PendingRequests,
    resumes: Arc<std::sync::Mutex<Resumes>>,
    child: Arc<Mutex<Option<Child>>>,
    debuggee_pid: Arc<AtomicU32>,
    /// Holds the adapter and everything it starts. Closing it ends them.
    #[cfg(windows)]
    job: std::sync::Mutex<Option<Job>>,
}

impl DapClient {
    /// Spawn a DAP adapter subprocess communicating over stdio.
    pub(crate) fn spawn(
        program: &Path,
        args: &[String],
        native_code: bool,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Value>), String> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if native_code {
            // LLDB's Python would cache bytecode inside the installed app, and
            // the Windows uninstaller leaves files behind that it didn't install.
            command.env(NO_PYTHON_BYTECODE, "1");
        }
        // A session of its own also makes the adapter a group leader, as
        // `kill_process_tree` expects. debugpy moves the debuggee to another
        // group and puts that in the foreground of any terminal the app was
        // started from. With no terminal in the session, it can't.
        #[cfg(unix)]
        unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        #[cfg(windows)]
        command.creation_flags(0x08000000 | 0x00000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        let mut child = command.spawn().map_err(|error| {
            format!(
                "Could not start debug adapter {}: {error}",
                program.display()
            )
        })?;
        // Before anything else, as only what the adapter starts from now on is
        // included. It starts a debuggee once asked to.
        #[cfg(windows)]
        let job = Job::assign(&child);
        let stdin = child.stdin.take().ok_or("Debug adapter has no stdin")?;
        let stdout = child.stdout.take().ok_or("Debug adapter has no stdout")?;
        if let Some(mut stderr) = child.stderr.take() {
            // Drain adapter stderr so its pipe buffer can never block execution.
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                while let Ok(read) = stderr.read(&mut buffer).await {
                    if read == 0 {
                        break;
                    }
                }
            });
        }
        let (mut client, events) = Self::from_streams(stdout, stdin, Some(child));
        client.native_code = native_code;
        #[cfg(windows)]
        {
            client.job = std::sync::Mutex::new(job);
        }
        Ok((client, events))
    }

    /// Build a DAP client over arbitrary async streams (also used by unit tests).
    pub(crate) fn from_streams<R, W>(
        reader: R,
        mut writer: W,
        child: Option<Child>,
    ) -> (Self, mpsc::UnboundedReceiver<Value>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (write_tx, mut write_rx) = mpsc::unbounded_channel::<Value>();
        let (event_tx, event_rx) = mpsc::unbounded_channel::<Value>();
        let pending: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
        let debuggee_pid = Arc::new(AtomicU32::new(0));
        let resumes = Arc::new(std::sync::Mutex::new(Resumes::default()));

        let writer_task = tokio::spawn(async move {
            while let Some(message) = write_rx.recv().await {
                if write_dap_message(&mut writer, &message).await.is_err() {
                    break;
                }
            }
        });

        let pending_reader = Arc::clone(&pending);
        let write_tx_reader = write_tx.clone();
        let pid_reader = Arc::clone(&debuggee_pid);
        let resumes_reader = Arc::clone(&resumes);
        tokio::spawn(async move {
            let mut buffered = BufReader::new(reader);
            let mut answered = Instant::now();
            while let Ok(Some(message)) = read_dap_message(&mut buffered).await {
                match message.get("type").and_then(Value::as_str) {
                    Some("response") => {
                        if let Some(request_seq) =
                            message.get("request_seq").and_then(Value::as_u64)
                        {
                            let succeeded = message["success"] == true;
                            if let Some(continued) = resumes_reader
                                .lock()
                                .expect("resume tracking")
                                .answered(request_seq, succeeded)
                            {
                                let _ = event_tx.send(continued);
                            }
                            if let Some((sent, sender)) =
                                pending_reader.lock().await.remove(&request_seq)
                            {
                                let busy = sent.max(answered).elapsed();
                                answered = Instant::now();
                                let _ = sender.send((parse_dap_response(&message), busy));
                            }
                        }
                    }
                    Some("event") => {
                        if let Some(pid) = launched_process_id(&message) {
                            pid_reader.store(pid, Ordering::SeqCst);
                        }
                        let events = resumes_reader
                            .lock()
                            .expect("resume tracking")
                            .event(message);
                        for event in events {
                            let _ = event_tx.send(event);
                        }
                    }
                    Some("request") => {
                        // Answer adapter reverse requests so it never stalls waiting for a reply.
                        if let Some(request_seq) = message.get("seq").and_then(Value::as_u64) {
                            let command = message
                                .get("command")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let _ = write_tx_reader.send(json!({
                                "seq": 0,
                                "type": "response",
                                "request_seq": request_seq,
                                "success": false,
                                "command": command,
                                "message": "Unsupported reverse request"
                            }));
                        }
                    }
                    _ => {}
                }
            }
            let mut remaining = pending_reader.lock().await;
            for (_, (_, sender)) in remaining.drain() {
                let reply = Err("Debug adapter disconnected".into());
                let _ = sender.send((reply, Duration::ZERO));
            }
        });

        let client = Self {
            tx: write_tx,
            writer_task: writer_task.abort_handle(),
            evaluate_conditions_on_stop: false,
            line_condition: None,
            condition_calls: None,
            thread_exit_drain: None,
            line_map: None,
            native_code: false,
            exception_filters: Vec::new(),
            supports_exception_info: false,
            next_seq: AtomicU64::new(1),
            pending,
            resumes,
            child: Arc::new(Mutex::new(child)),
            debuggee_pid,
            #[cfg(windows)]
            job: std::sync::Mutex::new(None),
        };
        (client, event_rx)
    }

    /// Send a DAP request and return the oneshot receiver for its response.
    pub(crate) async fn send_request(
        &self,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<oneshot::Receiver<DapReply>, String> {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        if matches!(command, "continue" | "next" | "stepIn" | "stepOut") {
            self.resumes.lock().expect("resume tracking").sent(seq);
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(seq, (Instant::now(), tx));
        let mut payload = json!({
            "seq": seq,
            "type": "request",
            "command": command,
        });
        if let Some(arguments) = arguments {
            payload["arguments"] = arguments;
        }
        if self.tx.send(payload).is_err() {
            self.pending.lock().await.remove(&seq);
            return Err("Debug adapter input channel is closed".into());
        }
        Ok(rx)
    }

    /// Send a DAP request and await its response body with a timeout.
    pub(crate) async fn request(
        &self,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<Value, String> {
        let rx = self.send_request(command, arguments).await?;
        Self::wait_for_response(command, rx, DAP_REQUEST_TIMEOUT)
            .await
            .0
    }

    async fn wait_for_response(
        command: &str,
        rx: oneshot::Receiver<DapReply>,
        wait: Duration,
    ) -> DapReply {
        match timeout(wait, rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => (
                Err(format!("Debug adapter closed while handling '{command}'")),
                Duration::ZERO,
            ),
            Err(_) => (
                Err(format!("Debug adapter timed out handling '{command}'")),
                wait,
            ),
        }
    }

    pub(crate) async fn initialize(&self, adapter_id: &str) -> Result<Value, String> {
        self.request(
            "initialize",
            Some(json!({
                "clientID": "codingpad",
                "clientName": "CodingPad",
                "adapterID": adapter_id,
                "pathFormat": "path",
                "linesStartAt1": true,
                "columnsStartAt1": true,
                "supportsRunInTerminalRequest": false,
                "supportsVariablePaging": true,
            })),
        )
        .await
    }

    pub(crate) async fn set_breakpoints(
        &self,
        source_path: &str,
        breakpoints: &[DebugBreakpoint],
    ) -> Result<Value, String> {
        let breakpoints: Vec<Value> = breakpoints
            .iter()
            .map(|breakpoint| {
                let line = self.adapter_line(breakpoint.line);
                match &breakpoint.condition {
                    Some(condition) => json!({ "line": line, "condition": condition }),
                    None => json!({ "line": line }),
                }
            })
            .collect();
        self.request(
            "setBreakpoints",
            Some(json!({
                "source": { "path": source_path },
                "breakpoints": breakpoints,
            })),
        )
        .await
    }

    pub(crate) async fn set_exception_breakpoints(
        &self,
        filters: &[String],
    ) -> Result<Value, String> {
        if let Some(unknown) = filters
            .iter()
            .find(|filter| !self.exception_filters.contains(filter))
        {
            return Err(format!("The debugger can't break on '{unknown}'."));
        }
        let set = self.request(
            "setExceptionBreakpoints",
            Some(json!({ "filters": filters })),
        );
        if !self.native_code || filters.is_empty() {
            return set.await;
        }
        // LLDB puts a breakpoint on a function past what it takes for the start.
        // In Windows debug information for `rust_panic`, that is past the call
        // that unwinds, where a panic never gets.
        self.skip_function_starts(false).await?;
        let response = set.await;
        self.skip_function_starts(true).await?;
        response
    }

    /// Where LLDB puts the breakpoints set from now on. A line breakpoint on the
    /// start of a function has to skip it, for its arguments to be readable.
    async fn skip_function_starts(&self, skip: bool) -> Result<(), String> {
        let command = format!("settings set target.skip-prologue {skip}");
        let arguments = json!({ "expression": command, "context": "_command" });
        self.request("evaluate", Some(arguments)).await.map(drop)
    }

    /// Learn about exceptions from the adapter's capabilities. CodeLLDB sends
    /// the filters for Rust in an event, once `launch` has named the language.
    fn read_capabilities(&mut self, capabilities: &Value) {
        if let Some(filters) = capabilities["exceptionBreakpointFilters"].as_array() {
            self.exception_filters = filters
                .iter()
                .filter_map(|filter| filter["filter"].as_str().map(str::to_owned))
                .collect();
        }
        if let Some(supported) = capabilities["supportsExceptionInfoRequest"].as_bool() {
            self.supports_exception_info = supported;
        }
    }

    /// The line of the adapter's source for an editor line, if it has one.
    fn adapter_line(&self, line: u32) -> Option<u32> {
        match &self.line_map {
            Some(map) => map.to_adapter(line),
            None => Some(line),
        }
    }

    pub(crate) async fn configuration_done(&self) -> Result<Value, String> {
        self.request("configurationDone", Some(json!({}))).await
    }

    pub(crate) async fn stack_trace(
        &self,
        thread_id: i64,
        start_frame: u32,
        levels: u32,
    ) -> Result<Value, String> {
        self.request(
            "stackTrace",
            Some(json!({
                "threadId": thread_id,
                "startFrame": start_frame,
                "levels": levels,
            })),
        )
        .await
    }

    pub(crate) async fn continue_execution(&self, thread_id: i64) -> Result<Value, String> {
        self.resume("continue", thread_id).await
    }

    pub(crate) async fn next(&self, thread_id: i64) -> Result<Value, String> {
        self.resume("next", thread_id).await
    }

    pub(crate) async fn step_in(&self, thread_id: i64) -> Result<Value, String> {
        self.resume("stepIn", thread_id).await
    }

    pub(crate) async fn step_out(&self, thread_id: i64) -> Result<Value, String> {
        self.resume("stepOut", thread_id).await
    }

    /// Send a command that resumes the debuggee.
    ///
    /// dncdbg 1.4.x marks every thread as running before it resumes, and gives
    /// up if one has exited while the debugger has yet to hear of it. The exit
    /// is only reported once the debuggee runs again, so each further attempt
    /// follows an evaluation that runs it. A short evaluation can finish before
    /// the exiting thread has had a turn, so this may take several.
    /// See docs/kernel-protocol.md.
    async fn resume(&self, command: &str, thread_id: i64) -> Result<Value, String> {
        let arguments = json!({ "threadId": thread_id });
        let began = Instant::now();
        loop {
            let result = self.request(command, Some(arguments.clone())).await;
            let Some(expression) = self.thread_exit_drain.filter(|_| {
                began.elapsed() < THREAD_EXIT_DRAIN_LIMIT
                    && result
                        .as_ref()
                        .is_err_and(|error| error.contains(CORDBG_E_BAD_THREAD_STATE))
            }) else {
                return result;
            };
            // Without a frameId, dncdbg evaluates on the stopped thread. A
            // failed evaluation ran nothing, so another attempt would be blind.
            let drain = json!({ "expression": expression, "context": "watch" });
            if self.request("evaluate", Some(drain)).await.is_err() {
                return result;
            }
        }
    }

    pub(crate) async fn disconnect(&self, terminate_debuggee: bool) -> Result<Value, String> {
        let rx = self
            .send_request(
                "disconnect",
                Some(json!({ "terminateDebuggee": terminate_debuggee })),
            )
            .await?;
        match timeout(DAP_DISCONNECT_TIMEOUT, rx).await {
            Ok(Ok((result, _))) => result,
            _ => Ok(Value::Null),
        }
    }

    /// Wait briefly for a clean exit (after target EOF), then force-terminate if needed.
    pub(crate) async fn shutdown_graceful(&self) {
        self.writer_task.abort(); // Release stdin so adapters waiting for EOF can exit.
        let exited = {
            let mut guard = self.child.lock().await;
            if let Some(child) = guard.as_mut() {
                let done = matches!(
                    timeout(DAP_GRACEFUL_EXIT_TIMEOUT, child.wait()).await,
                    Ok(Ok(_))
                );
                if done {
                    *guard = None;
                    self.debuggee_pid.store(0, Ordering::SeqCst);
                }
                done
            } else {
                self.debuggee_pid.store(0, Ordering::SeqCst);
                true
            }
        };
        if !exited {
            self.kill().await;
        }
        // Run also ends what the script left behind here.
        #[cfg(windows)]
        drop(self.lock_job().take());
    }

    /// Forcefully end the adapter and debuggee without hanging or leaking processes.
    pub(crate) async fn terminate(&self) {
        let _ = self.disconnect(true).await;
        self.writer_task.abort();
        self.kill().await;
    }

    async fn kill(&self) {
        self.terminate_job();
        self.kill_debuggee();
        let child = self.child.lock().await.take();
        if let Some(mut child) = child {
            let session = child.id();
            self.kill_debug_servers(&child);
            kill_process_tree(&mut child);
            if let Some(session) = session {
                let _ = timeout(DAP_KILL_TIMEOUT, async {
                    while self.kill_session(session) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await;
            }
            let _ = timeout(DAP_KILL_TIMEOUT, child.wait()).await;
        }
    }

    /// End the adapter, its debug server and the debuggee at once, wherever the
    /// debuggee is in starting and whichever of them have already exited.
    fn terminate_job(&self) {
        #[cfg(windows)]
        if self
            .lock_job()
            .as_ref()
            .is_some_and(|job| job.terminate().is_ok())
        {
            // Nothing is left to find by process ID.
            self.debuggee_pid.store(0, Ordering::SeqCst);
        }
    }

    #[cfg(windows)]
    fn lock_job(&self) -> std::sync::MutexGuard<'_, Option<Job>> {
        self.job.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn kill_debuggee(&self) {
        let pid = self.debuggee_pid.swap(0, Ordering::SeqCst);
        if pid == 0 {
            return;
        }
        // Processes the debuggee started outlive it, so end its group too.
        #[cfg(unix)]
        if self.native_code {
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        kill_pid(pid);
    }

    /// LLDB debugs through a server process, and neither that nor the debuggee is
    /// in the adapter's process group. While the debuggee is starting, its
    /// process ID isn't known yet either.
    fn kill_debug_servers(&self, adapter: &Child) {
        #[cfg(target_os = "linux")]
        if let Some(pid) = adapter.id().filter(|_| self.native_code) {
            kill_descendants(pid);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = adapter;
    }

    /// Synchronous best-effort teardown for `Drop` paths so neither the adapter
    /// nor the debuggee can be orphaned if a session is dropped without awaiting.
    pub(crate) fn terminate_sync(&self) {
        self.writer_task.abort();
        self.terminate_job();
        self.kill_debuggee();
        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(mut child) = guard.take() {
                let session = child.id();
                self.kill_debug_servers(&child);
                kill_process_tree(&mut child);
                if let Some(session) = session {
                    self.kill_session(session);
                }
            }
        }
    }

    /// Kill what is left of the session the adapter `leader` started, and return
    /// whether there was anything. This reaches a debuggee that the adapter
    /// hadn't reported yet, even one that `kill_process_tree` missed: on Linux
    /// because it is in a process group of its own, and on Windows because its
    /// parent had already exited or it started while the tree was being listed.
    /// `leader` must not have been waited for, so that its ID can't belong to a
    /// newer process.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    fn kill_session(&self, leader: u32) -> bool {
        #[cfg(target_os = "linux")]
        return kill_linux_session(leader);
        #[cfg(windows)]
        return self.lock_job().as_ref().is_some_and(Job::kill);
        #[cfg(not(any(target_os = "linux", windows)))]
        return false;
    }
}

impl Drop for DapClient {
    fn drop(&mut self) {
        self.terminate_sync();
    }
}

/// The debuggee's process ID, once an adapter event gives it.
fn launched_process_id(message: &Value) -> Option<u32> {
    let body = &message["body"];
    match message["event"].as_str()? {
        "process" => u32::try_from(body["systemProcessId"].as_u64()?).ok(),
        // CodeLLDB sends no `process` event, only this console message.
        "output" if body["category"] == "console" => {
            let (pid, _) = body["output"]
                .as_str()?
                .strip_prefix("Launched process ")?
                .split_once(" from ")?;
            pid.parse().ok()
        }
        _ => None,
    }
}

fn parse_dap_response(message: &Value) -> Result<Value, String> {
    if message.get("success").and_then(Value::as_bool) == Some(true) {
        return Ok(message.get("body").cloned().unwrap_or(Value::Null));
    }
    let detail = message
        .pointer("/body/error/format")
        .and_then(Value::as_str)
        .or_else(|| message.get("message").and_then(Value::as_str))
        .unwrap_or("DAP request failed");
    Err(detail.to_owned())
}

/// Kill every process in the session `leader` started, and return whether there
/// was any.
#[cfg(target_os = "linux")]
fn kill_linux_session(leader: u32) -> bool {
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return false;
    };
    let mut found = false;
    for process in processes.flatten() {
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(process.path().join("stat")) else {
            continue;
        };
        // The name can hold spaces and parentheses. After it come the state,
        // parent, process group and session.
        let mut fields = stat
            .rsplit_once(')')
            .map_or("", |(_, fields)| fields)
            .split_ascii_whitespace();
        let exited = matches!(fields.next(), Some("Z" | "X") | None);
        if !exited && fields.nth(2).and_then(|id| id.parse().ok()) == Some(leader) {
            found = true;
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
    found
}

fn kill_pid(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Kill everything a process has started, leaving the process itself stopped.
#[cfg(target_os = "linux")]
fn kill_descendants(root: u32) {
    let signal = |pid: u32, signal| unsafe {
        libc::kill(pid as i32, signal);
    };
    // Stop each process before listing its children, so it can't add any.
    signal(root, libc::SIGSTOP);
    let mut tree = vec![root];
    loop {
        let known = tree.len();
        for (pid, parent) in process_parents() {
            if tree.contains(&parent) && !tree.contains(&pid) {
                signal(pid, libc::SIGSTOP);
                tree.push(pid);
            }
        }
        if tree.len() == known {
            break;
        }
    }
    for &pid in &tree[1..] {
        signal(pid, libc::SIGKILL);
    }
}

/// Every process ID with its parent's.
#[cfg(target_os = "linux")]
fn process_parents() -> Vec<(u32, u32)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read(entry.path().join("stat")).ok()?;
            // "pid (name) state parent …", where the name can contain anything.
            let name_end = stat.iter().rposition(|&byte| byte == b')')?;
            let fields = std::str::from_utf8(&stat[name_end + 1..]).ok()?;
            let parent = fields.split_whitespace().nth(1)?.parse().ok()?;
            Some((pid, parent))
        })
        .collect()
}

/// Shared breakpoint state between `Supervisor::debug_set_breakpoints` and an
/// initializing or active `DapSession`. Queues toggles made during startup so
/// the latest set is applied before `configurationDone` without losing edits.
pub(crate) struct BreakpointState {
    inner: Mutex<BreakpointInner>,
    apply_lock: Mutex<()>,
    exceptions: ExceptionBreakpoints,
}

/// Which exceptions to break on, by the adapter's filter names.
#[derive(Default)]
struct ExceptionBreakpoints {
    latest: std::sync::Mutex<Vec<String>>,
    /// Locked until the adapter has answered, so that a stop is only looked up
    /// once the breakpoints that caused it are known.
    applied: Mutex<AppliedExceptions>,
}

#[derive(Default)]
struct AppliedExceptions {
    filters: Vec<String>,
    /// Every breakpoint the adapter has used for them.
    ids: HashSet<i64>,
    ended: bool,
}

impl ExceptionBreakpoints {
    fn set(&self, filters: &[String]) {
        *self.latest.lock().expect("exception filters") = filters.to_vec();
    }

    async fn apply(&self, client: &DapClient) -> Result<(), String> {
        let mut applied = self.applied.lock().await;
        let filters = self.latest.lock().expect("exception filters").clone();
        if applied.ended || applied.filters == filters {
            return Ok(());
        }
        let response = client.set_exception_breakpoints(&filters).await?;
        applied.ids.extend(
            response["breakpoints"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|breakpoint| breakpoint["id"].as_i64()),
        );
        applied.filters = filters;
        Ok(())
    }

    /// Break on nothing from now on, whatever is still queued.
    async fn end(&self, client: &DapClient) -> Result<(), String> {
        let mut applied = self.applied.lock().await;
        applied.ended = true;
        if !applied.filters.is_empty() {
            client.set_exception_breakpoints(&[]).await?;
            applied.filters.clear();
        }
        Ok(())
    }
}

struct BreakpointInner {
    latest: Vec<DebugBreakpoint>,
    applied: Vec<AppliedBreakpoint>,
    disabled: HashSet<DebugBreakpoint>,
    version: u64,
    applied_version: Option<u64>,
    session: Option<Arc<DapSession>>,
    line_map: Option<Arc<LineMap>>,
}

struct AppliedBreakpoint {
    requested: DebugBreakpoint,
    id: Option<i64>,
    bound_line: Option<u32>,
}

pub(crate) struct ConditionFailure {
    id: i64,
    line: Option<u32>,
    version: u64,
    competing_breakpoint: bool,
}

#[derive(Default)]
pub(crate) struct HostConditionStop {
    pub(crate) errors: Vec<DebugEvent>,
    pub(crate) resumed: bool,
    pub(crate) note: Option<String>,
    pub(crate) interrupted_step: bool,
}

pub(crate) struct ConditionStop<'a> {
    pub(crate) breakpoints: &'a BreakpointState,
    pub(crate) failure: ConditionFailure,
    pub(crate) hit_ids: Option<&'a Value>,
}

enum ConditionResume {
    Unrelated,
    Interrupted,
    Resumed,
}

fn bound_breakpoint_line(body: &Value, line_map: Option<&LineMap>) -> Option<u32> {
    if body["verified"].as_bool() == Some(false) {
        return None;
    }
    let line = u32::try_from(body["line"].as_u64()?)
        .ok()
        .filter(|line| *line > 0)?;
    match line_map {
        Some(map) => map.to_editor(line),
        None => Some(line),
    }
}

fn condition_error_message(message: &str, condition: &str) -> Option<String> {
    let message = message.trim();
    let message = message
        .strip_prefix("Breakpoint error: ")
        .unwrap_or(message);
    let details = message
        .strip_prefix("The condition for a breakpoint failed to execute. The condition was '")
        .or_else(|| {
            message.strip_prefix(
                "The condition for a breakpoint failed to evaluate and will be removed. The condition was '",
            )
        })?
        .strip_prefix(condition)?;
    if details == "'." {
        return Some(message.to_owned());
    }
    let error = details.strip_prefix("'. The error returned was '")?;
    let error = error
        .strip_suffix("'.")
        .or_else(|| error.rsplit_once("'. - ").map(|(error, _location)| error))?;
    Some(error.trim().to_owned())
}

fn host_condition_error(message: String) -> String {
    if message
        .strip_prefix("can't parse:")
        .is_some_and(|detail| detail.contains("vector") || detail.contains("out_of_range"))
    {
        "A name in the breakpoint condition could not be resolved.".into()
    } else {
        message
    }
}

impl BreakpointState {
    pub(crate) fn new(initial: &[DebugBreakpoint]) -> Self {
        Self {
            inner: Mutex::new(BreakpointInner {
                latest: initial.to_vec(),
                applied: Vec::new(),
                disabled: Default::default(),
                version: 0,
                applied_version: None,
                session: None,
                line_map: None,
            }),
            apply_lock: Mutex::new(()),
            exceptions: ExceptionBreakpoints::default(),
        }
    }

    pub(crate) fn with_exceptions(self, filters: &[String]) -> Self {
        self.exceptions.set(filters);
        self
    }

    /// `update` for the exceptions to break on.
    pub(crate) async fn update_exceptions(&self, filters: &[String]) -> Result<(), String> {
        self.exceptions.set(filters);
        match self.session().await {
            Some(session) => self.apply_exceptions(&session.client).await,
            None => Ok(()),
        }
    }

    async fn apply_exceptions(&self, client: &DapClient) -> Result<(), String> {
        // `set_exception_breakpoints` changes a setting of LLDB's meanwhile, which
        // no line breakpoint may be set with.
        let _apply = self.apply_lock.lock().await;
        self.exceptions.apply(client).await
    }

    /// Whether the debuggee stopped at a breakpoint the adapter set in order to
    /// break on exceptions. CodeLLDB reports panics as any other breakpoint.
    pub(crate) async fn hit_exception(&self, stopped: &Value) -> bool {
        let Some(hit) = stopped["hitBreakpointIds"]
            .as_array()
            .filter(|_| stopped["reason"] == "breakpoint")
        else {
            return false;
        };
        let applied = self.exceptions.applied.lock().await;
        hit.iter()
            .filter_map(Value::as_i64)
            .any(|id| applied.ids.contains(&id))
    }

    /// Whether the user has asked to break on any exceptions.
    pub(crate) async fn breaks_on_exceptions(&self) -> bool {
        !self.exceptions.applied.lock().await.filters.is_empty()
    }

    /// Break on no exceptions from now on. The kernel of a finished run has
    /// nobody to resume it.
    pub(crate) async fn end_exceptions(&self, session: &DapSession) {
        let _ = self.exceptions.end(&session.client).await;
    }

    /// Record the latest requested breakpoints and apply immediately if the
    /// DAP session is ready. Startup applies queued edits before configurationDone
    /// and flushes later edits when the session attaches.
    pub(crate) async fn update(&self, breakpoints: &[DebugBreakpoint]) -> Result<(), String> {
        let session = {
            let mut inner = self.inner.lock().await;
            inner.latest = breakpoints.to_vec();
            inner
                .disabled
                .retain(|breakpoint| breakpoints.contains(breakpoint));
            inner.version = inner.version.wrapping_add(1);
            inner.session.clone()
        };
        if let Some(session) = session {
            self.apply(&session.client, &session.source_path).await?;
        }
        Ok(())
    }

    /// Record that a breakpoint's condition failed, which turns it off for this
    /// run. `version` is the one `line_condition` got with it. False if it is
    /// already off or no longer set.
    ///
    /// The debuggee has turned it off too. `apply_latest` therefore sends nothing
    /// while others are set: debugpy clears a file's breakpoints before it sets
    /// the new ones, and the running script would pass the others meanwhile.
    pub(crate) async fn disable(&self, breakpoint: &DebugBreakpoint, version: u64) -> bool {
        let mut inner = self.inner.lock().await;
        if !inner.latest.contains(breakpoint) || !inner.disabled.insert(breakpoint.clone()) {
            return false;
        }
        // Only a set sent since then can still have it turned on.
        let resent = inner.version != version;
        let others = inner
            .latest
            .iter()
            .any(|other| !inner.disabled.contains(other));
        if resent || !others {
            inner.version = inner.version.wrapping_add(1);
        }
        true
    }

    /// Send the adapter any breakpoint changes it doesn't have yet.
    pub(crate) async fn apply_latest(&self) -> Result<(), String> {
        match self.session().await {
            Some(session) => self.apply(&session.client, &session.source_path).await,
            None => Ok(()),
        }
    }

    /// Mark the session ready and flush edits made during configurationDone.
    pub(crate) async fn attach_session(&self, session: Arc<DapSession>) -> Result<(), String> {
        self.inner.lock().await.session = Some(Arc::clone(&session));
        self.apply(&session.client, &session.source_path).await?;
        self.apply_exceptions(&session.client).await
    }

    pub(crate) async fn session(&self) -> Option<Arc<DapSession>> {
        self.inner.lock().await.session.clone()
    }

    async fn apply(&self, client: &DapClient, source_path: &str) -> Result<(), String> {
        let _apply = self.apply_lock.lock().await;
        // Whether the adapter gets one breakpoint for all of those on a line.
        let per_line = client.evaluate_conditions_on_stop || client.line_condition.is_some();
        loop {
            let (breakpoints, latest, version) = {
                let inner = self.inner.lock().await;
                if inner.applied_version == Some(inner.version) {
                    return Ok(());
                }
                let mut enabled = inner
                    .latest
                    .iter()
                    .filter(|breakpoint| !inner.disabled.contains(*breakpoint))
                    .filter(|breakpoint| client.adapter_line(breakpoint.line).is_some())
                    .cloned()
                    .collect::<Vec<_>>();
                // netcoredbg may keep an old binding when duplicate requests
                // on a line are replaced by one. Remove the line before
                // reinstalling its surviving breakpoint.
                let mut removed_line = false;
                enabled.retain(|breakpoint| {
                    let bindings = || {
                        inner
                            .applied
                            .iter()
                            .filter(|applied| applied.requested.line == breakpoint.line)
                    };
                    let reset = !per_line
                        && bindings().nth(1).is_some()
                        && bindings().any(|applied| {
                            inner.disabled.contains(&applied.requested)
                                || !inner.latest.contains(&applied.requested)
                        });
                    removed_line |= reset;
                    !reset
                });
                (
                    enabled,
                    inner.version,
                    (!removed_line).then_some(inner.version),
                )
            };
            let mut wire = breakpoints.clone();
            if per_line {
                let mut lines = HashSet::new();
                wire.retain(|breakpoint| lines.insert(breakpoint.line));
                for on_wire in &mut wire {
                    let on_line: Vec<_> = breakpoints
                        .iter()
                        .filter(|breakpoint| breakpoint.line == on_wire.line)
                        .collect();
                    let own = on_wire.condition.take();
                    on_wire.condition = if let Some(line_condition) = client.line_condition {
                        on_line
                            .iter()
                            .any(|breakpoint| breakpoint.condition.is_some())
                            .then(|| line_condition(&on_line, latest))
                    } else {
                        client
                            .condition_calls
                            .filter(|_| on_line.len() == 1)
                            .and_then(|calls| own.as_deref().map(calls.on_breakpoint))
                    };
                }
            }
            let response = client.set_breakpoints(source_path, &wire).await?;
            let mut inner = self.inner.lock().await;
            let results = response["breakpoints"]
                .as_array()
                .filter(|results| results.len() == wire.len());
            let positions: HashMap<_, _> = wire
                .iter()
                .enumerate()
                .map(|(index, breakpoint)| (breakpoint.line, index))
                .collect();
            inner.applied = breakpoints
                .into_iter()
                .enumerate()
                .map(|(index, requested)| {
                    let index = if per_line {
                        positions[&requested.line]
                    } else {
                        index
                    };
                    let result = results.map_or(&Value::Null, |results| &results[index]);
                    AppliedBreakpoint {
                        requested,
                        id: result["id"].as_i64(),
                        bound_line: bound_breakpoint_line(result, client.line_map.as_deref()),
                    }
                })
                .collect();
            inner.line_map = client.line_map.clone();
            inner.applied_version = version;
        }
    }

    /// Track the adapter's resolved line and match condition errors to the
    /// requested breakpoint by ID and echoed expression.
    pub(crate) async fn breakpoint_changed(
        &self,
        body: &Value,
    ) -> Option<(ConditionFailure, DebugEvent)> {
        let failure = &body["breakpoint"];
        let id = failure["id"].as_i64()?;
        let _apply = self.apply_lock.lock().await;
        let mut inner = self.inner.lock().await;
        let bound_line = bound_breakpoint_line(failure, inner.line_map.as_deref());
        // CodeLLDB describes every binding this way.
        let message = failure["message"]
            .as_str()
            .filter(|message| !message.starts_with("Resolved locations: "));
        let Some(message) = message else {
            for applied in inner
                .applied
                .iter_mut()
                .filter(|applied| applied.id == Some(id))
            {
                applied.bound_line = bound_line;
            }
            return None;
        };
        let mut matches = inner.applied.iter().filter_map(|applied| {
            let breakpoint = &applied.requested;
            if applied.id != Some(id)
                || !inner.latest.contains(breakpoint)
                || inner.disabled.contains(breakpoint)
            {
                return None;
            }
            let error = condition_error_message(message, breakpoint.condition.as_deref()?)?;
            Some((applied, error))
        });
        let (applied, message) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let line = bound_line.or(applied.bound_line);
        let breakpoint = applied.requested.clone();
        inner.disabled.insert(breakpoint.clone());
        inner.version = inner.version.wrapping_add(1);
        let failure = ConditionFailure {
            id,
            line,
            version: inner.version,
            competing_breakpoint: inner.has_enabled_breakpoint_at(line)
                || inner
                    .latest
                    .iter()
                    .any(|other| other.line == breakpoint.line && !inner.disabled.contains(other)),
        };
        Some((
            failure,
            DebugEvent::BreakpointError {
                breakpoint,
                message,
            },
        ))
    }

    /// Check conditions through DAP evaluate for adapters whose breakpoint
    /// callbacks can exit on an unresolved name. A shared source binding can
    /// represent multiple logical breakpoints on the same line.
    pub(crate) async fn check_conditions_on_stop(
        &self,
        session: &DapSession,
        thread_id: i64,
        body: &Value,
    ) -> HostConditionStop {
        let mut outcome = HostConditionStop::default();
        if !session.client.evaluate_conditions_on_stop || body["reason"] != "breakpoint" {
            return outcome;
        }
        let Some(ids) = body["hitBreakpointIds"]
            .as_array()
            .filter(|ids| !ids.is_empty())
        else {
            return outcome;
        };
        let applicable = {
            let inner = self.inner.lock().await;
            inner
                .applied
                .iter()
                .filter(|applied| {
                    applied
                        .id
                        .is_some_and(|id| ids.iter().any(|hit| hit.as_i64() == Some(id)))
                        && inner.latest.contains(&applied.requested)
                        && !inner.disabled.contains(&applied.requested)
                })
                .map(|applied| applied.requested.clone())
                .collect::<Vec<_>>()
        };
        if applicable.is_empty()
            || applicable
                .iter()
                .all(|breakpoint| breakpoint.condition.is_none())
        {
            return outcome;
        }
        let _evaluation = match session.begin_evaluation().await {
            Ok(guard) => guard,
            Err(_) => return outcome,
        };
        let mut arguments = json!({ "context": "watch" });
        // dncdbg supplies the last stopped thread's top frame when frameId is
        // omitted. The event loop processes this stop before resuming.
        if session.client.native_code {
            let Ok(stack) = session.client.stack_trace(thread_id, 0, 1).await else {
                return outcome;
            };
            arguments["frameId"] = stack["stackFrames"][0]["id"].clone();
        }
        let mut stop = false;
        for breakpoint in &applicable {
            let Some(condition) = &breakpoint.condition else {
                stop = true;
                continue;
            };
            arguments["expression"] = match session.client.condition_calls {
                Some(calls) => (calls.on_stop)(condition).into(),
                None => condition.as_str().into(),
            };
            let result = session
                .watched_request(
                    "evaluate",
                    session
                        .client
                        .send_request("evaluate", Some(arguments.clone()))
                        .await,
                    crate::csharp_debug_eval::TIMEOUT,
                )
                .await;
            if session.broken.borrow().is_some() {
                return outcome;
            }
            let error = match result {
                Ok(value) if value["type"] == "bool" => {
                    stop |= value["result"] == "true";
                    continue;
                }
                Ok(_) => "The breakpoint condition must evaluate to a boolean.".into(),
                Err(message) => host_condition_error(message),
            };
            let mut inner = self.inner.lock().await;
            if inner.latest.contains(breakpoint) && inner.disabled.insert(breakpoint.clone()) {
                inner.version = inner.version.wrapping_add(1);
                outcome.errors.push(DebugEvent::BreakpointError {
                    breakpoint: breakpoint.clone(),
                    message: error,
                });
            }
        }

        if !outcome.errors.is_empty() {
            if let Err(error) = self.apply(&session.client, &session.source_path).await {
                outcome.note = Some(format!(
                    "Could not update breakpoints after a condition error: {error}"
                ));
                return outcome;
            }
        }
        if stop {
            return outcome;
        }
        let step = session
            .pause_state
            .lock()
            .await
            .jmc
            .origin
            .as_ref()
            .map(|origin| origin.action);
        let resumed = match step {
            Some(_) if !outcome.errors.is_empty() => {
                outcome.interrupted_step = true;
                return outcome;
            }
            Some(step) => session.send_step_action(step, thread_id).await,
            None => session.client.continue_execution(thread_id).await,
        };
        match resumed {
            Ok(_) => {
                outcome.resumed = true;
                if !outcome.errors.is_empty() {
                    outcome.note =
                        Some("Resumed after disabling a breakpoint with a condition error".into());
                }
            }
            // The script stays paused, which needs explaining.
            Err(error) => {
                let cause = if outcome.errors.is_empty() {
                    "a false breakpoint condition"
                } else {
                    "disabling a breakpoint with a condition error"
                };
                outcome.note = Some(format!("Could not resume after {cause}: {error}"));
            }
        }
        outcome
    }

    async fn resume_after_condition_error(
        &self,
        session: &DapSession,
        thread_id: i64,
        failure: ConditionFailure,
        hit_ids: Option<&Value>,
        top_line: Option<u32>,
    ) -> Result<ConditionResume, String> {
        self.apply(&session.client, &session.source_path).await?;
        let inner = self.inner.lock().await;
        if inner.version != failure.version
            || failure.competing_breakpoint
            || inner.has_enabled_breakpoint_at(top_line)
            || !failure.matches_stop(top_line, hit_ids)
        {
            return Ok(ConditionResume::Unrelated);
        }
        let mut state = session.pause_state.lock().await;
        if state.jmc.origin.is_some() {
            return Ok(ConditionResume::Interrupted);
        }
        state.invalidate();
        session.client.continue_execution(thread_id).await?;
        Ok(ConditionResume::Resumed)
    }
}

impl BreakpointInner {
    fn has_enabled_breakpoint_at(&self, line: Option<u32>) -> bool {
        self.applied.iter().any(|applied| {
            Some(applied.bound_line.unwrap_or(applied.requested.line)) == line
                && !self.disabled.contains(&applied.requested)
        })
    }
}

impl ConditionFailure {
    fn matches_stop(&self, top_line: Option<u32>, hit_ids: Option<&Value>) -> bool {
        self.line.is_some()
            && self.line == top_line
            && hit_ids.is_none_or(|ids| {
                ids.as_array().is_some_and(|ids| {
                    !ids.is_empty() && ids.iter().all(|id| id.as_i64() == Some(self.id))
                })
            })
    }
}

#[derive(Clone, Default)]
struct JmcState {
    auto_steps: u32,
    origin: Option<StepOrigin>,
    stepped_out_of_external: bool,
    passed_generated_code: bool,
    last_external_stop: Option<ExternalStopSignature>,
    last_paused_location: Option<PausedLocation>,
    /// Set when JMC falls back to pausing at the topmost script frame while the
    /// actual top frame is outside the script; the next user step starts with
    /// `stepOut` from that external top frame and, if that returns to the
    /// origin script line and depth, finishes the user's requested action with
    /// one follow-up step.
    paused_in_external: bool,
    paused_on_exception: bool,
}

impl JmcState {
    fn reset(&mut self, keep_last_location: bool) {
        self.auto_steps = 0;
        self.origin = None;
        self.stepped_out_of_external = false;
        self.passed_generated_code = false;
        self.last_external_stop = None;
        self.paused_in_external = false;
        self.paused_on_exception = false;
        if !keep_last_location {
            self.last_paused_location = None;
        }
    }
}

#[derive(Default)]
struct PauseState {
    paused_thread: Option<i64>,
    generation: u64,
    /// Each script frame's id and displayed name.
    script_frames: HashMap<i64, String>,
    variable_references: HashMap<i64, i64>,
    local_scopes: HashMap<i64, i64>,
    locals: HashMap<i64, Vec<Value>>,
    /// Frames whose Locals snapshot an evaluation has since discarded.
    outdated_locals: HashSet<i64>,
    /// `evaluateName`s of the arrays and lists whose pages can be read directly.
    paged_paths: HashMap<i64, String>,
    variable_pages: HashMap<i64, BTreeMap<u64, i64>>,
    large_collections: HashMap<i64, LargeCollection>,
    jmc: JmcState,
    /// Survives a resume, unlike the rest of the pause. Native code only.
    last_script_stop: Option<ScriptStop>,
}

impl PauseState {
    fn invalidate(&mut self) {
        self.paused_thread = None;
        self.generation = NEXT_PAUSE_GENERATION.fetch_add(1, Ordering::Relaxed);
        self.script_frames.clear();
        self.variable_references.clear();
        self.local_scopes.clear();
        self.locals.clear();
        self.outdated_locals.clear();
        self.paged_paths.clear();
        self.variable_pages.clear();
        self.large_collections.clear();
    }

    fn is_current(&self, generation: u64) -> bool {
        self.paused_thread.is_some() && self.generation == generation
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PausedLocation {
    line: Option<u32>,
    column: Option<u32>,
    script_depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StepOrigin {
    action: StepAction,
    line: Option<u32>,
    script_depth: usize,
    from_fallback_pause: bool,
}

/// Where a thread last stopped at a line of the script, in machine code.
#[derive(Clone, Debug)]
struct ScriptStop {
    thread_id: i64,
    function: String,
    line: Option<u32>,
    depth: usize,
    address: u64,
    at_breakpoint: bool,
}

impl ScriptStop {
    fn new(
        thread_id: i64,
        reason: &str,
        stack_trace: &Value,
        frames: &[DebugStackFrame],
    ) -> Option<Self> {
        let top = frames.first()?;
        let address = stack_trace
            .pointer("/stackFrames/0/instructionPointerReference")?
            .as_str()?
            .strip_prefix("0x")?;
        Some(Self {
            thread_id,
            function: top.name.clone(),
            line: top.line,
            depth: frames.len(),
            address: u64::from_str_radix(address, 16).ok()?,
            at_breakpoint: reason == "breakpoint",
        })
    }

    /// Whether this is a breakpoint stop in the same execution of the line as
    /// the previous stop. LLDB gives a line such as `println!("{x}")` several
    /// breakpoint locations, in ascending order, and running the line again
    /// starts back at the first. It also reports a location that a step has
    /// just reached once more, before running anything.
    fn repeats(&self, previous: &Self) -> bool {
        let advanced = self.address > previous.address
            || self.address == previous.address && !previous.at_breakpoint;
        self.at_breakpoint
            && advanced
            && self.thread_id == previous.thread_id
            && self.line == previous.line
            && self.depth == previous.depth
            && self.function == previous.function
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ExternalStopSignature {
    source: Option<String>,
    line: Option<u32>,
    name: String,
    depth: usize,
}

/// Active DAP session managing one debug run's adapter lifecycle and controls.
pub(crate) struct DapSession {
    client: DapClient,
    source_path: String,
    /// The saved script, if there is one. `source_path` is either the same file
    /// or a temporary copy with its unsaved edits.
    saved_path: Option<String>,
    format_script_frame_name: Option<fn(&str) -> String>,
    watch_reply: Option<ReplyWatcher>,
    continuation_paging: bool,
    capture_runtime_type: bool,
    format_variable: Option<fn(&mut Value)>,
    filter_rows: Option<fn(&str, &mut Vec<Value>)>,
    pause_state: Mutex<PauseState>,
    load_locals: Mutex<()>,
    /// Held across each sequence of requests that evaluates an expression. A
    /// resume command waits for it: netcoredbg aborts a running evaluation when
    /// one arrives, and a second abort hangs the adapter.
    evaluation: Mutex<()>,
    /// What the debuggee itself has said about the exception it is about to
    /// stop on.
    announced_exception: Mutex<Option<DebugExceptionInfo>>,
    /// Whether an evaluation in this session was aborted for taking too long.
    timed_out: AtomicBool,
    /// Whether the holder of `evaluation` is running code in the debuggee.
    evaluating: AtomicBool,
    /// Why the session can no longer be used, once it can't.
    broken: watch::Sender<Option<&'static str>>,
}

pub(crate) struct EvaluationGuard<'a> {
    session: &'a DapSession,
    _lock: tokio::sync::MutexGuard<'a, ()>,
}

impl Drop for EvaluationGuard<'_> {
    fn drop(&mut self) {
        self.session.evaluating.store(false, Ordering::SeqCst);
    }
}

impl DapSession {
    /// Spawn the adapter and complete the standard DAP startup handshake:
    /// `initialize` -> `launch` -> wait for `initialized` -> `setBreakpoints` ->
    /// `setExceptionBreakpoints` if there are any -> `configurationDone`.
    pub(crate) async fn start(
        launch: DapAdapterLaunch,
        source_path: String,
        saved_path: Option<String>,
        breakpoints: &BreakpointState,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<(Self, Vec<Value>, mpsc::UnboundedReceiver<Value>), String> {
        let (mut client, events) =
            DapClient::spawn(&launch.program, &launch.args, launch.native_code)?;
        client.evaluate_conditions_on_stop = launch.evaluate_conditions_on_stop;
        client.line_condition = launch.line_condition;
        client.condition_calls = launch.condition_calls;
        client.thread_exit_drain = launch.thread_exit_drain;
        client.line_map = launch.line_map;
        let (mut session, buffered_events, events) = Self::handshake(
            client,
            events,
            &launch.adapter_id,
            launch.launch_arguments,
            source_path,
            launch.format_script_frame_name,
            breakpoints,
            stop,
        )
        .await?;
        session.saved_path = saved_path;
        session.watch_reply = launch.watch_reply;
        session.continuation_paging = launch.continuation_paging;
        session.capture_runtime_type = launch.capture_runtime_type;
        session.format_variable = launch.format_variable;
        session.filter_rows = launch.filter_rows;
        Ok((session, buffered_events, events))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn handshake(
        mut client: DapClient,
        mut events: mpsc::UnboundedReceiver<Value>,
        adapter_id: &str,
        launch_arguments: Value,
        source_path: String,
        format_script_frame_name: Option<fn(&str) -> String>,
        breakpoints: &BreakpointState,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<(Self, Vec<Value>, mpsc::UnboundedReceiver<Value>), String> {
        let init_result = tokio::select! {
            biased;
            _ = stop.changed() => {
                client.terminate().await;
                return Err("Debug session stopped".into());
            }
            result = client.initialize(adapter_id) => result,
        };
        match init_result {
            Ok(capabilities) => client.read_capabilities(&capabilities),
            Err(error) => {
                client.terminate().await;
                return Err(format!("Could not initialize debug adapter: {error}"));
            }
        }

        let mut launch_rx = match client.send_request("launch", Some(launch_arguments)).await {
            Ok(rx) => rx,
            Err(error) => {
                client.terminate().await;
                return Err(format!("Could not send launch to debug adapter: {error}"));
            }
        };

        // Some adapters emit `initialized` right after `initialize` (netcoredbg);
        // others emit it only after receiving `launch` (debugpy/LLDB) and hold the
        // `launch` response until `configurationDone`. Handle both cleanly.
        let mut buffered_events = Vec::new();
        let mut launch_done = false;
        let deadline = tokio::time::Instant::now() + DAP_HANDSHAKE_TIMEOUT;
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => {
                    client.terminate().await;
                    return Err("Debug session stopped".into());
                }
                result = &mut launch_rx, if !launch_done => {
                    match result {
                        Ok((Ok(_), _)) => launch_done = true,
                        Ok((Err(error), _)) => {
                            client.terminate().await;
                            return Err(format!("Debug adapter failed to launch target: {error}"));
                        }
                        Err(_) => {
                            client.terminate().await;
                            return Err("Debug adapter exited during launch".into());
                        }
                    }
                }
                maybe_event = events.recv() => {
                    let Some(event) = maybe_event else {
                        client.terminate().await;
                        return Err("Debug adapter exited before completing initialization".into());
                    };
                    let is_initialized = event.get("event").and_then(Value::as_str) == Some("initialized");
                    if event["event"] == "capabilities" {
                        client.read_capabilities(&event["body"]["capabilities"]);
                    }
                    buffered_events.push(event);
                    if is_initialized {
                        break;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    client.terminate().await;
                    return Err("Timed out waiting for debug adapter to initialize".into());
                }
            }
        }

        let setup_result: Result<(), String> = tokio::select! {
            biased;
            _ = stop.changed() => Err("Debug session stopped".into()),
            result = async {
                breakpoints
                    .apply(&client, &source_path)
                    .await?;
                breakpoints.apply_exceptions(&client).await?;
                client.configuration_done().await?;
                if !launch_done {
                    match timeout(DAP_REQUEST_TIMEOUT, launch_rx).await {
                        Ok(Ok((Ok(_), _))) => {}
                        Ok(Ok((Err(error), _))) => return Err(format!("Debug adapter failed to launch target: {error}")),
                        Ok(Err(_)) => return Err("Debug adapter exited during launch".into()),
                        Err(_) => return Err("Debug adapter timed out completing launch".into()),
                    }
                }
                Ok(())
            } => result,
        };
        if let Err(error) = setup_result {
            client.terminate().await;
            return Err(error);
        }

        Ok((
            Self {
                client,
                source_path,
                saved_path: None,
                format_script_frame_name,
                watch_reply: None,
                continuation_paging: false,
                capture_runtime_type: false,
                format_variable: None,
                filter_rows: None,
                pause_state: Mutex::new(PauseState::default()),
                load_locals: Mutex::default(),
                evaluation: Mutex::default(),
                announced_exception: Mutex::default(),
                timed_out: AtomicBool::new(false),
                evaluating: AtomicBool::new(false),
                broken: watch::channel(None).0,
            },
            buffered_events,
            events,
        ))
    }

    pub(crate) async fn handle_continued(&self) {
        let mut state = self.pause_state.lock().await;
        state.invalidate();
    }

    pub(crate) async fn handle_terminated(&self) {
        let mut state = self.pause_state.lock().await;
        state.invalidate();
        state.jmc.reset(false);
    }

    async fn record_pause_location(
        &self,
        thread_id: i64,
        frame: &DebugStackFrame,
        script_frames: &[DebugStackFrame],
        paused_in_external: bool,
        paused_on_exception: bool,
    ) -> u64 {
        let mut state = self.pause_state.lock().await;
        state.jmc.reset(false);
        state.jmc.paused_in_external = paused_in_external;
        state.jmc.paused_on_exception = paused_on_exception;
        state.jmc.last_paused_location = Some(PausedLocation {
            line: frame.line,
            column: frame.column,
            script_depth: script_frames.len(),
        });
        state.paused_thread = Some(thread_id);
        state.script_frames.extend(
            script_frames
                .iter()
                .map(|frame| (frame.id, frame.name.clone())),
        );
        state.generation
    }

    /// Resolve a DAP `stopped` event with Just My Code enforcement:
    /// - If `stackTrace` fails (after one retry), pause with an unknown
    ///   location and empty frames rather than treating it as "no script
    ///   frames" and continuing.
    /// - If the top stack frame is in the user's script:
    ///   - If we just stepped back out of external code and landed on the exact
    ///     same line at the same script stack depth:
    ///     - During a user `StepAction::Into`, issue one more `stepIn` so
    ///       stepping into a package/helper call either enters a subsequent
    ///       script call on the same line or advances to the next script line.
    ///     - From a fallback pause, complete the user's original action with
    ///       one follow-up request (`next` for Over, `stepOut` for Out, or
    ///       `stepIn` for Into), counted against `MAX_JMC_AUTO_STEPS`, then
    ///       pause wherever it lands (with normal JMC rules if it lands outside
    ///       the script).
    ///   - Otherwise pause and return both filtered script frames and the full call stack.
    /// - If the top frame is outside the script while a script frame is still
    ///   on the stack (e.g., stepped into `.Dump()`, a NuGet package with PDBs, or
    ///   a generated data context), issue `stepOut` up to `MAX_JMC_AUTO_STEPS`.
    ///   If the bound is hit, a stuck external frame repeats, or `stepOut` fails
    ///   while script frames remain, pause at the topmost script frame with a
    ///   short run-output note instead of silently continuing.
    /// - If a step ends in code generated around the script's, step past it, and
    ///   then finish the user's action if that returns to the line it began on.
    /// - An exception, or a signal in native code, pauses at the topmost script
    ///   frame at once: stepping out would lose it.
    /// - In native code, a breakpoint's later locations on the line already paused
    ///   at are skipped.
    /// - If no script frame remains on the stack (e.g., stepped out of top
    ///   level or over the last line into kernel code), issue `continue` so the
    ///   run finishes normally without pausing outside the script.
    pub(crate) async fn handle_stopped(
        &self,
        thread_id: i64,
        mut reason: String,
        condition_stop: Option<ConditionStop<'_>>,
        exception: Option<DebugExceptionInfo>,
    ) -> StoppedOutcome {
        {
            let mut state = self.pause_state.lock().await;
            state.invalidate();
        }
        let stack_body = match self
            .client
            .stack_trace(thread_id, 0, STACK_TRACE_MAX_LEVELS)
            .await
        {
            Ok(body) => Ok(body),
            Err(_) => {
                self.client
                    .stack_trace(thread_id, 0, STACK_TRACE_MAX_LEVELS)
                    .await
            }
        };
        let all_frames = stack_body.as_ref().map_or_else(
            |_| Vec::new(),
            |body| {
                parse_stack_frames(
                    body,
                    &self.source_path,
                    self.saved_path.as_deref(),
                    self.client.line_map.as_deref(),
                    self.format_script_frame_name,
                )
            },
        );
        let script_frames: Vec<DebugStackFrame> = all_frames
            .iter()
            .filter(|frame| frame.script)
            .cloned()
            .collect();

        let mut note = None;
        let condition_stop = if let Some(ConditionStop {
            breakpoints,
            failure,
            hit_ids,
        }) = condition_stop
        {
            let top_line = all_frames
                .first()
                .filter(|top| top.script && reason == "breakpoint")
                .and_then(|top| top.line);
            let matches_stop =
                failure.matches_stop(top_line, hit_ids) && !failure.competing_breakpoint;
            match breakpoints
                .resume_after_condition_error(self, thread_id, failure, hit_ids, top_line)
                .await
            {
                Ok(ConditionResume::Resumed) => return StoppedOutcome::ResumedAfterConditionError,
                Ok(ConditionResume::Unrelated) => {}
                Ok(ConditionResume::Interrupted) => reason = "breakpointConditionError".into(),
                Err(error) => {
                    if matches_stop {
                        reason = "breakpointConditionError".into();
                    }
                    note = Some(format!(
                        "Could not update breakpoints or resume after a condition error: {error}"
                    ));
                }
            }
            true
        } else {
            false
        };

        if stack_body.is_err() || (condition_stop && script_frames.is_empty()) {
            let mut state = self.pause_state.lock().await;
            state.jmc.reset(false);
            state.paused_thread = Some(thread_id);
            return StoppedOutcome::Paused {
                event: DebugEvent::Paused {
                    thread_id,
                    generation: state.generation,
                    line: None,
                    source: None,
                    reason,
                    frames: Vec::new(),
                    all_frames: Vec::new(),
                    exception,
                },
                note,
            };
        }

        if reason == "step"
            && self
                .step_past_generated_code(thread_id, &stack_body, &all_frames)
                .await
        {
            return StoppedOutcome::AutoResumed;
        }
        let threw = reason == "exception";
        if let Some(top) = all_frames.first().filter(|frame| frame.script) {
            if self.client.native_code
                && self
                    .skip_repeated_location(thread_id, &reason, &stack_body, &all_frames)
                    .await
            {
                return StoppedOutcome::AutoResumed;
            }
            let follow_up_action = {
                let mut state = self.pause_state.lock().await;
                let returned_to_origin_line = !condition_stop
                    && !threw
                    && state.jmc.auto_steps < MAX_JMC_AUTO_STEPS
                    && state.jmc.origin.as_ref().is_some_and(|origin| {
                        let returned = state.jmc.stepped_out_of_external
                            && (origin.from_fallback_pause || origin.action == StepAction::Into);
                        (returned || state.jmc.passed_generated_code)
                            && origin.line == top.line
                            && origin.script_depth == script_frames.len()
                    });
                if returned_to_origin_line {
                    let origin = state.jmc.origin.as_ref().cloned();
                    state.jmc.auto_steps += 1;
                    state.jmc.stepped_out_of_external = false;
                    state.jmc.passed_generated_code = false;
                    state.jmc.last_external_stop = None;
                    state.jmc.paused_in_external = false;
                    if origin
                        .as_ref()
                        .is_some_and(|origin| origin.from_fallback_pause)
                    {
                        state.jmc.origin = None;
                    }
                    origin.map(|origin| origin.action)
                } else {
                    None
                }
            };
            if let Some(action) = follow_up_action {
                if self.send_step_action(action, thread_id).await.is_ok() {
                    let mut state = self.pause_state.lock().await;
                    state.invalidate();
                    return StoppedOutcome::AutoResumed;
                }
            }
            let exception = self.exception_info(thread_id, &reason, exception).await;
            let generation = self
                .record_pause_location(thread_id, top, &script_frames, false, threw)
                .await;
            return StoppedOutcome::Paused {
                event: DebugEvent::Paused {
                    thread_id,
                    generation,
                    line: top.line,
                    source: top.source.clone(),
                    reason,
                    frames: script_frames,
                    all_frames,
                    exception,
                },
                note,
            };
        }

        if let Some(top_script) = script_frames.first().cloned() {
            let signature = all_frames.first().map(|top| ExternalStopSignature {
                source: top.source.clone(),
                line: top.line,
                name: top.name.clone(),
                depth: all_frames.len(),
            });
            let can_step_out = {
                let mut state = self.pause_state.lock().await;
                let stuck = signature.is_some() && state.jmc.last_external_stop == signature;
                if !condition_stop && !threw && state.jmc.auto_steps < MAX_JMC_AUTO_STEPS && !stuck
                {
                    state.jmc.auto_steps += 1;
                    state.jmc.stepped_out_of_external = true;
                    state.jmc.last_external_stop = signature;
                    state.jmc.paused_in_external = false;
                    true
                } else {
                    false
                }
            };
            if can_step_out && self.client.step_out(thread_id).await.is_ok() {
                let mut state = self.pause_state.lock().await;
                state.invalidate();
                return StoppedOutcome::AutoResumed;
            }
            let exception = self.exception_info(thread_id, &reason, exception).await;
            let generation = self
                .record_pause_location(thread_id, &top_script, &script_frames, true, threw)
                .await;
            return StoppedOutcome::Paused {
                event: DebugEvent::Paused {
                    thread_id,
                    generation,
                    line: top_script.line,
                    source: top_script.source,
                    reason,
                    frames: script_frames,
                    all_frames,
                    exception,
                },
                note: note.or_else(|| {
                    (!condition_stop && !threw).then(|| JMC_EXTERNAL_PAUSE_NOTE.into())
                }),
            };
        }

        // Execution has left the user's script completely (no script frames
        // remain on the stack). Resume so the run finishes normally.
        {
            let mut state = self.pause_state.lock().await;
            state.jmc.reset(false);
            state.invalidate();
        }
        let _ = self.client.continue_execution(thread_id).await;
        StoppedOutcome::AutoResumed
    }

    pub(crate) async fn announce_exception(&self, exception: DebugExceptionInfo) {
        *self.announced_exception.lock().await = Some(exception);
    }

    pub(crate) async fn take_announced_exception(&self) -> Option<DebugExceptionInfo> {
        self.announced_exception.lock().await.take()
    }

    /// Describe the exception a thread has just stopped on. `known` is what is
    /// known without asking the adapter.
    async fn exception_info(
        &self,
        thread_id: i64,
        reason: &str,
        known: Option<DebugExceptionInfo>,
    ) -> Option<DebugExceptionInfo> {
        if reason != "exception" {
            return None;
        }
        if !self.client.supports_exception_info {
            return known;
        }
        // Reading the message can run code of the script's.
        let Ok(_evaluation) = self.begin_evaluation().await else {
            return known;
        };
        const COMMAND: &str = "exceptionInfo";
        let Ok(response) = self
            .client
            .send_request(COMMAND, Some(json!({ "threadId": thread_id })))
            .await
        else {
            return known;
        };
        // Not a `watched_request`: a slow answer is still a good one, and doesn't
        // mean that an evaluation was aborted.
        let wait = crate::csharp_debug_eval::TIMEOUT;
        let (reply, _) = DapClient::wait_for_response(COMMAND, response, wait).await;
        reply
            .ok()
            .as_ref()
            .and_then(DebugExceptionInfo::from_response)
            .or(known)
    }

    /// Keep stepping when a step ends in code generated around the script's, such
    /// as the start of its `main`. True if it resumed.
    async fn step_past_generated_code(
        &self,
        thread_id: i64,
        stack_body: &Result<Value, String>,
        frames: &[DebugStackFrame],
    ) -> bool {
        let (Some(map), Ok(body), Some(top)) = (&self.client.line_map, stack_body, frames.first())
        else {
            return false;
        };
        let position = |name: &str| {
            let value = body["stackFrames"][0][name].as_u64()?;
            u32::try_from(value).ok().filter(|value| *value > 0)
        };
        let in_source = top
            .source
            .as_deref()
            .is_some_and(|path| paths_match(path, &self.source_path));
        let generated = in_source
            && position("line").is_some_and(|line| map.is_generated(line, position("column")));
        if !generated {
            return false;
        }
        {
            let mut state = self.pause_state.lock().await;
            if state.jmc.origin.is_none() || state.jmc.auto_steps >= MAX_JMC_AUTO_STEPS {
                return false;
            }
            state.jmc.auto_steps += 1;
            state.jmc.passed_generated_code = true;
        }
        // Whatever the user asked for, never step into what this calls.
        self.client.next(thread_id).await.is_ok()
    }

    /// Resume from a breakpoint location on the line that is already running, as
    /// though the line had only its first location. True if it resumed.
    async fn skip_repeated_location(
        &self,
        thread_id: i64,
        reason: &str,
        stack_body: &Result<Value, String>,
        frames: &[DebugStackFrame],
    ) -> bool {
        let stop = stack_body
            .as_ref()
            .ok()
            .and_then(|body| ScriptStop::new(thread_id, reason, body, frames));
        let action = {
            let mut state = self.pause_state.lock().await;
            let previous = std::mem::replace(&mut state.last_script_stop, stop);
            let repeated = state
                .last_script_stop
                .as_ref()
                .zip(previous.as_ref())
                .is_some_and(|(stop, previous)| stop.repeats(previous));
            if !repeated {
                return false;
            }
            state.jmc.origin.as_ref().map(|origin| origin.action)
        };
        let resumed = match action {
            Some(action) => self.send_step_action(action, thread_id).await,
            None => self.client.continue_execution(thread_id).await,
        };
        resumed.is_ok()
    }

    fn resolve_target_thread_locked(
        state: &mut PauseState,
        thread_id: Option<i64>,
    ) -> Result<(i64, u64), String> {
        match (state.paused_thread, thread_id) {
            (Some(paused_id), None) => {
                state.paused_thread = None;
                Ok((paused_id, state.generation))
            }
            (Some(paused_id), Some(requested_id)) if paused_id == requested_id => {
                state.paused_thread = None;
                Ok((paused_id, state.generation))
            }
            _ => Err("The debugger is not currently paused.".to_owned()),
        }
    }

    async fn restore_pause_if_unchanged(
        &self,
        generation: u64,
        thread_id: i64,
        prev_jmc: JmcState,
    ) {
        let mut state = self.pause_state.lock().await;
        if state.generation == generation {
            state.paused_thread = Some(thread_id);
            state.jmc = prev_jmc;
        }
    }

    async fn send_step_action(&self, action: StepAction, thread_id: i64) -> Result<Value, String> {
        match action {
            StepAction::Over => self.client.next(thread_id).await,
            StepAction::Into => self.client.step_in(thread_id).await,
            StepAction::Out => self.client.step_out(thread_id).await,
        }
    }

    pub(crate) async fn continue_execution(&self, thread_id: Option<i64>) -> Result<(), String> {
        let (target, generation, prev_jmc) = {
            let mut state = self.pause_state.lock().await;
            let (target, generation) = Self::resolve_target_thread_locked(&mut state, thread_id)?;
            let prev_jmc = std::mem::take(&mut state.jmc);
            (target, generation, prev_jmc)
        };
        let _evaluation = self.evaluation.lock().await;
        if let Err(error) = self.client.continue_execution(target).await {
            self.restore_pause_if_unchanged(generation, target, prev_jmc)
                .await;
            return Err(error);
        }
        Ok(())
    }

    pub(crate) async fn step(
        &self,
        action: StepAction,
        thread_id: Option<i64>,
    ) -> Result<(), String> {
        let (target, generation, prev_jmc) = {
            let mut state = self.pause_state.lock().await;
            let (target, generation) = Self::resolve_target_thread_locked(&mut state, thread_id)?;
            let prev = state.jmc.clone();
            let external = state.jmc.paused_in_external;
            state.jmc.auto_steps = 0;
            state.jmc.stepped_out_of_external = external;
            state.jmc.passed_generated_code = false;
            state.jmc.last_external_stop = None;
            state.jmc.paused_in_external = false;
            state.jmc.origin = state
                .jmc
                .last_paused_location
                .as_ref()
                .map(|loc| StepOrigin {
                    action,
                    line: loc.line,
                    script_depth: loc.script_depth,
                    from_fallback_pause: external,
                });
            (target, generation, prev)
        };
        let _evaluation = self.evaluation.lock().await;
        let result = if prev_jmc.paused_in_external {
            self.client.step_out(target).await
        } else {
            self.send_step_action(action, target).await
        };
        if let Err(error) = result {
            // .NET 11 refuses any step from an exception, and .NET 10 one from an
            // exception that the script didn't throw itself.
            let refused = prev_jmc.paused_on_exception && error.contains(E_FAIL);
            self.restore_pause_if_unchanged(generation, target, prev_jmc)
                .await;
            return Err(if refused {
                NO_STEP_FROM_EXCEPTION.into()
            } else {
                error
            });
        }
        Ok(())
    }

    pub(crate) async fn scopes(
        &self,
        generation: u64,
        frame_id: i64,
    ) -> Result<Vec<Value>, String> {
        self.inspect_pause(
            generation,
            "scopes",
            json!({ "frameId": frame_id }),
            |state| state.script_frames.contains_key(&frame_id),
        )
        .await
    }

    pub(crate) async fn variables(
        &self,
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
        if self.continuation_paging {
            let (local_frame, path) = {
                let state = self.pause_state.lock().await;
                if !state.is_current(generation) {
                    return Err(VARIABLES_UNAVAILABLE.into());
                }
                let offset = state
                    .variable_pages
                    .get(&reference)
                    .and_then(|pages| pages.range(..=u64::from(start)).next_back())
                    .map_or(0, |(&offset, _)| offset);
                let distant = u64::from(start) >= offset + u64::from(MAX_VARIABLE_PAGE);
                (
                    state.local_scopes.get(&reference).copied(),
                    state
                        .paged_paths
                        .get(&reference)
                        .filter(|_| distant)
                        .cloned(),
                )
            };
            if let Some(frame_id) = local_frame {
                return self
                    .local_variables(generation, frame_id, reference, start, count)
                    .await;
            }
            if let Some(path) = path {
                if let Some(rows) = self
                    .direct_page(generation, reference, &path, start, count)
                    .await?
                {
                    return Ok(rows);
                }
            }
            return self
                .continuation_variables(generation, reference, start, count)
                .await;
        }
        if self.client.native_code {
            return self
                .native_variables(generation, reference, start, count)
                .await;
        }
        self.inspect_pause(
            generation,
            "variables",
            json!({ "variablesReference": reference, "start": start, "count": count }),
            |state| state.variable_references.contains_key(&reference),
        )
        .await
    }

    async fn native_variables(
        &self,
        generation: u64,
        reference: i64,
        start: u32,
        count: u32,
    ) -> Result<Vec<Value>, String> {
        let (local_frame, large, frame_id) = {
            let state = self.pause_state.lock().await;
            if !state.is_current(generation) {
                return Err(VARIABLES_UNAVAILABLE.into());
            }
            (
                state.local_scopes.get(&reference).copied(),
                state.large_collections.get(&reference).cloned(),
                state.variable_references.get(&reference).copied(),
            )
        };
        if let Some(frame_id) = local_frame {
            return self
                .local_variables(generation, frame_id, reference, start, count)
                .await;
        }
        let left = large.as_ref().map_or(0, |collection| {
            collection.length.saturating_sub(start.into())
        });
        let expected = left.min(count.into()) as usize;
        let items = large.and_then(|collection| collection.items);
        if let (Some(items), Some(frame_id), true) = (items, frame_id, expected > 0) {
            let range = start..start + expected as u32;
            // An adapter's path to it is not always an expression.
            if let Ok(rows) =
                crate::rust::debug_eval::items(self, generation, frame_id, &items, range).await
            {
                return Ok(rows);
            }
        }
        let rows = self
            .inspect_pause(
                generation,
                "variables",
                json!({ "variablesReference": reference, "start": start, "count": count }),
                |state| state.variable_references.contains_key(&reference),
            )
            .await?;
        // The adapter leaves out what it had no time for.
        if rows.len() < expected {
            return Err("The debugger could not read that many items.".into());
        }
        Ok(rows)
    }

    /// Make an evaluated value part of the current pause, as though it were a row
    /// of its variables. `items` says how to read it if it's a large collection.
    pub(crate) async fn adopt_value(
        &self,
        generation: u64,
        frame_id: i64,
        row: &mut Value,
        items: Option<CollectionItems>,
    ) -> Result<(), String> {
        let mut state = self.pause_state.lock().await;
        if !state.is_current(generation) {
            return Err(VARIABLES_UNAVAILABLE.into());
        }
        if let Some(format) = self.format_variable {
            format(row);
        }
        self.record_reference(&mut state, frame_id, row, items);
        Ok(())
    }

    fn record_reference(
        &self,
        state: &mut PauseState,
        frame_id: i64,
        row: &Value,
        items: Option<CollectionItems>,
    ) {
        let Some(reference) = row["variablesReference"].as_i64().filter(|id| *id > 0) else {
            return;
        };
        state.variable_references.insert(reference, frame_id);
        if self.client.native_code {
            if let Some(large) = crate::rust::debug_eval::large_collection(row, items) {
                state.large_collections.insert(reference, large);
            }
        }
    }

    async fn local_variables(
        &self,
        generation: u64,
        frame_id: i64,
        reference: i64,
        start: u32,
        count: u32,
    ) -> Result<Vec<Value>, String> {
        // Coalesce Variables and Evaluate reads within the same frame. The
        // adapter formats every row at once, including DebuggerDisplay.
        let _loading = self.load_locals.lock().await;
        let page = |rows: &[Value]| {
            rows.iter()
                .skip(start as usize)
                .take(count as usize)
                .cloned()
                .collect()
        };
        {
            let state = self.pause_state.lock().await;
            if !state.is_current(generation) {
                return Err(VARIABLES_UNAVAILABLE.into());
            }
            if let Some(rows) = state.locals.get(&frame_id) {
                return Ok(page(rows));
            }
        }
        let rows = self
            .inspect_pause(
                generation,
                "variables",
                json!({ "variablesReference": reference }),
                |state| state.local_scopes.get(&reference) == Some(&frame_id),
            )
            .await?;
        let mut state = self.pause_state.lock().await;
        if !state.is_current(generation) {
            return Err(VARIABLES_UNAVAILABLE.into());
        }
        let page = page(&rows);
        state.outdated_locals.remove(&frame_id);
        state.locals.insert(frame_id, rows);
        Ok(page)
    }

    /// Drop the Locals snapshots once an evaluation has run, since it may have
    /// changed anything they show.
    pub(crate) async fn discard_locals(&self) {
        // Wait out a read in flight, which would otherwise store old rows.
        let _loading = self.load_locals.lock().await;
        let mut state = self.pause_state.lock().await;
        let frames: Vec<i64> = state.locals.drain().map(|(frame, _)| frame).collect();
        state.outdated_locals.extend(frames);
    }

    /// Whether this frame's Locals were read and then discarded.
    pub(crate) async fn locals_outdated(&self, frame_id: i64) -> bool {
        self.pause_state
            .lock()
            .await
            .outdated_locals
            .contains(&frame_id)
    }

    pub(crate) async fn cached_local(
        &self,
        generation: u64,
        frame_id: i64,
        name: &str,
    ) -> Result<Option<Value>, String> {
        let state = self.pause_state.lock().await;
        if !state.is_current(generation) || !state.script_frames.contains_key(&frame_id) {
            return Err(VARIABLES_UNAVAILABLE.into());
        }
        Ok(state
            .locals
            .get(&frame_id)
            .and_then(|rows| rows.iter().find(|row| row["name"] == name))
            .cloned())
    }

    /// Read a distant page of an array or `List<T>` without walking the pages
    /// before it, or `None` if that isn't possible for this one.
    async fn direct_page(
        &self,
        generation: u64,
        reference: i64,
        path: &str,
        start: u32,
        count: u32,
    ) -> Result<Option<Vec<Value>>, String> {
        let frame_id = {
            let state = self.pause_state.lock().await;
            if !state.is_current(generation) {
                return Err(VARIABLES_UNAVAILABLE.into());
            }
            *state
                .variable_references
                .get(&reference)
                .ok_or(VARIABLES_UNAVAILABLE)?
        };
        let Some(page) =
            crate::csharp_debug_eval::page(self, generation, frame_id, path, start, count).await?
        else {
            return Ok(None);
        };
        if page == 0 {
            return Ok(Some(Vec::new()));
        }
        {
            let mut state = self.pause_state.lock().await;
            if !state.is_current(generation) {
                return Err(VARIABLES_UNAVAILABLE.into());
            }
            state.variable_references.insert(page, frame_id);
        }
        let mut rows = self
            .inspect_pause(
                generation,
                "variables",
                json!({ "variablesReference": page }),
                |state| state.variable_references.contains_key(&page),
            )
            .await?;
        for (index, row) in rows.iter_mut().enumerate() {
            let index = u64::from(start) + index as u64;
            row["name"] = json!(format!("[{index}]"));
            // Not the temporary copy's name.
            row["evaluateName"] = json!(format!("{path}[{index}]"));
        }
        Ok(Some(rows))
    }

    /// Adapt a chain of [More] references to the offset-based Variables API.
    /// Remember the offsets reached in this pause so loading the next page
    /// never replays the previous ones. Scope rows arrive as a single array.
    async fn continuation_variables(
        &self,
        generation: u64,
        reference: i64,
        start: u32,
        count: u32,
    ) -> Result<Vec<Value>, String> {
        let start = u64::from(start);
        let end = start + u64::from(count);
        let (mut offset, mut page) = {
            let state = self.pause_state.lock().await;
            if !state.is_current(generation) || !state.variable_references.contains_key(&reference)
            {
                return Err(VARIABLES_UNAVAILABLE.into());
            }
            state
                .variable_pages
                .get(&reference)
                .and_then(|pages| pages.range(..=start).next_back())
                .map_or((0, reference), |(&offset, &page)| (offset, page))
        };
        let mut result = Vec::new();
        while offset < end && page > 0 {
            let mut rows = self
                .inspect_pause(
                    generation,
                    "variables",
                    json!({ "variablesReference": page }),
                    |state| state.variable_references.contains_key(&page),
                )
                .await?;
            let next = rows
                .iter()
                .position(|row| {
                    row["name"] == "[More]"
                        && row["value"] == ""
                        && row["variablesReference"]
                            .as_i64()
                            .is_some_and(|next| next > 0)
                })
                .and_then(|index| rows.remove(index)["variablesReference"].as_i64());
            let next_offset = offset + rows.len() as u64;
            if let Some(next) = next {
                if next_offset == offset || next == page {
                    return Err(
                        "The debug adapter returned an invalid variables continuation.".into(),
                    );
                }
                let mut state = self.pause_state.lock().await;
                if !state.is_current(generation) {
                    return Err(VARIABLES_UNAVAILABLE.into());
                }
                state
                    .variable_pages
                    .entry(reference)
                    .or_default()
                    .insert(next_offset, next);
            }
            result.extend(
                rows.into_iter()
                    .skip(start.saturating_sub(offset) as usize)
                    .take((end - offset.max(start)) as usize),
            );
            offset = next_offset;
            page = next.unwrap_or(0);
        }
        Ok(result)
    }

    async fn inspect_pause(
        &self,
        generation: u64,
        command: &str,
        arguments: Value,
        is_allowed: impl FnOnce(&PauseState) -> bool,
    ) -> Result<Vec<Value>, String> {
        let start = arguments["start"].as_u64();
        let count = arguments["count"].as_u64();
        let reference = arguments["variablesReference"].as_i64();
        let frame_id = arguments["frameId"].as_i64();
        let result = self
            .pause_request(
                generation,
                command,
                arguments,
                DAP_REQUEST_TIMEOUT,
                is_allowed,
            )
            .await
            .ok_or(VARIABLES_UNAVAILABLE)?;
        let mut state = self.pause_state.lock().await;
        if !state.is_current(generation) {
            return Err(VARIABLES_UNAVAILABLE.into());
        }
        let mut body = result?;
        let Some(Value::Array(mut rows)) = body.get_mut(command).map(Value::take) else {
            return Err(format!(
                "Invalid '{command}' response from the debug adapter."
            ));
        };
        if let Some(filter) = self.filter_rows {
            filter(command, &mut rows);
        }
        // CodeLLDB always returns every row.
        if self.client.native_code {
            let start = start.unwrap_or(0) as usize;
            let count = count.map_or(usize::MAX, |count| count as usize);
            rows = rows.into_iter().skip(start).take(count).collect();
        }
        if count.is_some_and(|count| rows.len() as u64 > count) {
            return Err("The debug adapter did not return a bounded page of variables.".into());
        }
        let frame_id = frame_id
            .or_else(|| {
                reference.and_then(|reference| state.variable_references.get(&reference).copied())
            })
            .ok_or(VARIABLES_UNAVAILABLE)?;
        if command == "variables" {
            if let Some(format) = self.format_variable {
                rows.iter_mut().for_each(format);
            }
        }
        for row in &rows {
            let Some(reference) = row["variablesReference"].as_i64().filter(|id| *id > 0) else {
                continue;
            };
            self.record_reference(&mut state, frame_id, row, None);
            let locals = if self.client.native_code {
                "Local"
            } else {
                "Locals"
            };
            if command == "scopes"
                && row["name"] == locals
                && (self.client.native_code || self.continuation_paging)
            {
                state.local_scopes.insert(reference, frame_id);
            }
            if !self.continuation_paging {
                continue;
            }
            if command == "variables"
                && row["type"].as_str().is_some_and(|ty| {
                    ty.ends_with("[]") || ty.starts_with("System.Collections.Generic.List<")
                })
            {
                if let Some(path) = row["evaluateName"].as_str() {
                    state.paged_paths.insert(reference, path.into());
                }
            }
        }
        Ok(rows)
    }

    /// Send a request about the current pause, or `None` if that pause is gone.
    /// The reply is returned even if the pause ends while waiting, so callers
    /// must check `is_current` before using it.
    async fn pause_request(
        &self,
        generation: u64,
        command: &str,
        arguments: Value,
        wait: Duration,
        is_allowed: impl FnOnce(&PauseState) -> bool,
    ) -> Option<Result<Value, String>> {
        let response = {
            // Enqueue under the same lock that accepts a resume, so a request
            // for this pause cannot be written behind that resume command.
            let state = self.pause_state.lock().await;
            if !state.is_current(generation) || !is_allowed(&state) {
                return None;
            }
            self.client.send_request(command, Some(arguments)).await
        };
        Some(self.watched_request(command, response, wait).await)
    }

    async fn watched_request(
        &self,
        command: &str,
        response: Result<oneshot::Receiver<DapReply>, String>,
        wait: Duration,
    ) -> Result<Value, String> {
        let after_abort = self.client.evaluate_conditions_on_stop
            && command == "evaluate"
            && self.timed_out.load(Ordering::SeqCst);
        let wait = if after_abort {
            wait.min(crate::csharp_debug_eval::SECOND_ABORT_DEADLINE)
        } else {
            wait
        };
        let (reply, busy) = match response {
            Ok(response) => DapClient::wait_for_response(command, response, wait).await,
            Err(error) => (Err(error), Duration::ZERO),
        };
        if let Some(watch) = self.watch_reply {
            watch(self, command, reply, busy)
        } else {
            reply
        }
    }

    /// `pause_request` for work in one of the pause's script frames.
    pub(crate) async fn frame_request(
        &self,
        generation: u64,
        frame_id: i64,
        command: &str,
        arguments: Value,
        wait: Duration,
    ) -> Option<Result<Value, String>> {
        self.pause_request(generation, command, arguments, wait, |state| {
            state.script_frames.contains_key(&frame_id)
        })
        .await
    }

    /// Let `rows` be expanded during this pause, where the debuggee answers for
    /// variables itself instead of the adapter.
    pub(crate) async fn allow_references(
        &self,
        generation: u64,
        frame_id: i64,
        rows: &[Value],
    ) -> Result<(), String> {
        let mut state = self.pause_state.lock().await;
        if !state.is_current(generation) {
            return Err(VARIABLES_UNAVAILABLE.into());
        }
        let references = rows
            .iter()
            .filter_map(|row| row["variablesReference"].as_i64())
            .filter(|reference| *reference > 0);
        state
            .variable_references
            .extend(references.map(|reference| (reference, frame_id)));
        Ok(())
    }

    /// The frame that a variables reference of this pause was read from.
    pub(crate) async fn reference_frame(
        &self,
        generation: u64,
        reference: i64,
    ) -> Result<i64, String> {
        let state = self.pause_state.lock().await;
        state
            .variable_references
            .get(&reference)
            .filter(|_| state.is_current(generation))
            .copied()
            .ok_or_else(|| VARIABLES_UNAVAILABLE.into())
    }

    /// The displayed name of a script frame of the current pause.
    pub(crate) async fn script_frame_name(&self, frame_id: i64) -> Option<String> {
        let state = self.pause_state.lock().await;
        state.script_frames.get(&frame_id).cloned()
    }

    pub(crate) async fn is_current(&self, generation: u64) -> bool {
        self.pause_state.lock().await.is_current(generation)
    }

    pub(crate) fn debugs_native_code(&self) -> bool {
        self.client.native_code
    }

    /// Forget a debuggee that has exited, whose process ID may be reused.
    pub(crate) fn debuggee_exited(&self) {
        self.client.debuggee_pid.store(0, Ordering::SeqCst);
    }

    pub(crate) fn captures_runtime_type(&self) -> bool {
        self.capture_runtime_type
    }

    pub(crate) async fn begin_evaluation(&self) -> Result<EvaluationGuard<'_>, String> {
        let lock = self.evaluation.lock().await;
        if let Some(reason) = *self.broken.borrow() {
            return Err(reason.into());
        }
        self.evaluating.store(true, Ordering::SeqCst);
        Ok(EvaluationGuard {
            session: self,
            _lock: lock,
        })
    }

    /// Record an aborted evaluation; true if there was an earlier one.
    pub(crate) fn record_timeout(&self) -> bool {
        self.timed_out.swap(true, Ordering::SeqCst)
    }

    pub(crate) fn is_evaluating(&self) -> bool {
        self.evaluating.load(Ordering::SeqCst)
    }

    pub(crate) fn broken(&self) -> watch::Receiver<Option<&'static str>> {
        self.broken.subscribe()
    }

    /// Record that the session has to end. The first reason wins.
    pub(crate) fn mark_broken(&self, reason: &'static str) {
        self.broken.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(reason);
            }
            first
        });
    }

    /// Keep the debuggee running after its run, so that it can serve previews.
    /// They run getters and other script code, and background threads may still
    /// be running too. A step still in progress would pause at either one, with
    /// nothing to show the pause or resume from it.
    pub(crate) async fn release(self: &Arc<Self>, mut events: mpsc::UnboundedReceiver<Value>) {
        let _ = self.client.set_breakpoints(&self.source_path, &[]).await;
        // Fails if nothing is paused, as is usual.
        let _ = self.continue_execution(None).await;
        self.handle_terminated().await;
        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(message) = events.recv().await {
                if message["event"] != "stopped" {
                    continue;
                }
                let Some(session) = session.upgrade() else {
                    return;
                };
                let thread_id = message["body"]["threadId"].as_i64().unwrap_or(0);
                let _ = session.client.continue_execution(thread_id).await;
            }
        });
    }

    pub(crate) async fn request(
        &self,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<Value, String> {
        self.client.request(command, arguments).await
    }

    pub(crate) async fn shutdown_graceful(&self) {
        self.client.shutdown_graceful().await;
    }

    pub(crate) async fn terminate(&self) {
        self.client.terminate().await;
    }

    pub(crate) fn terminate_sync(&self) {
        self.client.terminate_sync();
    }
}

/// The frames of a `stackTrace` response. Those in `expected_source` are the
/// script's, and are reported under `saved_path` if there is one.
fn parse_stack_frames(
    stack_trace_body: &Value,
    expected_source: &str,
    saved_path: Option<&str>,
    line_map: Option<&LineMap>,
    format_script_frame_name: Option<fn(&str) -> String>,
) -> Vec<DebugStackFrame> {
    let Some(frames) = stack_trace_body
        .get("stackFrames")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    frames
        .iter()
        .map(|frame| {
            let id = frame.get("id").and_then(Value::as_i64).unwrap_or(0);
            let raw_name = frame
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("<unknown>");
            let mut line = frame
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value > 0);
            let mut column = frame
                .get("column")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value > 0);
            let source = frame.pointer("/source/path").and_then(Value::as_str);
            let in_script = source.is_some_and(|path| paths_match(path, expected_source));
            let mut script = line.is_some() && in_script;
            if line_map.is_some() && source.is_none() {
                // LLDB numbers the lines of a disassembly.
                line = None;
                column = None;
            } else if let Some(map) = line_map.filter(|_| script) {
                // Generated lines aren't the user's, so they count as external.
                let editor_line = line.and_then(|line| map.to_editor(line));
                script = editor_line.is_some();
                line = editor_line.or(line);
                // The column would be that of the generated line.
                column = None;
            }
            let source = match saved_path {
                Some(saved) if in_script => Some(saved),
                _ => source,
            }
            .map(ToOwned::to_owned);
            let name = match (script, format_script_frame_name) {
                (true, Some(formatter)) => formatter(raw_name),
                _ => raw_name.to_owned(),
            };
            DebugStackFrame {
                id,
                name,
                line,
                column,
                source,
                script,
            }
        })
        .collect()
}

fn paths_match(left: &str, right: &str) -> bool {
    if !cfg!(windows) {
        return left == right;
    }
    let [left, right] = [left, right].map(|path| path.replace('/', "\\").to_ascii_lowercase());
    // The temporary folder can be given by a short name, such as `RUNNER~1`,
    // which CodeLLDB replaces with the long one. Only the file system knows.
    let same_file = || {
        let [left, right] = [&left, &right].map(Path::new);
        left.file_name() == right.file_name()
            && std::fs::canonicalize(left)
                .is_ok_and(|left| std::fs::canonicalize(right).is_ok_and(|right| left == right))
    };
    left == right || same_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `taskkill /T` can't find a process whose parent has exited.
    #[cfg(windows)]
    #[tokio::test]
    async fn killing_an_adapter_ends_processes_it_left_behind() {
        let powershell = |script: String| {
            ["-NoProfile", "-NonInteractive", "-Command", &script].map(String::from)
        };
        // An address no other process pings identifies this one.
        let address = format!("127.77.{}.1", std::process::id() / 4 % 250);
        let is_running = || {
            let output = std::process::Command::new("powershell.exe")
                .args(powershell(
                    "(Get-CimInstance Win32_Process -Filter \"Name='ping.exe'\").CommandLine"
                        .into(),
                ))
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            String::from_utf8_lossy(&output.stdout).contains(&address)
        };
        // `cmd` exits as soon as it has started `ping`.
        let adapter = powershell(format!(
            "cmd.exe /c 'start /b ping.exe -n 120 {address}'; Start-Sleep 600"
        ));
        let (client, _events) =
            DapClient::spawn(Path::new("powershell.exe"), &adapter, false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !is_running() {
            assert!(Instant::now() < deadline, "ping did not start");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        client.kill().await;
        assert!(!is_running());
    }

    #[test]
    fn reports_script_frames_under_the_saved_path() {
        let body = json!({ "stackFrames": [
            { "id": 1, "name": "f", "line": 2, "source": { "path": "/tmp/copy/script.py" } },
            { "id": 2, "name": "g", "line": 3, "source": { "path": "/lib/other.py" } },
        ]});
        let sources = |saved| {
            parse_stack_frames(&body, "/tmp/copy/script.py", saved, None, None)
                .into_iter()
                .map(|frame| (frame.source.unwrap(), frame.script))
                .collect::<Vec<_>>()
        };
        let other = ("/lib/other.py".to_owned(), false);
        assert_eq!(
            sources(Some("/work/saved.py")),
            [("/work/saved.py".into(), true), other.clone()]
        );
        assert_eq!(sources(None), [("/tmp/copy/script.py".into(), true), other]);
    }

    #[test]
    fn matches_netcoredbg_condition_errors() {
        let message = "The condition for a breakpoint failed to execute. The condition was 'i =='. The error returned was 'Expected expression\n'.";
        assert_eq!(
            condition_error_message(message, "i ==").as_deref(),
            Some("Expected expression"),
        );
        assert_eq!(condition_error_message(message, "i == 50"), None);
    }

    #[test]
    fn reports_unresolved_host_condition_names_on_all_platforms() {
        for wording in [
            "vector::_M_range_check: __n (which is 0) >= this->size() (which is 0)",
            "invalid vector subscript",
            "std::out_of_range",
        ] {
            assert_eq!(
                host_condition_error(format!("can't parse: {wording}")),
                "A name in the breakpoint condition could not be resolved."
            );
        }
        assert_eq!(
            host_condition_error("can't parse: Expected expression".into()),
            "can't parse: Expected expression"
        );
    }

    #[test]
    fn matches_dncdbg_condition_errors() {
        let plain = "The condition for a breakpoint failed to evaluate and will be removed. The condition was 'i =='.";
        assert_eq!(
            condition_error_message(plain, "i ==").as_deref(),
            Some(plain)
        );
        let with_details = format!("Breakpoint error: {plain} The error returned was 'Malformed syntax.'. - /work/script.cs:4:5\n");
        assert_eq!(
            condition_error_message(&with_details, "i ==").as_deref(),
            Some("Malformed syntax."),
        );
        assert_eq!(condition_error_message(&with_details, "i == 50"), None);
    }

    #[tokio::test]
    async fn reused_id_with_stale_condition_cannot_match_a_stop() {
        let current = DebugBreakpoint {
            line: 3,
            condition: Some("i == 50".into()),
            revision: Some(2),
        };
        let state = BreakpointState::new(std::slice::from_ref(&current));
        state.inner.lock().await.applied.push(AppliedBreakpoint {
            requested: current,
            id: Some(1),
            bound_line: Some(4),
        });
        let mut body = json!({
            "reason": "changed",
            "breakpoint": {
                "id": 1, "line": 4, "verified": true,
                "message": "The condition for a breakpoint failed to execute. The condition was 'missingName'. The error returned was 'Unknown name'."
            }
        });
        assert!(state.breakpoint_changed(&body).await.is_none());
        body["breakpoint"]["message"] = json!(
            "The condition for a breakpoint failed to execute. The condition was 'i == 50'. The error returned was 'Unknown name'."
        );
        let (failure, _) = state.breakpoint_changed(&body).await.unwrap();
        assert!(failure.matches_stop(Some(4), None));
        assert!(failure.matches_stop(Some(4), Some(&json!([1]))));
        assert!(!failure.matches_stop(Some(3), Some(&json!([1]))));
        assert!(!failure.matches_stop(Some(4), Some(&json!([2]))));
        assert!(!failure.matches_stop(Some(4), Some(&json!([1, 2]))));
        assert!(!failure.matches_stop(Some(4), Some(&json!([]))));
        assert!(state.breakpoint_changed(&body).await.is_none());
    }

    /// Two generated lines come before the script, and one after.
    fn generated_source() -> LineMap {
        LineMap::new(vec![None, None, Some(1), Some(2), Some(3), None])
    }

    #[tokio::test]
    async fn breakpoints_use_the_adapters_lines_on_the_wire_only() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let adapter = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let request = read_dap_message(&mut reader).await.unwrap().unwrap();
            // The second breakpoint moves to the next line that has code.
            let response = json!({
                "seq": 1, "type": "response", "request_seq": request["seq"],
                "success": true, "command": "setBreakpoints",
                "body": { "breakpoints": [
                    { "id": 1, "line": 3, "verified": true },
                    { "id": 2, "line": 5, "verified": true },
                ] },
            });
            write_dap_message(&mut server_write, &response)
                .await
                .unwrap();
            request["arguments"]["breakpoints"].clone()
        });
        let (mut client, _events) = DapClient::from_streams(client_read, client_write, None);
        client.line_map = Some(Arc::new(generated_source()));
        // Line 9 is not in the adapter's source.
        let state = BreakpointState::new(&[1, 9, 2].map(DebugBreakpoint::from));
        state.apply(&client, "main.rs").await.unwrap();
        assert_eq!(
            adapter.await.unwrap(),
            json!([{ "line": 3 }, { "line": 4 }])
        );
        let bound = || async {
            let inner = state.inner.lock().await;
            let lines = inner.applied.iter();
            lines
                .map(|applied| (applied.requested.line, applied.bound_line))
                .collect::<Vec<_>>()
        };
        assert_eq!(bound().await, [(1, Some(1)), (2, Some(3))]);

        let moved = json!({ "breakpoint": {
            "id": 1, "line": 4, "verified": true, "message": "Resolved locations: 2",
        } });
        assert!(state.breakpoint_changed(&moved).await.is_none());
        assert_eq!(bound().await, [(1, Some(2)), (2, Some(3))]);
    }

    #[tokio::test]
    async fn a_failed_condition_is_resent_only_when_no_other_breakpoint_can_be_missed() {
        let failing = |line| DebugBreakpoint {
            line,
            condition: Some("missing".into()),
            revision: Some(line.into()),
        };
        let state = BreakpointState::new(&[failing(3), failing(4), 5.into()]);
        let version = || async { state.inner.lock().await.version };

        // The debuggee has turned it off, and line 5 must stay set throughout.
        assert!(state.disable(&failing(3), 0).await);
        assert!(!state.disable(&failing(3), 0).await);
        assert!(!state.disable(&failing(9), 0).await);
        assert_eq!(version().await, 0);

        // An edit sent before the failure was known has the breakpoint turned on.
        let edited = [failing(3), failing(4), 6.into()];
        state.update(&edited).await.unwrap();
        assert_eq!(version().await, 1);
        assert!(state.disable(&failing(4), 0).await);
        assert_eq!(version().await, 2);

        // With no other left, the debuggee need not check the line any more.
        state.update(&[failing(7)]).await.unwrap();
        assert!(state.disable(&failing(7), 3).await);
        assert_eq!(version().await, 4);

        // Set again, it is tried again.
        state.update(&[]).await.unwrap();
        state.update(&[failing(7)]).await.unwrap();
        assert!(state.disable(&failing(7), 6).await);
    }

    #[test]
    fn stack_frames_use_editor_lines_and_leave_out_generated_ones() {
        let frame = |id: i64, line: i64, path: Option<&str>| {
            let mut frame = json!({ "id": id, "name": "raw", "line": line, "column": 7 });
            if let Some(path) = path {
                frame["source"] = json!({ "path": path });
            }
            frame
        };
        let body = json!({ "stackFrames": [
            frame(1, 4, Some("/shadow/src/main.rs")),
            frame(2, 2, Some("/shadow/src/main.rs")),
            frame(3, 4, Some("/std/rt.rs")),
            frame(4, 40, None),
        ] });
        let clean: fn(&str) -> String = |_| "clean".into();
        let parse = |map: Option<&LineMap>| {
            parse_stack_frames(&body, "/shadow/src/main.rs", None, map, Some(clean))
                .into_iter()
                .map(|frame| (frame.name, frame.line, frame.column, frame.script))
                .collect::<Vec<_>>()
        };
        let clean = || "clean".to_owned();
        let raw = || "raw".to_owned();
        assert_eq!(
            parse(Some(&generated_source())),
            [
                (clean(), Some(2), None, true),
                (raw(), Some(2), None, false),
                (raw(), Some(4), Some(7), false),
                (raw(), None, None, false),
            ]
        );
        assert_eq!(
            parse(None),
            [
                (clean(), Some(4), Some(7), true),
                (clean(), Some(2), Some(7), true),
                (raw(), Some(4), Some(7), false),
                (raw(), Some(40), Some(7), false),
            ]
        );
    }

    #[test]
    fn recognizes_generated_code_that_shares_a_line() {
        let mut map = generated_source();
        assert!(map.is_generated(2, Some(1)));
        assert!(!map.is_generated(3, Some(12)));
        for alone in [true, false] {
            map.inline = Some(InlineCode {
                line: 3,
                columns: 10..20,
                alone,
            });
            assert!(!map.is_generated(3, Some(9)));
            assert!(map.is_generated(3, Some(10)));
            assert!(!map.is_generated(3, Some(20)));
            assert!(!map.is_generated(4, Some(10)));
            assert_eq!(map.is_generated(3, None), alone);
        }
    }

    #[test]
    fn a_later_location_of_a_line_is_the_same_execution_of_it() {
        let stop = |reason: &str, line: u32, address: &str| {
            let body = json!({ "stackFrames": [{ "instructionPointerReference": address }] });
            let top = DebugStackFrame {
                id: 1,
                name: "main".into(),
                line: Some(line),
                column: None,
                source: None,
                script: true,
            };
            ScriptStop::new(1, reason, &body, &[top]).unwrap()
        };
        let first = stop("breakpoint", 4, "0x55d0");
        let second = stop("breakpoint", 4, "0x55E0");
        assert!(second.repeats(&first));
        // A loop came back to the line.
        assert!(!first.repeats(&second));
        assert!(!first.repeats(&first));
        // A step reached the breakpoint, which is then reported in its place.
        assert!(first.repeats(&stop("step", 4, "0x55d0")));
        assert!(!stop("breakpoint", 5, "0x55f0").repeats(&second));
        assert!(!stop("step", 4, "0x55e0").repeats(&first));
        let deeper = ScriptStop {
            depth: 2,
            ..second.clone()
        };
        assert!(!deeper.repeats(&first));
        let other_thread = ScriptStop {
            thread_id: 2,
            ..second
        };
        assert!(!other_thread.repeats(&first));
    }

    #[test]
    fn learns_the_debuggee_process_from_either_adapter() {
        let event = |event: &str, body: Value| {
            launched_process_id(&json!({ "type": "event", "event": event, "body": body }))
        };
        let output = |category: &str, text: &str| {
            event("output", json!({ "category": category, "output": text }))
        };
        assert_eq!(event("process", json!({ "systemProcessId": 42 })), Some(42));
        let launched = "Launched process 4321 from '/tmp/from here/script'\n";
        assert_eq!(output("console", launched), Some(4321));
        assert_eq!(output("stdout", launched), None);
        assert_eq!(output("console", "Launching: /tmp/script\n"), None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn kills_descendants_in_other_process_groups() {
        // `set -m` gives each background job a process group of its own.
        let mut shell = Command::new("bash")
            .args([
                "-c",
                "set -m; bash -c 'sleep 60 & echo $! $$; wait' & sleep 60 & wait",
            ])
            .stdout(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(shell.stdout.take().unwrap())
            .read_line(&mut line)
            .await
            .unwrap();
        let started: Vec<u32> = line
            .split_whitespace()
            .map(|pid| pid.parse().unwrap())
            .collect();
        kill_descendants(shell.id().unwrap());
        let alive = || {
            started.iter().any(|pid| {
                std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .is_ok_and(|stat| !stat.contains(") Z "))
            })
        };
        timeout(Duration::from_secs(5), async {
            while alive() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a descendant survived");
        shell.kill().await.unwrap();
    }

    /// An adapter that has already exited leaves nothing for `taskkill /T` to
    /// start from.
    #[cfg(windows)]
    #[tokio::test]
    async fn the_job_ends_what_an_exited_adapter_started() {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::{
            Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
        };
        let directory = tempfile::tempdir().unwrap();
        for dropped in [false, true] {
            let started = directory.path().join(format!("started-{dropped}"));
            let script = format!(
                "$child = Start-Process ping.exe -ArgumentList '-n 300 127.0.0.1' -NoNewWindow -PassThru; \
                 [IO.File]::WriteAllText('{0}.part', $child.Id); \
                 [IO.File]::Move('{0}.part', '{0}')",
                started.display()
            );
            let args = ["-NoProfile", "-NonInteractive", "-Command", &script].map(str::to_owned);
            let (client, _events) =
                DapClient::spawn(Path::new("powershell.exe"), &args, true).unwrap();
            let pid: u32 = timeout(Duration::from_secs(60), async {
                loop {
                    if let Ok(pid) = std::fs::read_to_string(&started) {
                        break pid.trim().parse().unwrap();
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the adapter started nothing");
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
            let descendant = unsafe { OwnedHandle::from_raw_handle(handle) };
            let wait = |milliseconds| unsafe {
                WaitForSingleObject(descendant.as_raw_handle(), milliseconds)
            };
            let mut adapter = client.child.lock().await;
            timeout(Duration::from_secs(60), adapter.as_mut().unwrap().wait())
                .await
                .expect("the adapter kept running")
                .unwrap();
            drop(adapter);
            assert_eq!(wait(0), WAIT_TIMEOUT, "ended before the session did");

            if dropped {
                drop(client);
            } else {
                client.terminate().await;
            }
            assert_eq!(wait(5000), WAIT_OBJECT_0, "survived; dropped: {dropped}");
        }
    }

    #[tokio::test]
    async fn dap_framing_round_trips_messages_and_handles_eof() {
        let (mut client, server) = tokio::io::duplex(4096);
        let first = json!({"seq": 1, "type": "request", "command": "initialize"});
        let second =
            json!({"seq": 2, "type": "event", "event": "stopped", "body": {"threadId": 7}});
        write_dap_message(&mut client, &first).await.unwrap();
        write_dap_message(&mut client, &second).await.unwrap();
        drop(client);

        let mut reader = BufReader::new(server);
        assert_eq!(read_dap_message(&mut reader).await.unwrap(), Some(first));
        assert_eq!(read_dap_message(&mut reader).await.unwrap(), Some(second));
        assert_eq!(read_dap_message(&mut reader).await.unwrap(), None);
    }

    #[tokio::test]
    async fn dap_framing_rejects_missing_or_invalid_content_length() {
        let mut bad_header = BufReader::new(&b"X-Other: 1\r\n\r\n{}"[..]);
        assert!(read_dap_message(&mut bad_header)
            .await
            .unwrap_err()
            .contains("Missing DAP Content-Length"));

        let mut bad_number = BufReader::new(&b"Content-Length: nope\r\n\r\n"[..]);
        assert!(read_dap_message(&mut bad_number)
            .await
            .unwrap_err()
            .contains("Invalid DAP Content-Length"));
    }

    #[tokio::test]
    async fn handshake_handles_initialized_after_launch_and_resolves_stopped_line() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        // Mock DAP adapter that sends `initialized` AFTER `launch` and holds
        // the `launch` response until `configurationDone` (like debugpy).
        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut launch_seq = None;
            let mut seq = 1u64;
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("");
                let req_seq = msg["seq"].as_u64().unwrap();
                match cmd {
                    "initialize" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "initialize", "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "launch" => {
                        launch_seq = Some(req_seq);
                        write_dap_message(
                            &mut server_write,
                            &json!({"seq": seq, "type": "event", "event": "initialized", "body": {}}),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "setBreakpoints" => {
                        let lines: Vec<Value> = msg["arguments"]["breakpoints"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|bp| json!({"verified": true, "line": bp["line"]}))
                            .collect();
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "setBreakpoints",
                                "body": {"breakpoints": lines}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "configurationDone" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "configurationDone", "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                        if let Some(lseq) = launch_seq.take() {
                            write_dap_message(
                                &mut server_write,
                                &json!({
                                    "seq": seq, "type": "response", "request_seq": lseq,
                                    "success": true, "command": "launch", "body": {}
                                }),
                            )
                            .await
                            .unwrap();
                            seq += 1;
                        }
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "event", "event": "stopped",
                                "body": {"reason": "breakpoint", "threadId": 42}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "stackTrace" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "stackTrace",
                                "body": {
                                    "stackFrames": [
                                        {"id": 2, "name": "Script.<Main>", "line": 4, "source": {"path": "/work/demo.cs"}},
                                        {"id": 1, "name": "Kernel.Run", "line": 99, "source": {"path": "/internal/Program.cs"}}
                                    ]
                                }
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "continue" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "continue", "body": {"allThreadsContinued": true}
                            }),
                        )
                        .await
                        .unwrap();
                        break;
                    }
                    _ => {}
                }
            }
        });

        let (client, events) = DapClient::from_streams(client_read, client_write, None);
        let (_stop_tx, mut stop_rx) = watch::channel(false);
        let breakpoints = BreakpointState::new(&[4.into()]);
        let (session, buffered, mut events) = DapSession::handshake(
            client,
            events,
            "mock",
            json!({"program": "test"}),
            "/work/demo.cs".into(),
            None,
            &breakpoints,
            &mut stop_rx,
        )
        .await
        .unwrap();

        assert!(buffered
            .iter()
            .any(|event| event["event"].as_str() == Some("initialized")));
        let stopped = events.recv().await.unwrap();
        assert_eq!(stopped["event"], "stopped");
        let thread_id = stopped["body"]["threadId"].as_i64().unwrap();
        assert_eq!(thread_id, 42);

        let outcome = session
            .handle_stopped(thread_id, "breakpoint".into(), None, None)
            .await;
        match outcome {
            StoppedOutcome::Paused {
                event:
                    DebugEvent::Paused {
                        line,
                        source,
                        frames,
                        all_frames,
                        ..
                    },
                note,
            } => {
                assert_eq!(note, None);
                assert_eq!(line, Some(4));
                assert_eq!(source.as_deref(), Some("/work/demo.cs"));
                assert_eq!(frames.len(), 1);
                assert_eq!(frames[0].name, "Script.<Main>");
                assert!(frames[0].script);
                assert_eq!(all_frames.len(), 2);
                assert!(!all_frames[1].script);
            }
            _ => panic!("expected Paused outcome"),
        }

        session.continue_execution(None).await.unwrap();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn dap_client_propagates_adapter_error_responses() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            if let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let req_seq = msg["seq"].as_u64().unwrap();
                let _ = write_dap_message(
                    &mut server_write,
                    &json!({
                        "seq": 1, "type": "response", "request_seq": req_seq,
                        "success": false, "command": msg["command"],
                        "message": "Unable to launch target"
                    }),
                )
                .await;
            }
        });

        let (client, _events) = DapClient::from_streams(client_read, client_write, None);
        let error = client.request("launch", Some(json!({}))).await.unwrap_err();
        assert_eq!(error, "Unable to launch target");
    }

    #[tokio::test]
    async fn drops_a_continued_event_that_arrives_after_the_next_stop() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (client, mut events) = DapClient::from_streams(client_read, client_write, None);
        let mut requests = BufReader::new(server_read);
        // dncdbg writes `continued` and `stopped` from different threads, so a
        // short step can report its stop first.
        for names in [["continued", "stopped"], ["stopped", "continued"]] {
            let resumed = client.send_request("next", Some(json!({ "threadId": 1 })));
            let _resumed = resumed.await.unwrap();
            read_dap_message(&mut requests).await.unwrap().unwrap();
            for name in names.into_iter().chain(["output"]) {
                let event = json!({ "seq": 1, "type": "event", "event": name });
                write_dap_message(&mut server_write, &event).await.unwrap();
            }
            let mut received = Vec::new();
            loop {
                let event = events.recv().await.unwrap();
                if event["event"] == "output" {
                    break;
                }
                received.push(event["event"].as_str().unwrap().to_owned());
            }
            let expected: &[&str] = if names[0] == "continued" {
                &["continued", "stopped"]
            } else {
                &["stopped"]
            };
            assert_eq!(received, expected);
        }
    }

    #[tokio::test]
    async fn drops_a_late_continued_event_after_a_failed_resume() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (client, mut events) = DapClient::from_streams(client_read, client_write, None);
        let mut requests = BufReader::new(server_read);
        let event = |name: &str| json!({ "seq": 1, "type": "event", "event": name });
        write_dap_message(&mut server_write, &event("stopped"))
            .await
            .unwrap();
        assert_eq!(events.recv().await.unwrap()["event"], "stopped");

        // A failed resume, its retry, then one that succeeds.
        for succeeds in [false, false, true] {
            let response = client.send_request("continue", Some(json!({ "threadId": 1 })));
            let response = response.await.unwrap();
            let request = read_dap_message(&mut requests).await.unwrap().unwrap();
            let reply = json!({
                "seq": 1, "type": "response", "request_seq": request["seq"],
                "success": succeeds, "command": "continue",
            });
            // While the response is outstanding, and again once it has arrived.
            for message in [event("continued"), reply, event("output")] {
                write_dap_message(&mut server_write, &message)
                    .await
                    .unwrap();
            }
            assert_eq!(response.await.unwrap().0.is_ok(), succeeds);
            if succeeds {
                assert_eq!(events.recv().await.unwrap()["event"], "continued");
            }
            assert_eq!(events.recv().await.unwrap()["event"], "output");
            if !succeeds {
                for message in [event("continued"), event("output")] {
                    write_dap_message(&mut server_write, &message)
                        .await
                        .unwrap();
                }
                assert_eq!(events.recv().await.unwrap()["event"], "output");
            }
        }
    }

    #[tokio::test]
    async fn reports_why_a_false_condition_left_the_script_paused() {
        const FAILURE: &str = "Failed command 'continue' : 0x8013132d";
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("").to_owned();
                let req_seq = msg["seq"].as_u64().unwrap();
                let (success, body) = match cmd.as_str() {
                    "setBreakpoints" => (true, json!({ "breakpoints": [{ "id": 1, "line": 2 }] })),
                    "evaluate" => (true, json!({ "result": "false", "type": "bool" })),
                    "continue" => (false, Value::Null),
                    _ => {
                        handle_mock_handshake_command(&mut server_write, &mut seq, &cmd, req_seq)
                            .await;
                        continue;
                    }
                };
                let reply = json!({
                    "seq": seq, "type": "response", "request_seq": req_seq,
                    "success": success, "command": cmd, "body": body, "message": FAILURE,
                });
                write_dap_message(&mut server_write, &reply).await.unwrap();
                seq += 1;
            }
        });

        let (mut client, events) = DapClient::from_streams(client_read, client_write, None);
        client.evaluate_conditions_on_stop = true;
        let (_stop_tx, mut stop_rx) = watch::channel(false);
        let breakpoints = BreakpointState::new(&[DebugBreakpoint {
            line: 2,
            condition: Some("i == 59".into()),
            revision: None,
        }]);
        let (session, _, _) = DapSession::handshake(
            client,
            events,
            "mock",
            json!({}),
            "/work/script.cs".into(),
            None,
            &breakpoints,
            &mut stop_rx,
        )
        .await
        .unwrap();

        let body = json!({ "reason": "breakpoint", "hitBreakpointIds": [1] });
        let outcome = breakpoints
            .check_conditions_on_stop(&session, 7, &body)
            .await;
        assert!(!outcome.resumed);
        assert!(outcome.errors.is_empty());
        assert_eq!(
            outcome.note.unwrap(),
            format!("Could not resume after a false breakpoint condition: {FAILURE}")
        );
        session.terminate().await;
    }

    #[tokio::test]
    async fn handshake_applies_breakpoints_queued_during_startup_before_configuration_done() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let (launch_seen_tx, launch_seen_rx) = oneshot::channel::<()>();
        let (release_init_tx, release_init_rx) = oneshot::channel::<()>();

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            let mut seen_breakpoints: Vec<Vec<u64>> = Vec::new();
            let mut launch_seen_tx = Some(launch_seen_tx);
            let mut release_init_rx = Some(release_init_rx);
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("");
                let req_seq = msg["seq"].as_u64().unwrap();
                match cmd {
                    "initialize" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "initialize", "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "launch" => {
                        if let Some(tx) = launch_seen_tx.take() {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = release_init_rx.take() {
                            let _ = rx.await;
                        }
                        write_dap_message(
                            &mut server_write,
                            &json!({"seq": seq, "type": "event", "event": "initialized", "body": {}}),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "launch", "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "setBreakpoints" => {
                        let lines: Vec<u64> = msg["arguments"]["breakpoints"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|bp| bp["line"].as_u64().unwrap())
                            .collect();
                        seen_breakpoints.push(lines.clone());
                        let bps: Vec<Value> = lines
                            .iter()
                            .map(|line| json!({"verified": true, "line": line}))
                            .collect();
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "setBreakpoints",
                                "body": {"breakpoints": bps}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "configurationDone" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "configurationDone", "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        break;
                    }
                    _ => {}
                }
            }
            seen_breakpoints
        });

        let (client, events) = DapClient::from_streams(client_read, client_write, None);
        let (_stop_tx, mut stop_rx) = watch::channel(false);
        let breakpoints = Arc::new(BreakpointState::new(&[]));
        let bp_updater = Arc::clone(&breakpoints);

        let update_task = tokio::spawn(async move {
            launch_seen_rx.await.unwrap();
            bp_updater.update(&[3.into()]).await.unwrap();
            bp_updater.update(&[7.into(), 12.into()]).await.unwrap();
            let _ = release_init_tx.send(());
        });

        let (_session, _buffered, _events) = DapSession::handshake(
            client,
            events,
            "mock",
            json!({"program": "test"}),
            "/work/demo.cs".into(),
            None,
            &breakpoints,
            &mut stop_rx,
        )
        .await
        .unwrap();

        update_task.await.unwrap();
        let seen = server_task.await.unwrap();
        assert_eq!(seen, vec![vec![7, 12]]);
    }

    #[tokio::test]
    async fn jmc_steps_out_of_external_frame_and_advances_same_line_step_in() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            let mut stack_calls = 0usize;
            let mut received_commands = Vec::new();
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("").to_owned();
                let req_seq = msg["seq"].as_u64().unwrap();
                received_commands.push(cmd.clone());
                match cmd.as_str() {
                    "initialize" | "setBreakpoints" | "configurationDone" | "launch" => {
                        if cmd == "launch" {
                            write_dap_message(
                                &mut server_write,
                                &json!({"seq": seq, "type": "event", "event": "initialized", "body": {}}),
                            )
                            .await
                            .unwrap();
                            seq += 1;
                        }
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": cmd, "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "stackTrace" => {
                        stack_calls += 1;
                        let frames = match stack_calls {
                            // Initial pause on script line 3.
                            1 => json!([
                                {"id": 1, "name": "<top-level>", "line": 3, "column": 1, "source": {"path": "/work/script.cs"}},
                                {"id": 2, "name": "Program.Execute", "line": 293, "column": 1, "source": {"path": "/kernel/Program.cs"}}
                            ]),
                            // StepIn landed inside NuGet package (with script line 3 below).
                            2 => json!([
                                {"id": 10, "name": "Pkg.DoubleIt", "line": 6, "column": 1, "source": {"path": "/pkg/MathHelper.cs"}},
                                {"id": 11, "name": "<top-level>", "line": 3, "column": 1, "source": {"path": "/work/script.cs"}}
                            ]),
                            // StepOut returned to script line 3 (same line and depth).
                            3 => json!([
                                {"id": 20, "name": "<top-level>", "line": 3, "column": 1, "source": {"path": "/work/script.cs"}}
                            ]),
                            // Follow-up StepIn advanced to script line 4.
                            _ => json!([
                                {"id": 30, "name": "<top-level>", "line": 4, "column": 1, "source": {"path": "/work/script.cs"}}
                            ]),
                        };
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "stackTrace",
                                "body": {"stackFrames": frames}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                        if stack_calls >= 4 {
                            break;
                        }
                    }
                    "stepIn" | "stepOut" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": cmd, "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    _ => break,
                }
            }
            received_commands
        });

        let (client, events) = DapClient::from_streams(client_read, client_write, None);
        let (_stop_tx, mut stop_rx) = watch::channel(false);
        let breakpoints = BreakpointState::new(&[3.into()]);
        let (session, _, _) = DapSession::handshake(
            client,
            events,
            "mock",
            json!({}),
            "/work/script.cs".into(),
            None,
            &breakpoints,
            &mut stop_rx,
        )
        .await
        .unwrap();

        // 1. Initial breakpoint pause at line 3.
        assert!(matches!(
            session
                .handle_stopped(7, "breakpoint".into(), None, None)
                .await,
            StoppedOutcome::Paused {
                event: DebugEvent::Paused { line: Some(3), .. },
                note: None,
            }
        ));
        // 2. User issues Step Into -> lands in external frame -> JMC auto-issues stepOut.
        session.step(StepAction::Into, None).await.unwrap();
        assert!(matches!(
            session.handle_stopped(7, "step".into(), None, None).await,
            StoppedOutcome::AutoResumed
        ));
        // 3. stepOut returns to line 3 -> JMC auto-issues stepIn to finish the line.
        assert!(matches!(
            session.handle_stopped(7, "step".into(), None, None).await,
            StoppedOutcome::AutoResumed
        ));
        // 4. Follow-up stepIn lands on line 4 -> pauses for the user!
        match session.handle_stopped(7, "step".into(), None, None).await {
            StoppedOutcome::Paused {
                event:
                    DebugEvent::Paused {
                        line,
                        frames,
                        all_frames,
                        ..
                    },
                note,
            } => {
                assert_eq!(note, None);
                assert_eq!(line, Some(4));
                assert_eq!(frames.len(), 1);
                assert!(frames[0].script);
                assert_eq!(all_frames.len(), 1);
            }
            _ => panic!("expected pause on line 4"),
        }

        drop(session);
        let commands = server_task.await.unwrap();
        let step_ops: Vec<&str> = commands
            .iter()
            .map(String::as_str)
            .filter(|cmd| matches!(*cmd, "stepIn" | "stepOut" | "continue"))
            .collect();
        assert_eq!(step_ops, vec!["stepIn", "stepOut", "stepIn"]);
    }

    #[tokio::test]
    async fn inspection_rejects_requests_and_replies_while_a_step_resumes_the_pause() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (client, _events) = DapClient::from_streams(client_read, client_write, None);
        let generation = NEXT_PAUSE_GENERATION.fetch_add(1, Ordering::Relaxed);
        let session = DapSession {
            client,
            source_path: "/work/script.cs".into(),
            saved_path: None,
            format_script_frame_name: None,
            watch_reply: None,
            continuation_paging: false,
            capture_runtime_type: false,
            format_variable: None,
            filter_rows: None,
            pause_state: Mutex::new(PauseState {
                paused_thread: Some(1),
                generation,
                script_frames: HashMap::from([(2, String::new())]),
                variable_references: HashMap::from([(3, 2)]),
                ..PauseState::default()
            }),
            load_locals: Mutex::default(),
            evaluation: Mutex::default(),
            announced_exception: Mutex::default(),
            timed_out: AtomicBool::new(false),
            evaluating: AtomicBool::new(false),
            broken: watch::channel(None).0,
        };
        let (expand_seen, begin_step) = oneshot::channel();
        let adapter = async {
            let mut reader = BufReader::new(server_read);
            let expand = read_dap_message(&mut reader).await.unwrap().unwrap();
            assert_eq!(expand["command"], "variables");
            assert_eq!(
                expand["arguments"],
                json!({
                    "variablesReference": 3, "start": 100, "count": 5,
                })
            );

            expand_seen.send(()).unwrap();
            let step = read_dap_message(&mut reader).await.unwrap().unwrap();
            assert_eq!(step["command"], "next");
            assert_eq!(
                session.scopes(generation, 2).await.unwrap_err(),
                VARIABLES_UNAVAILABLE,
            );
            for (request, body) in [
                (
                    expand,
                    json!({"variables": [{"name": "[100]", "value": "1", "variablesReference": 0}]}),
                ),
                (step, json!({})),
            ] {
                write_dap_message(
                    &mut server_write,
                    &json!({
                        "type": "response",
                        "request_seq": request["seq"],
                        "command": request["command"],
                        "success": true,
                        "body": body,
                    }),
                )
                .await
                .unwrap();
            }
        };
        let (expansion, step, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(
                session.variables(generation, 3, 100, 5),
                async {
                    begin_step.await.unwrap();
                    session.step(StepAction::Over, None).await
                },
                adapter,
            )
        })
        .await
        .expect("step should proceed with an inspection request pending");
        step.unwrap();
        assert_eq!(expansion.unwrap_err(), VARIABLES_UNAVAILABLE);
    }

    /// Helper that handles the standard DAP handshake (`initialize`, `launch`,
    /// `setBreakpoints`, `configurationDone`) in mock-adapter unit tests.
    async fn handle_mock_handshake_command<W: AsyncWrite + Unpin>(
        server_write: &mut W,
        seq: &mut u64,
        cmd: &str,
        req_seq: u64,
    ) -> bool {
        if !matches!(
            cmd,
            "initialize" | "setBreakpoints" | "configurationDone" | "launch"
        ) {
            return false;
        }
        if cmd == "launch" {
            write_dap_message(
                server_write,
                &json!({"seq": *seq, "type": "event", "event": "initialized", "body": {}}),
            )
            .await
            .unwrap();
            *seq += 1;
        }
        write_dap_message(
            server_write,
            &json!({
                "seq": *seq, "type": "response", "request_seq": req_seq,
                "success": true, "command": cmd, "body": {}
            }),
        )
        .await
        .unwrap();
        *seq += 1;
        true
    }

    async fn start_mock_session<R, W>(
        client_read: R,
        client_write: W,
        source_path: &str,
    ) -> DapSession
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (client, events) = DapClient::from_streams(client_read, client_write, None);
        let (_stop_tx, mut stop_rx) = watch::channel(false);
        let breakpoints = BreakpointState::new(&[]);
        let (session, _, _) = DapSession::handshake(
            client,
            events,
            "mock",
            json!({}),
            source_path.into(),
            None,
            &breakpoints,
            &mut stop_rx,
        )
        .await
        .unwrap();
        session
    }

    #[tokio::test]
    async fn jmc_continues_only_when_no_script_frames_remain_and_pauses_when_stuck_in_external_code(
    ) {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            let mut stack_calls = 0usize;
            let mut resume_commands = Vec::new();
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("").to_owned();
                let req_seq = msg["seq"].as_u64().unwrap();
                if handle_mock_handshake_command(&mut server_write, &mut seq, &cmd, req_seq).await {
                    continue;
                }
                match cmd.as_str() {
                    "stackTrace" => {
                        stack_calls += 1;
                        let frames = match stack_calls {
                            // 0 script frames: stepped out of top-level into kernel code.
                            1 => json!([
                                {"id": 1, "name": "Program.Execute", "line": 293, "source": {"path": "/kernel/Program.cs"}}
                            ]),
                            // Same external frame twice in a row (stuck stepOut).
                            2 | 3 => json!([
                                {"id": 2, "name": "External.Loop", "line": 10, "source": {"path": "/ext/Loop.cs"}},
                                {"id": 3, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
                            ]),
                            // First `stepOut` from the fallback pause returns to the
                            // script call line (as netcoredbg does), then the follow-up
                            // `next` advances to script line 6.
                            4 => json!([
                                {"id": 4, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
                            ]),
                            _ => json!([
                                {"id": 5, "name": "<top-level>", "line": 6, "source": {"path": "/work/script.cs"}}
                            ]),
                        };
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "stackTrace",
                                "body": {"stackFrames": frames}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                        if stack_calls >= 5 {
                            break;
                        }
                    }
                    "stepOut" | "next" | "stepIn" | "continue" => {
                        resume_commands.push(cmd.clone());
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": cmd, "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    _ => break,
                }
            }
            resume_commands
        });

        let session = start_mock_session(client_read, client_write, "/work/script.cs").await;

        // 1. Zero script frames -> immediately issues `continue`.
        assert!(matches!(
            session.handle_stopped(9, "step".into(), None, None).await,
            StoppedOutcome::AutoResumed
        ));
        // 2. First external frame with script below -> issues `stepOut`.
        assert!(matches!(
            session.handle_stopped(9, "step".into(), None, None).await,
            StoppedOutcome::AutoResumed
        ));
        // 3. Exact same external frame again (stuck) -> pauses at the topmost
        //    script frame with a short note instead of silently continuing.
        match session.handle_stopped(9, "step".into(), None, None).await {
            StoppedOutcome::Paused {
                event:
                    DebugEvent::Paused {
                        thread_id,
                        line,
                        source,
                        frames,
                        all_frames,
                        ..
                    },
                note,
            } => {
                assert_eq!(thread_id, 9);
                assert_eq!(line, Some(5));
                assert_eq!(source.as_deref(), Some("/work/script.cs"));
                assert_eq!(frames.len(), 1);
                assert!(frames[0].script);
                assert_eq!(all_frames.len(), 2);
                assert_eq!(note.as_deref(), Some(JMC_EXTERNAL_PAUSE_NOTE));
            }
            _ => panic!("expected fallback pause at topmost script frame"),
        }
        // 4. Next user step starts with `stepOut` from the real external top frame;
        //    when it lands back on the call line (5), JMC completes the Over with
        //    one follow-up `next` and pauses on script line 6.
        session.step(StepAction::Over, Some(9)).await.unwrap();
        assert!(matches!(
            session.handle_stopped(9, "step".into(), None, None).await,
            StoppedOutcome::AutoResumed
        ));
        match session.handle_stopped(9, "step".into(), None, None).await {
            StoppedOutcome::Paused {
                event: DebugEvent::Paused { line, frames, .. },
                note,
            } => {
                assert_eq!(line, Some(6));
                assert_eq!(frames.len(), 1);
                assert_eq!(note, None);
            }
            _ => panic!("expected pause on script line 6"),
        }

        drop(session);
        let resume_commands = server_task.await.unwrap();
        assert_eq!(
            resume_commands,
            vec!["continue", "stepOut", "stepOut", "next"]
        );
    }

    async fn run_fallback_pause_step_scenario(
        action: StepAction,
        fallback_frames: Value,
        post_step_stops: Vec<Value>,
    ) -> (StoppedOutcome, Vec<String>) {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let total_stops = 2 + post_step_stops.len();
        let mut scripted_stacks = Vec::with_capacity(total_stops);
        // Two identical external stops trigger the stuck-frame fallback pause.
        scripted_stacks.push(fallback_frames.clone());
        scripted_stacks.push(fallback_frames);
        scripted_stacks.extend(post_step_stops);

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            let mut stack_calls = 0usize;
            let mut resume_commands = Vec::new();
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("").to_owned();
                let req_seq = msg["seq"].as_u64().unwrap();
                if handle_mock_handshake_command(&mut server_write, &mut seq, &cmd, req_seq).await {
                    continue;
                }
                match cmd.as_str() {
                    "stackTrace" => {
                        let frames = scripted_stacks[stack_calls].clone();
                        stack_calls += 1;
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "stackTrace",
                                "body": {"stackFrames": frames}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                        if stack_calls >= scripted_stacks.len() {
                            break;
                        }
                    }
                    "stepOut" | "next" | "stepIn" | "continue" => {
                        resume_commands.push(cmd.clone());
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": cmd, "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    _ => break,
                }
            }
            resume_commands
        });

        let session = start_mock_session(client_read, client_write, "/work/script.cs").await;

        // First external stop auto-issues stepOut; second identical stop triggers fallback pause.
        assert!(matches!(
            session.handle_stopped(9, "step".into(), None, None).await,
            StoppedOutcome::AutoResumed
        ));
        assert!(matches!(
            session.handle_stopped(9, "step".into(), None, None).await,
            StoppedOutcome::Paused {
                note: Some(note),
                ..
            } if note == JMC_EXTERNAL_PAUSE_NOTE
        ));

        session.step(action, Some(9)).await.unwrap();
        for _ in 0..(total_stops - 3) {
            assert!(matches!(
                session.handle_stopped(9, "step".into(), None, None).await,
                StoppedOutcome::AutoResumed
            ));
        }
        let final_outcome = session.handle_stopped(9, "step".into(), None, None).await;

        drop(session);
        let all_commands = server_task.await.unwrap();
        // Drop the initial auto `stepOut` that led into the fallback pause.
        assert_eq!(all_commands.first().map(String::as_str), Some("stepOut"));
        (final_outcome, all_commands[1..].to_vec())
    }

    #[tokio::test]
    async fn fallback_pause_step_over_completes_with_next() {
        let (outcome, commands) = run_fallback_pause_step_scenario(
            StepAction::Over,
            json!([
                {"id": 1, "name": "External.Loop", "line": 10, "source": {"path": "/ext/Loop.cs"}},
                {"id": 2, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
            ]),
            vec![
                // Initial stepOut returns to the script call line (5).
                json!([
                    {"id": 3, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
                ]),
                // Follow-up `next` advances to line 6.
                json!([
                    {"id": 4, "name": "<top-level>", "line": 6, "source": {"path": "/work/script.cs"}}
                ]),
            ],
        )
        .await;

        assert_eq!(commands, vec!["stepOut", "next"]);
        match outcome {
            StoppedOutcome::Paused {
                event: DebugEvent::Paused { line, frames, .. },
                note,
            } => {
                assert_eq!(line, Some(6));
                assert_eq!(frames.len(), 1);
                assert_eq!(note, None);
            }
            _ => panic!("expected pause on line 6"),
        }
    }

    #[tokio::test]
    async fn fallback_pause_step_out_completes_with_step_out() {
        let (outcome, commands) = run_fallback_pause_step_scenario(
            StepAction::Out,
            json!([
                {"id": 1, "name": "External.Loop", "line": 10, "source": {"path": "/ext/Loop.cs"}},
                {"id": 2, "name": "Helper()", "line": 14, "source": {"path": "/work/script.cs"}},
                {"id": 3, "name": "<top-level>", "line": 3, "source": {"path": "/work/script.cs"}}
            ]),
            vec![
                // Initial stepOut returns to the script call line (14, depth 2).
                json!([
                    {"id": 4, "name": "Helper()", "line": 14, "source": {"path": "/work/script.cs"}},
                    {"id": 5, "name": "<top-level>", "line": 3, "source": {"path": "/work/script.cs"}}
                ]),
                // Follow-up `stepOut` leaves Helper() and returns to <top-level> line 3.
                json!([
                    {"id": 6, "name": "<top-level>", "line": 3, "source": {"path": "/work/script.cs"}}
                ]),
            ],
        )
        .await;

        assert_eq!(commands, vec!["stepOut", "stepOut"]);
        match outcome {
            StoppedOutcome::Paused {
                event: DebugEvent::Paused { line, frames, .. },
                note,
            } => {
                assert_eq!(line, Some(3));
                assert_eq!(frames.len(), 1);
                assert_eq!(frames[0].name, "<top-level>");
                assert_eq!(note, None);
            }
            _ => panic!("expected pause on caller line 3"),
        }
    }

    #[tokio::test]
    async fn fallback_pause_step_into_completes_with_single_step_in() {
        let (outcome, commands) = run_fallback_pause_step_scenario(
            StepAction::Into,
            json!([
                {"id": 1, "name": "External.Loop", "line": 10, "source": {"path": "/ext/Loop.cs"}},
                {"id": 2, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
            ]),
            vec![
                // Initial stepOut returns to the script call line (5).
                json!([
                    {"id": 3, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
                ]),
                // Follow-up `stepIn` enters a subsequent script helper on line 5.
                json!([
                    {"id": 4, "name": "LocalHelper()", "line": 20, "source": {"path": "/work/script.cs"}},
                    {"id": 5, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
                ]),
            ],
        )
        .await;

        assert_eq!(commands, vec!["stepOut", "stepIn"]);
        match outcome {
            StoppedOutcome::Paused {
                event: DebugEvent::Paused { line, frames, .. },
                note,
            } => {
                assert_eq!(line, Some(20));
                assert_eq!(frames.len(), 2);
                assert_eq!(frames[0].name, "LocalHelper()");
                assert_eq!(note, None);
            }
            _ => panic!("expected pause inside LocalHelper() on line 20"),
        }

        // If the single follow-up `stepIn` lands back outside the script, normal
        // JMC steps out and then pauses on the script line without looping.
        let (external_outcome, external_commands) = run_fallback_pause_step_scenario(
            StepAction::Into,
            json!([
                {"id": 1, "name": "External.Loop", "line": 10, "source": {"path": "/ext/Loop.cs"}},
                {"id": 2, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
            ]),
            vec![
                // Initial stepOut returns to the script call line (5).
                json!([
                    {"id": 3, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
                ]),
                // Follow-up `stepIn` lands in external code -> normal JMC steps out.
                json!([
                    {"id": 4, "name": "External.Other", "line": 12, "source": {"path": "/ext/Other.cs"}},
                    {"id": 5, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
                ]),
                // That stepOut returns to line 5 -> pauses instead of issuing another stepIn.
                json!([
                    {"id": 6, "name": "<top-level>", "line": 5, "source": {"path": "/work/script.cs"}}
                ]),
            ],
        )
        .await;

        assert_eq!(external_commands, vec!["stepOut", "stepIn", "stepOut"]);
        match external_outcome {
            StoppedOutcome::Paused {
                event: DebugEvent::Paused { line, frames, .. },
                note,
            } => {
                assert_eq!(line, Some(5));
                assert_eq!(frames.len(), 1);
                assert_eq!(note, None);
            }
            _ => panic!("expected pause on line 5 after single follow-up stepIn"),
        }
    }

    #[tokio::test]
    async fn stack_trace_failure_pauses_instead_of_continuing() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            let mut commands = Vec::new();
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("").to_owned();
                let req_seq = msg["seq"].as_u64().unwrap();
                if handle_mock_handshake_command(&mut server_write, &mut seq, &cmd, req_seq).await {
                    continue;
                }
                commands.push(cmd.clone());
                match cmd.as_str() {
                    "stackTrace" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": false, "command": "stackTrace",
                                "message": "Unable to read stack frames"
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "continue" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "continue", "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        break;
                    }
                    _ => break,
                }
            }
            commands
        });

        let session = start_mock_session(client_read, client_write, "/work/script.cs").await;

        match session
            .handle_stopped(12, "breakpoint".into(), None, None)
            .await
        {
            StoppedOutcome::Paused {
                event:
                    DebugEvent::Paused {
                        thread_id,
                        line,
                        source,
                        reason,
                        frames,
                        all_frames,
                        ..
                    },
                note,
            } => {
                assert_eq!(thread_id, 12);
                assert_eq!(line, None);
                assert_eq!(source, None);
                assert_eq!(reason, "breakpoint");
                assert!(frames.is_empty());
                assert!(all_frames.is_empty());
                assert_eq!(note, None);
            }
            _ => {
                panic!("stackTrace error must pause rather than auto-continue");
            }
        }

        // User still owns the paused thread and can resume explicitly.
        session.continue_execution(Some(12)).await.unwrap();
        drop(session);
        let commands = server_task.await.unwrap();
        assert_eq!(commands, vec!["stackTrace", "stackTrace", "continue"]);
    }

    #[tokio::test]
    async fn jmc_pauses_at_top_script_frame_when_step_out_fails_or_cap_reached() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            let mut stack_calls = 0u32;
            let mut step_out_calls = 0u32;
            let mut saw_continue = false;
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("").to_owned();
                let req_seq = msg["seq"].as_u64().unwrap();
                if handle_mock_handshake_command(&mut server_write, &mut seq, &cmd, req_seq).await {
                    continue;
                }
                match cmd.as_str() {
                    "stackTrace" => {
                        stack_calls += 1;
                        let ext_line = 100 + stack_calls;
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "stackTrace",
                                "body": {
                                    "stackFrames": [
                                        {"id": 1, "name": "External.Deep", "line": ext_line, "source": {"path": "/ext/Deep.cs"}},
                                        {"id": 2, "name": "Helper()", "line": 14, "source": {"path": "/work/script.cs"}},
                                        {"id": 3, "name": "<top-level>", "line": 3, "source": {"path": "/work/script.cs"}}
                                    ]
                                }
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "stepOut" => {
                        step_out_calls += 1;
                        // First stepOut fails; subsequent ones succeed so we can hit MAX_JMC_AUTO_STEPS.
                        let ok = step_out_calls > 1;
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": ok, "command": "stepOut",
                                "message": if ok { "" } else { "stepOut failed" },
                                "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "continue" => {
                        saw_continue = true;
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "continue", "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    _ => break,
                }
            }
            (step_out_calls, saw_continue)
        });

        let session = start_mock_session(client_read, client_write, "/work/script.cs").await;

        // 1. stepOut fails while script frames remain -> pauses at topmost script frame (line 14).
        match session.handle_stopped(5, "step".into(), None, None).await {
            StoppedOutcome::Paused {
                event:
                    DebugEvent::Paused {
                        line,
                        source,
                        frames,
                        all_frames,
                        ..
                    },
                note,
            } => {
                assert_eq!(line, Some(14));
                assert_eq!(source.as_deref(), Some("/work/script.cs"));
                assert_eq!(frames.len(), 2);
                assert_eq!(all_frames.len(), 3);
                assert_eq!(note.as_deref(), Some(JMC_EXTERNAL_PAUSE_NOTE));
            }
            _ => panic!("expected fallback pause when stepOut fails"),
        }

        // 2. Hit MAX_JMC_AUTO_STEPS distinct external stops -> the next stop hits the cap and pauses.
        for _ in 0..MAX_JMC_AUTO_STEPS {
            assert!(matches!(
                session.handle_stopped(5, "step".into(), None, None).await,
                StoppedOutcome::AutoResumed
            ));
        }
        match session.handle_stopped(5, "step".into(), None, None).await {
            StoppedOutcome::Paused {
                event:
                    DebugEvent::Paused {
                        line,
                        source,
                        frames,
                        ..
                    },
                note,
            } => {
                assert_eq!(line, Some(14));
                assert_eq!(source.as_deref(), Some("/work/script.cs"));
                assert_eq!(frames.len(), 2);
                assert_eq!(note.as_deref(), Some(JMC_EXTERNAL_PAUSE_NOTE));
            }
            _ => panic!("expected fallback pause when MAX_JMC_AUTO_STEPS is reached"),
        }

        session.terminate().await;
        let (step_out_calls, saw_continue) = server_task.await.unwrap();
        assert_eq!(step_out_calls, 1 + MAX_JMC_AUTO_STEPS);
        assert!(!saw_continue);
    }

    #[tokio::test]
    async fn step_and_continue_reject_when_not_paused_or_wrong_thread() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            let mut control_commands = Vec::new();
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("").to_owned();
                let req_seq = msg["seq"].as_u64().unwrap();
                if handle_mock_handshake_command(&mut server_write, &mut seq, &cmd, req_seq).await {
                    continue;
                }
                match cmd.as_str() {
                    "stackTrace" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "stackTrace",
                                "body": {
                                    "stackFrames": [
                                        {"id": 1, "name": "<top-level>", "line": 2, "source": {"path": "/work/script.cs"}}
                                    ]
                                }
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "next" | "stepIn" | "stepOut" | "continue" => {
                        control_commands.push(cmd.clone());
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": cmd, "body": {}
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    _ => break,
                }
            }
            control_commands
        });

        let session = start_mock_session(client_read, client_write, "/work/script.cs").await;

        // Before pausing: both explicit thread_id and None are rejected.
        assert_eq!(
            session.step(StepAction::Over, Some(7)).await.unwrap_err(),
            "The debugger is not currently paused."
        );
        assert_eq!(
            session.step(StepAction::Into, None).await.unwrap_err(),
            "The debugger is not currently paused."
        );

        // Pause on thread 7: wrong thread_id is rejected.
        assert!(matches!(
            session
                .handle_stopped(7, "breakpoint".into(), None, None)
                .await,
            StoppedOutcome::Paused { .. }
        ));
        assert_eq!(
            session.step(StepAction::Over, Some(99)).await.unwrap_err(),
            "The debugger is not currently paused."
        );

        // Resume via continue, then verify stepping with the stale thread_id is rejected.
        session.continue_execution(Some(7)).await.unwrap();
        assert_eq!(
            session.step(StepAction::Over, Some(7)).await.unwrap_err(),
            "The debugger is not currently paused."
        );
        assert_eq!(
            session.continue_execution(Some(7)).await.unwrap_err(),
            "The debugger is not currently paused."
        );

        // Pause again, step once, then verify a second step before the next stop is rejected.
        assert!(matches!(
            session.handle_stopped(7, "step".into(), None, None).await,
            StoppedOutcome::Paused { .. }
        ));
        session.step(StepAction::Over, Some(7)).await.unwrap();
        assert_eq!(
            session.step(StepAction::Out, Some(7)).await.unwrap_err(),
            "The debugger is not currently paused."
        );

        session.terminate().await;
        let control_commands = server_task.await.unwrap();
        assert_eq!(control_commands, vec!["continue", "next"]);
    }

    #[tokio::test]
    async fn request_error_does_not_restore_stale_pause_after_continued() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let (next_seen_tx, next_seen_rx) = oneshot::channel::<()>();
        let (release_next_err_tx, release_next_err_rx) = oneshot::channel::<()>();
        let (cont_seen_tx, cont_seen_rx) = oneshot::channel::<()>();
        let (release_cont_err_tx, release_cont_err_rx) = oneshot::channel::<()>();

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            let mut next_seen_tx = Some(next_seen_tx);
            let mut release_next_err_rx = Some(release_next_err_rx);
            let mut cont_seen_tx = Some(cont_seen_tx);
            let mut release_cont_err_rx = Some(release_cont_err_rx);
            let mut next_calls = 0usize;
            while let Ok(Some(msg)) = read_dap_message(&mut reader).await {
                let cmd = msg["command"].as_str().unwrap_or("").to_owned();
                let req_seq = msg["seq"].as_u64().unwrap();
                if handle_mock_handshake_command(&mut server_write, &mut seq, &cmd, req_seq).await {
                    continue;
                }
                match cmd.as_str() {
                    "stackTrace" => {
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": true, "command": "stackTrace",
                                "body": {
                                    "stackFrames": [
                                        {"id": 1, "name": "<top-level>", "line": 4, "source": {"path": "/work/script.cs"}}
                                    ]
                                }
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "next" => {
                        next_calls += 1;
                        if next_calls == 1 {
                            if let Some(tx) = next_seen_tx.take() {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = release_next_err_rx.take() {
                                let _ = rx.await;
                            }
                        }
                        write_dap_message(
                            &mut server_write,
                            &json!({
                                "seq": seq, "type": "response", "request_seq": req_seq,
                                "success": false, "command": "next",
                                "message": "step request failed"
                            }),
                        )
                        .await
                        .unwrap();
                        seq += 1;
                    }
                    "continue" => {
                        if let Some(tx) = cont_seen_tx.take() {
                            let _ = tx.send(());
                            if let Some(rx) = release_cont_err_rx.take() {
                                let _ = rx.await;
                            }
                            write_dap_message(
                                &mut server_write,
                                &json!({
                                    "seq": seq, "type": "response", "request_seq": req_seq,
                                    "success": false, "command": "continue",
                                    "message": "continue request failed"
                                }),
                            )
                            .await
                            .unwrap();
                        } else {
                            write_dap_message(
                                &mut server_write,
                                &json!({
                                    "seq": seq, "type": "response", "request_seq": req_seq,
                                    "success": true, "command": "continue", "body": {}
                                }),
                            )
                            .await
                            .unwrap();
                        }
                        seq += 1;
                    }
                    _ => break,
                }
            }
        });

        let session = start_mock_session(client_read, client_write, "/work/script.cs").await;

        // 1. Step fails AFTER a concurrent `continued` event -> must NOT restore paused_thread.
        assert!(matches!(
            session
                .handle_stopped(7, "breakpoint".into(), None, None)
                .await,
            StoppedOutcome::Paused { .. }
        ));
        let (step_result, _) = tokio::join!(session.step(StepAction::Over, Some(7)), async {
            next_seen_rx.await.unwrap();
            session.handle_continued().await;
            let _ = release_next_err_tx.send(());
        });
        assert_eq!(step_result.unwrap_err(), "step request failed");
        assert_eq!(
            session.step(StepAction::Over, Some(7)).await.unwrap_err(),
            "The debugger is not currently paused."
        );

        // 2. Continue fails AFTER a concurrent `continued` event -> must NOT restore paused_thread.
        assert!(matches!(
            session
                .handle_stopped(7, "breakpoint".into(), None, None)
                .await,
            StoppedOutcome::Paused { .. }
        ));
        let (cont_result, _) = tokio::join!(session.continue_execution(Some(7)), async {
            cont_seen_rx.await.unwrap();
            session.handle_continued().await;
            let _ = release_cont_err_tx.send(());
        });
        assert_eq!(cont_result.unwrap_err(), "continue request failed");
        assert_eq!(
            session.continue_execution(Some(7)).await.unwrap_err(),
            "The debugger is not currently paused."
        );
        {
            let state = session.pause_state.lock().await;
            assert_eq!(state.paused_thread, None);
            assert_eq!(state.jmc.last_paused_location, None);
        }

        // 3. Control case: step fails with NO intervening event -> paused_thread IS restored.
        assert!(matches!(
            session
                .handle_stopped(7, "breakpoint".into(), None, None)
                .await,
            StoppedOutcome::Paused { .. }
        ));
        assert_eq!(
            session.step(StepAction::Over, Some(7)).await.unwrap_err(),
            "step request failed"
        );
        session.continue_execution(Some(7)).await.unwrap();

        session.terminate().await;
        server_task.await.unwrap();
    }

    /// Every command an adapter was sent, with its arguments.
    type Sent = Arc<std::sync::Mutex<Vec<(String, Value)>>>;

    /// An adapter with exception filters, which arrive the way CodeLLDB sends
    /// them. `answer` replies to what isn't one of the handshake's own commands.
    async fn exception_session(
        filters: &[&str],
        answer: impl Fn(&str, &Value) -> Result<Value, &'static str> + Send + 'static,
    ) -> (
        Result<Arc<DapSession>, String>,
        BreakpointState,
        mpsc::UnboundedReceiver<Value>,
        Sent,
    ) {
        exception_session_for(false, filters, answer).await
    }

    async fn exception_session_for(
        native_code: bool,
        filters: &[&str],
        answer: impl Fn(&str, &Value) -> Result<Value, &'static str> + Send + 'static,
    ) -> (
        Result<Arc<DapSession>, String>,
        BreakpointState,
        mpsc::UnboundedReceiver<Value>,
        Sent,
    ) {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let sent = Sent::default();
        let commands = Arc::clone(&sent);
        tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            while let Ok(Some(request)) = read_dap_message(&mut reader).await {
                let command = request["command"].as_str().unwrap().to_owned();
                let arguments = request["arguments"].clone();
                let result = match command.as_str() {
                    "initialize" => Ok(json!({
                        "supportsExceptionInfoRequest": true,
                        "exceptionBreakpointFilters": [{ "filter": "cpp_throw" }],
                    })),
                    "launch" => {
                        for event in [
                            json!({"type": "event", "event": "capabilities", "body": {
                                "capabilities": { "exceptionBreakpointFilters": [
                                    { "filter": "all", "label": "All" },
                                    { "filter": "user-unhandled", "label": "Uncaught" },
                                    { "filter": "rust_panic", "label": "Rust: on panic" },
                                ]},
                            }}),
                            json!({"type": "event", "event": "initialized"}),
                        ] {
                            write_dap_message(&mut server_write, &event).await.unwrap();
                        }
                        Ok(json!({}))
                    }
                    "setBreakpoints" | "configurationDone" => Ok(json!({})),
                    "setExceptionBreakpoints" => Ok(json!({ "breakpoints": [{ "id": 31 }] })),
                    _ => answer(&command, &arguments),
                };
                let mut response = json!({
                    "type": "response", "request_seq": request["seq"], "command": command,
                    "success": result.is_ok(),
                });
                match result {
                    Ok(body) => response["body"] = body,
                    Err(message) => response["message"] = message.into(),
                }
                commands.lock().unwrap().push((command, arguments));
                write_dap_message(&mut server_write, &response)
                    .await
                    .unwrap();
            }
        });
        let (mut client, events) = DapClient::from_streams(client_read, client_write, None);
        client.native_code = native_code;
        let (_stop_tx, mut stop_rx) = watch::channel(false);
        let filters: Vec<String> = filters.iter().map(ToString::to_string).collect();
        let breakpoints = BreakpointState::new(&[]).with_exceptions(&filters);
        let (session, events) = match DapSession::handshake(
            client,
            events,
            "mock",
            json!({}),
            "/work/script.cs".into(),
            None,
            &breakpoints,
            &mut stop_rx,
        )
        .await
        {
            Ok((session, _, events)) => (Ok(Arc::new(session)), events),
            Err(error) => (Err(error), mpsc::unbounded_channel().1),
        };
        (session, breakpoints, events, sent)
    }

    fn names(commands: &[(String, Value)]) -> Vec<&str> {
        commands.iter().map(|(name, _)| name.as_str()).collect()
    }

    fn sent_filters(commands: &[(String, Value)]) -> Vec<&Value> {
        commands
            .iter()
            .filter(|(name, _)| name == "setExceptionBreakpoints")
            .map(|(_, arguments)| &arguments["filters"])
            .collect()
    }

    #[tokio::test]
    async fn exception_filters_are_set_before_configuration_done_and_on_each_change() {
        let (session, breakpoints, _events, sent) =
            exception_session(&["user-unhandled"], |_, _| Err("unexpected")).await;
        let session = session.unwrap();
        breakpoints
            .attach_session(Arc::clone(&session))
            .await
            .unwrap();
        assert!(breakpoints.breaks_on_exceptions().await);

        let all = ["all".to_owned()];
        breakpoints.update_exceptions(&all).await.unwrap();
        // The same again has nothing to say.
        breakpoints.update_exceptions(&all).await.unwrap();
        assert_eq!(
            breakpoints.update_exceptions(&["cpp_throw".into()]).await,
            Err("The debugger can't break on 'cpp_throw'.".into())
        );
        breakpoints.update_exceptions(&[]).await.unwrap();
        assert!(!breakpoints.breaks_on_exceptions().await);

        let commands = sent.lock().unwrap();
        assert_eq!(
            names(&commands)[..5],
            [
                "initialize",
                "launch",
                "setBreakpoints",
                "setExceptionBreakpoints",
                "configurationDone"
            ]
        );
        assert_eq!(
            sent_filters(&commands),
            [&json!(["user-unhandled"]), &json!(["all"]), &json!([])]
        );
    }

    #[tokio::test]
    async fn exception_filters_are_sent_only_if_chosen_and_known() {
        let (session, _breakpoints, _events, sent) =
            exception_session(&[], |_, _| Err("unexpected")).await;
        session.unwrap();
        assert!(sent_filters(&sent.lock().unwrap()).is_empty());

        let (session, ..) = exception_session(&["swift_throw"], |_, _| Err("unexpected")).await;
        let error = session.err().unwrap();
        assert!(error.contains("can't break on 'swift_throw'"), "{error}");
    }

    #[tokio::test]
    async fn panic_breakpoints_go_to_the_very_start_of_the_function() {
        let (session, breakpoints, _events, sent) =
            exception_session_for(true, &["rust_panic"], |_, _| Ok(json!({}))).await;
        breakpoints.attach_session(session.unwrap()).await.unwrap();
        breakpoints.update_exceptions(&[]).await.unwrap();
        breakpoints
            .update_exceptions(&["rust_panic".into()])
            .await
            .unwrap();

        let commands = sent.lock().unwrap();
        let commands: Vec<_> = commands
            .iter()
            .map(|(name, arguments)| match name.as_str() {
                "evaluate" => arguments["expression"].as_str().unwrap(),
                name => name,
            })
            .collect();
        let entry = "settings set target.skip-prologue false";
        let normal = "settings set target.skip-prologue true";
        let set = "setExceptionBreakpoints";
        assert_eq!(
            commands[2..],
            [
                "setBreakpoints",
                entry,
                set,
                normal,
                "configurationDone",
                // Turned off, and on again.
                set,
                entry,
                set,
                normal,
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_panic_breakpoint_leaves_line_breakpoints_as_they_were() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (mut client, _events) = DapClient::from_streams(client_read, client_write, None);
        client.native_code = true;
        client.exception_filters = vec!["rust_panic".into()];
        let adapter = async {
            let mut reader = BufReader::new(server_read);
            let mut last = Value::Null;
            for _ in 0..3 {
                last = read_dap_message(&mut reader).await.unwrap().unwrap();
                let response = json!({
                    "type": "response", "request_seq": last["seq"], "command": last["command"],
                    "success": last["command"] == "evaluate", "message": "refused",
                });
                write_dap_message(&mut server_write, &response)
                    .await
                    .unwrap();
            }
            last
        };
        let filters = ["rust_panic".to_owned()];
        let (result, last) = tokio::join!(client.set_exception_breakpoints(&filters), adapter);
        assert!(result.unwrap_err().contains("refused"));
        assert_eq!(
            last["arguments"]["expression"],
            "settings set target.skip-prologue true"
        );
    }

    #[tokio::test]
    async fn a_finished_run_breaks_on_no_exceptions_from_then_on() {
        let (session, breakpoints, _events, sent) =
            exception_session(&["all"], |_, _| Err("unexpected")).await;
        let session = session.unwrap();
        breakpoints
            .attach_session(Arc::clone(&session))
            .await
            .unwrap();
        breakpoints.end_exceptions(&session).await;
        // An edit in the editor no longer reaches the retained kernel.
        breakpoints
            .update_exceptions(&["user-unhandled".into()])
            .await
            .unwrap();

        let commands = sent.lock().unwrap();
        assert_eq!(sent_filters(&commands), [&json!(["all"]), &json!([])]);
    }

    #[tokio::test]
    async fn an_exception_breakpoint_is_known_by_its_id() {
        let (session, breakpoints, _events, _sent) =
            exception_session(&["all"], |_, _| Err("unexpected")).await;
        session.unwrap();
        let hit = |reason: &str, ids: Value| json!({ "reason": reason, "hitBreakpointIds": ids });
        assert!(
            breakpoints
                .hit_exception(&hit("breakpoint", json!([4, 31])))
                .await
        );
        assert!(
            !breakpoints
                .hit_exception(&hit("breakpoint", json!([4])))
                .await
        );
        assert!(!breakpoints.hit_exception(&hit("step", json!([31]))).await);
        assert!(
            !breakpoints
                .hit_exception(&json!({ "reason": "breakpoint" }))
                .await
        );
    }

    #[tokio::test]
    async fn only_native_code_has_breakpoints_that_are_panics() {
        for native_code in [false, true] {
            let (session, breakpoints, _events, _sent) =
                exception_session_for(native_code, &["all"], |command, _| match command {
                    "stackTrace" => Ok(json!({ "stackFrames": [{
                        "id": 1, "name": "main", "line": 5, "source": { "path": "/work/script.cs" },
                    }]})),
                    "evaluate" => Ok(json!({})),
                    _ => Err("no information"),
                })
                .await;
            let session = session.unwrap();
            let stopped = json!({ "event": "stopped", "body": {
                "reason": "breakpoint", "threadId": 7, "hitBreakpointIds": [31],
            }});
            let (_stop, mut stop) = watch::channel(false);
            let mut pauses = Vec::new();
            crate::handle_dap_event(
                &session,
                stopped,
                &breakpoints,
                &mut None,
                &mut |event| {
                    if let DebugEvent::Paused {
                        reason, exception, ..
                    } = event
                    {
                        pauses.push((reason, exception.map(|exception| exception.id)));
                    }
                },
                &mut stop,
            )
            .await;
            let expected = if native_code {
                ("exception".to_owned(), Some("Rust panic".to_owned()))
            } else {
                ("breakpoint".to_owned(), None)
            };
            assert_eq!(pauses, [expected]);
        }
    }

    fn library_above_script() -> Value {
        json!({ "stackFrames": [
            { "id": 1, "name": "Number.Throw", "line": 0 },
            { "id": 2, "name": "Script.Main", "line": 5, "source": { "path": "/work/script.cs" } },
        ]})
    }

    #[tokio::test]
    async fn an_exception_in_a_library_pauses_at_the_script_without_stepping_out() {
        let (session, _breakpoints, _events, sent) =
            exception_session(&["all"], |command, _| match command {
                "stackTrace" => Ok(library_above_script()),
                "exceptionInfo" => Ok(json!({
                    "exceptionId": "CLR/System.FormatException",
                    "details": { "message": "Not a number" },
                })),
                "stepOut" => Err("Failed command 'stepOut' : 0x80004005"),
                _ => Err("unexpected"),
            })
            .await;
        let session = session.unwrap();
        let StoppedOutcome::Paused {
            event:
                DebugEvent::Paused {
                    line,
                    reason,
                    exception,
                    all_frames,
                    ..
                },
            note,
        } = session
            .handle_stopped(7, "exception".into(), None, None)
            .await
        else {
            panic!("expected a pause");
        };
        assert_eq!((line, reason.as_str(), note), (Some(5), "exception", None));
        assert_eq!(all_frames.len(), 2);
        let exception = exception.unwrap();
        assert_eq!(exception.id, "System.FormatException");
        assert_eq!(exception.description, "Not a number");

        // A refused step says what to do instead, and can be followed by another.
        for _ in 0..2 {
            assert_eq!(
                session.step(StepAction::Over, Some(7)).await,
                Err(NO_STEP_FROM_EXCEPTION.into())
            );
        }
        assert_eq!(
            names(&sent.lock().unwrap())[5..],
            ["stackTrace", "exceptionInfo", "stepOut", "stepOut"]
        );
    }

    #[tokio::test]
    async fn an_exception_outside_the_script_goes_on() {
        let (session, _breakpoints, _events, sent) =
            exception_session(&["all"], |command, _| match command {
                "stackTrace" => Ok(json!({ "stackFrames": [{ "id": 1, "name": "Host.Run" }] })),
                "continue" => Ok(json!({})),
                _ => Err("unexpected"),
            })
            .await;
        let session = session.unwrap();
        assert!(matches!(
            session
                .handle_stopped(7, "exception".into(), None, None)
                .await,
            StoppedOutcome::AutoResumed
        ));
        assert_eq!(
            names(&sent.lock().unwrap())[5..],
            ["stackTrace", "continue"]
        );
    }

    #[tokio::test]
    async fn an_exception_the_adapter_cannot_describe_keeps_what_the_stop_said() {
        let (session, _breakpoints, _events, _sent) =
            exception_session(&["all"], |command, _| match command {
                "stackTrace" => Ok(library_above_script()),
                _ => Err("no information"),
            })
            .await;
        let known = DebugExceptionInfo::from_stopped(&json!({ "text": "It broke" }));
        assert_eq!(known.as_ref().unwrap().description, "It broke");
        let outcome = session
            .unwrap()
            .handle_stopped(7, "exception".into(), None, known.clone())
            .await;
        let StoppedOutcome::Paused {
            event: DebugEvent::Paused { exception, .. },
            ..
        } = outcome
        else {
            panic!("expected a pause");
        };
        assert_eq!(exception, known);
    }

    #[tokio::test]
    async fn a_slow_description_of_an_exception_is_not_an_aborted_evaluation() {
        let (session, _breakpoints, _events, _sent) =
            exception_session(&["all"], |command, _| match command {
                "stackTrace" => Ok(library_above_script()),
                "exceptionInfo" => Ok(json!({
                    "exceptionId": "CLR/System.FormatException", "description": "Not a number",
                })),
                _ => Err("unexpected"),
            })
            .await;
        // What C# does with a reply it takes for an aborted evaluation's.
        let mut session = session.unwrap();
        Arc::get_mut(&mut session).unwrap().watch_reply = Some(|session, _, _, _| {
            session.record_timeout();
            Err("aborted".into())
        });
        let outcome = session
            .handle_stopped(7, "exception".into(), None, None)
            .await;
        let StoppedOutcome::Paused {
            event: DebugEvent::Paused { exception, .. },
            ..
        } = outcome
        else {
            panic!("expected a pause");
        };
        assert_eq!(exception.unwrap().description, "Not a number");
        assert!(!session.timed_out.load(Ordering::SeqCst));
    }

    #[test]
    fn reads_what_adapters_say_about_an_exception() {
        // dncdbg, with inner exceptions.
        let mut inner = json!({ "fullTypeName": "System.IO.IOException", "message": "disk 9" });
        for depth in (0..9).rev() {
            inner = json!({
                "fullTypeName": "System.Exception",
                "message": format!("cause {depth}"),
                "innerException": [inner],
            });
        }
        let info = DebugExceptionInfo::from_response(&json!({
            "exceptionId": "CLR/System.InvalidOperationException",
            "description": "a longer text",
            "details": {
                "fullTypeName": "System.InvalidOperationException",
                "message": "No order",
                "innerException": [inner],
            },
        }))
        .unwrap();
        assert_eq!(info.id, "System.InvalidOperationException");
        assert_eq!(info.description, "No order");
        let details = info.details.unwrap();
        assert_eq!(details.lines().count(), MAX_EXCEPTION_CAUSES);
        assert!(details.starts_with("System.Exception: cause 0\n"));

        // CodeLLDB, for a signal and for a panic.
        let signal = DebugExceptionInfo::from_response(
            &json!({ "exceptionId": "Signal", "description": "signal SIGABRT" }),
        );
        assert_eq!(
            signal,
            Some(DebugExceptionInfo {
                id: "Signal".into(),
                description: "signal SIGABRT".into(),
                details: None,
            })
        );
        assert_eq!(
            DebugExceptionInfo::from_response(
                &json!({ "exceptionId": "Breakpoint", "description": "breakpoint 1.1" })
            ),
            None
        );
        assert_eq!(
            DebugExceptionInfo::from_stopped(&json!({ "text": "" })),
            None
        );
    }
}
