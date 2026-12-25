//! Debugging Rust scripts with the real CodeLLDB. Set
//! `CODINGPAD_REQUIRE_RUST_DEBUGGER=1` to fail rather than skip without it.
use codingpad_kernel_core::{
    databases::{Connection, ConnectionStore, DatabaseKind, TlsMode},
    resolve_rust_debug_adapter,
    secrets::{SecretStore, Vault},
    DebugBreakpoint, DebugEvent, DebugStackFrame, Language, RunResult, Supervisor,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{process::Command, sync::mpsc, task::JoinHandle, time::timeout};

const SCRIPT_ID: &str = "rust-debug";
/// Enough for a first build of the runtime crate on a busy machine.
const WAIT: Duration = Duration::from_secs(120);
/// How soon Stop has to have ended everything (D81).
const STOP_WAIT: Duration = Duration::from_secs(2);

fn skip_without_debug_adapter(test_name: &str) -> bool {
    match resolve_rust_debug_adapter(None) {
        Ok(_) => false,
        Err(reason) => {
            assert!(
                std::env::var("CODINGPAD_REQUIRE_RUST_DEBUGGER").as_deref() != Ok("1"),
                "{test_name}: {reason}"
            );
            eprintln!("SKIPPING {test_name}: {reason}");
            true
        }
    }
}

struct Pause {
    generation: u64,
    line: Option<u32>,
    reason: String,
    frames: Vec<DebugStackFrame>,
    all_frames: Vec<DebugStackFrame>,
}

impl Pause {
    /// The name and line of each script frame, innermost first.
    fn stack(&self) -> Vec<(&str, u32)> {
        self.frames
            .iter()
            .map(|frame| (frame.name.as_str(), frame.line.unwrap()))
            .collect()
    }
}

/// A script being debugged, and everything it has reported.
struct Debugged {
    supervisor: Arc<Supervisor>,
    run: JoinHandle<Result<RunResult, String>>,
    rx: mpsc::UnboundedReceiver<DebugEvent>,
    events: Vec<DebugEvent>,
}

impl Debugged {
    fn start(supervisor: &Arc<Supervisor>, source: &str, breakpoints: &[u32]) -> Self {
        Self::start_at(supervisor, source, None, breakpoints)
    }

    fn start_at(
        supervisor: &Arc<Supervisor>,
        source: &str,
        path: Option<&str>,
        breakpoints: &[u32],
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let supervisor = Arc::clone(supervisor);
        let source = source.to_owned();
        let path = path.map(str::to_owned);
        let breakpoints = breakpoints.to_vec();
        let host = Arc::clone(&supervisor);
        let run = tokio::spawn(async move {
            host.debug_language_at_with_data(
                SCRIPT_ID,
                &source,
                Language::Rust,
                path.as_deref(),
                &breakpoints,
                None,
                move |event| {
                    let _ = tx.send(event);
                },
            )
            .await
        });
        Self {
            supervisor,
            run,
            rx,
            events: Vec::new(),
        }
    }

    /// Receive events until `found` picks one.
    async fn until<T>(&mut self, mut found: impl FnMut(&DebugEvent) -> Option<T>) -> T {
        timeout(WAIT, async {
            while let Some(event) = self.rx.recv().await {
                let result = found(&event);
                self.events.push(event);
                if let Some(result) = result {
                    return result;
                }
            }
            panic!("The debug run ended early, after {:#?}", self.events);
        })
        .await
        .expect("Timed out waiting for a debug event")
    }

    async fn pause(&mut self) -> Pause {
        self.until(|event| match event {
            DebugEvent::Paused {
                generation,
                line,
                reason,
                frames,
                all_frames,
                ..
            } => Some(Pause {
                generation: *generation,
                line: *line,
                reason: reason.clone(),
                frames: frames.clone(),
                all_frames: all_frames.clone(),
            }),
            _ => None,
        })
        .await
    }

    async fn resume(&mut self) {
        self.supervisor
            .debug_continue(SCRIPT_ID, None)
            .await
            .unwrap();
    }

    async fn step_over(&mut self) -> Pause {
        self.supervisor
            .debug_step_over(SCRIPT_ID, None)
            .await
            .unwrap();
        self.pause().await
    }

    async fn step_into(&mut self) -> Pause {
        self.supervisor
            .debug_step_into(SCRIPT_ID, None)
            .await
            .unwrap();
        self.pause().await
    }

    async fn step_out(&mut self) -> Pause {
        self.supervisor
            .debug_step_out(SCRIPT_ID, None)
            .await
            .unwrap();
        self.pause().await
    }

    /// Let the run end, which it must do without pausing again.
    async fn finish(&mut self) -> Result<RunResult, String> {
        let before = self.pauses();
        let result = timeout(WAIT, &mut self.run)
            .await
            .expect("Timed out waiting for the debug run to end")
            .unwrap();
        while let Ok(event) = self.rx.try_recv() {
            self.events.push(event);
        }
        assert_eq!(self.pauses(), before, "paused again: {:#?}", self.events);
        result
    }

    fn pauses(&self) -> usize {
        self.events
            .iter()
            .filter(|event| matches!(event, DebugEvent::Paused { .. }))
            .count()
    }

    fn reports(&self, method: &str) -> Vec<&Value> {
        self.events
            .iter()
            .filter_map(|event| match event {
                DebugEvent::Kernel { event } if event.method == method => Some(&event.params),
                _ => None,
            })
            .collect()
    }

    fn dumps(&self) -> Vec<&Value> {
        let reports = self.reports("dump");
        reports.into_iter().map(|params| &params["node"]).collect()
    }

    fn output(&self, stream: &str) -> String {
        self.reports("stream")
            .into_iter()
            .filter(|params| params["stream"] == stream)
            .map(|params| params["text"].as_str().unwrap())
            .collect()
    }

    fn reached_the_debugger(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, DebugEvent::Dap { .. }))
    }
}

#[tokio::test]
async fn top_level_script_pauses_on_editor_lines_and_keeps_its_results() {
    if skip_without_debug_adapter("top_level_script_pauses_on_editor_lines_and_keeps_its_results") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "#![allow(unused_mut)]\n",                                    // 1
        "use codingpad::dump;\n",                                     // 2
        "let mut total = 40;\n",                                      // 3
        "println!(\"first {total}\");\n",                             // 4 <- breakpoint
        "eprintln!(\"warning\");\n",                                  // 5
        "let deep = vec![vec![vec![vec![vec![vec![vec![13]]]]]]];\n", // 6 <- added
        "dump(&deep);\n",                                             // 7
        "total + 2\n",                                                // 8 <- added
    );
    // Debugging builds and binds again each time, so do it twice.
    for _ in 0..2 {
        let mut script = Debugged::start(&supervisor, source, &[4]);
        let pause = script.pause().await;
        assert_eq!(pause.line, Some(4));
        assert_eq!(pause.reason, "breakpoint");
        assert_eq!(pause.stack(), [("<top-level>", 4)]);
        assert!(pause.all_frames.len() > pause.frames.len());
        assert!(pause.all_frames[1..].iter().all(|frame| !frame.script));
        assert_eq!(script.output("stdout"), "");

        let breakpoints = [4, 6, 8].map(DebugBreakpoint::from);
        supervisor
            .debug_set_breakpoints(SCRIPT_ID, &breakpoints)
            .await
            .unwrap();
        // println! has several breakpoint locations, but runs once.
        script.resume().await;
        assert_eq!(script.pause().await.line, Some(6));
        assert_eq!(script.output("stdout"), "first 40\n");
        assert_eq!(script.output("stderr"), "warning\n");
        assert!(script.dumps().is_empty());
        script.resume().await;
        assert_eq!(script.pause().await.line, Some(8));
        assert_eq!(script.dumps().len(), 1);
        script.resume().await;

        let result = script.finish().await.unwrap();
        assert!(result.ok && !result.stopped, "{:#?}", script.events);
        assert_eq!(
            script.reports("run_finished"),
            [&json!({"ok": true, "runId": script.reports("run_finished")[0]["runId"]})]
        );
        let dumps = script.dumps();
        assert_eq!(dumps.len(), 2);
        assert_eq!(dumps[1]["v"], 42);

        // The process is gone, and its results can still be explored.
        let mut nested = dumps[0];
        for _ in 0..6 {
            nested = &nested["items"][0];
        }
        assert_eq!(nested["kind"], "lazy", "{}", dumps[0]);
        let page = supervisor
            .expand(SCRIPT_ID, nested["handle"].as_str().unwrap(), None, None)
            .await
            .unwrap();
        assert_eq!(page.node["items"][0]["v"], 13);
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn native_main_pauses_once_for_each_time_a_line_runs() {
    if skip_without_debug_adapter("native_main_pauses_once_for_each_time_a_line_runs") {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.rs");
    let source = concat!(
        "fn describe(n: i32) -> String {\n",                 // 1
        "    format!(\"item {n}\")\n",                       // 2 <- breakpoint
        "}\n",                                               // 3
        "\n",                                                // 4
        "fn main() {\n",                                     // 5
        "    let cwd = std::env::current_dir().unwrap();\n", // 6 <- breakpoint
        "    println!(\"{}\", cwd.display());\n",            // 7
        "    for n in 0..2 {\n",                             // 8
        "        println!(\"{}\", describe(n));\n",          // 9
        "    }\n",                                           // 10
        "}\n",                                               // 11
    );
    std::fs::write(&path, source).unwrap();
    let supervisor = Arc::new(Supervisor::default());
    let mut script = Debugged::start_at(&supervisor, source, path.to_str(), &[2, 6]);
    assert_eq!(script.pause().await.stack(), [("main", 6)]);
    for n in 0..2 {
        script.resume().await;
        let pause = script.pause().await;
        assert_eq!(pause.stack(), [("describe", 2), ("main", 9)]);
        assert_eq!(script.output("stdout").matches("item").count(), n);
    }
    script.resume().await;
    assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);
    assert_eq!(script.output("stderr"), "");
    // The script runs in its own directory, as it does with Run.
    let stdout = script.output("stdout");
    let (cwd, items) = stdout.split_once('\n').unwrap();
    assert_eq!(
        std::fs::canonicalize(cwd).unwrap(),
        std::fs::canonicalize(directory.path()).unwrap()
    );
    assert_eq!(items, "item 0\nitem 1\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn frontmatter_keeps_breakpoints_on_the_editor_line() {
    if skip_without_debug_adapter("frontmatter_keeps_breakpoints_on_the_editor_line") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let frontmatter = "---cargo\n[package]\nedition = \"2024\"\n---\n";
    for (script, name) in [
        ("let a = 1;\nprintln!(\"{a}\");\n", "<top-level>"),
        ("fn main() { let a = 1;\nprintln!(\"{a}\"); }\n", "main"),
    ] {
        // Cargo reads line 3, so nothing can stop there.
        let mut script = Debugged::start(&supervisor, &format!("{frontmatter}{script}"), &[3, 6]);
        assert_eq!(script.pause().await.stack(), [(name, 6)]);
        script.resume().await;
        assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);
        assert_eq!(script.output("stdout"), "1\n");
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn stepping_stays_in_the_script() {
    if skip_without_debug_adapter("stepping_stays_in_the_script") {
        return;
    }
    let source = concat!(
        "use codingpad::dump;\n",                                            // 1
        "fn add(left: i32, right: i32) -> i32 {\n",                          // 2
        "    let sum = left + right;\n",                                     // 3
        "    sum + 1\n",                                                     // 4
        "}\n",                                                               // 5
        "let a = 10;\n",                                                     // 6 <- breakpoint
        "let b = add(a, 5);\n",                                              // 7
        "let c: i32 = \"7\".parse().unwrap();\n",                            // 8
        "dump(b + c);\n",                                                    // 9
        "let doubled: Vec<i32> = [b, c].iter().map(|n| n * 2).collect();\n", // 10
        "println!(\"{doubled:?}\");\n",                                      // 11 <- breakpoint
        "let last = add(1, 2);\n",                                           // 12
        "assert_eq!(last, 4);\n",                                            // 13
    );
    let supervisor = Arc::new(Supervisor::default());
    let mut script = Debugged::start(&supervisor, source, &[6, 11]);
    assert_eq!(script.pause().await.stack(), [("<top-level>", 6)]);
    let pause = script.step_over().await;
    assert_eq!(pause.line, Some(7), "{:#?}", script.events);
    assert_eq!(pause.reason, "step");

    let pause = script.step_into().await;
    assert_eq!(pause.stack(), [("add", 3), ("<top-level>", 7)]);
    assert_eq!(script.step_over().await.line, Some(4));
    let mut pause = script.step_out().await;
    if pause.line == Some(7) {
        // The call has returned, but its result is still to be stored.
        assert_eq!(pause.stack(), [("<top-level>", 7)]);
        pause = script.step_over().await;
    }
    assert_eq!(pause.stack(), [("<top-level>", 8)]);

    // Into the standard library, then into CodingPad's own dump().
    assert_eq!(script.step_into().await.stack(), [("<top-level>", 9)]);
    assert!(script.dumps().is_empty());
    assert_eq!(script.step_into().await.stack(), [("<top-level>", 10)]);
    assert_eq!(script.dumps()[0]["v"], 23);
    assert_eq!(script.step_over().await.stack(), [("<top-level>", 11)]);
    // The line's own breakpoint has further locations to step past.
    assert_eq!(script.step_over().await.stack(), [("<top-level>", 12)]);
    assert_eq!(script.output("stdout"), "[32, 14]\n");
    assert_eq!(script.step_over().await.stack(), [("<top-level>", 13)]);
    // Only generated code follows the last line.
    supervisor.debug_step_over(SCRIPT_ID, None).await.unwrap();
    assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);

    let error = supervisor
        .debug_continue(SCRIPT_ID, None)
        .await
        .unwrap_err();
    assert!(error.contains("No active debug session"), "{error}");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn stepping_a_native_main_skips_its_generated_start() {
    if skip_without_debug_adapter("stepping_a_native_main_skips_its_generated_start") {
        return;
    }
    let source = concat!(
        "fn main() {\n",            // 1 <- breakpoint, the second time
        "    let a = 10;\n",        // 2 <- breakpoint, the first time
        "    let b = a + 1;\n",     // 3
        "    println!(\"{b}\");\n", // 4
        "}\n",                      // 5
    );
    let supervisor = Arc::new(Supervisor::default());
    for breakpoint in [2, 1] {
        let mut script = Debugged::start(&supervisor, source, &[breakpoint]);
        // The compiler sets constants before anything on the first line runs,
        // so LLDB can report either line for a breakpoint on it.
        let mut line = script.pause().await.line.unwrap();
        assert!((breakpoint..=2).contains(&line), "{line}");
        while line < 5 {
            let next = script.step_over().await.line.unwrap();
            assert_eq!(next, line + 1, "breakpoint on line {breakpoint}");
            line = next;
        }
        supervisor.debug_step_over(SCRIPT_ID, None).await.unwrap();
        assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);
        assert_eq!(script.output("stdout"), "11\n");
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn variables_come_in_bounded_pages_and_evaluation_is_declined() {
    if skip_without_debug_adapter("variables_come_in_bounded_pages_and_evaluation_is_declined") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = "let many: Vec<u32> = (0..150).collect();\nprintln!(\"{}\", many.len());\n";
    let mut script = Debugged::start(&supervisor, source, &[2]);
    let pause = script.pause().await;
    let frame = pause.frames[0].id;
    let scopes = supervisor
        .debug_scopes(SCRIPT_ID, pause.generation, frame)
        .await
        .unwrap();
    let page = |reference: &Value, start| {
        let reference = reference.as_i64().unwrap();
        supervisor.debug_variables(SCRIPT_ID, pause.generation, reference, start, 100)
    };
    let locals = page(&scopes[0]["variablesReference"], 0).await.unwrap();
    let many = locals.iter().find(|row| row["name"] == "many").unwrap();
    let first = page(&many["variablesReference"], 0).await.unwrap();
    assert_eq!(first.len(), 100);
    assert_eq!(first[99]["value"], "99");
    let second = page(&many["variablesReference"], 100).await.unwrap();
    assert_eq!(second[0]["value"], "100");
    assert_eq!(second[49]["value"], "149");

    let error = supervisor
        .debug_evaluate(SCRIPT_ID, pause.generation, frame, "many", false)
        .await
        .unwrap_err();
    assert!(error.contains("not available for Rust"), "{error}");
    script.resume().await;
    assert!(script.finish().await.unwrap().ok);
    supervisor.shutdown().await;
}

/// A script that reports its own process and one it started, then waits.
const WAITING: &str = concat!(
    "let child = std::process::Command::new(if cfg!(windows) { \"ping\" } else { \"sleep\" })\n",
    "    .args(if cfg!(windows) { &[\"-n\", \"300\", \"127.0.0.1\"][..] } else { &[\"300\"][..] })\n",
    "    .stdout(std::process::Stdio::null())\n",
    "    .spawn().unwrap();\n",
    "codingpad::dump([std::process::id(), child.id()]);\n",
    "loop { std::thread::sleep(std::time::Duration::from_millis(10)); }\n",
);

/// Every process of a debug run: the adapter, any debug server it started, the
/// script, and the script's child.
async fn processes(script: &mut Debugged, paused: bool) -> Vec<u32> {
    let mut ids = Vec::new();
    let mut ready = !paused;
    script
        .until(|event| {
            match event {
                DebugEvent::Kernel { event } if event.method == "dump" => {
                    ids = event.params["node"]["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|item| item["v"].as_u64().unwrap() as u32)
                        .collect();
                }
                DebugEvent::Paused { line, .. } => {
                    assert_eq!(*line, Some(6));
                    ready = true;
                }
                _ => {}
            }
            (ready && !ids.is_empty()).then_some(())
        })
        .await;
    let mut parent = ids[0];
    loop {
        parent = parent_process_id(parent)
            .await
            .expect("The debugged process must be alive");
        if parent == std::process::id() {
            break;
        }
        ids.push(parent);
        assert!(ids.len() < 6, "not started by this test: {ids:?}");
    }
    assert!(ids.len() >= 3, "no adapter above the script: {ids:?}");
    ids
}

async fn assert_exited(processes: Vec<u32>) {
    // The script's child is reaped by whichever process adopted it.
    for id in processes {
        let gone = timeout(Duration::from_secs(1), async {
            while parent_process_id(id).await.is_some() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        assert!(gone.await.is_ok(), "process {id} survived the debug run");
    }
}

/// The parent of a process that is alive, not counting one that has exited but
/// still has to be reaped.
async fn parent_process_id(pid: u32) -> Option<u32> {
    #[cfg(unix)]
    let mut command = Command::new("ps");
    #[cfg(unix)]
    command.args(["-o", "ppid=,stat=", "-p", &pid.to_string()]);
    #[cfg(windows)]
    let mut command = Command::new("powershell.exe");
    #[cfg(windows)]
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!("(Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}').ParentProcessId"),
    ]);
    let output = command.output().await.expect("Could not list processes");
    let text = String::from_utf8(output.stdout).unwrap();
    let mut fields = text.split_whitespace();
    let parent = fields.next()?.parse().expect("Invalid parent process ID");
    let state = fields.next().unwrap_or_default();
    (!state.starts_with('Z')).then_some(parent)
}

#[tokio::test]
async fn stop_ends_a_paused_or_running_script_and_every_process() {
    if skip_without_debug_adapter("stop_ends_a_paused_or_running_script_and_every_process") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    for paused in [true, false] {
        let breakpoints: &[u32] = if paused { &[6] } else { &[] };
        let mut script = Debugged::start(&supervisor, WAITING, breakpoints);
        let processes = processes(&mut script, paused).await;
        stop(&supervisor, &mut script).await;
        assert_exited(processes).await;
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn close_and_shutdown_end_every_process() {
    if skip_without_debug_adapter("close_and_shutdown_end_every_process") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let mut script = Debugged::start(&supervisor, WAITING, &[6]);
    let paused = processes(&mut script, true).await;
    let result = timeout(STOP_WAIT, async {
        supervisor.close(SCRIPT_ID).await;
        script.finish().await
    })
    .await
    .expect("Closing took too long");
    assert_eq!(result.unwrap_err(), "Script was closed");
    assert_exited(paused).await;

    let mut script = Debugged::start(&supervisor, WAITING, &[]);
    let running = processes(&mut script, false).await;
    let result = timeout(STOP_WAIT, async {
        supervisor.shutdown().await;
        script.finish().await.unwrap()
    })
    .await
    .expect("Shutting down took too long");
    assert!(result.stopped);
    assert_exited(running).await;
}

/// Set in the process that `stop_ends_a_script_that_is_compiling_or_starting`
/// runs itself in, to a value of its own. Everything started from there inherits
/// it, which tells a process that outlives its parent from those of other tests.
const ISOLATED: &str = "CODINGPAD_TEST_ISOLATED_RUN";

#[tokio::test]
async fn stop_ends_a_script_that_is_compiling_or_starting() {
    const NAME: &str = "stop_ends_a_script_that_is_compiling_or_starting";
    if skip_without_debug_adapter(NAME) {
        return;
    }
    if std::env::var_os(ISOLATED).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(ISOLATED, format!("{NAME}-{}", std::process::id()))
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("waits.rs");
    let path = path.to_str();
    let source = "loop { std::thread::sleep(std::time::Duration::from_millis(10)); }\n";
    let supervisor = Arc::new(Supervisor::default());
    // The compiler works on this for far longer than the check afterwards waits,
    // so Cargo and the compiler can't be gone just because they finished.
    let slow = concat!(
        "#![allow(long_running_const_eval)]\n",
        "const SLOW: u64 = { let mut n = 0; while n < 2_000_000_000 { n += 1; } n };\n",
        "println!(\"{SLOW}\");\n",
    );
    let mut script = Debugged::start_at(&supervisor, slow, path, &[]);
    #[cfg(target_os = "linux")]
    until_started(&[("cargo", ""), ("rustc", "--crate-name codingpad_")]).await;
    #[cfg(not(target_os = "linux"))]
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop(&supervisor, &mut script).await;
    assert!(!script.reached_the_debugger());
    #[cfg(target_os = "linux")]
    assert_nothing_left("compiling").await;

    // Then stop at ever later points between building and running.
    let mut script = Debugged::start_at(&supervisor, source, path, &[]);
    script
        .until(|event| matches!(event, DebugEvent::Dap { .. }).then_some(()))
        .await;
    #[cfg(target_os = "linux")]
    until_started(&[("codelldb", ""), ("lldb-server", ""), ("codingpad-", "")]).await;
    stop(&supervisor, &mut script).await;
    #[cfg(target_os = "linux")]
    assert_nothing_left("running").await;
    for delay in (0..1800).step_by(150) {
        let mut script = Debugged::start_at(&supervisor, source, path, &[]);
        tokio::time::sleep(Duration::from_millis(delay)).await;
        stop(&supervisor, &mut script).await;
        #[cfg(target_os = "linux")]
        assert_nothing_left(&format!("starting for {delay} ms")).await;
    }
    supervisor.shutdown().await;
}

/// Wait until each of these is running, given the start of its name and part of
/// its arguments. The script and its crate are called `codingpad` and a hash.
#[cfg(target_os = "linux")]
async fn until_started(wanted: &[(&str, &str)]) {
    timeout(WAIT, async {
        loop {
            let running = isolated_processes();
            if wanted.iter().all(|(name, arguments)| {
                running
                    .iter()
                    .any(|process| process.0.starts_with(name) && process.1.contains(arguments))
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{wanted:?} not all in {:#?}", isolated_processes()));
}

#[cfg(target_os = "linux")]
async fn assert_nothing_left(stopped_while: &str) {
    timeout(Duration::from_secs(1), async {
        while !isolated_processes().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let left = isolated_processes();
        panic!("survived Stop while {stopped_while}: {left:#?}")
    });
}

/// The name and arguments of every other process of this isolated run: the adapter,
/// its server, the script, Cargo and compilers, whoever their parent is now.
/// One that has exited but still has to be reaped has no environment.
#[cfg(target_os = "linux")]
fn isolated_processes() -> Vec<(String, String)> {
    let marker = format!("{ISOLATED}={}", std::env::var(ISOLATED).unwrap());
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let environment = std::fs::read(entry.path().join("environ")).ok()?;
            let marked = environment
                .split(|&byte| byte == 0)
                .any(|variable| variable == marker.as_bytes());
            let name = std::fs::read_to_string(entry.path().join("comm")).ok()?;
            let arguments = std::fs::read(entry.path().join("cmdline")).ok()?;
            (marked && pid != std::process::id()).then(|| {
                let arguments = String::from_utf8_lossy(&arguments).replace('\0', " ");
                (name.trim().to_owned(), arguments)
            })
        })
        .collect()
}

async fn stop(supervisor: &Supervisor, script: &mut Debugged) {
    let result = timeout(STOP_WAIT, async {
        supervisor.stop(SCRIPT_ID).await;
        script.finish().await.unwrap()
    })
    .await
    .expect("Stop took too long");
    assert!(result.stopped && !result.ok && !result.cache_cleared);
    assert_eq!(script.reports("run_finished")[0]["ok"], false);
}

#[tokio::test]
async fn debug_neither_reads_nor_writes_the_cache_of_run() {
    if skip_without_debug_adapter("debug_neither_reads_nor_writes_the_cache_of_run") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = |value: &str| format!("codingpad::cache(\"answer\", || {value:?}.to_owned())");
    async fn run(supervisor: &Supervisor, source: &str) -> Vec<Value> {
        let mut dumps = Vec::new();
        let result = supervisor
            .run_language(SCRIPT_ID, source, Language::Rust, |event| {
                if event.method == "dump" {
                    dumps.push(event.params["node"]["v"].clone());
                }
            })
            .await
            .unwrap();
        assert!(result.ok);
        dumps
    }
    assert_eq!(run(&supervisor, &source("run")).await, ["run"]);
    for value in ["debug", "debug again"] {
        let mut script = Debugged::start(&supervisor, &source(value), &[]);
        assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);
        assert_eq!(script.dumps()[0]["v"], value);
    }
    assert_eq!(run(&supervisor, &source("later")).await, ["run"]);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn compile_errors_are_reported_without_starting_the_debugger() {
    if skip_without_debug_adapter("compile_errors_are_reported_without_starting_the_debugger") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    for (source, line) in [
        ("println!(\"never\");\nlet text: String = 5;\n", 2),
        ("---cargo\n[package\n---\nprintln!(\"never\");\n", 2),
    ] {
        let mut script = Debugged::start(&supervisor, source, &[1]);
        let result = script.finish().await.unwrap();
        assert!(!result.ok && !result.stopped);
        let diagnostics = &script.reports("diagnostics")[0]["diagnostics"];
        assert_eq!(diagnostics[0]["line"], line, "{diagnostics}");
        assert_eq!(script.dumps()[0]["kind"], "error");
        assert_eq!(script.reports("run_finished")[0]["ok"], false);
        assert!(!script.reached_the_debugger(), "{:#?}", script.events);
        assert_eq!(script.output("stdout"), "");
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn panics_and_exit_codes_are_reported_as_they_are_by_run() {
    if skip_without_debug_adapter("panics_and_exit_codes_are_reported_as_they_are_by_run") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = "let empty: Vec<i32> = Vec::new();\nprint!(\"unfinished line\");\nlet index = empty.len();\nprintln!(\"{}\", empty[index]);\n";
    let mut script = Debugged::start(&supervisor, source, &[]);
    assert!(!script.finish().await.unwrap().ok);
    let error = script.dumps()[0].clone();
    assert_eq!(error["type"], "Rust panic", "{:#?}", script.events);
    assert!(error["message"].as_str().unwrap().contains("index is 0"));
    assert_eq!(error["traceback"][0]["line"], 4);
    assert_eq!(script.output("stdout"), "unfinished line");

    let mut script = Debugged::start(&supervisor, "std::process::exit(3);\n", &[]);
    assert!(!script.finish().await.unwrap().ok);
    let error = script.dumps()[0].clone();
    assert_eq!(error["type"], "Rust script failed");
    assert!(error["message"].as_str().unwrap().contains('3'), "{error}");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn a_broken_runtime_channel_still_reports_earlier_output() {
    if skip_without_debug_adapter("a_broken_runtime_channel_still_reports_earlier_output") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "use std::io::Write;\n",
        "println!(\"before\");\n",
        // Only the end of a run reports a line without its end.
        "print!(\"unfinished line\");\n",
        "std::io::stdout().flush().unwrap();\n",
        "let variable = |name| std::env::var(name).unwrap();\n",
        "let address = variable(\"CODINGPAD_RUST_OUTPUT\");\n",
        "let mut channel = std::net::TcpStream::connect(address).unwrap();\n",
        "channel.write_all(variable(\"CODINGPAD_RUST_TOKEN\").as_bytes()).unwrap();\n",
        "channel.write_all(b\"not a frame\\n\").unwrap();\n",
        "loop { std::thread::sleep(std::time::Duration::from_millis(10)); }\n",
    );
    let mut script = Debugged::start(&supervisor, source, &[]);
    let error = script.finish().await.unwrap_err();
    assert!(
        error.contains("Could not read from the Rust script"),
        "{error}"
    );
    assert_eq!(script.output("stdout"), "before\nunfinished line");

    // The failed run is over, so the script can be debugged again.
    let mut script = Debugged::start(&supervisor, "40 + 2\n", &[]);
    assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);
    assert_eq!(script.dumps()[0]["v"], 42);
    supervisor.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_signal_pauses_at_the_script_line_that_caused_it() {
    if skip_without_debug_adapter("a_signal_pauses_at_the_script_line_that_caused_it") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = "println!(\"before\");\nstd::process::abort();\n";
    let mut script = Debugged::start(&supervisor, source, &[]);
    let pause = script.pause().await;
    assert_eq!(pause.stack(), [("<top-level>", 2)]);
    assert!(!pause.all_frames[0].script);
    assert_eq!(script.output("stdout"), "before\n");
    assert!(
        script.output("stderr").contains("SIGABRT"),
        "{:#?}",
        script.events
    );
    script.resume().await;
    assert!(!script.finish().await.unwrap().ok);
    supervisor.shutdown().await;
}

struct Greeting;

impl Vault for Greeting {
    fn get(&self, name: &str) -> Result<Option<String>, String> {
        Ok((name == "greeting").then(|| "hello".into()))
    }

    fn set(&self, _: &str, _: &str) -> Result<(), String> {
        Err("Read-only test vault".into())
    }

    fn delete(&self, _: &str) -> Result<(), String> {
        Err("Read-only test vault".into())
    }
}

#[tokio::test]
async fn the_database_and_secrets_work_and_rows_stay_for_paging() {
    if skip_without_debug_adapter("the_database_and_secrets_work_and_rows_stay_for_paging") {
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let connections = Arc::new(ConnectionStore::new(data.path()));
    connections
        .save(Connection {
            id: String::new(),
            name: "test".into(),
            kind: DatabaseKind::Sqlite,
            path: Some(":memory:".into()),
            host: None,
            port: None,
            database: None,
            user: None,
            secret: None,
            tls: TlsMode::default(),
            trust_server_certificate: false,
        })
        .unwrap();
    let secrets = Arc::new(SecretStore::with_vault(data.path(), Arc::new(Greeting)));
    let supervisor = Arc::new(
        Supervisor::with_data_dir_and_secrets(data.path().to_owned(), secrets)
            .with_connections(connections),
    );
    let source = concat!(
        "// codingpad: connection=test\n",
        "use codingpad::{db, dump, secret};\n",
        "dump(secret(\"greeting\"));\n",
        "let rows = db.query(\"SELECT 1 AS n UNION SELECT 2\", &[]).unwrap();\n",
        "dump(rows);\n", // 5 <- breakpoint
    );
    let mut script = Debugged::start(&supervisor, source, &[5]);
    assert_eq!(script.pause().await.line, Some(5));
    assert_eq!(script.dumps()[0]["v"], "hello");
    script.resume().await;
    assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);
    let table = script.dumps()[1].clone();
    assert_eq!(table["kind"], "table");
    let handle = table["handle"].as_str().unwrap();
    let page = supervisor
        .export_page(SCRIPT_ID, handle, Some("1"), 10)
        .await
        .unwrap();
    assert_eq!(page.rows[0][0], 2);
    supervisor.shutdown().await;
}
