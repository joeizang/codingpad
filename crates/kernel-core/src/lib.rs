//! Desktop-independent supervisor for one warm kernel process per script.
pub mod crash;
mod csharp;
mod csharp_debug_eval;
pub mod dap;
pub mod data_context;
pub mod databases;
mod debug_connect;
mod dump;
pub mod export;
pub mod html;
pub mod installer;
pub mod lsp;
mod packages;
mod python;
mod python_debug_eval;
mod roslyn;
mod rust;
pub mod samples;
pub mod secrets;
pub mod shadow;
pub mod store;
pub mod text;
pub mod toolchains;
mod ts7;
mod typescript;
mod typescript_debug_eval;
pub mod updates;
#[cfg(windows)]
mod windows_job;

pub use csharp::{resolve_csharp_debug_adapter, CsharpDebugAdapter};
pub use dap::{DebugBreakpoint, DebugEvent, DebugExceptionInfo, DebugStackFrame};
pub use python::resolve_python_debug_adapter;
pub use rust::resolve_rust_debug_adapter;

use packages::Packages;
use secrets::{SecretSnapshot, SecretStore};

/// Names the script lexically passes to `secret(...)`/`Secret(...)`.
/// `Some(names)` means read only those; `None` means a dynamic call or an
/// ambiguous use, so every non-connection secret must be available.
fn referenced_secret_names(source: &str) -> Option<Vec<String>> {
    // Imports (including inline/dynamic imports) can call secret() in unseen modules.
    // A conservative substring check may fetch extra names, but cannot omit them.
    let lower = source.to_ascii_lowercase();
    if lower.contains("import") {
        return None;
    }
    if !lower.contains("secret") {
        return Some(Vec::new());
    }
    let bytes = source.as_bytes();
    let mut names = Vec::new();
    let mut index = 0;
    while index + 6 <= bytes.len() {
        if !bytes[index..index + 6].eq_ignore_ascii_case(b"secret") {
            index += 1;
            continue;
        }
        index += 6;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if bytes.get(index) != Some(&b'(') {
            // `s = secret`, a non-call reference, etc.
            return None;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let quote = bytes
            .get(index)
            .copied()
            .filter(|byte| *byte == b'"' || *byte == b'\'')?;
        index += 1;
        let mut value = Vec::new();
        let mut closed = false;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b'\\' {
                // Escapes make the runtime name unknowable; fetch every name.
                return None;
            }
            if byte == quote {
                closed = true;
                index += 1;
                break;
            }
            value.push(byte);
            index += 1;
        }
        if !closed {
            return None;
        }
        let mut lookahead = index;
        while lookahead < bytes.len() && bytes[lookahead].is_ascii_whitespace() {
            lookahead += 1;
        }
        if bytes.get(lookahead) != Some(&b')') {
            // `secret('db-' + env)` or `secret('tok' 'en')`.
            return None;
        }
        let Ok(value) = String::from_utf8(value) else {
            return None;
        };
        if !value.is_empty() && !names.contains(&value) {
            names.push(value);
        }
        index = lookahead + 1;
    }
    if names.is_empty() {
        None
    } else {
        Some(names)
    }
}

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines},
    net::{
        tcp::{OwnedReadHalf, OwnedWriteHalf},
        TcpListener, TcpStream,
    },
    process::{Child, ChildStdin, Command},
    sync::{watch, Mutex, OnceCell, OwnedMutexGuard},
};

/// Canonicalize a script path into one consistent string shared by the host,
/// DAP `setBreakpoints`, Roslyn compilation/PDBs, and runtime error frames.
/// On Windows this expands 8.3 short components (such as `RUNNER~1`) and strips
/// the `\\?\` extended-length prefix for both existing files and non-existent
/// paths whose parent directory exists (e.g. a scratch temp dir).
pub fn canonical_script_path(path: &Path) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(path)
        .map_err(|error| format!("Could not resolve script path {}: {error}", path.display()))?;
    let mut existing = absolute.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(existing) {
            let mut resolved = strip_windows_verbatim(canonical);
            for component in tail.into_iter().rev() {
                resolved.push(component);
            }
            return Ok(resolved);
        }
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                existing = parent;
            }
            _ => return Ok(strip_windows_verbatim(absolute)),
        }
    }
}

/// The canonical path of a saved script, or `None` for an unsaved one.
fn canonical_saved_path(path: Option<&str>) -> Result<Option<String>, String> {
    path.filter(|saved| !saved.trim().is_empty())
        .map(|saved| {
            canonical_script_path(Path::new(saved)).map(|path| path.to_string_lossy().into_owned())
        })
        .transpose()
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn kill_process_tree(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // The child was started in its own process group, so this also stops
        // its descendants.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.start_kill();
}

/// How long an accepted connection has to present the token. Generous, so a
/// loaded machine never loses the kernel, and bounded, so a silent stranger's
/// socket is closed.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Connections still owing a token. Accepting pauses at this many until one
/// finishes, so strangers can't pile up sockets.
const MAX_HANDSHAKES: usize = 32;

/// Accept connections until one presents the token. Each connection is read on
/// its own task, so a silent stranger cannot hold up the kernel, and the kernel
/// is never dropped for being slow to send the token on a loaded machine.
///
/// Not cancel-safe: dropping the future closes connections it already accepted,
/// so pin it once and keep polling it. The caller bounds the wait.
async fn accept_kernel(listener: &TcpListener, token: &[u8; 32]) -> std::io::Result<TcpStream> {
    accept_kernel_within(listener, token, HANDSHAKE_TIMEOUT).await
}

async fn accept_kernel_within(
    listener: &TcpListener,
    token: &[u8; 32],
    handshake_timeout: std::time::Duration,
) -> std::io::Result<TcpStream> {
    let mut handshakes = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if handshakes.len() < MAX_HANDSHAKES => {
                let (mut stream, _) = accepted?;
                let token = *token;
                handshakes.spawn(async move {
                    let mut received = [0u8; 32];
                    tokio::time::timeout(handshake_timeout, stream.read_exact(&mut received))
                        .await
                        .ok()?
                        .ok()?;
                    (received == token).then_some(stream)
                });
            }
            Some(handshake) = handshakes.join_next() => {
                if let Ok(Some(stream)) = handshake {
                    return Ok(stream);
                }
            }
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

/// Process one raw DAP event from the debug adapter. Returns `true` if Stop fired
/// while resolving the paused stack frame.
async fn handle_dap_event(
    session: &dap::DapSession,
    message: Value,
    breakpoints: &dap::BreakpointState,
    condition_failure: &mut Option<dap::ConditionFailure>,
    emit: &mut (impl FnMut(DebugEvent) + Send),
    stop: &mut watch::Receiver<bool>,
) -> bool {
    let event = message
        .get("event")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let body = message.get("body").cloned().unwrap_or(Value::Null);
    let thread_id = body["threadId"].as_i64();
    let checked = if let Some(thread_id) = thread_id.filter(|_| event == "stopped") {
        tokio::select! {
            biased;
            _ = stop.changed() => return true,
            result = breakpoints.check_conditions_on_stop(session, thread_id, &body) => result,
        }
    } else {
        dap::HostConditionStop::default()
    };
    if session.broken().borrow().is_some() {
        return false;
    }
    let condition_failed = !checked.errors.is_empty();
    if !checked.resumed || condition_failed {
        emit(DebugEvent::Dap {
            event: event.clone(),
            body: body.clone(),
        });
    }
    for error in checked.errors {
        emit(error);
    }
    if let Some(text) = checked.note {
        emit_dap_note(emit, text);
    }
    if checked.resumed {
        return false;
    }
    match event.as_str() {
        "breakpoint" => {
            let error = tokio::select! {
                biased;
                _ = stop.changed() => return true,
                error = breakpoints.breakpoint_changed(&body) => error,
            };
            if let Some((failure, error)) = error {
                *condition_failure = Some(failure);
                emit(error);
            }
        }
        "stopped" => {
            let condition_stop = condition_failure.take().map(|failure| dap::ConditionStop {
                breakpoints,
                failure,
                hit_ids: body.get("hitBreakpointIds"),
            });
            if let Some(thread_id) = thread_id {
                // Only CodeLLDB reports what it breaks on as a breakpoint.
                let panicked = session.debugs_native_code()
                    && tokio::select! {
                        biased;
                        _ = stop.changed() => return true,
                        hit = breakpoints.hit_exception(&body) => hit,
                    };
                let exception = if panicked {
                    let announced = session.take_announced_exception().await;
                    Some(announced.unwrap_or_else(rust::unannounced_panic))
                } else if body["reason"] == "exception" {
                    DebugExceptionInfo::from_stopped(&body)
                } else {
                    None
                };
                let reason = if checked.interrupted_step {
                    "breakpointConditionError"
                } else if panicked {
                    "exception"
                } else {
                    body["reason"].as_str().unwrap_or("pause")
                }
                .to_owned();
                let outcome = tokio::select! {
                    biased;
                    _ = stop.changed() => return true,
                    outcome = session.handle_stopped(thread_id, reason, condition_stop, exception) => outcome,
                };
                let (note, paused) = match outcome {
                    dap::StoppedOutcome::Paused { event, note } => (note, Some(event)),
                    dap::StoppedOutcome::ResumedAfterConditionError => (
                        Some("Resumed after disabling a breakpoint with a condition error".into()),
                        None,
                    ),
                    dap::StoppedOutcome::AutoResumed => (None, None),
                };
                // A signal can come from code the user never sees, so say which.
                let signal = body["description"]
                    .as_str()
                    .filter(|_| session.debugs_native_code() && body["reason"] == "exception")
                    .filter(|_| paused.is_some())
                    .map(|signal| format!("The script received {signal}"));
                for text in note.into_iter().chain(signal) {
                    emit_dap_note(emit, text);
                }
                if let Some(event) = paused {
                    emit(event);
                }
            }
        }
        "continued" => {
            *condition_failure = None;
            let thread_id = body.get("threadId").and_then(Value::as_i64);
            session.handle_continued().await;
            emit(DebugEvent::Continued { thread_id });
        }
        "terminated" | "exited" => {
            *condition_failure = None;
            session.handle_terminated().await;
        }
        _ => {}
    }
    false
}

fn emit_dap_note(emit: &mut impl FnMut(DebugEvent), text: String) {
    emit(DebugEvent::Kernel {
        event: KernelEvent {
            method: "stream".into(),
            params: json!({
                "runId": 1,
                "stream": "stderr",
                "text": format!("{text}\n"),
            }),
        },
    });
}

// Write bytes explicitly: Windows piped stdout may use an ANSI code page.
const PYTHON_EXECUTABLE_PROBE: &str =
    "import sys; sys.stdout.buffer.write(sys.executable.encode('utf-8'))";

const KERNEL: &str = include_str!("../../../kernels/python/kernel.py");
pub(crate) const RUNTIME: &str = include_str!("../../../runtimes/python/codingpad/__init__.py");

const PYTHON_DEBUG_RUNTIME: &str = include_str!("../../../runtimes/python/codingpad/_debug.py");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Python,
    Csharp,
    Typescript,
    Rust,
}

impl Language {
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension {
            "py" => Some(Self::Python),
            "cs" => Some(Self::Csharp),
            "ts" => Some(Self::Typescript),
            "rs" => Some(Self::Rust),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Python => "Python",
            Self::Csharp => "C#",
            Self::Typescript => "TypeScript",
            Self::Rust => "Rust",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Python => "py",
            Self::Csharp => "cs",
            Self::Typescript => "ts",
            Self::Rust => "rs",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelEvent {
    pub method: String,
    pub params: Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RunResult {
    pub ok: bool,
    #[serde(default)]
    pub stopped: bool,
    #[serde(default, rename = "cacheCleared")]
    pub cache_cleared: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExpandResult {
    pub node: Value,
}

/// Generated models and connection details for one run. The connection may
/// contain a vault password and is never written to disk.
#[derive(Clone, Debug)]
pub struct DataContextRun {
    pub source: String,
    pub connection: crate::data_context::ConnectionInfo,
}

#[derive(Serialize)]
struct RunConnection {
    settings: databases::Connection,
    password: Option<String>,
}

/// The connection named by a script's `codingpad:` header, if any.
pub fn attached_connection(source: &str) -> Option<String> {
    store::parse_header(source)?
        .settings
        .get("connection")
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// How long schema discovery may take before a run starts without models.
const DATA_CONTEXT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Build the typed models and connection details for a script's header
/// connection. Kernels receive the result as their `db` client; a failure is
/// reported as a message and the script still runs without models.
pub async fn attached_data_context(
    sql: &databases::SqlManager,
    source: &str,
    language: Language,
) -> (Option<DataContextRun>, Option<String>) {
    if matches!(language, Language::Typescript | Language::Rust) {
        return (None, None);
    }
    let Some(name) = attached_connection(source) else {
        return (None, None);
    };
    let generated = tokio::time::timeout(DATA_CONTEXT_TIMEOUT, sql.data_context(&name)).await;
    match generated {
        Ok(Ok(generated)) => {
            let source = match language {
                Language::Python => generated.python,
                Language::Csharp => generated.csharp,
                Language::Typescript | Language::Rust => return (None, None),
            };
            (
                Some(DataContextRun {
                    source,
                    connection: generated.connection,
                }),
                None,
            )
        }
        Ok(Err(error)) => (None, Some(format!("Data context unavailable: {error}"))),
        Err(_) => (
            None,
            Some(format!(
                "Data context unavailable: schema discovery timed out after {} seconds.",
                DATA_CONTEXT_TIMEOUT.as_secs()
            )),
        ),
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ResultsSource {
    #[default]
    Warm,
    Debug,
    Rust,
}

#[derive(Default)]
struct SlotState {
    kernel: Option<Kernel>,
    debug_kernel: Option<DebugKernel>,
    rust_dumps: Option<rust::Dumps>,
    results_source: ResultsSource,
}

struct Slot {
    state: Mutex<SlotState>,
    closed: watch::Sender<bool>,
    stop: watch::Sender<u64>,
    rust_project: OnceCell<shadow::ShadowProject>,
}

impl Slot {
    fn new() -> Self {
        Self {
            state: Mutex::default(),
            closed: watch::channel(false).0,
            stop: watch::channel(0).0,
            rust_project: OnceCell::new(),
        }
    }
}

type SharedSlot = Arc<Slot>;

struct ActiveDebug {
    language: Language,
    stop: watch::Sender<bool>,
    done: Arc<Mutex<()>>,
    breakpoints: Arc<dap::BreakpointState>,
}

impl ActiveDebug {
    fn new(
        language: Language,
        initial_breakpoints: &[DebugBreakpoint],
        exception_filters: &[String],
    ) -> Self {
        Self {
            language,
            stop: watch::channel(false).0,
            done: Arc::new(Mutex::new(())),
            breakpoints: Arc::new(
                dap::BreakpointState::new(initial_breakpoints).with_exceptions(exception_filters),
            ),
        }
    }
}

/// The debug adapter for one language, found when the session is reserved.
enum DebugAdapter {
    /// For a language whose scripts run in a kernel.
    Kernel(KernelDebugAdapter),
    /// The CodeLLDB executable.
    Rust(PathBuf),
}

enum KernelDebugAdapter {
    Csharp(CsharpDebugAdapter),
    /// The debugpy package.
    Python(PathBuf),
    /// Bun runs CodingPad's own bridge.
    Typescript,
}

impl From<KernelDebugAdapter> for DebugAdapter {
    fn from(adapter: KernelDebugAdapter) -> Self {
        Self::Kernel(adapter)
    }
}

/// An adapter and the kernel it will start, ready to launch.
enum DebugTarget<'a> {
    Csharp(&'a CsharpDebugAdapter, csharp::PreparedLaunch),
    Python(&'a Path, PythonLaunch),
    Typescript(typescript::DebugLaunch),
}

impl DebugTarget<'_> {
    fn launch(
        &self,
        source_path: &str,
        port: u16,
        token_hex: &str,
        cwd: &Path,
    ) -> dap::DapAdapterLaunch {
        match self {
            Self::Csharp(adapter, prepared) => {
                csharp::debug_launch((*adapter).clone(), prepared, port, token_hex, cwd)
            }
            Self::Python(debugpy, launch) => {
                python::debug_launch(debugpy, launch, source_path, port, token_hex, cwd)
            }
            // A run's working directory is the kernel's own, not the app's.
            Self::Typescript(launch) => launch.adapter(source_path, port, token_hex),
        }
    }

    fn source(
        &self,
        language: Language,
        source: &str,
        path: Option<&str>,
    ) -> Result<DebugSource, String> {
        let Self::Typescript(launch) = self else {
            return DebugSource::resolve(language, source, path);
        };
        // Bun reports the script under its real path.
        let saved = canonical_saved_path(path)?;
        let unsaved = match saved {
            Some(_) => None,
            None => Some(launch.unsaved_path()?.to_string_lossy().into_owned()),
        };
        Ok(DebugSource {
            dap_path: saved.clone().or(unsaved.clone()).unwrap_or_default(),
            path: saved,
            source_path: unsaved,
            scratch_dir: None,
        })
    }

    /// What must outlive the kernel's process: its own files, and the packages
    /// that a script can still load from while its results are expanded.
    fn into_files(self) -> (Arc<TempDir>, Option<Arc<typescript::Project>>) {
        match self {
            Self::Csharp(_, prepared) => (prepared.files, None),
            Self::Python(_, launch) => (launch.files, None),
            Self::Typescript(launch) => (launch.files, Some(launch.run.project)),
        }
    }
}

/// Where a debugged script lives. The adapter's breakpoints and the kernel's
/// compiled code must name it identically, including on Windows, where a path
/// can have a short 8.3 form.
struct DebugSource {
    dap_path: String,
    /// The run request's `path` and `source_path`. Script frames are reported
    /// under `path`, if there is one, since `dap_path` can be a temporary copy.
    path: Option<String>,
    source_path: Option<String>,
    scratch_dir: Option<TempDir>,
}

impl DebugSource {
    fn resolve(language: Language, source: &str, path: Option<&str>) -> Result<Self, String> {
        let saved = canonical_saved_path(path)?;
        let is_python = language == Language::Python;
        if let Some(saved) = saved
            .as_ref()
            .filter(|saved| !is_python || python::is_saved(Path::new(saved), source))
        {
            return Ok(Self {
                dap_path: saved.clone(),
                path: Some(saved.clone()),
                source_path: is_python.then(|| saved.clone()),
                scratch_dir: None,
            });
        }
        let scratch_dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let scratch = canonical_script_path(
            &scratch_dir
                .path()
                .join(format!("script.{}", language.extension())),
        )?
        .to_string_lossy()
        .into_owned();
        if is_python {
            // See `python::is_saved` for why debugpy needs a real file.
            std::fs::write(&scratch, source)
                .map_err(|error| format!("Could not write the script to debug: {error}"))?;
        }
        Ok(Self {
            dap_path: scratch.clone(),
            path: saved,
            source_path: Some(scratch),
            scratch_dir: Some(scratch_dir),
        })
    }
}

/// Reservation for an in-flight debug session.
///
/// Registering the reservation before slow pre-launch work (such as data-context
/// schema discovery) ensures breakpoint toggles arriving during preparation are
/// queued into the session's `BreakpointState` and duplicate launches are
/// rejected. Dropping the reservation automatically removes it from the
/// supervisor and unblocks any waiting `stop`/`reset`/`close`/`shutdown`.
pub struct DebugReservation {
    sessions: Arc<StdMutex<HashMap<String, Arc<ActiveDebug>>>>,
    script_id: String,
    active: Arc<ActiveDebug>,
    adapter: DebugAdapter,
    // Dropped after `Drop::drop` removes the map entry so waiters on `done`
    // observe the slot as already free.
    _done: OwnedMutexGuard<()>,
}

impl DebugReservation {
    /// Wait until `stop`, `reset`, `close`, or `shutdown` cancels this
    /// reserved debug session.
    pub async fn cancelled(&self) {
        let mut rx = self.active.stop.subscribe();
        let _ = rx.wait_for(|&stopped| stopped).await;
    }

    /// Whether cancellation has already been requested for this reservation.
    pub fn is_stopped(&self) -> bool {
        *self.active.stop.borrow()
    }

    /// Run an async pre-launch step while holding this reservation, returning
    /// `None` immediately if the session is stopped, reset, closed, or shut down.
    pub async fn prepare<F, T>(&self, future: F) -> Option<T>
    where
        F: std::future::Future<Output = T>,
    {
        if self.is_stopped() {
            return None;
        }
        tokio::select! {
            biased;
            _ = self.cancelled() => None,
            output = future => Some(output),
        }
    }
}

impl Drop for DebugReservation {
    fn drop(&mut self) {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if sessions
            .get(&self.script_id)
            .is_some_and(|current| Arc::ptr_eq(current, &self.active))
        {
            sessions.remove(&self.script_id);
        }
    }
}

struct PreparedRunInputs {
    secrets: SecretSnapshot,
    connection: Option<RunConnection>,
    data: Option<Value>,
}

impl PreparedRunInputs {
    fn into_params(
        self,
        source: &str,
        path: Option<&str>,
        source_path: Option<&str>,
        eager: bool,
        final_expression: Option<typescript::FinalExpression>,
        sql_server_driver: Option<PathBuf>,
    ) -> Value {
        let mut params = json!({
            "source": source,
            "path": path,
            "secrets": self.secrets.values,
            "secret_errors": self.secrets.errors,
            "connection": self.connection,
            "data": self.data,
            "eager": eager,
            "final_expression": final_expression,
            "sql_server_driver": sql_server_driver,
        });
        if let Some(source_path) = source_path {
            params["source_path"] = json!(source_path);
        }
        params
    }
}

enum PrepareOutcome<T> {
    Ready(T),
    Stopped,
    Closed,
}

enum CancelKind {
    Closed,
    Stopped,
}

struct RunCancel<'a> {
    closed: &'a mut watch::Receiver<bool>,
    run_stop: Option<&'a mut watch::Receiver<u64>>,
    debug_stop: Option<&'a mut watch::Receiver<bool>>,
}

impl RunCancel<'_> {
    async fn cancelled(&mut self) -> CancelKind {
        tokio::select! {
            biased;
            _ = self.closed.changed() => CancelKind::Closed,
            _ = async {
                match self.run_stop.as_mut() {
                    Some(stop) => {
                        let _ = stop.changed().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => CancelKind::Stopped,
            _ = async {
                match self.debug_stop.as_mut() {
                    Some(stop) => {
                        let _ = stop.changed().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => CancelKind::Stopped,
        }
    }
}

pub struct Supervisor {
    uv: PathBuf,
    dotnet: Option<PathBuf>,
    bun: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    resource_dir: Option<PathBuf>,
    kernels: Mutex<HashMap<String, SharedSlot>>,
    debug_sessions: Arc<StdMutex<HashMap<String, Arc<ActiveDebug>>>>,
    shadow_projects: Arc<shadow::ShadowProjects>,
    csharp: OnceCell<csharp::Installation>,
    rust_cache: OnceCell<TempDir>,
    rust_cache_data: Option<PathBuf>,
    secrets: Option<Arc<SecretStore>>,
    connections: Option<Arc<databases::ConnectionStore>>,
    eager_dumps: bool,
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::with_uv(find_uv())
    }
}

// Desktop launchers (especially Finder) often provide only the system PATH.
fn uv_search_dirs(
    path: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    macos: bool,
) -> Vec<PathBuf> {
    let mut directories: Vec<_> = path
        .as_ref()
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default();
    if let Some(home) = home {
        for directory in [".local/bin", ".cargo/bin"] {
            directories.push(PathBuf::from(&home).join(directory));
        }
    }
    if macos {
        directories.extend([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]);
    }
    directories
}

pub(crate) fn find_uv() -> PathBuf {
    let name = if cfg!(windows) { "uv.exe" } else { "uv" };
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    uv_search_dirs(std::env::var_os("PATH"), home, cfg!(target_os = "macos"))
        .into_iter()
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

impl Supervisor {
    pub fn with_uv(uv: PathBuf) -> Self {
        Self {
            uv,
            dotnet: None,
            bun: None,
            data_dir: None,
            resource_dir: None,
            kernels: Mutex::new(HashMap::new()),
            debug_sessions: Arc::default(),
            shadow_projects: Arc::default(),
            csharp: OnceCell::new(),
            rust_cache: OnceCell::new(),
            rust_cache_data: None,
            secrets: None,
            connections: None,
            eager_dumps: false,
        }
    }

    /// Pin C# execution to one `dotnet` host, as the installer acceptance test
    /// does when the user's own SDK must not be used.
    pub fn with_dotnet(dotnet: PathBuf) -> Self {
        Self {
            uv: find_uv(),
            dotnet: Some(dotnet),
            bun: None,
            data_dir: None,
            resource_dir: None,
            kernels: Mutex::new(HashMap::new()),
            debug_sessions: Arc::default(),
            shadow_projects: Arc::default(),
            csharp: OnceCell::new(),
            rust_cache: OnceCell::new(),
            rust_cache_data: None,
            secrets: None,
            connections: None,
            eager_dumps: false,
        }
    }

    /// Pin TypeScript execution to one Bun, as the installer acceptance test
    /// does when the user's own Bun must not be used.
    pub fn with_bun(bun: PathBuf) -> Self {
        Self {
            shadow_projects: Arc::new(shadow::ShadowProjects::with_bun(bun.clone())),
            bun: Some(bun),
            ..Self::default()
        }
    }

    /// Resolve the private install through an explicit data folder, without a
    /// user Bun. Tests use this to exercise the real start path deterministically.
    #[cfg(test)]
    fn with_private_bun(data_dir: PathBuf, bun: PathBuf) -> Self {
        Self {
            data_dir: Some(data_dir),
            bun: Some(bun.clone()),
            shadow_projects: Arc::new(shadow::ShadowProjects::with_bun(bun)),
            ..Self::default()
        }
    }

    /// Resolve user tools first, then the app-private installation on each startup.
    pub fn with_data_dir(data_dir: PathBuf) -> Self {
        Self {
            data_dir: Some(data_dir.clone()),
            rust_cache_data: Some(data_dir.join("rust-cache")),
            shadow_projects: Arc::new(shadow::ShadowProjects::with_data_dir(data_dir)),
            ..Self::default()
        }
    }

    /// Share the app's secret store with every kernel this supervisor starts.
    pub fn with_data_dir_and_secrets(data_dir: PathBuf, secrets: Arc<SecretStore>) -> Self {
        Self {
            secrets: Some(secrets),
            ..Self::with_data_dir(data_dir)
        }
    }

    /// Look for installed tools in the desktop application's bundle.
    pub fn with_resource_dir(mut self, resource_dir: Option<PathBuf>) -> Self {
        self.resource_dir = resource_dir;
        self
    }

    /// Keep Rust values for this host session when script IDs are temporary.
    pub fn with_session_rust_cache(mut self) -> Self {
        self.rust_cache_data = None;
        self
    }

    /// Use the same live connection store as the desktop connection editor.
    pub fn with_connections(mut self, connections: Arc<databases::ConnectionStore>) -> Self {
        self.connections = Some(connections);
        self
    }

    pub fn shadow_projects(&self) -> Arc<shadow::ShadowProjects> {
        self.shadow_projects.clone()
    }

    /// Ask kernels to materialise lazy values inside each dump instead of
    /// sending expandable placeholders. Text hosts such as `cpad run` cannot
    /// click a preview, so the desktop keeps the default deferred behaviour.
    pub fn with_eager_dumps(mut self) -> Self {
        self.eager_dumps = true;
        self
    }

    fn uv_path(&self) -> PathBuf {
        self.data_dir
            .as_deref()
            .map(toolchains::resolve_uv)
            .unwrap_or_else(|| self.uv.clone())
    }

    fn bun_path(&self) -> PathBuf {
        toolchains::bun_for(self.bun.as_deref(), self.data_dir.as_deref())
    }

    /// After a failed TypeScript start, remove a private Bun only when the binary
    /// itself no longer runs. A handshake timeout, antivirus scan or temp-file
    /// failure must not force a needless re-download.
    async fn recover_typescript_start_error(&self, bun: &Path, error: String) -> String {
        let private = self.data_dir.as_deref().map(toolchains::private_bun);
        if !private.as_deref().is_some_and(|private| private == bun)
            || !toolchains::bun_is_broken(bun).await
        {
            return error;
        }
        let _ = std::fs::remove_file(bun);
        // Surface the same message a missing Bun produces so Results offers
        // Install Bun and run on this run rather than the next one.
        typescript::BUN_NOT_FOUND.to_owned()
    }

    pub async fn rust_build_cache_size(&self) -> Result<u64, String> {
        self.shadow_projects.rust_build.size().await
    }

    pub async fn clear_rust_build_cache(&self) -> Result<(), String> {
        self.shadow_projects.rust_build.clear().await
    }

    fn rust_cache_path_if_initialized(&self, script_id: &str) -> Option<PathBuf> {
        let root = self
            .rust_cache_data
            .as_deref()
            .or_else(|| self.rust_cache.get().map(TempDir::path))?;
        Some(root.join(rust::cache_key(script_id)))
    }

    async fn rust_cache_path(&self, script_id: &str) -> Result<PathBuf, String> {
        if let Some(path) = self.rust_cache_path_if_initialized(script_id) {
            return Ok(path);
        }
        let root = self
            .rust_cache
            .get_or_try_init(|| async {
                tempfile::tempdir()
                    .map_err(|error| format!("Could not create the Rust cache: {error}"))
            })
            .await?;
        Ok(root.path().join(rust::cache_key(script_id)))
    }

    pub async fn run(
        &self,
        script_id: &str,
        source: &str,
        mut emit: impl FnMut(KernelEvent) + Send,
    ) -> Result<RunResult, String> {
        self.run_language(script_id, source, Language::Python, &mut emit)
            .await
    }

    pub async fn run_language(
        &self,
        script_id: &str,
        source: &str,
        language: Language,
        mut emit: impl FnMut(KernelEvent) + Send,
    ) -> Result<RunResult, String> {
        self.run_language_at(script_id, source, language, None, &mut emit)
            .await
    }

    /// Run a saved script with file-relative NuGet configuration or imports.
    pub async fn run_language_at(
        &self,
        script_id: &str,
        source: &str,
        language: Language,
        path: Option<&str>,
        emit: impl FnMut(KernelEvent) + Send,
    ) -> Result<RunResult, String> {
        self.run_language_at_with_data(script_id, source, language, path, None, emit)
            .await
    }

    /// Resolve vault secrets, attached connection + password, and data-context
    /// payload shared between normal Run and Debug launches so they cannot drift.
    async fn prepare_run_inputs(
        &self,
        source: &str,
        all_secrets: bool,
        data: Option<DataContextRun>,
        cancel: &mut RunCancel<'_>,
    ) -> Result<PrepareOutcome<PreparedRunInputs>, String> {
        // Vault prompts block. Resolve values off the async thread and let Stop
        // or Close cancel the wait before the kernel slot lock is taken.
        let secrets = match &self.secrets {
            Some(store) => {
                let store = Arc::clone(store);
                let names = if all_secrets {
                    None
                } else {
                    referenced_secret_names(source)
                };
                let snapshot =
                    tokio::task::spawn_blocking(move || store.snapshot_named(names.as_deref()));
                tokio::select! {
                    biased;
                    kind = cancel.cancelled() => {
                        return Ok(match kind {
                            CancelKind::Closed => PrepareOutcome::Closed,
                            CancelKind::Stopped => PrepareOutcome::Stopped,
                        });
                    }
                    result = snapshot => result
                        .map_err(|error| format!("Could not read secrets from the vault: {error}"))?,
                }
            }
            None => SecretSnapshot::default(),
        };
        let connection = match attached_connection(source) {
            Some(name) => {
                let mut connection = self
                    .connections
                    .as_ref()
                    .and_then(|store| store.by_name(&name))
                    .ok_or_else(|| {
                        format!("Connection \"{name}\" was not found. Add it in Connections…")
                    })?;
                if connection.kind == databases::DatabaseKind::Sqlite {
                    if let Some(db_path) = connection
                        .path
                        .as_deref()
                        .map(str::trim)
                        .filter(|db_path| !db_path.is_empty() && *db_path != ":memory:")
                    {
                        let db_path = std::path::absolute(db_path).map_err(|error| {
                            format!("Could not resolve the SQLite database file: {error}")
                        })?;
                        connection.path = Some(db_path.to_string_lossy().into_owned());
                    }
                }
                let secret = connection
                    .secret
                    .clone()
                    .filter(|name| !name.trim().is_empty());
                let password = if connection.kind != databases::DatabaseKind::Sqlite {
                    if let Some(secret) = secret {
                        let store = self
                            .secrets
                            .clone()
                            .ok_or("The password vault is unavailable")?;
                        let read = tokio::task::spawn_blocking(move || store.get(&secret));
                        Some(tokio::select! {
                            biased;
                            kind = cancel.cancelled() => {
                                return Ok(match kind {
                                    CancelKind::Closed => PrepareOutcome::Closed,
                                    CancelKind::Stopped => PrepareOutcome::Stopped,
                                });
                            }
                            result = read => result.map_err(|error| format!("The password read failed: {error}"))??,
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };
                Some(RunConnection {
                    settings: connection,
                    password,
                })
            }
            None => None,
        };
        let data = data.map(|data| json!({"source": data.source, "connection": data.connection}));
        Ok(PrepareOutcome::Ready(PreparedRunInputs {
            secrets,
            connection,
            data,
        }))
    }

    async fn slot_for(&self, script_id: &str) -> SharedSlot {
        self.kernels
            .lock()
            .await
            .entry(script_id.into())
            .or_insert_with(|| Arc::new(Slot::new()))
            .clone()
    }

    /// Run a script with generated data-context models available to it.
    pub async fn run_language_at_with_data(
        &self,
        script_id: &str,
        source: &str,
        language: Language,
        path: Option<&str>,
        data: Option<DataContextRun>,
        mut emit: impl FnMut(KernelEvent) + Send,
    ) -> Result<RunResult, String> {
        if script_id.is_empty() {
            return Err("A script id is required".into());
        }
        let typescript_script = if language == Language::Typescript {
            typescript::parse(source)?
        } else {
            None
        };
        let slot = self.slot_for(script_id).await;
        let mut closed = slot.closed.subscribe();
        let mut stop = slot.stop.subscribe();
        if language == Language::Rust {
            let cache = self.rust_cache_path(script_id).await?;
            let mut guard = tokio::select! {
                biased;
                _ = closed.changed() => return Err("Script was closed".into()),
                _ = stop.changed() => return Ok(rust::stopped()),
                guard = slot.state.lock() => guard,
            };
            if *closed.borrow() {
                return Err("Script was closed".into());
            }
            let old_debug = guard.debug_kernel.take();
            *guard = SlotState {
                results_source: ResultsSource::Rust,
                ..SlotState::default()
            };
            if let Some(debug_kernel) = old_debug {
                debug_kernel.shutdown().await;
            }
            let project = slot
                .rust_project
                .get_or_try_init(|| async { shadow::ShadowProject::temporary(rust::SCRIPT_FILE) })
                .await?;
            let paths = rust::RunPaths {
                project,
                script: path.map(Path::new),
                values: &cache,
                services: rust::Services::new(
                    source,
                    self.connections.as_deref(),
                    self.secrets.clone(),
                ),
            };
            return tokio::select! {
                biased;
                _ = closed.changed() => Err("Script was closed".into()),
                result = rust::run(&self.shadow_projects.rust_build, source, paths, self.eager_dumps, &mut stop, &mut emit) => {
                    let (result, dumps) = result?;
                    guard.rust_dumps = Some(dumps);
                    Ok(result)
                }
            };
        }
        // Bun's require() can also load scripts that access secret().
        let all_secrets = typescript_script
            .as_ref()
            .is_some_and(|script| script.uses_require);
        let data_kind = data.as_ref().map(|data| data.connection.kind.clone());
        let prepared_inputs = {
            let mut cancel = RunCancel {
                closed: &mut closed,
                run_stop: Some(&mut stop),
                debug_stop: None,
            };
            match self
                .prepare_run_inputs(source, all_secrets, data, &mut cancel)
                .await?
            {
                PrepareOutcome::Ready(inputs) => inputs,
                PrepareOutcome::Closed => return Err("Script was closed".into()),
                PrepareOutcome::Stopped => {
                    return Ok(RunResult {
                        ok: false,
                        stopped: true,
                        cache_cleared: false,
                    });
                }
            }
        };
        // Given another path than the real one, Bun would run the saved file and
        // not the editor's text.
        let effective_path = if matches!(language, Language::Csharp | Language::Typescript) {
            canonical_saved_path(path)?
        } else {
            path.map(ToOwned::to_owned)
        };
        let mut guard = slot.state.lock().await;
        if *closed.borrow() {
            return Err("Script was closed".into());
        }
        if let Some(old_debug) = guard.debug_kernel.take() {
            old_debug.shutdown().await;
        }
        guard.rust_dumps = None;
        guard.results_source = ResultsSource::Warm;
        let connection_kind = prepared_inputs
            .connection
            .as_ref()
            .map(|connection| connection.settings.kind);
        let packages = if language == Language::Python {
            Packages::for_python_run(source, connection_kind, data_kind.as_deref())?
        } else {
            Packages::default()
        };
        let (typescript_project, sql_server_driver, final_expression) = if language
            == Language::Typescript
        {
            let prepare = typescript::prepare_run(
                &self.shadow_projects,
                script_id,
                source,
                typescript_script,
                connection_kind,
                |text| {
                    emit(KernelEvent {
                        method: "stream".into(),
                        params: json!({"runId": 0, "stream": "stderr", "text": format!("{text}\n")}),
                    });
                },
            );
            tokio::select! {
                biased;
                _ = closed.changed() => return Err("Script was closed".into()),
                _ = stop.changed() => return Ok(RunResult { ok: false, stopped: true, cache_cleared: false }),
                result = prepare => {
                    let prepared = result?;
                    (Some(prepared.project), prepared.sql_server_driver, prepared.final_expression)
                },
            }
        } else {
            (None, None, None)
        };
        if guard.kernel.as_ref().is_some_and(|kernel| {
            kernel.packages != packages
                || kernel.language != language
                || typescript_project.as_ref().is_some_and(|project| {
                    kernel
                        .typescript_project
                        .as_ref()
                        .is_some_and(|current| !Arc::ptr_eq(current, project))
                })
        }) {
            guard.kernel = None;
            emit(KernelEvent {
                method: "stream".into(),
                params: json!({"runId": 0, "stream": "stderr", "text": "Language or dependencies changed; restarting the kernel and clearing cache.\n"}),
            });
        }
        // Stop and Close can cancel preparation before the kernel starts.
        if guard.kernel.is_none() {
            let startup = tokio::select! {
                result = async {
                    match language {
                        Language::Csharp => {
                            let (command, files) = csharp::command(
                                &self.csharp,
                                self.data_dir.as_deref(),
                                self.dotnet.as_deref(),
                            ).await?;
                            Kernel::spawn(command, files, packages, language)
                        }
                        Language::Python => Kernel::start(&self.uv_path(), packages, &mut emit).await,
                        Language::Typescript => {
                            let bun = self.bun_path();
                            match Kernel::start_typescript(
                                packages,
                                typescript_project.unwrap(),
                                &bun,
                            ).await {
                                Ok(kernel) => Ok(kernel),
                                Err(error) => {
                                    Err(self.recover_typescript_start_error(&bun, error).await)
                                }
                            }
                        }
                        Language::Rust => unreachable!("Rust runs in a fresh process"),
                    }
                } => result,
                _ = closed.changed() => return Err("Script was closed".into()),
                _ = stop.changed() => return Ok(RunResult { ok: false, stopped: true, cache_cleared: true }),
            };
            guard.kernel = Some(startup?);
        }
        let kernel = guard.kernel.as_mut().unwrap();
        let params = prepared_inputs.into_params(
            source,
            effective_path.as_deref(),
            None,
            self.eager_dumps,
            final_expression,
            sql_server_driver,
        );
        let result = tokio::select! {
            result = kernel.run(params, &mut emit, &mut stop) => result,
            _ = closed.changed() => Err("Script was closed".into()),
        };
        if result.as_ref().is_ok_and(|result| result.cache_cleared) || result.is_err() {
            guard.kernel = None;
        }
        result
    }

    fn lock_debug_sessions(&self) -> StdMutexGuard<'_, HashMap<String, Arc<ActiveDebug>>> {
        self.debug_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Reserve a debug session before pre-launch preparation (such as data-context
    /// discovery) so breakpoint toggles arriving during preparation are queued
    /// and duplicate launches are rejected immediately. Dropping the returned
    /// guard releases the reservation on any early return, error, or cancellation.
    pub async fn reserve_debug_session(
        &self,
        script_id: &str,
        language: Language,
        breakpoints: &[u32],
    ) -> Result<DebugReservation, String> {
        let breakpoints: Vec<_> = breakpoints
            .iter()
            .copied()
            .map(DebugBreakpoint::from)
            .collect();
        self.reserve_debug_session_with_breakpoints(script_id, language, &breakpoints, &[])
            .await
    }

    /// `reserve_debug_session` with conditions, and the exceptions to break on
    /// (see `debug_set_exception_breakpoints`).
    pub async fn reserve_debug_session_with_breakpoints(
        &self,
        script_id: &str,
        language: Language,
        breakpoints: &[DebugBreakpoint],
        exception_filters: &[String],
    ) -> Result<DebugReservation, String> {
        if script_id.is_empty() {
            return Err("A script id is required".into());
        }
        let data_dir = self.data_dir.as_deref();
        let resource_dir = self.resource_dir.as_deref();
        let adapter = match language {
            Language::Csharp => KernelDebugAdapter::Csharp(
                csharp::resolve_csharp_debug_adapter_with_resources(data_dir, resource_dir)?,
            )
            .into(),
            Language::Python => KernelDebugAdapter::Python(
                python::resolve_python_debug_adapter_with_resources(data_dir, resource_dir)?,
            )
            .into(),
            Language::Rust => DebugAdapter::Rust(rust::resolve_rust_debug_adapter_with_resources(
                data_dir,
                resource_dir,
            )?),
            Language::Typescript => KernelDebugAdapter::Typescript.into(),
        };

        let active = Arc::new(ActiveDebug::new(language, breakpoints, exception_filters));
        let done = Arc::clone(&active.done).lock_owned().await;
        {
            let mut sessions = self.lock_debug_sessions();
            if sessions.contains_key(script_id) {
                return Err("A debug session is already running for this script.".into());
            }
            sessions.insert(script_id.to_owned(), Arc::clone(&active));
        }

        Ok(DebugReservation {
            sessions: Arc::clone(&self.debug_sessions),
            script_id: script_id.to_owned(),
            active,
            adapter,
            _done: done,
        })
    }

    /// Launch a previously reserved debug session (desktop only).
    /// Consumes `reservation` so it is always removed when the session ends.
    pub async fn debug_reserved_language_at_with_data(
        &self,
        reservation: DebugReservation,
        source: &str,
        path: Option<&str>,
        data: Option<DataContextRun>,
        mut emit: impl FnMut(DebugEvent) + Send,
    ) -> Result<RunResult, String> {
        if !Arc::ptr_eq(&self.debug_sessions, &reservation.sessions) {
            return Err("Debug reservation belongs to another supervisor.".into());
        }
        if reservation.is_stopped() {
            return Ok(RunResult {
                ok: false,
                stopped: true,
                cache_cleared: false,
            });
        }
        let slot = self.slot_for(&reservation.script_id).await;
        let active = &reservation.active;
        let outcome = match &reservation.adapter {
            DebugAdapter::Kernel(adapter) => {
                let script_id = &reservation.script_id;
                self.run_debug_session(
                    &slot, active, adapter, script_id, source, path, data, &mut emit,
                )
                .await
            }
            DebugAdapter::Rust(adapter) => {
                let adapter = adapter.clone();
                self.run_rust_debug_session(&slot, active, adapter, source, path, &mut emit)
                    .await
            }
        };
        drop(reservation);
        outcome
    }

    /// Run a script under a DAP debug adapter (desktop only).
    /// Starts a fresh, disposable process under the debug adapter so the warm
    /// kernel used by Run stays untouched. After the run finishes, its results
    /// stay available for lazy preview expansion / paging / export until the
    /// next Run or Debug in this tab, Reset, or tab close.
    #[allow(clippy::too_many_arguments)]
    pub async fn debug_language_at_with_data(
        &self,
        script_id: &str,
        source: &str,
        language: Language,
        path: Option<&str>,
        breakpoints: &[u32],
        data: Option<DataContextRun>,
        emit: impl FnMut(DebugEvent) + Send,
    ) -> Result<RunResult, String> {
        let reservation = self
            .reserve_debug_session(script_id, language, breakpoints)
            .await?;
        self.debug_reserved_language_at_with_data(reservation, source, path, data, emit)
            .await
    }

    async fn run_rust_debug_session(
        &self,
        slot: &SharedSlot,
        active: &Arc<ActiveDebug>,
        adapter: PathBuf,
        source: &str,
        path: Option<&str>,
        emit: &mut (impl FnMut(DebugEvent) + Send),
    ) -> Result<RunResult, String> {
        let mut closed = slot.closed.subscribe();
        let mut stop = active.stop.subscribe();
        let mut guard = tokio::select! {
            biased;
            _ = closed.wait_for(|&closed| closed) => return Err("Script was closed".into()),
            _ = stop.wait_for(|&stop| stop) => return Ok(rust::stopped()),
            guard = slot.state.lock() => guard,
        };
        if let Some(old_debug) = guard.debug_kernel.take() {
            old_debug.shutdown().await;
        }
        guard.rust_dumps = None;
        guard.results_source = ResultsSource::Rust;
        let project = slot
            .rust_project
            .get_or_try_init(|| async { shadow::ShadowProject::temporary(rust::SCRIPT_FILE) })
            .await?;
        // Values cached by Run stay as they are, and this run starts without any.
        let cache = tempfile::tempdir().map_err(|error| error.to_string())?;
        let paths = rust::RunPaths {
            project,
            script: path.map(Path::new),
            values: cache.path(),
            services: rust::Services::new(
                source,
                self.connections.as_deref(),
                self.secrets.clone(),
            ),
        };
        let debugger = rust::Debugger {
            adapter,
            breakpoints: &active.breakpoints,
            closed: &mut closed,
            stop: &mut stop,
        };
        let builds = &self.shadow_projects.rust_build;
        let (result, dumps) =
            rust::debug(builds, source, paths, self.eager_dumps, debugger, emit).await?;
        guard.rust_dumps = Some(dumps);
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_debug_session(
        &self,
        slot: &SharedSlot,
        active: &Arc<ActiveDebug>,
        adapter: &KernelDebugAdapter,
        script_id: &str,
        source: &str,
        path: Option<&str>,
        data: Option<DataContextRun>,
        emit: &mut (impl FnMut(DebugEvent) + Send),
    ) -> Result<RunResult, String> {
        let mut closed = slot.closed.subscribe();
        let mut stop_rx = active.stop.subscribe();
        if *closed.borrow() {
            return Err("Script was closed".into());
        }
        if *stop_rx.borrow() {
            return Ok(RunResult {
                ok: false,
                stopped: true,
                cache_cleared: false,
            });
        }

        let language = active.language;
        let mut typescript_script = match adapter {
            KernelDebugAdapter::Typescript => typescript::parse(source)?,
            _ => None,
        };
        // As in a run, since a script loaded by require() can use secret() too.
        let uses_require = typescript_script
            .as_ref()
            .is_some_and(|script| script.uses_require);
        let data_kind = data.as_ref().map(|data| data.connection.kind.clone());
        let prepared_inputs = {
            let mut cancel = RunCancel {
                closed: &mut closed,
                run_stop: None,
                debug_stop: Some(&mut stop_rx),
            };
            match self
                .prepare_run_inputs(source, uses_require, data, &mut cancel)
                .await?
            {
                PrepareOutcome::Ready(inputs) => inputs,
                PrepareOutcome::Closed => return Err("Script was closed".into()),
                PrepareOutcome::Stopped => {
                    return Ok(RunResult {
                        ok: false,
                        stopped: true,
                        cache_cleared: false,
                    });
                }
            }
        };

        let mut guard = tokio::select! {
            biased;
            _ = closed.changed() => return Err("Script was closed".into()),
            _ = stop_rx.changed() => {
                return Ok(RunResult { ok: false, stopped: true, cache_cleared: false });
            }
            guard = slot.state.lock() => guard,
        };
        if *closed.borrow() {
            return Err("Script was closed".into());
        }
        if let Some(old_debug) = guard.debug_kernel.take() {
            old_debug.shutdown().await;
        }
        guard.rust_dumps = None;
        guard.results_source = ResultsSource::Debug;

        let connection_kind = prepared_inputs
            .connection
            .as_ref()
            .map(|connection| connection.settings.kind);
        let prepare = async {
            match adapter {
                KernelDebugAdapter::Csharp(adapter) => csharp::prepared_launch(
                    &self.csharp,
                    self.data_dir.as_deref(),
                    self.dotnet.as_deref(),
                )
                .await
                .map(|prepared| DebugTarget::Csharp(adapter, prepared)),
                KernelDebugAdapter::Python(debugpy) => {
                    let packages =
                        Packages::for_python_run(source, connection_kind, data_kind.as_deref())?;
                    PythonLaunch::prepare(&self.uv_path(), &packages, &mut |event| {
                        emit(DebugEvent::Kernel { event })
                    })
                    .await
                    .map(|launch| DebugTarget::Python(debugpy, launch))
                }
                KernelDebugAdapter::Typescript => {
                    let run = typescript::prepare_run(
                        &self.shadow_projects,
                        script_id,
                        source,
                        typescript_script.take(),
                        connection_kind,
                        |text| {
                            emit(DebugEvent::Kernel {
                                event: KernelEvent {
                                    method: "stream".into(),
                                    params: json!({"runId": 0, "stream": "stderr", "text": format!("{text}\n")}),
                                },
                            });
                        },
                    )
                    .await?;
                    typescript::DebugLaunch::prepare(self.bun_path(), run, source)
                        .map(DebugTarget::Typescript)
                }
            }
        };
        let mut target = tokio::select! {
            biased;
            _ = closed.changed() => return Err("Script was closed".into()),
            _ = stop_rx.changed() => {
                return Ok(RunResult { ok: false, stopped: true, cache_cleared: false });
            }
            result = prepare => result?,
        };

        // Match Run's working directory (the supervisor's cwd); NuGet config
        // discovery stays on the saved script's parent directory via `path`.
        let cwd = std::env::current_dir()
            .map_err(|error| format!("Could not determine current working directory: {error}"))?;

        let debug_source = target.source(language, source, path)?;

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|error| format!("Could not open debug kernel channel: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let mut token = [0u8; 32];
        getrandom::fill(&mut token)
            .map_err(|error| format!("Could not generate channel token: {error}"))?;
        let token_hex = hex_encode(&token);

        let launch = target.launch(&debug_source.dap_path, port, &token_hex, &cwd);
        let (session, buffered_events, mut dap_events) = match dap::DapSession::start(
            launch,
            debug_source.dap_path,
            debug_source.path.clone(),
            &active.breakpoints,
            &mut stop_rx,
        )
        .await
        {
            Ok(started) => started,
            Err(_) if *stop_rx.borrow() => {
                return Ok(RunResult {
                    ok: false,
                    stopped: true,
                    cache_cleared: false,
                });
            }
            Err(error) if language == Language::Typescript => {
                return Err(self
                    .recover_typescript_start_error(&self.bun_path(), error)
                    .await);
            }
            Err(error) => return Err(error),
        };
        let session = Arc::new(session);
        if let Err(error) = active
            .breakpoints
            .attach_session(Arc::clone(&session))
            .await
        {
            if *stop_rx.borrow() {
                session.terminate().await;
                return Ok(RunResult {
                    ok: false,
                    stopped: true,
                    cache_cleared: false,
                });
            }
            session.terminate().await;
            return Err(error);
        }

        // Wait for the debugged kernel to authenticate on the loopback socket.
        let mut extra_events = buffered_events;
        let stream = tokio::select! {
            biased;
            _ = closed.changed() => {
                session.terminate().await;
                return Err("Script was closed".into());
            }
            _ = stop_rx.changed() => {
                session.terminate().await;
                emit(DebugEvent::Kernel {
                    event: KernelEvent {
                        method: "run_finished".into(),
                        params: json!({"runId": 1, "ok": false}),
                    },
                });
                return Ok(RunResult { ok: false, stopped: true, cache_cleared: false });
            }
            connected = debug_connect::wait_for_kernel(
                language.name(),
                &listener,
                &token,
                &mut dap_events,
                &mut extra_events,
                |thread| {
                    let session = Arc::clone(&session);
                    async move {
                        let _ = session
                            .request("continue", Some(json!({ "threadId": thread })))
                            .await;
                    }
                },
            ) => match connected {
                Ok(stream) => stream,
                Err(error) => {
                    session.terminate().await;
                    return Err(error);
                }
            },
        };
        drop(listener);

        let (tcp_read, mut tcp_write) = stream.into_split();
        let mut kernel_lines = BufReader::new(tcp_read).lines();
        let (final_expression, sql_server_driver) = match &mut target {
            DebugTarget::Typescript(launch) => (
                launch.run.final_expression.take(),
                launch.run.sql_server_driver.take(),
            ),
            _ => (None, None),
        };
        let mut params = prepared_inputs.into_params(
            source,
            debug_source.path.as_deref(),
            debug_source.source_path.as_deref(),
            self.eager_dumps,
            final_expression,
            sql_server_driver,
        );
        if language == Language::Typescript {
            params["debug"] = json!({ "uses_require": uses_require });
        }
        let run_request = format!(
            "{}\n",
            json!({"jsonrpc": "2.0", "id": 1, "method": "run", "params": params})
        );
        if let Err(error) = tcp_write.write_all(run_request.as_bytes()).await {
            session.terminate().await;
            return Err(format!("Could not send script to debug kernel: {error}"));
        }
        if let Err(error) = tcp_write.flush().await {
            session.terminate().await;
            return Err(format!("Could not flush debug kernel request: {error}"));
        }

        let mut stopped = false;
        let mut condition_failure = None;
        let run_outcome: Result<RunResult, String> = async {
            for message in extra_events {
                if handle_dap_event(&session, message, &active.breakpoints, &mut condition_failure, emit, &mut stop_rx).await {
                    stopped = true;
                    return Ok(RunResult {
                        ok: false,
                        stopped: true,
                        cache_cleared: false,
                    });
                }
            }
            let mut dap_open = true;
            let mut broken = session.broken();
            // Why the debugger itself has to end this run, if it does.
            let abandon = loop {
                tokio::select! {
                    biased;
                    _ = closed.changed() => {
                        return Err("Script was closed".into());
                    }
                    _ = stop_rx.changed() => {
                        stopped = true;
                        return Ok(RunResult {
                            ok: false,
                            stopped: true,
                            cache_cleared: false,
                        });
                    }
                    Ok(()) = broken.changed() => {
                        break broken.borrow().unwrap_or_default();
                    }
                    maybe_dap = dap_events.recv(), if dap_open => {
                        match maybe_dap {
                            Some(message) => {
                                if handle_dap_event(&session, message, &active.breakpoints, &mut condition_failure, emit, &mut stop_rx).await {
                                    stopped = true;
                                    return Ok(RunResult {
                                        ok: false,
                                        stopped: true,
                                        cache_cleared: false,
                                    });
                                }
                            }
                            None => dap_open = false,
                        }
                    }
                    line_result = kernel_lines.next_line() => {
                        let failure = match line_result {
                            Ok(Some(line)) => Ok(line),
                            Ok(None) => Err("Debug kernel exited before finishing.".into()),
                            Err(error) => Err(format!("Could not read debug kernel output: {error}")),
                        };
                        let line = match failure {
                            Ok(line) => line,
                            Err(error) => {
                                if let Some(reason) = *broken.borrow() {
                                    break reason;
                                }
                                // Code run by an evaluation can end the process.
                                if session.is_evaluating() {
                                    break match language {
                                        Language::Python => python_debug_eval::ENDED_WHILE_EVALUATING,
                                        Language::Typescript => typescript_debug_eval::ENDED_WHILE_EVALUATING,
                                        _ => csharp_debug_eval::ENDED_WHILE_EVALUATING,
                                    };
                                }
                                return Err(error);
                            }
                        };
                        let message: Value = serde_json::from_str(&line)
                            .map_err(|error| format!("Invalid kernel message: {error}"))?;
                        if message["jsonrpc"] != "2.0" {
                            return Err("Invalid kernel protocol version".into());
                        }
                        if message.get("id").is_some() {
                            if message["id"] != 1 {
                                return Err("Unexpected kernel response id".into());
                            }
                            if message["error"]["code"] == -32603 {
                                let text = message["error"]["message"]
                                    .as_str()
                                    .unwrap_or("Kernel run failed");
                                emit(DebugEvent::Kernel {
                                    event: KernelEvent {
                                        method: "stream".into(),
                                        params: json!({"runId": 1, "stream": "stderr", "text": format!("{text}\n")}),
                                    },
                                });
                                emit(DebugEvent::Kernel {
                                    event: KernelEvent {
                                        method: "run_finished".into(),
                                        params: json!({"runId": 1, "ok": false}),
                                    },
                                });
                                return Ok(RunResult {
                                    ok: false,
                                    stopped: false,
                                    cache_cleared: false,
                                });
                            }
                            let value = response_result(&message, 1).map_err(CallError::message)?;
                            let result: RunResult =
                                serde_json::from_value(value).map_err(|error| error.to_string())?;
                            return Ok(result);
                        }
                        if message["params"]["runId"] != 1 {
                            return Err("Unexpected kernel notification run id".into());
                        }
                        if message["method"] == "breakpoint_error" {
                            let params = &message["params"];
                            let breakpoint: DebugBreakpoint =
                                serde_json::from_value(params["breakpoint"].clone())
                                    .map_err(|error| format!("Invalid kernel notification: {error}"))?;
                            let version = params["version"].as_u64()
                                .ok_or("Invalid kernel notification: no breakpoint version")?;
                            let text = params["message"].as_str().unwrap_or_default().to_owned();
                            // It may have been edited since, or reported by two threads.
                            if !active.breakpoints.disable(&breakpoint, version).await {
                                continue;
                            }
                            emit_dap_note(emit, format!(
                                "Disabled the breakpoint on line {}: its condition failed ({text})",
                                breakpoint.line
                            ));
                            emit(DebugEvent::BreakpointError { breakpoint, message: text });
                            tokio::select! {
                                biased;
                                _ = stop_rx.changed() => {
                                    stopped = true;
                                    return Ok(RunResult {
                                        ok: false,
                                        stopped: true,
                                        cache_cleared: false,
                                    });
                                }
                                applied = active.breakpoints.apply_latest() => if let Err(error) = applied {
                                    emit_dap_note(emit, format!(
                                        "Could not update breakpoints after a condition error: {error}"
                                    ));
                                }
                            }
                            continue;
                        }
                        let event: KernelEvent = serde_json::from_value(message)
                            .map_err(|error| format!("Invalid kernel notification: {error}"))?;
                        emit(DebugEvent::Kernel { event });
                    }
                }
            };
            emit(DebugEvent::Kernel {
                event: KernelEvent {
                    method: "stream".into(),
                    params: json!({"runId": 1, "stream": "stderr", "text": format!("{abandon}\n")}),
                },
            });
            stopped = true;
            Ok(RunResult {
                ok: false,
                stopped: true,
                cache_cleared: false,
            })
        }
        .await;

        if stopped || run_outcome.is_err() {
            session.handle_terminated().await;
            drop(dap_events);
            drop(tcp_write);
            drop(kernel_lines);
            session.terminate().await;
            if stopped {
                emit(DebugEvent::Kernel {
                    event: KernelEvent {
                        method: "run_finished".into(),
                        params: json!({"runId": 1, "ok": false}),
                    },
                });
            }
        } else {
            active.breakpoints.end_exceptions(&session).await;
            session.release(dap_events).await;
            guard.debug_kernel = Some(DebugKernel {
                transport: Some(DebugTransport {
                    input: tcp_write,
                    output: kernel_lines,
                }),
                next_id: 1,
                session: Some(session),
                _files: target.into_files(),
                _scratch_dir: debug_source.scratch_dir,
            });
        }
        run_outcome
    }

    /// Resume a paused debug session for `script_id`.
    pub async fn debug_continue(
        &self,
        script_id: &str,
        thread_id: Option<i64>,
    ) -> Result<(), String> {
        let session = self.active_debug_session(script_id).await?;
        session.continue_execution(thread_id).await
    }

    /// Step over the current line in a paused debug session for `script_id`.
    pub async fn debug_step_over(
        &self,
        script_id: &str,
        thread_id: Option<i64>,
    ) -> Result<(), String> {
        let session = self.active_debug_session(script_id).await?;
        session.step(dap::StepAction::Over, thread_id).await
    }

    /// Step into a call on the current line in a paused debug session for `script_id`.
    pub async fn debug_step_into(
        &self,
        script_id: &str,
        thread_id: Option<i64>,
    ) -> Result<(), String> {
        let session = self.active_debug_session(script_id).await?;
        session.step(dap::StepAction::Into, thread_id).await
    }

    /// Step out of the current frame in a paused debug session for `script_id`.
    pub async fn debug_step_out(
        &self,
        script_id: &str,
        thread_id: Option<i64>,
    ) -> Result<(), String> {
        let session = self.active_debug_session(script_id).await?;
        session.step(dap::StepAction::Out, thread_id).await
    }

    /// Update line breakpoints on an active debug session (queued while starting;
    /// no-op if not debugging).
    pub async fn debug_set_breakpoints(
        &self,
        script_id: &str,
        breakpoints: &[DebugBreakpoint],
    ) -> Result<(), String> {
        let active = self.lock_debug_sessions().get(script_id).cloned();
        let Some(active) = active else {
            return Ok(());
        };
        active.breakpoints.update(breakpoints).await
    }

    /// Choose which exceptions pause an active debug session, by the names its
    /// adapter gives them: `user-unhandled` and `all` for C#, `rust_panic` for
    /// Rust, `uncaught` and `all` for TypeScript. Like line breakpoints, they are queued while starting.
    pub async fn debug_set_exception_breakpoints(
        &self,
        script_id: &str,
        filters: &[String],
    ) -> Result<(), String> {
        let active = self.lock_debug_sessions().get(script_id).cloned();
        let Some(active) = active else {
            return Ok(());
        };
        active.breakpoints.update_exceptions(filters).await
    }

    /// Read the scopes of a script frame in the current pause.
    pub async fn debug_scopes(
        &self,
        script_id: &str,
        generation: u64,
        frame_id: i64,
    ) -> Result<Vec<Value>, String> {
        let (session, language) = self.inspected_session(script_id).await?;
        match language {
            Language::Python => python_debug_eval::scopes(&session, generation, frame_id).await,
            _ => session.scopes(generation, frame_id).await,
        }
    }

    /// Read one bounded page from a scope or variable in the current pause.
    pub async fn debug_variables(
        &self,
        script_id: &str,
        generation: u64,
        reference: i64,
        start: u32,
        count: u32,
    ) -> Result<Vec<Value>, String> {
        let (session, language) = self.inspected_session(script_id).await?;
        match language {
            Language::Python => {
                python_debug_eval::variables(&session, generation, reference, start, count).await
            }
            _ => session.variables(generation, reference, start, count).await,
        }
    }

    /// Evaluate an expression in the script's language, in a script frame of the
    /// current pause. Expression errors are results. A hover returns the variable
    /// of that name (in C# and Rust, a local, parameter, `this` or `self`), or
    /// null, and runs none of the script's code. With dncdbg and CodeLLDB it
    /// reads the Variables snapshot.
    pub async fn debug_evaluate(
        &self,
        script_id: &str,
        generation: u64,
        frame_id: i64,
        expression: &str,
        hover: bool,
    ) -> Result<Value, String> {
        let (session, language) = self.inspected_session(script_id).await?;
        match language {
            Language::Python => {
                python_debug_eval::evaluate(&session, generation, frame_id, expression, hover).await
            }
            Language::Rust => {
                rust::debug_eval::evaluate(&session, generation, frame_id, expression, hover).await
            }
            Language::Typescript => {
                typescript_debug_eval::evaluate(&session, generation, frame_id, expression, hover)
                    .await
            }
            _ => {
                csharp_debug_eval::evaluate(&session, generation, frame_id, expression, hover).await
            }
        }
    }

    /// Expand part of a dump returned by `debug_evaluate` in the same pause. Rust and
    /// TypeScript give values, which expand through `debug_variables`, and never dumps.
    pub async fn debug_evaluate_expand(
        &self,
        script_id: &str,
        generation: u64,
        frame_id: i64,
        handle: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<Value, String> {
        let (session, language) = self.inspected_session(script_id).await?;
        match language {
            Language::Python => {
                python_debug_eval::expand(&session, generation, frame_id, handle, cursor, limit)
                    .await
            }
            Language::Rust | Language::Typescript => {
                Ok(csharp_debug_eval::error("That result cannot be expanded."))
            }
            _ => {
                csharp_debug_eval::expand(&session, generation, frame_id, handle, cursor, limit)
                    .await
            }
        }
    }

    /// Forward an arbitrary DAP request to the active debug adapter for `script_id`.
    pub async fn debug_dap_request(
        &self,
        script_id: &str,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<Value, String> {
        let session = self.active_debug_session(script_id).await?;
        if matches!(command, "scopes" | "variables") {
            return Err("Use the pause-scoped debug inspection commands.".into());
        }
        session.request(command, arguments).await
    }

    async fn active_debug_session(&self, script_id: &str) -> Result<Arc<dap::DapSession>, String> {
        Ok(self.inspected_session(script_id).await?.0)
    }

    /// The active session and the language its frames are inspected in.
    async fn inspected_session(
        &self,
        script_id: &str,
    ) -> Result<(Arc<dap::DapSession>, Language), String> {
        let active = self
            .lock_debug_sessions()
            .get(script_id)
            .cloned()
            .ok_or_else(|| "No active debug session for this script.".to_owned())?;
        let session = active
            .breakpoints
            .session()
            .await
            .ok_or_else(|| "The debug session is still starting.".to_owned())?;
        Ok((session, active.language))
    }

    pub async fn stop(&self, script_id: &str) {
        let active_debug = self.lock_debug_sessions().get(script_id).cloned();
        if let Some(debug) = active_debug {
            debug.stop.send_replace(true);
            drop(debug.done.lock().await);
        }
        let slot = self.kernels.lock().await.get(script_id).cloned();
        if let Some(slot) = slot {
            // New subscribers see the current version as already consumed.
            // Always notify runs subscribed before Stop, even before they lock.
            slot.stop.send_modify(|version| *version += 1);
            drop(slot.state.lock().await);
        }
    }

    pub async fn reset(&self, script_id: &str) -> Result<(), String> {
        let active_debug = self.lock_debug_sessions().get(script_id).cloned();
        if let Some(debug) = active_debug {
            debug.stop.send_replace(true);
            drop(debug.done.lock().await);
        }
        let slots = self.kernels.lock().await;
        let cache = self.rust_cache_path_if_initialized(script_id);
        let (retired, old_debug) = match slots.get(script_id).cloned() {
            Some(slot) => {
                drop(slots);
                slot.stop.send_modify(|version| *version += 1);
                let mut guard = slot.state.lock().await;
                if *slot.closed.borrow() {
                    return Err("Script was closed".into());
                }
                let old_debug = guard.debug_kernel.take();
                *guard = SlotState::default();
                (rust::retire_cache(cache.as_deref())?, old_debug)
            }
            None => {
                // Exclude registration of a new run until its old cache has
                // been moved out of the way, without creating an idle slot.
                let retired = rust::retire_cache(cache.as_deref())?;
                drop(slots);
                (retired, None)
            }
        };
        if let Some(debug_kernel) = old_debug {
            debug_kernel.shutdown().await;
        }
        rust::remove_retired_cache(retired).await
    }

    pub async fn close(&self, script_id: &str) {
        let active_debug = self.lock_debug_sessions().get(script_id).cloned();
        let slot = self.kernels.lock().await.get(script_id).cloned();
        if let Some(slot) = &slot {
            slot.closed.send_replace(true);
        }
        if let Some(debug) = active_debug {
            // A reservation or adapter handshake may only watch the stop
            // signal. A running script can observe closure first.
            debug.stop.send_replace(true);
            drop(debug.done.lock().await);
        }
        let slot = match slot {
            Some(slot) => Some(slot),
            None => {
                // A reserved debug session may have created its slot while
                // close was cancelling it.
                let slot = self.kernels.lock().await.get(script_id).cloned();
                if let Some(slot) = &slot {
                    slot.closed.send_replace(true);
                }
                slot
            }
        };
        let mut retired = None;
        let mut old_debug = None;
        if let Some(slot) = slot {
            {
                let mut guard = slot.state.lock().await;
                old_debug = guard.debug_kernel.take();
                *guard = SlotState::default();
            }
            let mut slots = self.kernels.lock().await;
            if slots
                .get(script_id)
                .is_some_and(|current| Arc::ptr_eq(current, &slot))
            {
                let cache = self.rust_cache_path_if_initialized(script_id);
                retired = rust::retire_cache(cache.as_deref()).unwrap_or_default();
                slots.remove(script_id);
            }
        }
        if let Some(debug_kernel) = old_debug {
            debug_kernel.shutdown().await;
        }
        self.shadow_projects.close(script_id).await;
        // Cache maintenance should never prevent closing a script.
        let _ = rust::remove_retired_cache(retired).await;
    }

    pub async fn expand(
        &self,
        script_id: &str,
        handle: &str,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<ExpandResult, String> {
        self.expand_within(
            script_id,
            handle,
            cursor,
            limit,
            std::time::Duration::from_secs(10),
        )
        .await
    }

    /// Expand with a caller-chosen timeout. Text hosts use a shorter limit when
    /// they have an overall post-run budget.
    pub async fn expand_within(
        &self,
        script_id: &str,
        handle: &str,
        cursor: Option<&str>,
        limit: Option<u32>,
        preview_timeout: std::time::Duration,
    ) -> Result<ExpandResult, String> {
        let node = self
            .call_kernel(
                script_id,
                "expand",
                json!({"handle": handle, "cursor": cursor, "limit": limit}),
                preview_timeout,
            )
            .await?;
        serde_json::from_value(node).map_err(|e| e.to_string())
    }

    /// One page of plain, untruncated cells from a table dump, for export.
    pub async fn export_page(
        &self,
        script_id: &str,
        handle: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<export::ExportPage, String> {
        let page = self
            .call_kernel(
                script_id,
                "export_rows",
                json!({"handle": handle, "cursor": cursor, "limit": limit}),
                // A page runs script code (getters, iterators), as a preview does.
                std::time::Duration::from_secs(30),
            )
            .await?;
        serde_json::from_value(page).map_err(|e| e.to_string())
    }

    async fn call_kernel(
        &self,
        script_id: &str,
        method: &str,
        params: Value,
        preview_timeout: std::time::Duration,
    ) -> Result<Value, String> {
        let slot = {
            let kernels = self.kernels.lock().await;
            kernels.get(script_id).cloned()
        };
        let unavailable =
            || "That preview is no longer available. Run the script again.".to_owned();
        let slot = slot.ok_or_else(unavailable)?;
        // Subscribe before taking the lock so Stop also cancels queued previews.
        let mut closed = slot.closed.subscribe();
        let mut stop = slot.stop.subscribe();
        let mut guard = tokio::select! {
            biased;
            _ = closed.changed() => return Err(unavailable()),
            _ = stop.changed() => return Err(unavailable()),
            guard = slot.state.lock() => guard,
        };
        if *closed.borrow() {
            return Err(unavailable());
        }
        match guard.results_source {
            ResultsSource::Rust => {
                let dumps = guard.rust_dumps.as_mut().ok_or_else(unavailable)?;
                dumps.request(method, &params)
            }
            ResultsSource::Debug => {
                // Never route debug-run handles to the warm kernel.
                let outcome = {
                    let debug_kernel = guard.debug_kernel.as_mut().ok_or_else(unavailable)?;
                    tokio::select! {
                        biased;
                        _ = closed.changed() => Err(CallError::Transport(unavailable())),
                        _ = stop.changed() => Err(CallError::Transport("Preview stopped. Run the script again.".into())),
                        _ = tokio::time::sleep(preview_timeout) => Err(CallError::Transport("Preview timed out. Run the script again.".into())),
                        result = debug_kernel.request(method, params) => result,
                    }
                };
                match outcome {
                    Ok(value) => Ok(value),
                    Err(CallError::Kernel(message)) => Err(message),
                    Err(CallError::Transport(message)) => {
                        let old = guard.debug_kernel.take();
                        drop(guard);
                        if let Some(debug_kernel) = old {
                            debug_kernel.terminate().await;
                        }
                        Err(message)
                    }
                }
            }
            ResultsSource::Warm => {
                let outcome = {
                    let kernel = guard.kernel.as_mut().ok_or_else(unavailable)?;
                    // Getters and iterators can execute arbitrary script code. On
                    // cancellation/timeout, discard the process and its partial response.
                    tokio::select! {
                        biased;
                        _ = closed.changed() => Err(CallError::Transport(unavailable())),
                        _ = stop.changed() => Err(CallError::Transport("Preview stopped; the kernel and cache were cleared. Run the script again.".into())),
                        _ = tokio::time::sleep(preview_timeout) => Err(CallError::Transport("Preview timed out; the kernel and cache were cleared. Run the script again.".into())),
                        result = kernel.request(method, params) => result,
                    }
                };
                match outcome {
                    Ok(value) => Ok(value),
                    Err(CallError::Kernel(message)) => Err(message),
                    Err(CallError::Transport(message)) => {
                        // The kernel died or answered with garbage. Drop it so the next
                        // run starts a fresh process instead of failing once.
                        guard.kernel = None;
                        Err(message)
                    }
                }
            }
        }
    }

    pub async fn shutdown(&self) {
        let debug_sessions: Vec<_> = self
            .lock_debug_sessions()
            .drain()
            .map(|(_, session)| session)
            .collect();
        for session in &debug_sessions {
            session.stop.send_replace(true);
        }
        for session in debug_sessions {
            drop(session.done.lock().await);
        }
        let slots: Vec<_> = self
            .kernels
            .lock()
            .await
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        for slot in &slots {
            slot.closed.send_replace(true);
        }
        let mut retained_debug = Vec::new();
        for slot in slots {
            let mut guard = slot.state.lock().await;
            if let Some(debug_kernel) = guard.debug_kernel.take() {
                retained_debug.push(debug_kernel);
            }
            *guard = SlotState::default();
        }
        for debug_kernel in retained_debug {
            debug_kernel.shutdown().await;
        }
        self.shadow_projects.shutdown().await;
    }
}

struct DebugTransport {
    input: OwnedWriteHalf,
    output: Lines<BufReader<OwnedReadHalf>>,
}

/// Retained debug kernel kept alive after a debug run finishes so lazy dump
/// expansion, table paging, and export continue to work until the next Run or
/// Debug in that tab, Reset, or tab close.
struct DebugKernel {
    transport: Option<DebugTransport>,
    next_id: u64,
    session: Option<Arc<dap::DapSession>>,
    _files: (Arc<TempDir>, Option<Arc<typescript::Project>>),
    _scratch_dir: Option<TempDir>,
}

impl DebugKernel {
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, CallError> {
        let transport = self.transport.as_mut().ok_or_else(|| {
            CallError::Transport(
                "That preview is no longer available. Run the script again.".into(),
            )
        })?;
        self.next_id += 1;
        jsonrpc_request(
            &mut transport.input,
            &mut transport.output,
            self.next_id,
            method,
            params,
        )
        .await
    }

    async fn shutdown(mut self) {
        self.transport = None;
        if let Some(session) = self.session.take() {
            session.shutdown_graceful().await;
        }
    }

    async fn terminate(mut self) {
        self.transport = None;
        if let Some(session) = self.session.take() {
            session.terminate().await;
        }
    }
}

impl Drop for DebugKernel {
    fn drop(&mut self) {
        self.transport = None;
        if let Some(session) = self.session.take() {
            session.terminate_sync();
        }
    }
}

async fn jsonrpc_request<W, R>(
    input: &mut W,
    output: &mut Lines<BufReader<R>>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, CallError>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let mut request = serde_json::to_vec(
        &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
    )
    .map_err(|e| CallError::Transport(e.to_string()))?;
    request.push(b'\n');
    input
        .write_all(&request)
        .await
        .map_err(|e| CallError::Transport(format!("Could not send request to kernel: {e}")))?;
    input
        .flush()
        .await
        .map_err(|e| CallError::Transport(format!("Could not flush request to kernel: {e}")))?;
    let line = output
        .next_line()
        .await
        .map_err(|e| CallError::Transport(format!("Could not read kernel output: {e}")))?
        .ok_or_else(|| {
            CallError::Transport(
                "Kernel exited before finishing. Run again to start a fresh kernel.".to_owned(),
            )
        })?;
    let message: Value = serde_json::from_str(&line)
        .map_err(|e| CallError::Transport(format!("Invalid kernel message: {e}")))?;
    if message.get("id").is_some() {
        return response_result(&message, id);
    }
    Err(CallError::Transport(
        "Unexpected kernel notification while waiting for a preview".into(),
    ))
}

/// An interpreter with the script's packages, and a fresh copy of the kernel.
struct PythonLaunch {
    executable: PathBuf,
    kernel: PathBuf,
    files: Arc<TempDir>,
}

impl PythonLaunch {
    /// Interpreter options for the kernel. -I isolates it from the user's site
    /// packages and environment.
    const ARGS: [&'static str; 4] = ["-I", "-u", "-X", "utf8"];

    async fn prepare(
        uv: &PathBuf,
        packages: &Packages,
        emit: &mut (impl FnMut(KernelEvent) + Send),
    ) -> Result<Self, String> {
        let mut discover = Command::new(uv);
        #[cfg(unix)]
        discover.process_group(0);
        #[cfg(windows)]
        discover.creation_flags(0x08000000 | 0x00000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        discover.kill_on_drop(true);
        let python = discover
            .args(["python", "find", ">=3.10", "--offline", "--no-config"])
            .output().await.map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    "uv was not found. Choose Install uv and run to install a private copy for CodingPad, or install uv on PATH yourself and run again.".into()
                } else { format!("Could not start uv: {e}") }
            })?;
        if !python.status.success() {
            return Err(format!("uv could not find an installed Python. Install Python 3.10+ (for example, `uv python install`) and try again. {}", String::from_utf8_lossy(&python.stderr).trim()));
        }
        let mut executable = String::from_utf8(python.stdout).map_err(|e| e.to_string())?;
        if packages.declared {
            emit(KernelEvent {
                method: "stream".into(),
                params: json!({"runId": 0, "stream": "stderr", "text": "Preparing Python packages (uv cache)…\n"}),
            });
            executable = prepare_packages(uv, packages, emit).await?;
        }
        let files = tempfile::tempdir().map_err(|e| e.to_string())?;
        let runtime = files.path().join("runtime/codingpad");
        std::fs::create_dir_all(&runtime).map_err(|e| e.to_string())?;
        std::fs::write(runtime.join("__init__.py"), RUNTIME).map_err(|e| e.to_string())?;
        std::fs::write(runtime.join("_debug.py"), PYTHON_DEBUG_RUNTIME)
            .map_err(|e| e.to_string())?;
        let kernel = files.path().join("kernel.py");
        std::fs::write(&kernel, KERNEL).map_err(|e| e.to_string())?;
        Ok(Self {
            executable: PathBuf::from(executable.trim()),
            kernel,
            files: Arc::new(files),
        })
    }
}

struct Kernel {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<Box<dyn AsyncRead + Unpin + Send>>>,
    next_id: u64,
    _files: Arc<TempDir>,
    packages: Packages,
    language: Language,
    // Retain the package directory while this kernel uses it. The manager
    // holds the current project independently of the kernel.
    typescript_project: Option<Arc<typescript::Project>>,
}

impl Kernel {
    fn spawn(
        command: Command,
        files: Arc<TempDir>,
        packages: Packages,
        language: Language,
    ) -> Result<Self, String> {
        let mut child = Self::spawn_child(command, language, Stdio::piped())?;
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        Ok(Self::from_child(
            child, input, output, files, packages, language,
        ))
    }

    async fn start_typescript(
        packages: Packages,
        project: Arc<typescript::Project>,
        bun: &Path,
    ) -> Result<Self, String> {
        let (command, files) = typescript::command(bun, &project)?;
        let language = Language::Typescript;
        let mut child = Self::spawn_child(command, language, Stdio::inherit())?;
        let mut input = child.stdin.take().unwrap();
        let output = typescript::connect(&mut child, &mut input).await?;
        let mut kernel = Self::from_child(child, input, output, files, packages, language);
        kernel.typescript_project = Some(project);
        Ok(kernel)
    }

    fn spawn_child(
        mut command: Command,
        language: Language,
        stdout: Stdio,
    ) -> Result<Child, String> {
        command
            .stdin(Stdio::piped())
            .stdout(stdout)
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        // Let the host handle terminal Ctrl-C and send Stop over the protocol.
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x08000000 | 0x00000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        command.spawn().map_err(|error| match language {
            Language::Python => format!("Could not start Python: {error}"),
            Language::Csharp => format!("Could not start C# kernel: {error}"),
            Language::Typescript => typescript::bun_not_found(&error)
                .unwrap_or_else(|| format!("Could not start the Bun kernel: {error}")),
            Language::Rust => format!("Could not start Rust: {error}"),
        })
    }

    fn from_child(
        child: Child,
        input: ChildStdin,
        output: impl AsyncRead + Unpin + Send + 'static,
        files: Arc<TempDir>,
        packages: Packages,
        language: Language,
    ) -> Self {
        Self {
            input,
            output: BufReader::new(Box::new(output) as Box<dyn AsyncRead + Unpin + Send>).lines(),
            child,
            next_id: 0,
            _files: files,
            packages,
            language,
            typescript_project: None,
        }
    }

    async fn start(
        uv: &PathBuf,
        packages: Packages,
        emit: &mut (impl FnMut(KernelEvent) + Send),
    ) -> Result<Self, String> {
        let launch = PythonLaunch::prepare(uv, &packages, emit).await?;
        let mut command = Command::new(&launch.executable);
        command.args(PythonLaunch::ARGS).arg(&launch.kernel);
        Self::spawn(command, launch.files, packages, Language::Python)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, CallError> {
        self.next_id += 1;
        jsonrpc_request(
            &mut self.input,
            &mut self.output,
            self.next_id,
            method,
            params,
        )
        .await
    }

    async fn next_message(&mut self) -> Result<Value, CallError> {
        let line = self
            .output
            .next_line()
            .await
            .map_err(|e| CallError::Transport(format!("Could not read kernel output: {e}")))?
            .ok_or_else(|| {
                CallError::Transport(
                    "Kernel exited before finishing. Run again to start a fresh kernel.".to_owned(),
                )
            })?;
        serde_json::from_str(&line)
            .map_err(|e| CallError::Transport(format!("Invalid kernel message: {e}")))
    }

    async fn run(
        &mut self,
        params: Value,
        emit: &mut (impl FnMut(KernelEvent) + Send),
        stop: &mut watch::Receiver<u64>,
    ) -> Result<RunResult, String> {
        self.next_id += 1;
        let id = self.next_id;
        let mut request = serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": id, "method": "run", "params": params}),
        )
        .map_err(|e| e.to_string())?;
        request.push(b'\n');
        self.input
            .write_all(&request)
            .await
            .map_err(|e| format!("Could not send script to kernel: {e}"))?;
        self.input.flush().await.map_err(|e| e.to_string())?;
        let mut stopped = false;
        let mut deadline = None;
        loop {
            let message = tokio::select! {
                message = self.next_message() => message.map_err(CallError::message)?,
                _ = stop.changed(), if !stopped => {
                    stopped = true;
                    let message = json!({"jsonrpc": "2.0", "method": "cancel", "params": {"runId": id}});
                    self.input.write_all(format!("{message}\n").as_bytes()).await.map_err(|e| e.to_string())?;
                    self.input.flush().await.map_err(|e| e.to_string())?;
                    deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(2));
                    continue;
                }
                _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                    emit(KernelEvent { method: "run_finished".into(), params: json!({"runId": id, "ok": false}) });
                    return Ok(RunResult { ok: false, stopped: true, cache_cleared: true });
                }
            };
            if message["jsonrpc"] != "2.0" {
                return Err("Invalid kernel protocol version".into());
            }
            if message.get("id").is_some() {
                if message["id"] != id {
                    return Err("Unexpected kernel response id".into());
                }
                if message["error"]["code"] == -32603 {
                    let text = message["error"]["message"]
                        .as_str()
                        .unwrap_or("Kernel run failed");
                    emit(KernelEvent {
                        method: "stream".into(),
                        params: json!({"runId": id, "stream": "stderr", "text": format!("{text}\n")}),
                    });
                    emit(KernelEvent {
                        method: "run_finished".into(),
                        params: json!({"runId": id, "ok": false}),
                    });
                    return Ok(RunResult {
                        ok: false,
                        stopped,
                        cache_cleared: false,
                    });
                }
                let value = response_result(&message, id).map_err(CallError::message)?;
                let mut result: RunResult =
                    serde_json::from_value(value).map_err(|e| e.to_string())?;
                result.stopped = stopped && !result.ok;
                return Ok(result);
            }
            if message["params"]["runId"] != id {
                return Err("Unexpected kernel notification run id".into());
            }
            emit(
                serde_json::from_value(message)
                    .map_err(|e| format!("Invalid kernel notification: {e}"))?,
            );
        }
    }
}

// A stable launcher per dependency set lets uv manage persistent script
// environments, including locking concurrent installs. Launch Python directly
// afterwards so Stop/Close own the actual kernel process on every platform.
async fn prepare_packages(
    uv: &PathBuf,
    packages: &Packages,
    emit: &mut (impl FnMut(KernelEvent) + Send),
) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let mut metadata = packages.clone();
    metadata.requires_python = Some(
        packages
            .requires_python
            .as_ref()
            .map(|spec| format!(">=3.10,{spec}"))
            .unwrap_or_else(|| ">=3.10".into()),
    );
    let metadata = toml::to_string(&metadata).map_err(|e| e.to_string())?;
    let launcher = format!(
        "# /// script\n{}# ///\n{PYTHON_EXECUTABLE_PROBE}\n",
        metadata
            .lines()
            .map(|line| format!("# {line}\n"))
            .collect::<String>()
    );
    let cache = dirs::cache_dir()
        .ok_or("Could not locate the user cache directory")?
        .join("codingpad/python-packages-v1");
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let path = cache.join(format!("{:x}.py", Sha256::digest(launcher.as_bytes())));
    if !path.exists() {
        let mut file = tempfile::NamedTempFile::new_in(&cache).map_err(|e| e.to_string())?;
        file.write_all(launcher.as_bytes())
            .map_err(|e| e.to_string())?;
        match file.persist_noclobber(&path) {
            Ok(_) => (),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.to_string()),
        }
    }
    let mut command = Command::new(uv);
    command
        .args([
            "run",
            "--no-project",
            "--no-config",
            "--no-env-file",
            "--no-python-downloads",
            "--color",
            "never",
            "--script",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x08000000 | 0x00000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not prepare Python packages: {e}"))?;
    let stderr = child.stderr.take().unwrap();
    let progress = stream_package_progress(stderr, emit);
    let (output, ()) = tokio::try_join!(
        async { child.wait_with_output().await.map_err(|e| e.to_string()) },
        progress
    )?;
    if !output.status.success() {
        let driver = packages
            .dependencies
            .iter()
            .any(|name| name.starts_with("psycopg[") || name.starts_with("mssql-python"));
        let detail = if driver {
            " The attached connection needs a database driver, which may require network access on first use."
        } else {
            ""
        };
        return Err(format!("Python package preparation failed. See uv output in Results; check the dependencies, requires-python and network connection. Python 3.10+ must already be installed.{detail}"));
    }
    let executable = String::from_utf8(output.stdout).map_err(|e| e.to_string())?;
    if !std::path::Path::new(executable.trim()).is_file() {
        return Err("uv did not return a usable Python interpreter".into());
    }
    Ok(executable)
}

async fn stream_package_progress(
    reader: impl tokio::io::AsyncRead + Unpin,
    emit: &mut (impl FnMut(KernelEvent) + Send),
) -> Result<(), String> {
    // Buffer complete lines before decoding: preserve split UTF-8 sequences,
    // while tolerating invalid bytes relayed from package build backends.
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    while reader
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| e.to_string())?
        != 0
    {
        emit(KernelEvent {
            method: "stream".into(),
            params: json!({"runId": 0, "stream": "stderr", "text": String::from_utf8_lossy(&line)}),
        });
        line.clear();
    }
    Ok(())
}

enum CallError {
    /// A JSON-RPC error reported by a live kernel; keep the process.
    Kernel(String),
    /// I/O, EOF or malformed protocol; the process cannot be trusted.
    Transport(String),
}

impl CallError {
    fn message(self) -> String {
        match self {
            Self::Kernel(message) | Self::Transport(message) => message,
        }
    }
}

fn response_result(message: &Value, id: u64) -> Result<Value, CallError> {
    if message["jsonrpc"] != "2.0" {
        return Err(CallError::Transport(
            "Invalid kernel protocol version".into(),
        ));
    }
    if message["id"] != id {
        return Err(CallError::Transport("Unexpected kernel response id".into()));
    }
    if let Some(error) = message.get("error") {
        let text = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("The kernel could not complete the request");
        return Err(CallError::Kernel(text.to_owned()));
    }
    Ok(message["result"].clone())
}

impl Drop for Kernel {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_bun_reports_how_to_run_typescript() {
        let files = Arc::new(tempfile::tempdir().unwrap());
        let command = Command::new(files.path().join("missing-bun"));
        let result = Kernel::spawn(
            command,
            files,
            Packages::parse("").unwrap(),
            Language::Typescript,
        );
        assert!(
            matches!(result, Err(message) if message.starts_with("Bun was not found. Choose Install Bun"))
        );
    }

    #[tokio::test]
    async fn a_broken_private_bun_is_discarded_with_the_install_message() {
        let data = tempfile::tempdir().unwrap();
        let private = toolchains::private_bun(data.path());
        std::fs::create_dir_all(private.parent().unwrap()).unwrap();
        std::fs::write(&private, "not a program").unwrap();
        let supervisor = Supervisor::with_data_dir(data.path().to_path_buf());
        assert_eq!(
            supervisor
                .recover_typescript_start_error(&private, "handshake timeout".into())
                .await,
            typescript::BUN_NOT_FOUND,
            "this run offers the one-click install instead of the next run"
        );
        assert!(!private.exists());
    }

    #[tokio::test]
    async fn a_failed_typescript_start_with_a_broken_private_bun_offers_install() {
        let data = tempfile::tempdir().unwrap();
        let private = toolchains::private_bun(data.path());
        std::fs::create_dir_all(private.parent().unwrap()).unwrap();
        std::fs::write(&private, "not a program").unwrap();
        // Route through the real start path with the private copy, even when
        // the test machine has its own Bun on PATH.
        let supervisor = Supervisor::with_private_bun(data.path().to_path_buf(), private.clone());
        let error = supervisor
            .run_language("private-bun", "1 + 1", Language::Typescript, |_| {})
            .await
            .unwrap_err();
        assert_eq!(error, typescript::BUN_NOT_FOUND);
        assert!(!private.exists());
        supervisor.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_working_private_bun_survives_an_unrelated_start_failure() {
        use std::os::unix::fs::PermissionsExt;

        let data = tempfile::tempdir().unwrap();
        let private = toolchains::private_bun(data.path());
        std::fs::create_dir_all(private.parent().unwrap()).unwrap();
        std::fs::write(&private, "#!/bin/sh\necho 1.4.2\n").unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o755)).unwrap();
        let supervisor = Supervisor::with_data_dir(data.path().to_path_buf());
        assert_eq!(
            supervisor
                .recover_typescript_start_error(&private, "handshake timeout".into())
                .await,
            "handshake timeout"
        );
        assert!(private.exists());
    }

    #[tokio::test]
    async fn a_pinned_bun_is_never_discarded() {
        let data = tempfile::tempdir().unwrap();
        let pinned = data.path().join("pinned-bun");
        std::fs::write(&pinned, "not a program").unwrap();
        let supervisor = Supervisor::with_bun(pinned.clone());
        assert_eq!(
            supervisor
                .recover_typescript_start_error(&pinned, "kept".into())
                .await,
            "kept"
        );
        assert!(pinned.exists());
    }

    #[test]
    fn secret_names_are_read_lexically_or_not_at_all() {
        for source in [
            "x = 1; import hlp",
            "if True: import hlp",
            "try: import hlp",
            "__import__('hlp').run()",
            "import\thlp",
            "secret('a')\nx = 1; import hlp",
            "importlib.import_module('hlp').run()",
        ] {
            assert_eq!(referenced_secret_names(source), None, "{source}");
        }
        assert_eq!(referenced_secret_names("print(1)"), Some(vec![]));
        assert_eq!(
            referenced_secret_names("from codingpad import secret\nsecret('token')"),
            None,
            "imports can hide calls, so every secret is read"
        );
        assert_eq!(
            referenced_secret_names("Secret(\"a\"); Secret( 'b' ); Secret(\"a\")"),
            Some(vec!["a".into(), "b".into()])
        );
        assert_eq!(referenced_secret_names("secret(name)"), None);
        assert_eq!(referenced_secret_names("secret('db-' + env)"), None);
        assert_eq!(
            referenced_secret_names("secret('token'); s = secret; s('other')"),
            None
        );
        assert_eq!(referenced_secret_names("secret('tok' 'en')"), None);
        assert_eq!(
            referenced_secret_names("secret('clé')"),
            Some(vec!["clé".into()])
        );
        assert_eq!(
            referenced_secret_names("import hlp\nhlp.run()"),
            None,
            "a module may call secret()"
        );
    }

    #[tokio::test]
    async fn stop_during_a_vault_read_does_not_claim_the_cache_was_cleared() {
        use crate::secrets::Vault;
        use std::time::Duration;

        struct SlowVault;
        impl Vault for SlowVault {
            fn get(&self, _: &str) -> Result<Option<String>, String> {
                std::thread::sleep(Duration::from_millis(300));
                Ok(None)
            }
            fn set(&self, _: &str, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("secrets.json"), "[\"token\"]").unwrap();
        let store = Arc::new(SecretStore::with_vault(
            directory.path(),
            Arc::new(SlowVault),
        ));
        let supervisor =
            Supervisor::with_data_dir_and_secrets(directory.path().to_path_buf(), store);
        let mut run = std::pin::pin!(supervisor.run("slow-secret", "secret('token')", |_| {}));
        let result = tokio::select! {
            result = &mut run => result,
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                supervisor.stop("slow-secret").await;
                run.await
            }
        };
        let result = result.unwrap();
        assert!(result.stopped);
        assert!(
            !result.cache_cleared,
            "no kernel existed, so no cache was cleared"
        );
    }

    #[tokio::test]
    async fn interpreter_probe_writes_utf8_with_an_ascii_stdout_encoding() {
        let expected = "C:/José/用户/python.exe";
        let output = Command::new(find_uv())
            .args(["run", "--offline", "--no-project", "--no-config", "--no-python-downloads", "python", "-I", "-c",
                "import sys; sys.executable = sys.argv[1]; sys.stdout.reconfigure(encoding='ascii'); exec(sys.argv[2])",
                expected, PYTHON_EXECUTABLE_PROBE])
            .output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    }

    #[tokio::test]
    async fn package_progress_preserves_unicode_split_across_reads() {
        // A one-byte pipe forces every multibyte character across read boundaries.
        let (mut writer, reader) = tokio::io::duplex(1);
        let expected = "error: × failure\n╰─▶ dependency missing\n";
        let mut events = Vec::new();
        let mut emit = |event| events.push(event);
        let write = async {
            writer.write_all(expected.as_bytes()).await.unwrap();
            writer.shutdown().await.unwrap();
        };
        let (result, ()) = tokio::join!(stream_package_progress(reader, &mut emit), write);
        result.unwrap();
        let text: String = events
            .iter()
            .map(|event| event.params["text"].as_str().unwrap())
            .collect();
        assert_eq!(text, expected);
    }

    #[tokio::test]
    async fn package_progress_tolerates_invalid_bytes_and_preserves_final_line() {
        let input = b"build backend: \xff\nactual uv error: \xfe";
        let mut events = Vec::new();
        stream_package_progress(&input[..], &mut |event| events.push(event))
            .await
            .unwrap();
        let text: String = events
            .iter()
            .map(|event| event.params["text"].as_str().unwrap())
            .collect();
        assert_eq!(text, "build backend: \u{fffd}\nactual uv error: \u{fffd}");
        assert_eq!(events.len(), 2);
    }

    #[tokio::test]
    async fn stop_notifies_a_run_subscribed_before_taking_kernel_lock() {
        let supervisor = Supervisor::default();
        let slot = Arc::new(Slot::new());
        supervisor
            .kernels
            .lock()
            .await
            .insert("one".into(), slot.clone());
        // Reproduce the window between run's subscription and lock acquisition.
        let pending_run = slot.stop.subscribe();
        supervisor.stop("one").await;
        assert!(pending_run.has_changed().unwrap());
        let next_run = slot.stop.subscribe();
        assert!(!next_run.has_changed().unwrap());
    }

    #[tokio::test]
    async fn stop_and_reset_succeed_when_the_toolchain_becomes_unavailable() {
        let mut supervisor = Supervisor::default();
        assert!(supervisor.run("one", "42", |_| {}).await.unwrap().ok);
        supervisor.uv = PathBuf::from("/codingpad-missing-toolchain/uv");
        let (ready, started) = tokio::sync::oneshot::channel();
        let mut ready = Some(ready);
        let run = supervisor.run("one", "import signal, time\nsignal.signal(signal.SIGINT, signal.SIG_IGN)\nprint('ready', flush=True)\ntime.sleep(60)", |event| {
            if event.method == "stream" && event.params["text"].as_str().is_some_and(|text| text.contains("ready")) {
                if let Some(ready) = ready.take() { let _ = ready.send(()); }
            }
        });
        let stop = async {
            started.await.unwrap();
            supervisor.stop("one").await;
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(6), async {
            tokio::join!(run, stop)
        })
        .await
        .unwrap();
        let result = result.unwrap();
        assert!(result.stopped && result.cache_cleared);
        supervisor.reset("one").await.unwrap();
        assert!(supervisor
            .run("one", "42", |_| {})
            .await
            .unwrap_err()
            .contains("uv was not found"));
    }

    #[tokio::test]
    async fn timed_out_preview_discards_the_kernel_and_the_next_run_recovers() {
        let supervisor = Supervisor::default();
        let mut events = Vec::new();
        supervisor.run_language("timeout", "new Item().Dump(); Environment.ProcessId.Dump(); class Item { public int Value { get { Thread.Sleep(Timeout.Infinite); return 0; } } }", Language::Csharp, |event| events.push(event)).await.unwrap();
        let nodes: Vec<_> = events
            .iter()
            .filter(|event| event.method == "dump")
            .map(|event| &event.params["node"])
            .collect();
        let handle = nodes[0]["fields"][0]["value"]["handle"].as_str().unwrap();
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            supervisor.expand_within(
                "timeout",
                handle,
                None,
                None,
                std::time::Duration::from_millis(100),
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.contains("Preview timed out"));
        assert!(error.contains("Run the script again"));
        let mut recovered = Vec::new();
        supervisor
            .run_language(
                "timeout",
                "Environment.ProcessId.Dump();",
                Language::Csharp,
                |event| recovered.push(event),
            )
            .await
            .unwrap();
        let pid = &recovered
            .iter()
            .find(|event| event.method == "dump")
            .unwrap()
            .params["node"]["v"];
        assert_ne!(pid, &nodes[1]["v"]);
        supervisor.shutdown().await;
    }

    #[test]
    fn finder_path_includes_both_homebrew_prefixes_after_user_tools() {
        let path = std::env::join_paths(["/usr/bin", "/bin"]).unwrap();
        let paths = uv_search_dirs(Some(path), Some("/Users/test".into()), true);
        assert_eq!(paths[0], PathBuf::from("/usr/bin"));
        assert!(paths.contains(&PathBuf::from("/Users/test/.local/bin")));
        assert!(paths.contains(&PathBuf::from("/opt/homebrew/bin")));
        assert!(paths.contains(&PathBuf::from("/usr/local/bin")));
        assert!(!uv_search_dirs(None, None, false).contains(&PathBuf::from("/opt/homebrew/bin")));
    }

    #[test]
    fn canonical_script_path_handles_existing_and_unsaved_files() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("saved.cs");
        std::fs::write(&existing, "1.Dump();").unwrap();
        let expected_dir = strip_windows_verbatim(std::fs::canonicalize(dir.path()).unwrap());
        assert_eq!(
            canonical_script_path(&existing).unwrap(),
            expected_dir.join("saved.cs")
        );
        let unsaved = dir.path().join("nested").join("script.cs");
        assert_eq!(
            canonical_script_path(&unsaved).unwrap(),
            expected_dir.join("nested").join("script.cs")
        );
    }
}
