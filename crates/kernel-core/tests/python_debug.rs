//! Debugging Python scripts with debugpy. Skipped when it isn't installed,
//! unless `CODINGPAD_REQUIRE_PYTHON_DEBUGGER=1`.
use codingpad_kernel_core::{
    canonical_script_path,
    databases::{Connection, ConnectionStore, DatabaseKind, TlsMode},
    resolve_python_debug_adapter,
    secrets::{SecretStore, Vault},
    DebugBreakpoint, DebugEvent, DebugStackFrame, KernelEvent, Language, RunResult, Supervisor,
};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{process::Command, sync::mpsc, task::JoinHandle, time::timeout};

const WAIT: Duration = Duration::from_secs(30);

fn skip_without_debug_adapter(test_name: &str) -> bool {
    match resolve_python_debug_adapter(None) {
        Ok(_) => false,
        Err(reason) => {
            assert!(
                std::env::var("CODINGPAD_REQUIRE_PYTHON_DEBUGGER").as_deref() != Ok("1"),
                "{test_name}: {reason}"
            );
            eprintln!("SKIPPING {test_name}: {reason}");
            true
        }
    }
}

/// What a kernel has sent so far, in order.
#[derive(Default)]
struct Output {
    stdout: String,
    stderr: String,
    dumps: Vec<Value>,
    /// The part of `stdout` that came from the Evaluate box.
    evaluated: String,
    /// The breakpoints whose condition failed, and why.
    failed: Vec<(DebugBreakpoint, String)>,
    /// How often the adapter paused, including any pause that wasn't shown.
    stops: usize,
}

impl Output {
    fn add(&mut self, event: &KernelEvent) {
        match event.method.as_str() {
            "stream" => {
                let text = event.params["text"].as_str().unwrap();
                if event.params["origin"] == "evaluate" {
                    self.evaluated.push_str(text);
                }
                match event.params["stream"].as_str() {
                    Some("stdout") => self.stdout.push_str(text),
                    _ => self.stderr.push_str(text),
                }
            }
            "dump" => self.dumps.push(event.params["node"].clone()),
            _ => {}
        }
    }

    /// Take in an event that isn't a pause.
    fn note(&mut self, event: DebugEvent) {
        match event {
            DebugEvent::Kernel { event } => self.add(&event),
            DebugEvent::BreakpointError {
                breakpoint,
                message,
            } => self.failed.push((breakpoint, message)),
            DebugEvent::Dap { event, .. } if event == "stopped" => self.stops += 1,
            _ => {}
        }
    }

    fn values(&self) -> Vec<Value> {
        self.dumps.iter().map(|node| node["v"].clone()).collect()
    }
}

#[derive(Debug)]
struct Pause {
    thread_id: i64,
    generation: u64,
    line: Option<u32>,
    source: Option<String>,
    reason: String,
    frames: Vec<DebugStackFrame>,
    all_frames: Vec<DebugStackFrame>,
}

impl Pause {
    fn names(&self) -> Vec<&str> {
        self.frames
            .iter()
            .map(|frame| frame.name.as_str())
            .collect()
    }
}

/// A debug run in progress.
struct Session {
    supervisor: Arc<Supervisor>,
    id: &'static str,
    events: mpsc::UnboundedReceiver<DebugEvent>,
    run: JoinHandle<Result<RunResult, String>>,
    output: Output,
}

impl Session {
    fn start(
        supervisor: &Arc<Supervisor>,
        id: &'static str,
        source: &str,
        path: Option<&Path>,
        breakpoints: &[u32],
    ) -> Self {
        let breakpoints: Vec<_> = breakpoints.iter().copied().map(Into::into).collect();
        Self::start_with(supervisor, id, source, path, &breakpoints, None)
    }

    /// Start with conditional breakpoints. `queued` replaces them as soon as the
    /// session is reserved, before the debugger starts.
    fn start_with(
        supervisor: &Arc<Supervisor>,
        id: &'static str,
        source: &str,
        path: Option<&Path>,
        breakpoints: &[DebugBreakpoint],
        queued: Option<&[DebugBreakpoint]>,
    ) -> Self {
        let (tx, events) = mpsc::unbounded_channel();
        let run = tokio::spawn({
            let supervisor = Arc::clone(supervisor);
            let source = source.to_owned();
            let path = path.map(|path| path.to_string_lossy().into_owned());
            let breakpoints = breakpoints.to_vec();
            let queued = queued.map(<[_]>::to_vec);
            async move {
                let reservation = supervisor
                    .reserve_debug_session_with_breakpoints(id, Language::Python, &breakpoints, &[])
                    .await?;
                if let Some(queued) = queued {
                    supervisor.debug_set_breakpoints(id, &queued).await?;
                }
                let result = supervisor
                    .debug_reserved_language_at_with_data(
                        reservation,
                        &source,
                        path.as_deref(),
                        None,
                        move |event| {
                            let _ = tx.send(event);
                        },
                    )
                    .await;
                // A run that ends early otherwise only shows as a closed channel.
                println!("debug run {id} ended: {result:?}");
                result
            }
        });
        Self {
            supervisor: Arc::clone(supervisor),
            id,
            events,
            run,
            output: Output::default(),
        }
    }

    /// Wait for the next pause, or return `None` if the run ends first.
    async fn pause_or_end(&mut self) -> Option<Pause> {
        timeout(WAIT, async {
            while let Some(event) = self.events.recv().await {
                match event {
                    DebugEvent::Paused {
                        thread_id,
                        generation,
                        line,
                        source,
                        reason,
                        frames,
                        all_frames,
                        exception: _,
                    } => {
                        return Some(Pause {
                            thread_id,
                            generation,
                            line,
                            source,
                            reason,
                            frames,
                            all_frames,
                        })
                    }
                    event => self.output.note(event),
                }
            }
            None
        })
        .await
        .expect("Timed out waiting for a pause")
    }

    async fn pause(&mut self) -> Pause {
        match self.pause_or_end().await {
            Some(pause) => pause,
            None => panic!(
                "The debug run ended before pausing. stderr: {}",
                self.output.stderr
            ),
        }
    }

    /// Wait for the next pause and check its line.
    async fn pause_at(&mut self, line: u32) -> Pause {
        let pause = self.pause().await;
        assert_eq!(pause.line, Some(line), "{pause:?}");
        pause
    }

    /// Read output until `ready`, without the run having to continue.
    async fn wait_for_output(&mut self, ready: impl Fn(&Output) -> bool) {
        timeout(WAIT, async {
            while !ready(&self.output) {
                match self.events.recv().await {
                    Some(event) => self.output.note(event),
                    None => panic!("The debug run ended before the expected output"),
                }
            }
        })
        .await
        .expect("Timed out waiting for output");
    }

    async fn resume(&self) {
        self.supervisor
            .debug_continue(self.id, None)
            .await
            .expect("continue failed");
    }

    async fn step_over(&self, from: &Pause) {
        self.supervisor
            .debug_step_over(self.id, Some(from.thread_id))
            .await
            .expect("step over failed");
    }

    async fn step_into(&self, from: &Pause) {
        self.supervisor
            .debug_step_into(self.id, Some(from.thread_id))
            .await
            .expect("step into failed");
    }

    async fn step_out(&self, from: &Pause) {
        self.supervisor
            .debug_step_out(self.id, Some(from.thread_id))
            .await
            .expect("step out failed");
    }

    /// A page of a scope or variable.
    async fn page(&self, pause: &Pause, row: &Value, start: u32, count: u32) -> Vec<Value> {
        let reference = row["variablesReference"].as_i64().unwrap();
        self.supervisor
            .debug_variables(self.id, pause.generation, reference, start, count)
            .await
            .unwrap_or_else(|error| panic!("{row}: {error}"))
    }

    async fn children(&self, pause: &Pause, row: &Value) -> Vec<Value> {
        self.page(pause, row, 0, 100).await
    }

    async fn scopes(&self, pause: &Pause, frame: usize) -> Vec<Value> {
        self.supervisor
            .debug_scopes(self.id, pause.generation, pause.frames[frame].id)
            .await
            .unwrap()
    }

    /// The local variables of the script frame at `frame`, where 0 is the top,
    /// by name: the order Python keeps them in differs between versions.
    async fn locals(&self, pause: &Pause, frame: usize) -> Vec<Value> {
        let scopes = self.scopes(pause, frame).await;
        assert_eq!(scopes[0]["name"], "Locals");
        let mut rows = self.children(pause, &scopes[0]).await;
        rows.sort_by_key(|row| row["name"].to_string());
        rows
    }

    async fn ask(&self, pause: &Pause, frame: usize, expression: &str, hover: bool) -> Value {
        let result = self
            .supervisor
            .debug_evaluate(
                self.id,
                pause.generation,
                pause.frames[frame].id,
                expression,
                hover,
            )
            .await
            .unwrap_or_else(|error| panic!("{expression}: {error}"));
        println!("{expression:?} (hover {hover}) -> {result:.300}");
        result
    }

    async fn hover(&self, pause: &Pause, name: &str) -> Value {
        self.ask(pause, 0, name, true).await
    }

    async fn evaluate(&self, pause: &Pause, expression: &str) -> Value {
        self.ask(pause, 0, expression, false).await
    }

    /// The value of an expression that evaluates to a scalar.
    async fn value(&self, pause: &Pause, expression: &str) -> Value {
        let result = self.evaluate(pause, expression).await;
        assert_eq!(result["kind"], "dump", "{expression}: {result}");
        result["node"]["v"].clone()
    }

    async fn error(&self, pause: &Pause, expression: &str) -> String {
        let result = self.evaluate(pause, expression).await;
        assert_eq!(result["kind"], "error", "{expression}: {result}");
        result["message"].as_str().unwrap().to_owned()
    }

    async fn expand(&self, pause: &Pause, handle: &Value, cursor: Option<&str>) -> Value {
        self.supervisor
            .debug_evaluate_expand(
                self.id,
                pause.generation,
                pause.frames[0].id,
                handle.as_str().unwrap(),
                cursor,
                100,
            )
            .await
            .unwrap()
    }

    /// The run must end by itself, without another pause.
    async fn finish(mut self) -> (RunResult, Output) {
        if let Some(pause) = self.pause_or_end().await {
            panic!("Unexpected pause: {pause:?}");
        }
        let result = timeout(WAIT, self.run)
            .await
            .expect("Timed out waiting for the debug run to end")
            .expect("debug task panicked")
            .expect("debug run returned an error");
        assert!(!result.stopped);
        (result, self.output)
    }

    async fn finish_ok(self) -> Output {
        let (result, output) = self.finish().await;
        assert!(result.ok, "stderr: {}", output.stderr);
        output
    }
}

/// An ordinary run in the warm kernel.
async fn run(supervisor: &Supervisor, id: &str, source: &str, path: Option<&Path>) -> Output {
    let mut output = Output::default();
    let path = path.map(|path| path.to_string_lossy().into_owned());
    let result = timeout(
        WAIT,
        supervisor.run_language_at(id, source, Language::Python, path.as_deref(), |event| {
            output.add(&event)
        }),
    )
    .await
    .expect("run timed out")
    .expect("run failed");
    assert!(result.ok, "stderr: {}", output.stderr);
    output
}

fn save(folder: &Path, name: &str, source: &str) -> std::path::PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, source).unwrap();
    path
}

fn canonical(path: &Path) -> String {
    canonical_script_path(path)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[tokio::test]
async fn python_debug_pauses_at_two_breakpoints_continues_and_run_ignores_breakpoints() {
    if skip_without_debug_adapter(
        "python_debug_pauses_at_two_breakpoints_continues_and_run_ignores_breakpoints",
    ) {
        return;
    }
    let source = concat!(
        "a = 10\n",
        "print('before')\n",
        "b = a + 5\n", // 3 <- breakpoint
        "import sys; print('mid', b, file=sys.stderr)\n",
        "c = b * 2\n", // 5 <- breakpoint
        "dump(c)\n",
    );
    // Characters that are special in debugpy's path rules, and a space.
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().join("a [1] b");
    std::fs::create_dir(&folder).unwrap();
    let path = save(&folder, "two breakpoints.py", source);
    let supervisor = Arc::new(Supervisor::default());

    // Each run gets a new kernel, so its breakpoints must bind again.
    for _ in 0..2 {
        let mut session = Session::start(&supervisor, "two", source, Some(&path), &[3, 5]);
        let first = session.pause_at(3).await;
        assert_eq!(first.reason, "breakpoint");
        assert_eq!(first.source.as_deref(), Some(canonical(&path).as_str()));
        assert_eq!(first.names(), ["<module>"]);
        // Output from before a breakpoint appears while paused at it.
        session
            .wait_for_output(|output| output.stdout == "before\n")
            .await;
        assert!(session.output.dumps.is_empty());
        session.resume().await;

        session.pause_at(5).await;
        session
            .wait_for_output(|output| output.stderr == "mid 15\n")
            .await;
        session.resume().await;

        let output = session.finish_ok().await;
        assert_eq!(output.stdout, "before\n");
        assert_eq!(output.stderr, "mid 15\n");
        assert_eq!(output.values(), [json!(30)]);
    }

    let output = run(&supervisor, "two", source, Some(&path)).await;
    assert_eq!(output.values(), [json!(30)]);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_uses_the_editor_text_for_unsaved_and_edited_scripts() {
    if skip_without_debug_adapter(
        "python_debug_uses_the_editor_text_for_unsaved_and_edited_scripts",
    ) {
        return;
    }
    let source = "a = 1\n\n\nb = a + 1\ndump(b)\n";
    let supervisor = Arc::new(Supervisor::default());

    let mut unsaved = Session::start(&supervisor, "unsaved", source, None, &[4]);
    let pause = unsaved.pause_at(4).await;
    assert!(pause.frames[0].script);
    unsaved.resume().await;
    assert_eq!(unsaved.finish_ok().await.values(), [json!(2)]);

    // Line 4 has no code in the file on disk, so debugpy would move the
    // breakpoint if it looked there.
    let folder = tempfile::tempdir().unwrap();
    let path = save(folder.path(), "edited.py", "a = 1\nb = 5\n\n\n\ndump(b)\n");
    let mut edited = Session::start(&supervisor, "edited", source, Some(&path), &[4]);
    let pause = edited.pause_at(4).await;
    // The temporary copy it runs from is never reported.
    let saved = canonical(&path);
    assert_eq!(pause.source.as_ref(), Some(&saved));
    assert_eq!(pause.frames[0].source.as_ref(), Some(&saved));
    assert_eq!(pause.all_frames[0].source.as_ref(), Some(&saved));
    assert!(pause.frames[0].script && pause.all_frames[0].script);
    edited.resume().await;
    assert_eq!(edited.finish_ok().await.values(), [json!(2)]);

    for (source, line, message) in [
        ("def f():\n    raise ValueError('no')\nf()\n", 2, "no"),
        ("a = 1\nb = = 2\n", 2, "invalid syntax (edited.py, line 2)"),
    ] {
        let failing = Session::start(&supervisor, "edited", source, Some(&path), &[]);
        let (result, output) = failing.finish().await;
        assert!(!result.ok);
        let error = output
            .dumps
            .iter()
            .find(|node| node["kind"] == "error")
            .unwrap_or_else(|| panic!("no error in {:?}", output.dumps));
        assert_eq!(error["message"], message);
        let frames = error["traceback"].as_array().unwrap();
        assert!(!frames.is_empty());
        for frame in frames {
            assert_eq!(frame["file"], saved);
            assert_eq!(frame["script"], true);
        }
        assert_eq!(frames.last().unwrap()["line"], line);
    }
    // Debugging must not save the file.
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "a = 1\nb = 5\n\n\n\ndump(b)\n"
    );
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_steps_over_into_and_out_within_the_script() {
    if skip_without_debug_adapter("python_debug_steps_over_into_and_out_within_the_script") {
        return;
    }
    let source = concat!(
        "import json, textwrap\n",                // 1
        "def add(x, y):\n",                       // 2
        "    total = x + y\n",                    // 3
        "    return total\n",                     // 4
        "\n",                                     // 5
        "a = 10\n",                               // 6 <- breakpoint
        "b = add(a, 5)\n",                        // 7
        "c = json.loads(json.dumps([b]))\n",      // 8
        "dump(c[0])\n",                           // 9
        "d = cache('k', lambda: 7)\n",            // 10
        "e = add(b, d)\n",                        // 11
        "s = sorted([3, 1], key=lambda n: -n)\n", // 12
        "dump(e)\n",                              // 13
        "print('end')\n",                         // 14
    );
    let folder = tempfile::tempdir().unwrap();
    let path = save(folder.path(), "stepping.py", source);
    let expected = canonical(&path);
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "step", source, Some(&path), &[6]);

    let mut pause = session.pause_at(6).await;
    session.step_over(&pause).await;
    pause = session.pause_at(7).await;
    assert_eq!(pause.reason, "step");

    session.step_into(&pause).await;
    pause = session.pause_at(3).await;
    assert_eq!(pause.names(), ["add", "<module>"]);
    assert_eq!(pause.frames[1].line, Some(7));
    assert!(pause
        .frames
        .iter()
        .all(|frame| frame.script && frame.source.as_deref() == Some(expected.as_str())));
    session.step_over(&pause).await;
    pause = session.pause_at(4).await;
    session.step_out(&pause).await;
    pause = session.pause().await;
    assert_eq!(pause.names(), ["<module>"]);
    if pause.line == Some(7) {
        // The assignment to `b` is still to do.
        session.step_over(&pause).await;
        pause = session.pause().await;
    }
    assert_eq!(pause.line, Some(8), "{pause:?}");

    // The standard library and dump() are not the script's code.
    session.step_into(&pause).await;
    pause = session.pause_at(9).await;
    session.step_into(&pause).await;
    pause = session.pause_at(10).await;

    // cache() isn't either, but the function it calls is.
    session.step_into(&pause).await;
    pause = session.pause_at(10).await;
    assert_eq!(pause.names(), ["<lambda>", "<module>"]);
    session.step_out(&pause).await;
    pause = session.pause().await;
    if pause.line == Some(10) {
        session.step_over(&pause).await;
        pause = session.pause().await;
    }
    assert_eq!(pause.line, Some(11), "{pause:?}");

    session.step_over(&pause).await;
    pause = session.pause_at(12).await;
    session.step_over(&pause).await;
    pause = session.pause_at(13).await;
    // There is nothing of the script to return to from its top level.
    session.step_out(&pause).await;
    let output = session.finish_ok().await;
    assert_eq!(output.values(), [json!(15), json!(22)]);
    assert_eq!(output.stdout, "end\n");
    supervisor.shutdown().await;
}

/// Build a small wheel, so that package tests never depend on PyPI.
fn package_fixture(folder: &Path) -> String {
    let output = std::process::Command::new("uv")
        .args(["run", "--offline", "--no-project", "--no-config", "--no-python-downloads", "python", "-c", r#"
import pathlib, sys, zipfile
folder = pathlib.Path(sys.argv[1])
name = 'cpad_debug_fixture'
wheel = folder / f'{name}-1-py3-none-any.whl'
info = f'{name}-1.dist-info'
with zipfile.ZipFile(wheel, 'w') as z:
    z.writestr(f'{name}.py', 'def double(n):\n    result = n * 2\n    return result\n\ndef call(function):\n    return function()\n')
    z.writestr(f'{info}/METADATA', f'Metadata-Version: 2.1\nName: {name}\nVersion: 1\n')
    z.writestr(f'{info}/WHEEL', 'Wheel-Version: 1.0\nGenerator: CodingPad test\nRoot-Is-Purelib: true\nTag: py3-none-any\n')
    z.writestr(f'{info}/RECORD', '')
print(f'{name} @ {wheel.as_uri()}')
"#])
        .arg(folder)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[tokio::test]
async fn python_debug_steps_over_inline_packages_but_into_their_callbacks() {
    if skip_without_debug_adapter(
        "python_debug_steps_over_inline_packages_but_into_their_callbacks",
    ) {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let source = format!(
        concat!(
            "# /// script\n",
            "# dependencies = [{}]\n",
            "# ///\n",
            "import cpad_debug_fixture as fixture\n", // 4 <- breakpoint
            "def callback():\n",                      // 5
            "    return 5\n",                         // 6
            "a = fixture.double(21)\n",               // 7
            "b = fixture.call(callback)\n",           // 8
            "dump(a + b)\n",                          // 9
        ),
        serde_json::to_string(&package_fixture(folder.path())).unwrap()
    );
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "package", &source, None, &[4]);
    let mut pause = session.pause_at(4).await;
    session.step_into(&pause).await;
    pause = session.pause_at(5).await;
    session.step_over(&pause).await;
    pause = session.pause_at(7).await;
    session.step_into(&pause).await;
    pause = session.pause_at(8).await;
    session.step_into(&pause).await;
    pause = session.pause_at(6).await;
    assert_eq!(pause.names(), ["callback", "<module>"]);
    session.resume().await;
    assert_eq!(session.finish_ok().await.values(), [json!(47)]);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_pauses_in_threads_and_coroutines() {
    if skip_without_debug_adapter("python_debug_pauses_in_threads_and_coroutines") {
        return;
    }
    let source = concat!(
        "import asyncio, threading\n",
        "found = []\n",
        "def work():\n",
        "    found.append('thread')\n", // 4 <- breakpoint
        "async def main():\n",
        "    await asyncio.sleep(0.01)\n", // 6 <- breakpoint
        "    found.append('task')\n",
        "worker = threading.Thread(target=work)\n",
        "worker.start()\n",
        "worker.join()\n",
        "asyncio.run(main())\n",
        "dump(' '.join(found))\n",
    );
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "threads", source, None, &[4, 6]);
    let pause = session.pause_at(4).await;
    assert_eq!(pause.names(), ["work"]);
    session.resume().await;
    let pause = session.pause_at(6).await;
    assert_eq!(pause.names().first(), Some(&"main"));
    session.step_over(&pause).await;
    session.pause_at(7).await;
    session.resume().await;
    assert_eq!(session.finish_ok().await.values(), [json!("thread task")]);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_steps_left_in_a_background_thread_do_not_block_previews() {
    if skip_without_debug_adapter(
        "python_debug_steps_left_in_a_background_thread_do_not_block_previews",
    ) {
        return;
    }
    // The step from line 6 finishes when the event is set, after the run.
    let source = concat!(
        "import threading\n",
        "ready, finish = threading.Event(), threading.Event()\n",
        "def work():\n",
        "    ready.set()\n",
        "    n = 1\n",
        "    finish.wait()\n", // 6 <- breakpoint
        "    n += 1\n",
        "threading.Thread(target=work, daemon=True).start()\n",
        "ready.wait()\n",
        "class Item:\n",
        "    __slots__ = ()\n",
        "    def __repr__(self):\n",
        "        finish.set()\n",
        "        threading.Event().wait(0.5)\n",
        "        return 'item'\n",
        "x = Item()\n",
        "for _ in range(8): x = (x,)\n",
        "threading.Event().wait(0.5)\n",
        "dump(x)\n",
    );
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "background", source, None, &[6]);
    let pause = session.pause_at(6).await;
    session.step_over(&pause).await;
    let output = session.finish_ok().await;
    let expanded = expand_fully(&supervisor, "background", &output.dumps[0]).await;
    assert!(expanded.to_string().contains("item"), "{expanded}");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_breakpoints_can_change_while_paused() {
    if skip_without_debug_adapter("python_debug_breakpoints_can_change_while_paused") {
        return;
    }
    let source = "a = 1\na += 1\na += 1\na += 1\ndump(a)\n";
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "toggle", source, None, &[1, 2]);
    session.pause_at(1).await;
    supervisor
        .debug_set_breakpoints("toggle", &[4.into()])
        .await
        .unwrap();
    session.resume().await;
    session.pause_at(4).await;
    session.resume().await;
    assert_eq!(session.finish_ok().await.values(), [json!(4)]);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_script_errors_match_run() {
    if skip_without_debug_adapter("python_debug_script_errors_match_run") {
        return;
    }
    let source = "def fail():\n    raise ValueError('boom')\n\nfail()\n";
    let supervisor = Arc::new(Supervisor::default());
    let session = Session::start(&supervisor, "errors", source, None, &[]);
    let (result, output) = session.finish().await;
    assert!(!result.ok);

    let mut ran = Output::default();
    let result = supervisor
        .run_language("errors", source, Language::Python, |event| ran.add(&event))
        .await
        .unwrap();
    assert!(!result.ok);
    let lines = |output: &Output| {
        let error = output
            .dumps
            .iter()
            .find(|node| node["kind"] == "error")
            .unwrap_or_else(|| panic!("no error in {:?}", output.dumps))
            .clone();
        let frames: Vec<_> = error["traceback"]
            .as_array()
            .unwrap()
            .iter()
            .map(|frame| {
                (
                    frame["line"].clone(),
                    frame["function"].clone(),
                    frame["text"].clone(),
                    frame["script"].clone(),
                )
            })
            .collect();
        (error["type"].clone(), error["message"].clone(), frames)
    };
    assert_eq!(lines(&output), lines(&ran));

    // A syntax error is reported the same way, rather than by the debugger.
    let session = Session::start(&supervisor, "errors", "a = 1\nb = = 2\n", None, &[1]);
    let (result, output) = session.finish().await;
    assert!(!result.ok);
    assert!(output
        .dumps
        .iter()
        .any(|node| node["kind"] == "error" && node["type"] == "SyntaxError"));
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_sees_the_same_environment_as_run() {
    if skip_without_debug_adapter("python_debug_sees_the_same_environment_as_run") {
        return;
    }
    let source = concat!(
        "import os, sys\n",
        "dump('\\n'.join(f'{name}={os.environ[name]}' for name in sorted(os.environ)))\n",
        "dump(os.getcwd())\n",
        "dump(__file__)\n",
        "dump(__name__)\n",
        "dump(sys.executable)\n",
        "dump('\\n'.join(p for p in sys.path if 'runtime' not in p))\n",
        "dump(sys.flags.isolated)\n",
        "try:\n    input()\nexcept RuntimeError as error:\n    dump(str(error))\n",
        "dump(' '.join(sorted(k for k in globals() if 'codingpad' not in k)))\n",
        "import subprocess\n",
        "subprocess.run([sys.executable, '-c', 'print(\"child\")'], check=True)\n",
        "names = ['DEBUGPY_RUNNING', 'PYDEVD_USE_FRAME_EVAL', 'PYTHONIOENCODING', 'PYTHONUNBUFFERED']\n",
        "dump(' '.join(str(os.environ.get(name)) for name in names))\n",
    );
    let folder = tempfile::tempdir().unwrap();
    let path = save(folder.path(), "environment.py", source);
    let supervisor = Arc::new(Supervisor::default());
    let ran = run(&supervisor, "same", source, Some(&path)).await;
    let debugged = Session::start(&supervisor, "same", source, Some(&path), &[])
        .finish_ok()
        .await;
    assert_eq!(debugged.values(), ran.values());
    assert_eq!(debugged.stdout, ran.stdout);
    assert_eq!(debugged.stdout.trim_end(), "child"); // Windows adds a CR.
    if std::env::var_os(DEBUGPY_VARIABLES_SET).is_some() {
        let values = DEBUGPY_VARIABLES.map(|(_, value)| value).join(" ");
        assert_eq!(debugged.values().last().unwrap(), &json!(values));
    }
    supervisor.shutdown().await;
}

const DEBUGPY_VARIABLES_SET: &str = "CODINGPAD_TEST_DEBUGPY_VARIABLES_SET";
/// The variables debugpy sets for itself, with values it wouldn't choose.
const DEBUGPY_VARIABLES: [(&str, &str); 4] = [
    ("DEBUGPY_RUNNING", "true"),
    ("PYDEVD_USE_FRAME_EVAL", "0"),
    ("PYTHONIOENCODING", "ascii"),
    ("PYTHONUNBUFFERED", "yes"),
];

/// Run one of these tests in a process of its own, for an environment that the
/// others don't share.
async fn run_alone(test_name: &str, change_environment: impl FnOnce(&mut Command)) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([test_name, "--exact", "--nocapture"])
        .kill_on_drop(true);
    change_environment(&mut command);
    // The slowest of them takes about 90 seconds on Windows.
    let output = timeout(WAIT * 10, command.output()).await;
    let output = output.expect("timed out").unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The same again where the app was started with those variables already set.
#[tokio::test]
async fn python_debug_keeps_the_variables_debugpy_would_replace() {
    if skip_without_debug_adapter("python_debug_keeps_the_variables_debugpy_would_replace") {
        return;
    }
    run_alone("python_debug_sees_the_same_environment_as_run", |command| {
        command
            .envs(DEBUGPY_VARIABLES)
            .env(DEBUGPY_VARIABLES_SET, "1");
    })
    .await;
}

#[tokio::test]
async fn python_debug_reads_secrets_and_connections_and_binds_breakpoints_set_while_starting() {
    if skip_without_debug_adapter(
        "python_debug_reads_secrets_and_connections_and_binds_breakpoints_set_while_starting",
    ) {
        return;
    }

    struct GatedVault {
        entered: StdMutex<Option<std::sync::mpsc::Sender<()>>>,
        release: StdMutex<Option<std::sync::mpsc::Receiver<()>>>,
    }
    impl Vault for GatedVault {
        fn get(&self, key: &str) -> Result<Option<String>, String> {
            if let Some(entered) = self.entered.lock().unwrap().take() {
                let _ = entered.send(());
            }
            if let Some(release) = self.release.lock().unwrap().take() {
                let _ = release.recv_timeout(Duration::from_secs(10));
            }
            Ok(Some(format!("value of {key}")))
        }
        fn set(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("secrets.json"), "[\"api_key\"]").unwrap();
    let database = folder.path().join("sample.sqlite");
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch("CREATE TABLE items(name TEXT); INSERT INTO items VALUES ('Ada');")
        .unwrap();
    let connections = Arc::new(ConnectionStore::new(folder.path()));
    connections
        .save(Connection {
            id: String::new(),
            name: "sample".into(),
            kind: DatabaseKind::Sqlite,
            path: Some(database.to_string_lossy().into()),
            host: None,
            port: None,
            database: None,
            user: None,
            secret: None,
            tls: TlsMode::Prefer,
            trust_server_certificate: false,
        })
        .unwrap();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let vault = Arc::new(GatedVault {
        entered: StdMutex::new(Some(entered_tx)),
        release: StdMutex::new(Some(release_rx)),
    });
    let supervisor = Arc::new(
        Supervisor::with_data_dir_and_secrets(
            folder.path().into(),
            Arc::new(SecretStore::with_vault(folder.path(), vault)),
        )
        .with_connections(connections),
    );

    let source = concat!(
        "# codingpad: connection=sample\n",
        "key = secret('api_key')\n",
        "dump(key)\n", // 3 <- set while starting
        "dump(db.query('select name from items'))\n",
    );
    let mut session = Session::start(&supervisor, "inputs", source, None, &[]);
    tokio::task::spawn_blocking(move || entered.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("The debug run never read its secrets");
    supervisor
        .debug_set_breakpoints("inputs", &[3.into()])
        .await
        .unwrap();
    release.send(()).unwrap();

    session.pause_at(3).await;
    session.resume().await;
    let output = session.finish_ok().await;
    assert_eq!(output.dumps[0]["v"], "value of api_key");
    assert_eq!(output.dumps[1]["kind"], "table");
    assert_eq!(output.dumps[1]["rows"][0][0]["v"], "Ada");
    supervisor.shutdown().await;
}

fn handle(node: &Value) -> Option<String> {
    if node["kind"] == "lazy" {
        return node["handle"].as_str().map(str::to_owned);
    }
    let fields = node["fields"].as_array().into_iter().flatten();
    fields
        .map(|field| &field["value"])
        .chain(node["items"].as_array().into_iter().flatten())
        .find_map(handle)
}

/// Expand lazy values until none are left.
async fn expand_fully(supervisor: &Supervisor, id: &str, node: &Value) -> Value {
    let mut node = node.clone();
    while let Some(lazy) = handle(&node) {
        node = timeout(WAIT, supervisor.expand(id, &lazy, None, None))
            .await
            .expect("expanding hung")
            .expect("expanding failed")
            .node;
    }
    node
}

#[tokio::test]
async fn python_debug_retains_its_kernel_for_expand_paging_and_export_until_the_next_run() {
    if skip_without_debug_adapter(
        "python_debug_retains_its_kernel_for_expand_paging_and_export_until_the_next_run",
    ) {
        return;
    }
    // Expanding the nested value calls `__repr__`, which is script code.
    let nested = |text: &str| {
        format!(
            concat!(
                "class Item:\n",
                "    __slots__ = ()\n",
                "    def __repr__(self):\n",
                "        text = '{}'\n", // 4 <- breakpoint in debug runs
                "        return text\n",
                "x = Item()\n",
                "for _ in range(8): x = (x,)\n",
                "dump(x)\n",
            ),
            text
        )
    };
    let supervisor = Arc::new(Supervisor::default());
    let warm = run(
        &supervisor,
        "keep",
        &format!("cache('k', lambda: 'warm')\n{}", nested("from warm")),
        None,
    )
    .await;
    let warm_handle = handle(&warm.dumps[0]).expect("a lazy value");

    let source = format!(
        "{}rows = [{{'name': f'row {{i}}', 'score': i}} for i in range(120)]\ndump(rows)\n",
        nested("from debug")
    );
    // Step off the last line as well, so a step is still pending at the end.
    let mut session = Session::start(&supervisor, "keep", &source, None, &[4, 10]);
    let pause = session.pause_at(10).await;
    session.step_over(&pause).await;
    let output = session.finish_ok().await;
    let expanded = expand_fully(&supervisor, "keep", &output.dumps[0]).await;
    assert!(expanded.to_string().contains("from debug"), "{expanded}");

    let table = output.dumps[1]["handle"].as_str().unwrap();
    let page = supervisor
        .expand("keep", table, Some("100"), Some(100))
        .await
        .unwrap();
    assert_eq!(page.node["rows"].as_array().unwrap().len(), 20);
    assert_eq!(page.node["rows"][0][1]["v"], 100);
    let exported = supervisor
        .export_page("keep", table, None, 1000)
        .await
        .unwrap();
    assert_eq!(exported.rows.len(), 120);

    // Stop ends the debug kernel. Its results never fall back to the warm one.
    let mut session = Session::start(&supervisor, "keep", "a = 1\ndump(a)\n", None, &[2]);
    session.pause_at(2).await;
    supervisor.stop("keep").await;
    assert!(session.run.await.unwrap().unwrap().stopped);
    let error = supervisor
        .expand("keep", &warm_handle, None, None)
        .await
        .unwrap_err();
    assert!(error.contains("no longer available"), "{error}");

    // Run goes back to the warm kernel and its cache.
    let after = run(
        &supervisor,
        "keep",
        &format!("dump(cache('k', lambda: 'lost'))\n{}", nested("back")),
        None,
    )
    .await;
    assert_eq!(after.dumps[0]["v"], "warm");
    let expanded = expand_fully(&supervisor, "keep", &after.dumps[1]).await;
    assert!(expanded.to_string().contains("back"), "{expanded}");

    // Reset ends a retained debug kernel too.
    let output = Session::start(&supervisor, "keep", &nested("reset"), None, &[])
        .finish_ok()
        .await;
    let lazy = handle(&output.dumps[0]).unwrap();
    supervisor.reset("keep").await.unwrap();
    let error = supervisor
        .expand("keep", &lazy, None, None)
        .await
        .unwrap_err();
    assert!(error.contains("no longer available"), "{error}");
    supervisor.shutdown().await;
}

/// The processes of a debug run: debugpy's adapter and launcher, the kernel,
/// and a process the script started. Each has its PID and its parent's.
struct Processes(Vec<(&'static str, u32, u32)>);

impl Processes {
    async fn assert_exited(self) {
        for (name, pid, parent) in self.0 {
            let found = parent_process_id(pid).await;
            // Windows soon gives a PID to another process, such as one of
            // another test. One that survived would still have the same parent.
            let exited = found.is_none() || (cfg!(windows) && found != Some(parent));
            assert!(exited, "{name} (PID {pid}) survived the debug session");
        }
    }
}

async fn parent_process_id(pid: u32) -> Option<u32> {
    #[cfg(unix)]
    let mut command = Command::new("ps");
    #[cfg(unix)]
    command.args(["-o", "ppid=", "-p", &pid.to_string()]);
    #[cfg(windows)]
    let mut command = Command::new("powershell.exe");
    #[cfg(windows)]
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!("(Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}').ParentProcessId"),
    ]);
    let output = command
        .output()
        .await
        .expect("Could not query process tree");
    let parent = std::str::from_utf8(&output.stdout).unwrap().trim();
    #[cfg(unix)]
    if !output.status.success() {
        assert_eq!(output.status.code(), Some(1));
        assert!(parent.is_empty() && output.stderr.is_empty());
    }
    #[cfg(windows)]
    assert!(output.status.success(), "{:?}", output.stderr);
    (!parent.is_empty()).then(|| parent.parse().expect("Invalid parent process ID"))
}

/// Start a script that reports its processes and then waits, either in Python
/// or at a breakpoint.
async fn start_waiting(
    supervisor: &Arc<Supervisor>,
    id: &'static str,
    paused: bool,
) -> (Session, Processes) {
    let source = concat!(
        "import os, subprocess, sys, time\n",
        "child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(600)'])\n",
        "dump(os.getpid())\n",
        "dump(child.pid)\n",
        "while True: time.sleep(600)\n", // 5 <- breakpoint
    );
    let breakpoints: &[u32] = if paused { &[5] } else { &[] };
    let mut session = Session::start(supervisor, id, source, None, breakpoints);
    if paused {
        session.pause_at(5).await;
    }
    session
        .wait_for_output(|output| output.dumps.len() == 2)
        .await;
    let pid = |index: usize| session.output.dumps[index]["v"].as_u64().unwrap() as u32;
    let (kernel, child) = (pid(0), pid(1));

    // A virtual environment's python.exe on Windows is itself a launcher, so
    // allow for more processes between the kernel and this test.
    let mut processes = vec![("script's child", child, kernel)];
    let mut process = kernel;
    while process != std::process::id() {
        let name = if process == kernel {
            "kernel"
        } else {
            "debugpy process"
        };
        let parent = parent_process_id(process)
            .await
            .expect("The debug session's processes must be alive");
        processes.push((name, process, parent));
        assert!(processes.len() < 10, "{processes:?}");
        process = parent;
    }
    assert!(processes.len() >= 4, "{processes:?}");
    (session, Processes(processes))
}

async fn assert_stop_keeps_warm_kernel_intact(paused: bool) {
    let supervisor = Arc::new(Supervisor::default());
    let warm = run(
        &supervisor,
        "warm",
        "import os\ndump(cache('pid', os.getpid))",
        None,
    )
    .await;
    let (session, processes) = start_waiting(&supervisor, "warm", paused).await;
    // One deadline covers Stop and the debug run returning to the tab.
    let result = timeout(Duration::from_secs(2), async {
        supervisor.stop("warm").await;
        session.run.await.unwrap().unwrap()
    })
    .await
    .expect("The debug run did not return within 2 seconds of Stop");
    assert!(result.stopped);
    assert!(!result.ok);
    assert!(!result.cache_cleared);
    processes.assert_exited().await;

    let after = run(
        &supervisor,
        "warm",
        "import os\nassert cache('pid', lambda: 0) == os.getpid()\ndump(os.getpid())",
        None,
    )
    .await;
    assert_eq!(after.values(), warm.values());
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_stop_while_paused_keeps_warm_kernel_intact() {
    if skip_without_debug_adapter("python_debug_stop_while_paused_keeps_warm_kernel_intact") {
        return;
    }
    assert_stop_keeps_warm_kernel_intact(true).await;
}

#[tokio::test]
async fn python_debug_stop_while_running_keeps_warm_kernel_intact() {
    if skip_without_debug_adapter("python_debug_stop_while_running_keeps_warm_kernel_intact") {
        return;
    }
    assert_stop_keeps_warm_kernel_intact(false).await;
}

#[tokio::test]
async fn python_debug_close_while_paused_ends_its_processes() {
    if skip_without_debug_adapter("python_debug_close_while_paused_ends_its_processes") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let (session, processes) = start_waiting(&supervisor, "close", true).await;
    let result = timeout(Duration::from_secs(2), async {
        supervisor.close("close").await;
        session.run.await.unwrap()
    })
    .await
    .expect("Closing the paused tab hung");
    assert_eq!(result.unwrap_err(), "Script was closed");
    processes.assert_exited().await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_shutdown_ends_active_and_retained_processes() {
    if skip_without_debug_adapter("python_debug_shutdown_ends_active_and_retained_processes") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let retained = Session::start(
        &supervisor,
        "retained",
        "import os\ndump(os.getpid())",
        None,
        &[],
    )
    .finish_ok()
    .await;
    let retained = retained.dumps[0]["v"].as_u64().unwrap() as u32;
    let retained_parent = parent_process_id(retained).await.unwrap();

    let (paused, paused_processes) = start_waiting(&supervisor, "paused", true).await;
    let (running, running_processes) = start_waiting(&supervisor, "running", false).await;
    timeout(Duration::from_secs(2), async {
        supervisor.shutdown().await;
        assert!(paused.run.await.unwrap().unwrap().stopped);
        assert!(running.run.await.unwrap().unwrap().stopped);
    })
    .await
    .expect("Shutting down with active debug sessions hung");
    paused_processes.assert_exited().await;
    running_processes.assert_exited().await;
    Processes(vec![("retained kernel", retained, retained_parent)])
        .assert_exited()
        .await;
}

fn copy_folder(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// The command lines of running processes that contain `text`.
#[cfg(target_os = "linux")]
async fn commands_containing(text: &str) -> Vec<String> {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|process| std::fs::read(process.path().join("cmdline")).ok())
        .map(|command| String::from_utf8_lossy(&command).replace('\0', " "))
        .filter(|command| command.contains(text))
        .collect()
}

#[cfg(windows)]
async fn commands_containing(text: &str) -> Vec<String> {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-CimInstance Win32_Process).CommandLine",
        ])
        .output()
        .await
        .expect("Could not list processes");
    assert!(output.status.success(), "{:?}", output.stderr);
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|command| command.contains(text))
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(any(target_os = "linux", windows))]
const DEBUGPY_TO_COPY: &str = "CODINGPAD_TEST_DEBUGPY_TO_COPY";

/// Stop has to work at every point of the startup, including after debugpy has
/// started the kernel but before it has reported the process.
#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn python_debug_stop_while_starting_leaves_no_processes() {
    const NAME: &str = "python_debug_stop_while_starting_leaves_no_processes";
    let debugpy = match std::env::var_os(DEBUGPY_TO_COPY) {
        Some(debugpy) => debugpy.into(),
        None if skip_without_debug_adapter(NAME) => return,
        None => resolve_python_debug_adapter(None).unwrap(),
    };
    if std::env::var_os("CODINGPAD_DEBUGPY").is_some() {
        // It would be used instead of the copy below.
        run_alone(NAME, |command| {
            command
                .env_remove("CODINGPAD_DEBUGPY")
                .env(DEBUGPY_TO_COPY, debugpy);
        })
        .await;
        return;
    }
    // A copy of debugpy that no other test uses identifies the processes.
    let resources = tempfile::Builder::new()
        .prefix("codingpad-starting-")
        .tempdir()
        .unwrap();
    copy_folder(&debugpy, &resources.path().join("tools/debugpy/debugpy"));
    let name = resources.path().file_name().unwrap().to_str().unwrap();

    let supervisor =
        Arc::new(Supervisor::default().with_resource_dir(Some(resources.path().into())));
    let source = "import time\ntime.sleep(600)\n";
    let mut most = 0;
    for delay in (0..1200).step_by(50) {
        let session = Session::start(&supervisor, "starting", source, None, &[]);
        tokio::time::sleep(Duration::from_millis(delay)).await;
        if cfg!(target_os = "linux") {
            // Listing processes takes too long on Windows to do it here.
            most = most.max(commands_containing(name).await.len());
        }
        let result = timeout(Duration::from_secs(3), async {
            supervisor.stop("starting").await;
            session.run.await.unwrap().unwrap()
        })
        .await
        .unwrap_or_else(|_| panic!("Stop after {delay} ms hung"));
        assert!(result.stopped, "after {delay} ms");
        assert_eq!(
            commands_containing(name).await,
            Vec::<String>::new(),
            "after {delay} ms"
        );
    }
    if cfg!(windows) {
        let session = Session::start(&supervisor, "starting", source, None, &[]);
        tokio::time::sleep(Duration::from_secs(5)).await;
        most = commands_containing(name).await.len();
        supervisor.stop("starting").await;
        assert!(session.run.await.unwrap().unwrap().stopped);
    }
    // Adapter, launcher and kernel.
    assert_eq!(most, 3);
    supervisor.shutdown().await;
}

/// The 1-based line of `source` that trims to `text`.
fn line_of(source: &str, text: &str) -> u32 {
    let index = source.lines().position(|line| line.trim() == text);
    index.unwrap_or_else(|| panic!("no line {text:?}")) as u32 + 1
}

fn names(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect()
}

fn named<'a>(rows: &'a [Value], name: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no {name:?} in {:?}", names(rows)))
}

const VARIABLES: &str = r#""""Docstring."""
from __future__ import annotations
import json, collections, enum, datetime, pathlib
from dataclasses import dataclass
from typing import NamedTuple
from math import sqrt as root

def plain(function):
    def wrapper(): return function()
    return wrapper

@plain
def decorated(): return 1

def make():
    def work(): return 1
    return work

@dataclass
class Person:
    name: str
    age: int
    friends: list

@dataclass(slots=True)
class Point:
    x: int
    y: int

class Pair(NamedTuple):
    left: int
    right: str

class Color(enum.Enum):
    RED = 1

class Loud:
    """Everything that a careless debugger would run."""
    def __init__(self): self.quiet = 1
    def __repr__(self): print("ran repr"); return "Loud"
    def __len__(self): print("ran len"); return 1
    def __getattr__(self, name): print("ran getattr", name); raise AttributeError(name)
    def __eq__(self, other): print("ran eq"); return True
    def __hash__(self): return 1
    @property
    def prop(self): print("ran property"); return 1

class LoudList(list):
    def __len__(self): print("ran len"); return 99
    def __iter__(self): print("ran iter"); return iter(())
    def __repr__(self): print("ran repr"); return "LoudList"

def helper(): return 1

nothing = None
flag = True
number = 42
huge = 10 ** 5000
ratio = 1.5
text = 'say "hi"\n\u00e9 \U0001f600 \ud800'
long_text = "x" * 20_000
raw = b"\x00abc"
when = datetime.date(2026, 12, 25)
color = Color.RED
numbers = [1, "two", None]
empty = []
pair = (1, 2)
named_pair = Pair(1, "b")
unique = {7}
mixed = {"name": 1, 1: "int", "1": "str", (1, "a"): 3, "<b>": 4}
person = Person("Ada", 36, [Person("Bob", 40, [])])
point = Point(3, 4)
loud = Loud()
loud_list = LoudList([1, 2])
nested = {loud: [loud]}
big = list(range(25_000))
big_dict = {f"key {n}": n for n in range(1_250)}
error = ValueError("bad", 3)
action = helper
work = make()
db = "replaced"
__version__ = "1.0"
print("end")
"#;

#[tokio::test]
async fn python_debug_shows_the_scripts_variables_without_running_its_code() {
    if skip_without_debug_adapter(
        "python_debug_shows_the_scripts_variables_without_running_its_code",
    ) {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let end = line_of(VARIABLES, r#"print("end")"#);
    let mut session = Session::start(&supervisor, "variables", VARIABLES, None, &[end]);
    let pause = session.pause_at(end).await;

    // At the top level the locals are the globals. Neither CodingPad's names nor
    // Python's are listed, and nor are imports and definitions.
    let scopes = session.scopes(&pause, 0).await;
    assert_eq!(names(&scopes), ["Locals"]);
    let locals = session.children(&pause, &scopes[0]).await;
    assert_eq!(
        names(&locals).join(" "),
        "db nothing flag number huge ratio text long_text raw when color numbers empty pair \
         named_pair unique mixed person point loud loud_list nested big big_dict error action \
         work __version__"
    );
    for (name, kind, value) in [
        ("nothing", "NoneType", "None"),
        ("flag", "bool", "True"),
        ("number", "int", "42"),
        ("huge", "int", "<int with 16610 bits>"),
        ("ratio", "float", "1.5"),
        ("text", "str", "\"say \\\"hi\\\"\\n\u{e9} \u{1f600} ?\""),
        ("raw", "bytes", r"b'\x00abc'"),
        ("when", "date", "datetime.date(2026, 12, 25)"),
        ("color", "Color", "Color.RED"),
        ("empty", "list", "list (0 items)"),
        ("action", "function", "function helper"),
        ("db", "str", "\"replaced\""),
    ] {
        let row = named(&locals, name);
        assert_eq!(row["type"], kind, "{row}");
        assert_eq!(row["value"], value, "{row}");
        assert_eq!(row["variablesReference"], 0, "{row}");
    }
    let long = named(&locals, "long_text");
    assert_eq!(long["length"], 20_000);
    assert_eq!(long["value"].as_str().unwrap().len(), 10_002);

    for (name, value, children) in [
        (
            "numbers",
            "list (3 items)",
            &[("[0]", "1"), ("[1]", "\"two\""), ("[2]", "None")][..],
        ),
        ("pair", "tuple (2 items)", &[("[0]", "1"), ("[1]", "2")][..]),
        (
            "named_pair",
            "Pair (2 items)",
            &[("left", "1"), ("right", "\"b\"")][..],
        ),
        ("unique", "set (1 items)", &[("[0]", "7")][..]),
        (
            "mixed",
            "dict (5 fields)",
            &[
                ("'name'", "1"),
                ("1", "\"int\""),
                ("'1'", "\"str\""),
                ("(1, 'a')", "3"),
                ("'<b>'", "4"),
            ][..],
        ),
        (
            "person",
            "Person (3 fields)",
            &[
                ("name", "\"Ada\""),
                ("age", "36"),
                ("friends", "list (1 items)"),
            ][..],
        ),
        ("point", "Point (2 fields)", &[("x", "3"), ("y", "4")][..]),
        ("loud", "Loud (1 fields)", &[("quiet", "1")][..]),
        (
            "loud_list",
            "LoudList (2 items)",
            &[("[0]", "1"), ("[1]", "2")][..],
        ),
        (
            "nested",
            "dict (1 fields)",
            &[("Loud object", "list (1 items)")][..],
        ),
        (
            "error",
            "ValueError (1 fields)",
            &[("args", "tuple (2 items)")][..],
        ),
    ] {
        let row = named(&locals, name);
        assert_eq!(row["value"], value);
        let rows = session.children(&pause, row).await;
        let shown: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().unwrap(),
                    row["value"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(shown, children, "{name}");
    }
    // Each level loads only when it is opened.
    let friends = session.children(&pause, named(&locals, "person")).await;
    let bob = session.children(&pause, &friends[2]).await;
    let bob = session.children(&pause, &bob[0]).await;
    assert_eq!(named(&bob, "name")["value"], "\"Bob\"");

    // Any page can be read without the ones before it.
    let big = named(&locals, "big");
    assert_eq!(big["indexedVariables"], 25_000);
    let page = session.page(&pause, big, 24_990, 100).await;
    assert_eq!(page.len(), 10);
    assert_eq!(page[0]["name"], "[24990]");
    assert_eq!(page[9]["value"], "24999");
    let big_dict = named(&locals, "big_dict");
    assert_eq!(big_dict["namedVariables"], 1_250);
    let page = session.page(&pause, big_dict, 1_200, 100).await;
    assert_eq!(page.len(), 50);
    assert_eq!(page[0]["name"], "'key 1200'");

    let reference = big["variablesReference"].as_i64().unwrap();
    for (generation, reference, count) in [
        (pause.generation, reference, 0),
        (pause.generation, reference, 101),
        (pause.generation, 999_999, 100),
        (pause.generation + 1, reference, 100),
    ] {
        supervisor
            .debug_variables("variables", generation, reference, 0, count)
            .await
            .unwrap_err();
    }

    session.resume().await;
    let output = session.finish_ok().await;
    // Nothing the script defines ran.
    assert_eq!(output.stdout, "end\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_shows_each_frames_variables_and_forgets_them_on_resume() {
    if skip_without_debug_adapter(
        "python_debug_shows_each_frames_variables_and_forgets_them_on_resume",
    ) {
        return;
    }
    let source = concat!(
        "import weakref\n",
        "class Item: pass\n",
        "kept = Item()\n",
        "alive = weakref.ref(kept)\n",
        "total = 1\n",
        "seen = 'global'\n",
        "def outer(limit):\n",
        "    def inner(seen, db):\n",
        "        count = limit + 1\n",
        "        return count\n", // 10 <- breakpoint
        "    inner('local', db)\n",
        "    square = limit * limit\n", // 12 <- breakpoint
        "outer(3)\n",
        "del kept\n",
        "dump(alive() is None)\n",
    );
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "frames", source, None, &[10, 12]);
    let pause = session.pause_at(10).await;
    assert_eq!(pause.names(), ["inner", "outer", "<module>"]);

    let scopes = session.scopes(&pause, 0).await;
    assert_eq!(names(&scopes), ["Locals", "Globals"]);
    assert_eq!(scopes[1]["expensive"], true);
    // `db` is an argument here, so it is listed even though it is CodingPad's.
    assert_eq!(
        names(&session.locals(&pause, 0).await),
        ["count", "db", "limit", "seen"]
    );
    assert_eq!(
        names(&session.children(&pause, &scopes[1]).await),
        ["kept", "alive", "total", "seen"]
    );
    assert_eq!(names(&session.locals(&pause, 1).await), ["inner", "limit"]);
    assert_eq!(
        names(&session.locals(&pause, 2).await),
        ["alive", "kept", "seen", "total"]
    );

    // Hover looks where the script would.
    assert_eq!(session.hover(&pause, "seen").await["value"], "\"local\"");
    assert_eq!(session.hover(&pause, "limit").await["value"], "3");
    assert_eq!(session.hover(&pause, "total").await["value"], "1");
    assert_eq!(session.ask(&pause, 1, "kept", false).await["kind"], "dump");
    session.resume().await;

    // Old references stop working, even if this pause reuses their numbers.
    let next = session.pause_at(12).await;
    let reference = scopes[0]["variablesReference"].as_i64().unwrap();
    supervisor
        .debug_variables("frames", pause.generation, reference, 0, 100)
        .await
        .unwrap_err();
    supervisor
        .debug_scopes("frames", pause.generation, pause.frames[0].id)
        .await
        .unwrap_err();
    // A local without a value yet isn't a global of the same name.
    assert_eq!(session.hover(&next, "square").await, Value::Null);
    session.ask(&next, 0, "[kept, kept]", false).await;
    session.resume().await;

    // Looking at `kept` didn't keep it alive.
    assert_eq!(session.finish_ok().await.values(), [json!(true)]);
    supervisor.shutdown().await;
}

const LOOP: &str = concat!(
    "count = 0\n",
    "for i in range(100):\n",
    "    count += 1\n", // 3
    "limit = 5\n",
    "def check(n, wanted):\n",
    "    return n\n", // 6
    "for i in range(10):\n",
    "    check(i, [3, 7])\n",
    "dump(count)\n",
);

fn conditional(line: u32, condition: &str, revision: u64) -> DebugBreakpoint {
    DebugBreakpoint {
        line,
        condition: Some(condition.into()),
        revision: Some(revision),
    }
}

#[tokio::test]
async fn python_debug_conditions_can_be_queued_and_edited_while_paused() {
    if skip_without_debug_adapter("python_debug_conditions_can_be_queued_and_edited_while_paused") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let path = save(folder.path(), "loop.py", LOOP);
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start_with(
        &supervisor,
        "conditions",
        LOOP,
        Some(&path),
        &[],
        Some(&[conditional(3, "i == 20", 1)]),
    );
    let pause = session.pause_at(3).await;
    assert_eq!(pause.reason, "breakpoint");
    assert_eq!(session.hover(&pause, "i").await["value"], "20");

    // Any value counts as in an `if`. Locals work in a nested scope too.
    supervisor
        .debug_set_breakpoints(
            "conditions",
            &[
                conditional(3, "i >= 80 and not i % 40", 2),
                conditional(
                    6,
                    "[w for w in wanted if (lambda: w == n and w > limit)()]",
                    3,
                ),
            ],
        )
        .await
        .unwrap();
    session.resume().await;
    let pause = session.pause_at(3).await;
    assert_eq!(session.hover(&pause, "i").await["value"], "80");
    session.resume().await;
    let pause = session.pause_at(6).await;
    assert_eq!(session.hover(&pause, "n").await["value"], "7");
    session.resume().await;

    let output = session.finish_ok().await;
    assert_eq!(output.values(), [json!(100)]);
    assert_eq!(output.failed, []);
    assert_eq!(output.stderr, "");
    // The conditions that were false never paused the script.
    assert_eq!(output.stops, 3);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_reports_invalid_conditions_once_and_keeps_running() {
    if skip_without_debug_adapter("python_debug_reports_invalid_conditions_once_and_keeps_running")
    {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    for (condition, message) in [
        ("i ==", "SyntaxError: "),
        ("i = 3", "SyntaxError: "),
        ("missing > 1", "NameError: name 'missing' is not defined"),
        ("1 / (i - 2)", "ZeroDivisionError: division by zero"),
        ("exit()", "SystemExit"),
        ("i.\"'\\\n", "SyntaxError: "),
    ] {
        let breakpoint = conditional(3, condition, 1);
        let session = Session::start_with(
            &supervisor,
            "invalid",
            LOOP,
            None,
            std::slice::from_ref(&breakpoint),
            None,
        );
        // `1 / (i - 2)` is true at first.
        if condition.starts_with("1 /") {
            let mut session = session;
            for expected in ["0", "1"] {
                let pause = session.pause_at(3).await;
                assert_eq!(session.hover(&pause, "i").await["value"], expected);
                session.resume().await;
            }
            let output = session.finish_ok().await;
            assert_eq!(output.failed, [(breakpoint, message.to_owned())]);
            continue;
        }
        let output = session.finish_ok().await;
        assert_eq!(output.values(), [json!(100)]);
        assert_eq!(output.stops, 0);
        let [(failed, text)] = &output.failed[..] else {
            panic!("{condition}: {:?}", output.failed);
        };
        assert_eq!(failed, &breakpoint);
        assert!(text.starts_with(message), "{condition}: {text}");
        assert!(
            output
                .stderr
                .starts_with("Disabled the breakpoint on line 3"),
            "{}",
            output.stderr
        );
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_a_failed_condition_leaves_other_breakpoints_and_can_be_fixed() {
    if skip_without_debug_adapter(
        "python_debug_a_failed_condition_leaves_other_breakpoints_and_can_be_fixed",
    ) {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let invalid = conditional(3, "missing", 1);
    let mut session = Session::start_with(
        &supervisor,
        "fixed",
        LOOP,
        None,
        &[invalid.clone(), conditional(3, "i == 50", 2)],
        None,
    );
    let pause = session.pause_at(3).await;
    assert_eq!(session.hover(&pause, "i").await["value"], "50");
    // The kernel reports it, and the adapter the pause, so either can come first.
    session
        .wait_for_output(|output| !output.failed.is_empty())
        .await;
    assert_eq!(session.output.failed.len(), 1);
    assert_eq!(session.output.failed[0].0, invalid);

    // Unchanged it stays off. Removed and set again, it is tried again.
    let set = |breakpoints: Vec<DebugBreakpoint>| {
        let supervisor = Arc::clone(&supervisor);
        async move {
            supervisor
                .debug_set_breakpoints("fixed", &breakpoints)
                .await
                .unwrap()
        }
    };
    set(vec![invalid.clone(), conditional(3, "i == 60", 3)]).await;
    session.resume().await;
    let pause = session.pause_at(3).await;
    assert_eq!(session.hover(&pause, "i").await["value"], "60");
    assert_eq!(session.output.failed.len(), 1);
    set(vec![]).await;
    set(vec![invalid.clone(), conditional(6, "n == limit", 4)]).await;
    session.resume().await;
    let pause = session.pause_at(6).await;
    assert_eq!(session.hover(&pause, "n").await["value"], "5");
    session
        .wait_for_output(|output| output.failed.len() > 1)
        .await;
    assert_eq!(session.output.failed.len(), 2);
    set(vec![]).await;
    session.resume().await;
    session.finish_ok().await;
    supervisor.shutdown().await;
}

/// debugpy clears a file's breakpoints before it sets new ones, so sending them
/// after a condition fails would let the running script pass the others.
#[tokio::test]
async fn python_debug_a_failed_condition_never_leaves_other_breakpoints_unset() {
    if skip_without_debug_adapter(
        "python_debug_a_failed_condition_never_leaves_other_breakpoints_unset",
    ) {
        return;
    }
    const SLOW_LOOP: &str = concat!(
        "import time\n",
        "same, other = [], []\n",
        "for i in range(300):\n",
        "    time.sleep(0.001)\n", // 4
        "    pass\n",              // 5
        "dump(len(same))\n",
        "dump(len(other))\n",
    );
    let supervisor = Arc::new(Supervisor::default());
    // `append` returns None, so these count the passes without stopping.
    let breakpoints = [
        conditional(4, "missing", 1),
        conditional(4, "same.append(i)", 2),
        conditional(5, "other.append(i)", 3),
    ];
    let session = Session::start_with(&supervisor, "unset", SLOW_LOOP, None, &breakpoints, None);
    let output = session.finish_ok().await;
    assert_eq!(output.failed.len(), 1);
    assert_eq!(output.values(), [json!(300), json!(300)]);
    assert_eq!(output.stops, 0);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_hovers_names_without_running_code() {
    if skip_without_debug_adapter("python_debug_hovers_names_without_running_code") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let end = line_of(VARIABLES, r#"print("end")"#);
    let mut session = Session::start(&supervisor, "hover", VARIABLES, None, &[end]);
    let pause = session.pause_at(end).await;

    let number = session.hover(&pause, "number").await;
    assert_eq!(
        number,
        json!({ "kind": "value", "type": "int", "value": "42", "variablesReference": 0 })
    );
    let person = session.hover(&pause, "person").await;
    assert_eq!(person["value"], "Person (3 fields)");
    assert_eq!(
        names(&session.children(&pause, &person).await),
        ["name", "age", "friends"]
    );
    assert_eq!(
        session.hover(&pause, "loud").await["value"],
        "Loud (1 fields)"
    );
    // Only a variable's own name is looked up: nothing is evaluated.
    for name in [
        "person.name",
        "loud.prop",
        "numbers[0]",
        "helper()",
        "print('ran')",
        "for",
        "None",
        "'text'",
        "missing",
        "",
        "len",
        "json",
        "Person",
        "dump",
        "__builtins__",
        "__codingpad_debug__",
        "__codingpad_auto_dump__",
    ] {
        assert_eq!(session.hover(&pause, name).await, Value::Null, "{name}");
    }

    session.resume().await;
    assert_eq!(session.finish_ok().await.stdout, "end\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_evaluates_expressions_and_expands_results() {
    if skip_without_debug_adapter("python_debug_evaluates_expressions_and_expands_results") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let end = line_of(VARIABLES, r#"print("end")"#);
    let mut session = Session::start(&supervisor, "evaluate", VARIABLES, None, &[end]);
    let pause = session.pause_at(end).await;

    for (expression, expected) in [
        ("number + 1", json!(43)),
        ("  person.friends[0].name.upper()  ", json!("BOB")),
        ("json.dumps(pair)", json!("[1, 2]")),
        ("[n * number for n in pair][1]", json!(84)),
        ("'\\\"' + '\u{e9}'", json!("\"\u{e9}")),
        ("(\n1 +\n2)", json!(3)),
        ("'y' * 100_000", json!("y".repeat(10_000))),
    ] {
        assert_eq!(session.value(&pause, expression).await, expected);
    }
    assert_eq!(
        session.evaluate(&pause, "mixed.get('missing')").await["node"]["kind"],
        "null"
    );

    // The same dumps as in Results, including tables, pages and lazy values.
    let table = session.evaluate(&pause, "[vars(person)] * 150").await;
    assert_eq!(table["node"]["kind"], "table");
    assert_eq!(table["node"]["rows"].as_array().unwrap().len(), 100);
    let page = session
        .expand(&pause, &table["node"]["handle"], Some("100"))
        .await;
    assert_eq!(page["kind"], "dump");
    assert_eq!(page["node"]["rows"].as_array().unwrap().len(), 50);
    let deep = session.evaluate(&pause, "[[[[[[[['deep']]]]]]]]").await;
    let mut node = deep["node"].clone();
    while node["kind"] == "list" {
        node = node["items"][0].clone();
    }
    assert_eq!(node["kind"], "lazy");
    let inner = session.expand(&pause, &node["handle"], None).await;
    assert_eq!(inner["node"]["items"][0]["items"][0]["v"], "deep");
    for handle in ["nonsense", "1:h1"] {
        let gone = session.expand(&pause, &json!(handle), None).await;
        assert_eq!(gone["kind"], "error");
        assert!(gone["message"]
            .as_str()
            .unwrap()
            .contains("no longer available"));
    }

    for (expression, expected) in [
        ("missing", "NameError: name 'missing' is not defined"),
        ("1 / 0", "ZeroDivisionError: division by zero"),
        ("mixed['nope']", "KeyError: 'nope'"),
        ("exit(3)", "SystemExit: 3"),
        ("return 1", "SyntaxError: 'return' outside function"),
        ("", "Type an expression to evaluate."),
    ] {
        assert_eq!(session.error(&pause, expression).await, expected);
    }
    assert!(session
        .error(&pause, "1 +")
        .await
        .starts_with("SyntaxError: "));
    assert_eq!(
        session.error(&pause, &"1".repeat(5_000)).await,
        "That expression is too long to evaluate."
    );

    // An answer belongs to its pause and frame.
    for (generation, frame) in [
        (pause.generation + 1, pause.frames[0].id),
        (pause.generation, 1),
    ] {
        supervisor
            .debug_evaluate("evaluate", generation, frame, "number", false)
            .await
            .unwrap_err();
    }

    session.resume().await;
    session.finish_ok().await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_evaluation_can_change_the_script() {
    if skip_without_debug_adapter("python_debug_evaluation_can_change_the_script") {
        return;
    }
    let source = concat!(
        "hits = 0\n",
        "def bump():\n",
        "    global hits\n",
        "    hits += 1\n", // 4 <- breakpoint
        "    print('bumped')\n",
        "    return hits\n",
        "def work(items, factor):\n",
        "    total = 0\n",
        "    def add(n):\n",
        "        nonlocal total\n",
        "        total += n\n",
        "    add(1)\n",
        "    return [items, factor, total]\n", // 13 <- breakpoint
        "dump(work([1], 2))\n",
        "dump(hits)\n", // 15 <- breakpoint
    );
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "change", source, None, &[4, 13, 15]);
    let pause = session.pause_at(13).await;

    session.evaluate(&pause, "items.append(2)").await;
    let locals = session.locals(&pause, 0).await;
    assert_eq!(named(&locals, "items")["value"], "list (2 items)");

    // Assignments reach the frame's own variables, and names nested scopes use.
    let done = json!({ "kind": "message", "message": "(no value)" });
    assert_eq!(session.evaluate(&pause, "factor = 10").await, done);
    assert_eq!(session.value(&pause, "(factor := factor + 1)").await, 11);
    assert_eq!(session.hover(&pause, "factor").await["value"], "11");
    assert_eq!(
        session
            .value(&pause, "sum(n * factor for n in items)")
            .await,
        33
    );
    // A closure's change survives an assignment made by the same evaluation.
    session.evaluate(&pause, "add(5); factor = 12").await;
    assert_eq!(session.hover(&pause, "total").await["value"], "6");
    assert_eq!(session.hover(&pause, "factor").await["value"], "12");
    assert_eq!(
        session.error(&pause, "del factor").await,
        "Deleting a variable isn't supported in this frame."
    );

    // Breakpoints don't stop an evaluation, and its output is labelled.
    assert_eq!(session.value(&pause, "bump()").await, 1);
    session.evaluate(&pause, "hits = hits + 1").await;
    session
        .wait_for_output(|output| output.evaluated == "bumped\n")
        .await;
    session.resume().await;

    let pause = session.pause_at(15).await;
    assert_eq!(session.hover(&pause, "hits").await["value"], "2");
    session.evaluate(&pause, "hits += 5").await;
    session.evaluate(&pause, "extra = 1").await;
    session.evaluate(&pause, "del extra").await;
    assert_eq!(session.hover(&pause, "extra").await, Value::Null);
    session.resume().await;

    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "bumped\n");
    assert_eq!(output.values().last(), Some(&json!(7)));
    let items = &output.dumps[0]["items"];
    assert_eq!(items[0]["items"].as_array().unwrap().len(), 2);
    assert_eq!(items[1]["v"], 12);
    assert_eq!(items[2]["v"], 6);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_inspects_background_threads_and_coroutines() {
    if skip_without_debug_adapter("python_debug_inspects_background_threads_and_coroutines") {
        return;
    }
    let source = concat!(
        "import asyncio, threading\n",
        "def work(n):\n",
        "    result = n * 2\n",
        "    print(result)\n", // 4 <- breakpoint
        "thread = threading.Thread(target=work, args=(21,))\n",
        "thread.start()\n",
        "thread.join()\n",
        "async def child(m):\n",
        "    await asyncio.sleep(0)\n",
        "    print(m)\n", // 10 <- breakpoint
        "async def main(label):\n",
        "    await child(1)\n",
        "asyncio.run(main('x'))\n",
    );
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "threads", source, None, &[4, 10]);
    let pause = session.pause_at(4).await;
    assert_eq!(names(&session.locals(&pause, 0).await), ["n", "result"]);
    session.evaluate(&pause, "result = result + n").await;
    // A loop in a thread can be stopped as well as one on the main thread.
    assert!(session
        .error(&pause, "[None for _ in iter(int, 1)]")
        .await
        .contains("took too long"));
    session.resume().await;
    let pause = session.pause_at(10).await;
    assert_eq!(session.hover(&pause, "m").await["value"], "1");
    assert_eq!(session.value(&pause, "m + 1").await, 2);
    assert_eq!(
        session.ask(&pause, 1, "label", false).await["node"]["v"],
        "x"
    );
    session.resume().await;
    assert_eq!(session.finish_ok().await.stdout, "63\n1\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_slow_evaluations_are_stopped_and_the_script_goes_on() {
    if skip_without_debug_adapter(
        "python_debug_slow_evaluations_are_stopped_and_the_script_goes_on",
    ) {
        return;
    }
    let source = concat!(
        "import time\n",
        "def stubborn():\n",
        "    tries = 0\n",
        "    while tries < 2:\n",
        "        try:\n",
        "            time.sleep(60)\n",
        "        except BaseException:\n",
        "            tries += 1\n",
        "    return tries\n",
        "a = 1\n", // 10 <- breakpoint
        "print('done')\n",
    );
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "slow", source, None, &[10]);
    let pause = session.pause_at(10).await;
    for expression in ["time.sleep(60)", "while True: pass"] {
        let started = std::time::Instant::now();
        let error = session.error(&pause, expression).await;
        assert!(error.contains("took too long"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(12));
    }
    // Script code that catches the interruption is interrupted again.
    assert_eq!(session.value(&pause, "stubborn()").await, 2);
    assert_eq!(session.value(&pause, "1 + 1").await, 2);
    session.resume().await;
    assert_eq!(session.finish_ok().await.stdout, "done\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn python_debug_an_evaluation_that_ends_the_process_ends_the_session_cleanly() {
    if skip_without_debug_adapter(
        "python_debug_an_evaluation_that_ends_the_process_ends_the_session_cleanly",
    ) {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "exit", "import os\na = 1\n", None, &[2]);
    let pause = session.pause_at(2).await;
    supervisor
        .debug_evaluate(
            "exit",
            pause.generation,
            pause.frames[0].id,
            "os._exit(3)",
            false,
        )
        .await
        .unwrap_err();
    assert!(session.pause_or_end().await.is_none());
    let result = timeout(WAIT, session.run).await.unwrap().unwrap().unwrap();
    assert!(result.stopped);
    assert!(
        session.output.stderr.contains("ended while evaluating"),
        "{}",
        session.output.stderr
    );
    let output = run(&supervisor, "exit", "dump(1)", None).await;
    assert_eq!(output.values(), [json!(1)]);
    supervisor.shutdown().await;
}
