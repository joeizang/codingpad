//! Runs a script under CodeLLDB: finding the adapter, starting the program and
//! serving its runtime channel while the debugger controls it.
use super::{
    build, debug_eval, peer_closed, script_name, services, stopped, token, write_runtime_reply,
    BuildCache, BuiltScript, Dumps, Events, RunPaths, RuntimeEvent, RuntimeMessage, BINARY_PREFIX,
    SCRIPT_BINARY_HASH_LENGTH, SCRIPT_FILE,
};
use crate::{
    dap::{
        BreakpointState, DapAdapterLaunch, DapSession, DebugEvent, DebugExceptionInfo,
        NO_PYTHON_BYTECODE,
    },
    toolchains::RustTool,
    KernelEvent, RunResult,
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::Instant,
};

const CODELLDB_ENV: &str = "CODINGPAD_CODELLDB";
/// How long to keep reading from a script that has exited, in case a process it
/// started is still writing.
const EXIT_DRAIN: Duration = Duration::from_millis(500);
const OUTPUT_POLL: Duration = Duration::from_millis(50);
const OUTPUT_CHUNK: usize = 64 * 1024;
const CLOSED: &str = "Script was closed";

fn codelldb_executable_name() -> &'static str {
    if cfg!(windows) {
        "codelldb.exe"
    } else {
        "codelldb"
    }
}

/// Locate the Rust adapter: `CODINGPAD_CODELLDB`, then the installed app's
/// resources, then `target/tools/codelldb` for development, then
/// `tools/codelldb` in the app data directory. The executable has to stay in
/// the `adapter` folder of a CodeLLDB install, which holds the LLDB it loads.
pub fn resolve_rust_debug_adapter(data_dir: Option<&Path>) -> Result<PathBuf, String> {
    resolve_rust_debug_adapter_with_resources(data_dir, None)
}

pub(crate) fn resolve_rust_debug_adapter_with_resources(
    data_dir: Option<&Path>,
    resource_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let codelldb = std::env::var_os(CODELLDB_ENV);
    let roots: Vec<_> = [std::env::current_exe(), std::env::current_dir()]
        .into_iter()
        .flatten()
        .collect();
    resolve_from(
        codelldb.as_deref().map(Path::new),
        &roots,
        data_dir,
        resource_dir,
    )
}

fn resolve_from(
    codelldb: Option<&Path>,
    search_roots: &[PathBuf],
    data_dir: Option<&Path>,
    resource_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(path) = codelldb.filter(|path| !path.as_os_str().is_empty()) {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(format!(
            "Rust debugger not found at {CODELLDB_ENV} ({}). Set {CODELLDB_ENV} to CodeLLDB's adapter executable or unset it and run `just fetch-codelldb`.",
            path.display()
        ));
    }
    let exe_name = codelldb_executable_name();
    let development = search_roots
        .iter()
        .flat_map(|root| root.ancestors())
        .flat_map(|ancestor| {
            // The target directory can have another parent than the sources.
            let target = ancestor.file_name().is_some_and(|name| name == "target");
            [
                Some(ancestor.join("target")),
                target.then(|| ancestor.to_path_buf()),
            ]
        })
        .flatten();
    resource_dir
        .map(Path::to_path_buf)
        .into_iter()
        .chain(development)
        .chain(data_dir.map(Path::to_path_buf))
        .map(|root| root.join("tools/codelldb/adapter").join(exe_name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            format!(
                "Rust debugger not found. Run `just fetch-codelldb` to install it for development, or set {CODELLDB_ENV} to CodeLLDB's adapter executable ({exe_name})."
            )
        })
}

/// Replace what a build adds to the script's own names: the generated crate
/// and, in a script without a `main`, the function its statements are put in.
pub(super) fn clean_frame_name(name: &str, top_level: bool) -> String {
    let crate_prefix = crate_prefix();
    let mut clean = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(start) = rest.find(&crate_prefix) {
        let (before, found) = rest.split_at(start);
        clean.push_str(before);
        rest = match path_in_script(found) {
            Some("main") if top_level && clean.is_empty() => return "<top-level>".into(),
            Some(path) if top_level => path.strip_prefix("main::").unwrap_or(path),
            Some(path) => path,
            None => {
                clean.push_str(&crate_prefix);
                &found[crate_prefix.len()..]
            }
        };
    }
    clean.push_str(rest);
    clean
}

fn crate_prefix() -> String {
    BINARY_PREFIX.replace('-', "_")
}

/// The rest of a path that starts with the crate generated for a script.
pub(super) fn path_in_script(path: &str) -> Option<&str> {
    path.strip_prefix(&crate_prefix())?
        .split_at_checked(SCRIPT_BINARY_HASH_LENGTH)
        .filter(|(hash, _)| hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .and_then(|(_, path)| path.strip_prefix("::"))
}

fn native_frame_name(name: &str) -> String {
    debug_eval::without_msvc_names(&clean_frame_name(name, false))
}

fn top_level_frame_name(name: &str) -> String {
    debug_eval::without_msvc_names(&clean_frame_name(name, true))
}

/// What the supervisor gives a debug run beyond an ordinary one.
pub(crate) struct Debugger<'a> {
    pub(crate) adapter: PathBuf,
    pub(crate) breakpoints: &'a BreakpointState,
    pub(crate) closed: &'a mut watch::Receiver<bool>,
    pub(crate) stop: &'a mut watch::Receiver<bool>,
}

enum End {
    Exited(i64),
    Stopped,
    Closed,
}

/// Compile a script as Run does and start it under the debugger.
pub(crate) async fn debug(
    builds: &BuildCache,
    source: &str,
    paths: RunPaths<'_>,
    eager: bool,
    debugger: Debugger<'_>,
    emit: &mut (impl FnMut(DebugEvent) + Send),
) -> Result<(RunResult, Dumps), String> {
    let RunPaths {
        project,
        script,
        values,
        services,
    } = paths;
    let Debugger {
        adapter,
        breakpoints,
        closed,
        stop,
    } = debugger;
    // The script's events and the debugger's go to the same place.
    let emit = Mutex::new(emit);
    let send = |event| emit.lock().unwrap_or_else(|error| error.into_inner())(event);
    let mut emit_kernel = |event: KernelEvent| send(DebugEvent::Kernel { event });
    let mut events = Events::new(&mut emit_kernel, eager);

    let prepared = tokio::select! {
        biased;
        _ = closed.changed() => return Err(CLOSED.into()),
        _ = stop.changed() => {
            events.send("run_finished", json!({"ok": false}));
            return Ok((stopped(), events.dumps));
        }
        prepared = async {
            let built = build(builds, source, project, script, &mut events).await?;
            Ok::<_, String>(match built {
                Some(built) => Some((built, sysroot(builds).await)),
                None => None,
            })
        } => prepared?,
    };
    let Some((built, sysroot)) = prepared else {
        return Ok((events.finish(false), events.dumps));
    };
    let BuiltScript {
        source,
        executable,
        files,
    } = built;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| error.to_string())?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    let (token, secret) = token()?;
    let mut output = Output::create(files.path())
        .map_err(|error| format!("Could not capture the script's output: {error}"))?;
    let helper = debug_eval::install(files.path())
        .map_err(|error| format!("Could not prepare the Rust debugger: {error}"))?;
    let cwd = script
        .and_then(|path| std::path::absolute(path).ok())
        .and_then(|path| path.parent().map(Path::to_path_buf));
    let mut environment = json!({
        "CODINGPAD_RUST_CANCEL": files.path().join("cancel").to_string_lossy(),
        "CODINGPAD_RUST_CACHE": values.to_string_lossy(),
        "CODINGPAD_RUST_OUTPUT": address.to_string(),
        "CODINGPAD_RUST_TOKEN": secret.to_string_lossy(),
    });
    // Later than initCommands, to come before the toolchain's formatters.
    let mut pre_run_commands = vec![helper];
    // The adapter has a value of its own, which the script would inherit.
    match std::env::var_os(NO_PYTHON_BYTECODE) {
        Some(value) => environment[NO_PYTHON_BYTECODE] = json!(value.to_string_lossy()),
        None => pre_run_commands.push(debug_eval::unset_variable(NO_PYTHON_BYTECODE)),
    }
    let launch = DapAdapterLaunch {
        program: adapter,
        // CodeLLDB speaks DAP on stdio unless told to use a port.
        args: Vec::new(),
        adapter_id: "lldb".into(),
        launch_arguments: json!({
            "program": executable.path.to_string_lossy(),
            "args": [],
            "cwd": cwd.as_deref().unwrap_or(files.path()).to_string_lossy(),
            "env": environment,
            "sourceLanguages": ["rust"],
            "stopOnEntry": false,
            "terminal": "console",
            "initCommands": output.lldb_commands(),
            "preRunCommands": pre_run_commands,
            "_adapterSettings": {
                "scriptConfig": sysroot.map_or(json!({}), |path| json!({ "lang.rust.sysroot": path })),
            },
        }),
        format_script_frame_name: Some(if source.top_level {
            top_level_frame_name
        } else {
            native_frame_name
        }),
        continuation_paging: false,
        evaluate_conditions_on_stop: true,
        line_condition: None,
        condition_calls: Some(debug_eval::CONDITION_CALLS),
        capture_runtime_type: false,
        format_variable: Some(if source.top_level {
            debug_eval::format_top_level_variable
        } else {
            debug_eval::format_native_variable
        }),
        filter_rows: Some(debug_eval::filter_rows),
        thread_exit_drain: None,
        watch_reply: None,
        line_map: Some(Arc::new(source.line_map())),
        native_code: true,
    };
    let source_path = debugged_source(project.root());
    let started = DapSession::start(launch, source_path, None, breakpoints, stop).await;
    let (session, early, dap_events) = match started {
        Ok(started) => started,
        // Close also sends Stop, which is all that starting watches.
        Err(_) if *closed.borrow() => return Err(CLOSED.into()),
        Err(_) if *stop.borrow() => {
            events.send("run_finished", json!({"ok": false}));
            return Ok((stopped(), events.dumps));
        }
        Err(error) => return Err(error),
    };
    let session = Arc::new(session);
    let end = match breakpoints.attach_session(Arc::clone(&session)).await {
        Ok(()) => {
            Execution {
                session: &session,
                breakpoints,
                early: early.into(),
                dap_events,
                output: &mut output,
                services: &services,
            }
            .run(&listener, &token, closed, stop, &mut events, &mut |event| {
                send(event)
            })
            .await
        }
        Err(_) if *closed.borrow() => Ok(End::Closed),
        Err(_) if *stop.borrow() => Ok(End::Stopped),
        Err(error) => Err(error),
    };
    session.handle_terminated().await;
    // Other owners of the session outlive this run, so end it explicitly.
    let code = match end {
        Ok(End::Exited(code)) => {
            session.debuggee_exited();
            session.shutdown_graceful().await;
            code
        }
        ended => {
            session.terminate().await;
            // However the run ended, keep what the script printed and cancel
            // the query it may have been waiting for.
            output.read_all(&mut events);
            if let Err(error) = services.close_database().await {
                events.stream("stderr", &format!("{error}\n"));
            }
            // Whatever noticed Stop first may not have been watching for Close.
            if matches!(ended?, End::Closed) || *closed.borrow() {
                return Err(CLOSED.into());
            }
            events.send("run_finished", json!({"ok": false}));
            return Ok((stopped(), events.dumps));
        }
    };
    let ok = code == 0;
    let status = format!("exit code {code}");
    events.exited(ok, &status, &source, script_name(script));
    Ok((events.finish(ok), events.dumps))
}

/// LLDB's formatters for Rust types come with the toolchain. CodeLLDB otherwise
/// asks the `rustc` on PATH for them, which desktop launchers often leave out.
async fn sysroot(builds: &BuildCache) -> Option<String> {
    let toolchain = builds.toolchain().await.ok()?;
    let output = toolchain
        .command(RustTool::Compiler)
        .arg("--print=sysroot")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    let path = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && !path.trim().is_empty()).then(|| path.trim().to_owned())
}

/// The script's path as the compiler records it: relative to the directory
/// Cargo ran in. Unix resolves links in that directory, and Windows keeps it as
/// given, short 8.3 names included.
fn debugged_source(root: &Path) -> String {
    let resolved = cfg!(unix)
        .then(|| std::fs::canonicalize(root).ok())
        .flatten();
    let mut path = resolved.unwrap_or_else(|| root.to_path_buf());
    path.extend(Path::new(SCRIPT_FILE));
    path.to_string_lossy().into_owned()
}

struct Execution<'a> {
    session: &'a DapSession,
    breakpoints: &'a BreakpointState,
    /// Events that arrived while the session was starting.
    early: VecDeque<Value>,
    dap_events: mpsc::UnboundedReceiver<Value>,
    output: &'a mut Output,
    services: &'a services::Services,
}

impl Execution<'_> {
    /// Serve the debugger and the script's runtime until one of them ends.
    async fn run(
        mut self,
        listener: &TcpListener,
        token: &[u8; 32],
        closed: &mut watch::Receiver<bool>,
        stop: &mut watch::Receiver<bool>,
        events: &mut Events<'_, impl FnMut(KernelEvent)>,
        emit: &mut (impl FnMut(DebugEvent) + Send),
    ) -> Result<End, String> {
        let failed = |error: io::Error| format!("Could not read from the Rust script: {error}");
        let mut runtime: Option<Lines<BufReader<TcpStream>>> = None;
        let mut request: Option<futures_util::future::BoxFuture<'_, services::Reply>> = None;
        let mut connected = false;
        let mut condition_failure = None;
        let mut exit: Option<i64> = None;
        let mut deadline = Instant::now();
        let mut more_output = false;
        let connect = crate::accept_kernel(listener, token);
        tokio::pin!(connect);
        loop {
            let poll = if more_output {
                Duration::ZERO
            } else {
                OUTPUT_POLL
            };
            tokio::select! {
                biased;
                _ = closed.changed() => return Ok(End::Closed),
                _ = stop.changed() => return Ok(End::Stopped),
                message = async {
                    match self.early.pop_front() {
                        Some(message) => Some(message),
                        None => self.dap_events.recv().await,
                    }
                }, if exit.is_none() => {
                    let message = message
                        .ok_or("The Rust debugger ended before the script finished.")?;
                    match message["event"].as_str() {
                        // Show what the script printed on the way here first.
                        Some("stopped") => self.output.read_all(events),
                        Some("exited") => {
                            exit = Some(message["body"]["exitCode"].as_i64().unwrap_or(-1));
                            deadline = Instant::now() + EXIT_DRAIN;
                            if request.take().is_some() {
                                runtime = None;
                            }
                        }
                        Some("terminated") => {
                            return Err("The Rust debugger lost track of the script.".into());
                        }
                        _ => {}
                    }
                    if crate::handle_dap_event(
                        self.session,
                        message,
                        self.breakpoints,
                        &mut condition_failure,
                        emit,
                        stop,
                    )
                    .await
                    {
                        return Ok(End::Stopped);
                    }
                }
                _ = tokio::time::sleep_until(deadline), if exit.is_some() => {}
                socket = &mut connect, if !connected => {
                    let socket = socket.map_err(failed)?;
                    socket.set_nodelay(true).map_err(failed)?;
                    runtime = Some(BufReader::new(socket).lines());
                    connected = true;
                }
                reply = async { request.as_mut().unwrap().await }, if request.is_some() => {
                    request = None;
                    let reply = reply.into_frame(&mut events.dumps);
                    if !write_runtime_reply(&mut runtime, &reply).await.map_err(failed)? {
                        runtime = None;
                    }
                }
                line = async { runtime.as_mut().unwrap().next_line().await }, if runtime.is_some() && request.is_none() => {
                    match line {
                        Ok(Some(line)) => {
                            let message = RuntimeMessage::parse(&line)
                                .map_err(|error| failed(error.into()))?;
                            let reply = match message {
                                RuntimeMessage::Request(message) if exit.is_none() => {
                                    request = Some(self.services.request(message));
                                    continue;
                                }
                                RuntimeMessage::Request(_) => {
                                    services::error_reply("The Rust run has ended.")
                                }
                                RuntimeMessage::Event(event) => {
                                    // Keep earlier output above this result.
                                    self.output.read(events);
                                    self.announce_panic(&event).await;
                                    events.runtime(event);
                                    b"1".to_vec()
                                }
                            };
                            if !write_runtime_reply(&mut runtime, &reply).await.map_err(failed)? {
                                runtime = None;
                            }
                        }
                        Ok(None) => runtime = None,
                        Err(error) if peer_closed(&error) => runtime = None,
                        Err(error) => return Err(failed(error)),
                    }
                }
                _ = tokio::time::sleep(poll), if exit.is_none() => {
                    more_output = self.output.read(events);
                }
            }
            if let Some(code) = exit {
                if runtime.is_none() || Instant::now() >= deadline {
                    self.output.read_all(events);
                    return Ok(End::Exited(code));
                }
            }
        }
    }
}

impl Execution<'_> {
    /// The runtime's hook reports a panic on the main thread before the debugger
    /// can stop on it, and only the hook knows the message.
    async fn announce_panic(&self, event: &RuntimeEvent) {
        if let RuntimeEvent::Panic(panic) = event {
            if self.breakpoints.breaks_on_exceptions().await {
                let panic = describe_panic(&panic.message);
                self.session.announce_exception(panic).await;
            }
        }
    }
}

fn describe_panic(message: &str) -> DebugExceptionInfo {
    DebugExceptionInfo {
        id: "Rust panic".into(),
        description: message.into(),
        details: None,
    }
}

/// A panic that the runtime's hook didn't report: one on another thread, or one
/// passed on by `resume_unwind`, which calls no hook.
pub(crate) fn unannounced_panic() -> DebugExceptionInfo {
    describe_panic("A thread panicked. Any message is in the output.")
}

/// The script's output streams. LLDB can start a program with its streams
/// attached to files but not to pipes it was given.
struct Output {
    streams: [OutputStream; 2],
}

struct OutputStream {
    name: &'static str,
    path: PathBuf,
    file: File,
    /// The start of a line whose end hasn't been read yet.
    partial: Vec<u8>,
}

impl Output {
    fn create(directory: &Path) -> io::Result<Self> {
        let stream = |name: &'static str| {
            let path = directory.join(name);
            Ok::<_, io::Error>(OutputStream {
                name,
                file: open_output(&path)?,
                path,
                partial: Vec::new(),
            })
        };
        Ok(Self {
            streams: [stream("stdout")?, stream("stderr")?],
        })
    }

    fn lldb_commands(&self) -> Vec<String> {
        let input = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let [stdout, stderr] = &self.streams;
        // LLDB takes the rest of the line as the path, without quoting.
        vec![
            format!("settings set target.input-path {input}"),
            format!("settings set target.output-path {}", stdout.path.display()),
            format!("settings set target.error-path {}", stderr.path.display()),
        ]
    }

    /// Forward the complete lines available now, up to a limit. True if there
    /// may be more.
    fn read(&mut self, events: &mut Events<'_, impl FnMut(KernelEvent)>) -> bool {
        let mut more = false;
        for stream in &mut self.streams {
            more |= stream.read(events);
        }
        more
    }

    /// Forward everything available, for when the script can't be writing. The
    /// limit is for processes it started, which can.
    fn read_all(&mut self, events: &mut Events<'_, impl FnMut(KernelEvent)>) {
        let started = std::time::Instant::now();
        while self.read(events) && started.elapsed() < EXIT_DRAIN {}
        for stream in &mut self.streams {
            stream.flush(events);
        }
    }
}

impl OutputStream {
    fn read(&mut self, events: &mut Events<'_, impl FnMut(KernelEvent)>) -> bool {
        let mut chunk = vec![0; OUTPUT_CHUNK];
        // A pipe without data gives an error, and a file without more gives 0.
        let count = self.file.read(&mut chunk).unwrap_or(0);
        self.partial.extend_from_slice(&chunk[..count]);
        if let Some(end) = self.partial.iter().rposition(|&byte| byte == b'\n') {
            let rest = self.partial.split_off(end + 1);
            self.flush(events);
            self.partial = rest;
        }
        count != 0
    }

    fn flush(&mut self, events: &mut Events<'_, impl FnMut(KernelEvent)>) {
        if !self.partial.is_empty() {
            events.stream(self.name, &String::from_utf8_lossy(&self.partial));
            self.partial.clear();
        }
    }
}

/// Create a pipe, so a script that never stops printing waits for the host
/// instead of filling the disk. Opening it for writing too means it never
/// reports its end, and that the script can open it at any time.
#[cfg(unix)]
fn open_output(path: &Path) -> io::Result<File> {
    use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(windows)]
fn open_output(path: &Path) -> io::Result<File> {
    File::create(path)?;
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_the_override_then_resources_then_dev_then_app_data() {
        let root = tempfile::tempdir().unwrap();
        let adapter = Path::new("tools/codelldb/adapter").join(codelldb_executable_name());
        let roots = [root.path().join("target/debug/deps")];
        let data = root.path().join("data");
        let resources = root.path().join("resources");
        let resolve = |codelldb| resolve_from(codelldb, &roots, Some(&data), Some(&resources));

        let missing = resolve(None).unwrap_err();
        assert!(missing.contains("just fetch-codelldb"), "{missing}");
        assert!(missing.contains("CODINGPAD_CODELLDB"), "{missing}");
        for directory in [&data, &root.path().join("target"), &resources] {
            let path = directory.join(&adapter);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
            assert_eq!(resolve(None).unwrap(), path);
            assert_eq!(resolve(Some(Path::new(""))).unwrap(), path);
        }

        let custom = root.path().join("custom");
        let error = resolve(Some(&custom)).unwrap_err();
        assert!(error.contains("CODINGPAD_CODELLDB"), "{error}");
        assert!(error.contains(custom.to_str().unwrap()), "{error}");
        std::fs::write(&custom, b"").unwrap();
        assert_eq!(resolve(Some(&custom)).unwrap(), custom);
    }

    #[test]
    fn finds_the_dev_adapter_in_a_relocated_target_directory() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let adapter = target
            .join("tools/codelldb/adapter")
            .join(codelldb_executable_name());
        std::fs::create_dir_all(adapter.parent().unwrap()).unwrap();
        std::fs::write(&adapter, b"").unwrap();
        assert_eq!(
            resolve_from(None, &[target.join("debug/app")], None, None).unwrap(),
            adapter
        );
    }

    #[test]
    fn frame_names_leave_out_the_generated_crate_and_main() {
        const CRATE: &str = "codingpad_0123456789abcdef01234567";
        for (name, native, top_level) in [
            ("::main", "main", "<top-level>"),
            ("::add", "add", "add"),
            ("::main::add", "main::add", "add"),
            ("::main::{closure#0}", "main::{closure#0}", "{closure#0}"),
            (
                "::shapes::area::<f64>",
                "shapes::area::<f64>",
                "shapes::area::<f64>",
            ),
        ] {
            let name = format!("{CRATE}{name}");
            assert_eq!(native_frame_name(&name), native);
            assert_eq!(top_level_frame_name(&name), top_level);
        }
        let method = format!("<{CRATE}::main::Circle as {CRATE}::main::Shape>::area");
        assert_eq!(
            native_frame_name(&method),
            "<main::Circle as main::Shape>::area"
        );
        assert_eq!(top_level_frame_name(&method), "<Circle as Shape>::area");
        // From Windows debug information.
        let method = format!("enum2$<{CRATE}::main::Shape>::area");
        assert_eq!(top_level_frame_name(&method), "Shape::area");
        for unrelated in [
            "core::ops::function::FnOnce::call_once",
            "codingpad::dump::<i32>",
            "codingpad_helpers::main",
            "codingpad_",
            "main",
        ] {
            assert_eq!(native_frame_name(unrelated), unrelated);
            assert_eq!(top_level_frame_name(unrelated), unrelated);
        }
    }

    #[test]
    fn output_arrives_in_whole_lines_until_everything_is_wanted() {
        use std::io::Write;
        let directory = tempfile::tempdir().unwrap();
        let mut output = Output::create(directory.path()).unwrap();
        let mut script = File::options()
            .write(true)
            .open(directory.path().join("stdout"))
            .unwrap();
        let mut received = Vec::new();
        let mut emit = |event: KernelEvent| {
            received.push((
                event.params["stream"].as_str().unwrap().to_owned(),
                event.params["text"].as_str().unwrap().to_owned(),
            ));
        };
        let mut events = Events::new(&mut emit, false);
        assert!(!output.read(&mut events));
        script.write_all("one\ntwo\ncaf".as_bytes()).unwrap();
        assert!(output.read(&mut events));
        assert!(!output.read(&mut events));
        script.write_all("é".as_bytes()).unwrap();
        output.read_all(&mut events);
        output.read_all(&mut events);
        let stdout = |text: &str| ("stdout".to_owned(), text.to_owned());
        assert_eq!(received, [stdout("one\ntwo\n"), stdout("café")]);
    }
}
