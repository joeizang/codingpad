//! Generic Debug Adapter Protocol (DAP) client and session plumbing.
//!
//! This module is intentionally language-agnostic so Python (debugpy), Rust
//! (LLDB), and TypeScript (Bun) can reuse it alongside C# (netcoredbg).
//! Language-specific adapter discovery and launch configuration live in their
//! own modules.

use crate::{kill_process_tree, KernelEvent};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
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

/// Language-agnostic launch description for starting a DAP debug adapter.
#[derive(Clone, Debug)]
pub struct DapAdapterLaunch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub adapter_id: String,
    pub launch_arguments: Value,
}

/// Events streamed from an active debug run to the desktop UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DebugEvent {
    /// Normal kernel output, dump, diagnostic, or run_finished notification.
    Kernel { event: KernelEvent },
    /// The debugger paused execution (location resolved via DAP `stackTrace`).
    Paused {
        #[serde(rename = "threadId")]
        thread_id: i64,
        line: Option<u32>,
        source: Option<String>,
        reason: String,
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

type PendingRequests = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// Low-level multiplexed DAP client over any `AsyncRead` / `AsyncWrite` transport.
pub(crate) struct DapClient {
    tx: mpsc::UnboundedSender<Value>,
    next_seq: AtomicU64,
    pending: PendingRequests,
    child: Arc<Mutex<Option<Child>>>,
    debuggee_pid: Arc<AtomicU32>,
}

impl DapClient {
    /// Spawn a DAP adapter subprocess communicating over stdio.
    pub(crate) fn spawn(
        program: &Path,
        args: &[String],
    ) -> Result<(Self, mpsc::UnboundedReceiver<Value>), String> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x08000000 | 0x00000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        let mut child = command.spawn().map_err(|error| {
            format!(
                "Could not start debug adapter {}: {error}",
                program.display()
            )
        })?;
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
        Ok(Self::from_streams(stdout, stdin, Some(child)))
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

        tokio::spawn(async move {
            while let Some(message) = write_rx.recv().await {
                if write_dap_message(&mut writer, &message).await.is_err() {
                    break;
                }
            }
        });

        let pending_reader = Arc::clone(&pending);
        let write_tx_reader = write_tx.clone();
        let pid_reader = Arc::clone(&debuggee_pid);
        tokio::spawn(async move {
            let mut buffered = BufReader::new(reader);
            while let Ok(Some(message)) = read_dap_message(&mut buffered).await {
                match message.get("type").and_then(Value::as_str) {
                    Some("response") => {
                        if let Some(request_seq) =
                            message.get("request_seq").and_then(Value::as_u64)
                        {
                            if let Some(sender) = pending_reader.lock().await.remove(&request_seq) {
                                let result = parse_dap_response(&message);
                                let _ = sender.send(result);
                            }
                        }
                    }
                    Some("event") => {
                        if message.get("event").and_then(Value::as_str) == Some("process") {
                            if let Some(pid) = message
                                .pointer("/body/systemProcessId")
                                .and_then(Value::as_u64)
                                .and_then(|value| u32::try_from(value).ok())
                            {
                                pid_reader.store(pid, Ordering::SeqCst);
                            }
                        }
                        let _ = event_tx.send(message);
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
            for (_, sender) in remaining.drain() {
                let _ = sender.send(Err("Debug adapter disconnected".into()));
            }
        });

        let client = Self {
            tx: write_tx,
            next_seq: AtomicU64::new(1),
            pending,
            child: Arc::new(Mutex::new(child)),
            debuggee_pid,
        };
        (client, event_rx)
    }

    /// Send a DAP request and return the oneshot receiver for its response.
    pub(crate) async fn send_request(
        &self,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<oneshot::Receiver<Result<Value, String>>, String> {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(seq, tx);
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
        match timeout(DAP_REQUEST_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(format!("Debug adapter closed while handling '{command}'")),
            Err(_) => Err(format!("Debug adapter timed out handling '{command}'")),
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
            })),
        )
        .await
    }

    pub(crate) async fn set_breakpoints(
        &self,
        source_path: &str,
        lines: &[u32],
    ) -> Result<Value, String> {
        let breakpoints: Vec<Value> = lines.iter().map(|line| json!({ "line": line })).collect();
        self.request(
            "setBreakpoints",
            Some(json!({
                "source": { "path": source_path },
                "breakpoints": breakpoints,
            })),
        )
        .await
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
        self.request("continue", Some(json!({ "threadId": thread_id })))
            .await
    }

    pub(crate) async fn disconnect(&self, terminate_debuggee: bool) -> Result<Value, String> {
        let rx = self
            .send_request(
                "disconnect",
                Some(json!({ "terminateDebuggee": terminate_debuggee })),
            )
            .await?;
        match timeout(DAP_DISCONNECT_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            _ => Ok(Value::Null),
        }
    }

    /// Wait briefly for a clean exit (after target EOF), then force-terminate if needed.
    pub(crate) async fn shutdown_graceful(&self) {
        let exited = {
            let mut guard = self.child.lock().await;
            if let Some(child) = guard.as_mut() {
                let done = timeout(DAP_GRACEFUL_EXIT_TIMEOUT, child.wait())
                    .await
                    .is_ok();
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
            self.terminate().await;
        }
    }

    /// Forcefully end the adapter and debuggee without hanging or leaking processes.
    pub(crate) async fn terminate(&self) {
        let _ = self.disconnect(true).await;
        let pid = self.debuggee_pid.swap(0, Ordering::SeqCst);
        if pid != 0 {
            kill_pid(pid);
        }
        let child = self.child.lock().await.take();
        if let Some(mut child) = child {
            kill_process_tree(&mut child);
            let _ = timeout(Duration::from_millis(500), child.wait()).await;
        }
    }

    /// Synchronous best-effort teardown for `Drop` paths so neither the adapter
    /// nor the debuggee can be orphaned if a session is dropped without awaiting.
    pub(crate) fn terminate_sync(&self) {
        let pid = self.debuggee_pid.swap(0, Ordering::SeqCst);
        if pid != 0 {
            kill_pid(pid);
        }
        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(mut child) = guard.take() {
                kill_process_tree(&mut child);
            }
        }
    }
}

impl Drop for DapClient {
    fn drop(&mut self) {
        self.terminate_sync();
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

/// Shared breakpoint state between `Supervisor::debug_set_breakpoints` and an
/// initializing or active `DapSession`. Queues toggles made during startup so
/// the latest set is applied before `configurationDone` without losing edits.
pub(crate) struct BreakpointState {
    inner: Mutex<BreakpointInner>,
    apply_lock: Mutex<()>,
}

struct BreakpointInner {
    latest: Vec<u32>,
    version: u64,
    applied_version: Option<u64>,
    session: Option<Arc<DapSession>>,
}

impl BreakpointState {
    pub(crate) fn new(initial: &[u32]) -> Self {
        Self {
            inner: Mutex::new(BreakpointInner {
                latest: initial.to_vec(),
                version: 0,
                applied_version: None,
                session: None,
            }),
            apply_lock: Mutex::new(()),
        }
    }

    /// Record the latest requested breakpoints and apply immediately if the
    /// DAP session has finished startup; otherwise they remain queued until
    /// `apply_before_configuration_done` / `attach_session`.
    pub(crate) async fn update(&self, lines: &[u32]) -> Result<(), String> {
        let session = {
            let mut inner = self.inner.lock().await;
            inner.latest = lines.to_vec();
            inner.version = inner.version.wrapping_add(1);
            inner.session.clone()
        };
        if let Some(session) = session {
            self.flush(&session).await?;
        }
        Ok(())
    }

    /// Apply the latest queued breakpoints right after `initialized` and before
    /// `configurationDone`, looping if newer toggles arrive while sending.
    pub(crate) async fn apply_before_configuration_done(
        &self,
        client: &DapClient,
        source_path: &str,
    ) -> Result<(), String> {
        let _apply = self.apply_lock.lock().await;
        loop {
            let (lines, version) = {
                let inner = self.inner.lock().await;
                (inner.latest.clone(), inner.version)
            };
            client.set_breakpoints(source_path, &lines).await?;
            let mut inner = self.inner.lock().await;
            inner.applied_version = Some(version);
            if inner.version == version {
                return Ok(());
            }
        }
    }

    /// Mark the DAP session as ready and flush any toggles that arrived while
    /// `configurationDone` / `launch` was completing.
    pub(crate) async fn attach_session(&self, session: Arc<DapSession>) -> Result<(), String> {
        let needs_flush = {
            let mut inner = self.inner.lock().await;
            inner.session = Some(Arc::clone(&session));
            inner.applied_version != Some(inner.version)
        };
        if needs_flush {
            self.flush(&session).await?;
        }
        Ok(())
    }

    pub(crate) async fn session(&self) -> Option<Arc<DapSession>> {
        self.inner.lock().await.session.clone()
    }

    async fn flush(&self, session: &DapSession) -> Result<(), String> {
        let _apply = self.apply_lock.lock().await;
        loop {
            let (lines, version) = {
                let inner = self.inner.lock().await;
                if inner.applied_version == Some(inner.version) {
                    return Ok(());
                }
                (inner.latest.clone(), inner.version)
            };
            session.set_breakpoints(&lines).await?;
            let mut inner = self.inner.lock().await;
            inner.applied_version = Some(version);
            if inner.version == version {
                return Ok(());
            }
        }
    }
}

/// Active DAP session managing one debug run's adapter lifecycle and controls.
pub(crate) struct DapSession {
    client: DapClient,
    source_path: String,
    paused_thread: Mutex<Option<i64>>,
}

impl DapSession {
    /// Spawn the adapter and complete the standard DAP startup handshake:
    /// `initialize` -> `launch` -> wait for `initialized` -> `setBreakpoints` -> `configurationDone`.
    pub(crate) async fn start(
        launch: DapAdapterLaunch,
        source_path: String,
        breakpoints: &BreakpointState,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<(Self, Vec<Value>, mpsc::UnboundedReceiver<Value>), String> {
        let (client, events) = DapClient::spawn(&launch.program, &launch.args)?;
        Self::handshake(
            client,
            events,
            &launch.adapter_id,
            launch.launch_arguments,
            source_path,
            breakpoints,
            stop,
        )
        .await
    }

    pub(crate) async fn handshake(
        client: DapClient,
        mut events: mpsc::UnboundedReceiver<Value>,
        adapter_id: &str,
        launch_arguments: Value,
        source_path: String,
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
        if let Err(error) = init_result {
            client.terminate().await;
            return Err(format!("Could not initialize debug adapter: {error}"));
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
                        Ok(Ok(_)) => launch_done = true,
                        Ok(Err(error)) => {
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
                    .apply_before_configuration_done(&client, &source_path)
                    .await?;
                client.configuration_done().await?;
                if !launch_done {
                    match timeout(DAP_REQUEST_TIMEOUT, launch_rx).await {
                        Ok(Ok(Ok(_))) => {}
                        Ok(Ok(Err(error))) => return Err(format!("Debug adapter failed to launch target: {error}")),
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
                paused_thread: Mutex::new(None),
            },
            buffered_events,
            events,
        ))
    }

    pub(crate) async fn set_paused_thread(&self, thread_id: Option<i64>) {
        *self.paused_thread.lock().await = thread_id;
    }

    /// Resolve the paused line and source path for a `stopped` event via DAP `stackTrace`.
    pub(crate) async fn resolve_paused_location(
        &self,
        thread_id: i64,
    ) -> (Option<u32>, Option<String>) {
        let Ok(body) = self.client.stack_trace(thread_id, 0, 20).await else {
            return (None, None);
        };
        select_script_frame(&body, &self.source_path)
    }

    pub(crate) async fn continue_execution(&self, thread_id: Option<i64>) -> Result<(), String> {
        let target = match thread_id {
            Some(id) => id,
            None => self
                .paused_thread
                .lock()
                .await
                .ok_or_else(|| "The debugger is not currently paused.".to_owned())?,
        };
        self.client.continue_execution(target).await?;
        Ok(())
    }

    pub(crate) async fn set_breakpoints(&self, lines: &[u32]) -> Result<Value, String> {
        self.client.set_breakpoints(&self.source_path, lines).await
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

fn select_script_frame(
    stack_trace_body: &Value,
    expected_source: &str,
) -> (Option<u32>, Option<String>) {
    let Some(frames) = stack_trace_body
        .get("stackFrames")
        .and_then(Value::as_array)
    else {
        return (None, None);
    };
    let matching = frames.iter().find(|frame| {
        frame
            .pointer("/source/path")
            .and_then(Value::as_str)
            .is_some_and(|path| paths_match(path, expected_source))
    });
    let chosen = matching.or_else(|| {
        frames
            .iter()
            .find(|frame| frame.get("line").and_then(Value::as_u64).unwrap_or(0) > 0)
    });
    let Some(frame) = chosen else {
        return (None, None);
    };
    let line = frame
        .get("line")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0);
    let source = frame
        .pointer("/source/path")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    (line, source)
}

fn paths_match(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.replace('/', "\\")
            .eq_ignore_ascii_case(&right.replace('/', "\\"))
    } else {
        left == right
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                                        {"id": 1, "name": "Kernel.Run", "line": 99, "source": {"path": "/internal/Program.cs"}},
                                        {"id": 2, "name": "Script.<Main>", "line": 4, "source": {"path": "/work/demo.cs"}}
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
        let breakpoints = BreakpointState::new(&[4]);
        let (session, buffered, mut events) = DapSession::handshake(
            client,
            events,
            "mock",
            json!({"program": "test"}),
            "/work/demo.cs".into(),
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
        session.set_paused_thread(Some(thread_id)).await;

        let (line, source) = session.resolve_paused_location(thread_id).await;
        assert_eq!(line, Some(4));
        assert_eq!(source.as_deref(), Some("/work/demo.cs"));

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
            bp_updater.update(&[3]).await.unwrap();
            bp_updater.update(&[7, 12]).await.unwrap();
            let _ = release_init_tx.send(());
        });

        let (_session, _buffered, _events) = DapSession::handshake(
            client,
            events,
            "mock",
            json!({"program": "test"}),
            "/work/demo.cs".into(),
            &breakpoints,
            &mut stop_rx,
        )
        .await
        .unwrap();

        update_task.await.unwrap();
        let seen = server_task.await.unwrap();
        assert_eq!(seen, vec![vec![7, 12]]);
    }
}
