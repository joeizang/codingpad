//! Debugging Rust scripts with the real CodeLLDB. Set
//! `CODINGPAD_REQUIRE_RUST_DEBUGGER=1` to fail rather than skip without it.
use codingpad_kernel_core::{
    databases::{Connection, ConnectionStore, DatabaseKind, TlsMode},
    resolve_rust_debug_adapter,
    secrets::{SecretStore, Vault},
    DebugBreakpoint, DebugEvent, DebugExceptionInfo, DebugStackFrame, Language, RunResult,
    Supervisor,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{process::Command, sync::mpsc, task::JoinHandle, time::timeout};

const SCRIPT_ID: &str = "rust-debug";
const RUST_PANIC: &str = "rust_panic";
/// Enough for a first build of the runtime crate on a busy machine.
const WAIT: Duration = Duration::from_secs(120);
/// Windows debug information doesn't give the types of a map's entries, so there
/// maps can't be searched, and their sizes and entries aren't tested.
#[cfg(windows)]
const NO_MAP_SEARCH: &str = "Maps can't be searched on Windows.";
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
    exception: Option<DebugExceptionInfo>,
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
        let breakpoints: Vec<_> = breakpoints.iter().copied().map(Into::into).collect();
        Self::start_with(supervisor, source, path, breakpoints, Vec::new())
    }

    fn start_breaking_on_panics(supervisor: &Arc<Supervisor>, source: &str) -> Self {
        let panics = vec![RUST_PANIC.to_owned()];
        Self::start_with(supervisor, source, None, Vec::new(), panics)
    }

    fn start_with(
        supervisor: &Arc<Supervisor>,
        source: &str,
        path: Option<&str>,
        breakpoints: Vec<DebugBreakpoint>,
        exceptions: Vec<String>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let supervisor = Arc::clone(supervisor);
        let source = source.to_owned();
        let path = path.map(str::to_owned);
        let host = Arc::clone(&supervisor);
        let run = tokio::spawn(async move {
            let reservation = host
                .reserve_debug_session_with_breakpoints(
                    SCRIPT_ID,
                    Language::Rust,
                    &breakpoints,
                    &exceptions,
                )
                .await?;
            host.debug_reserved_language_at_with_data(
                reservation,
                &source,
                path.as_deref(),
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
                exception,
                ..
            } => Some(Pause {
                generation: *generation,
                line: *line,
                reason: reason.clone(),
                frames: frames.clone(),
                all_frames: all_frames.clone(),
                exception: exception.clone(),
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

    /// What the adapter said about each stop it took for an exception.
    fn exceptions(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|event| match event {
                DebugEvent::Dap { event, body }
                    if event == "stopped" && body["reason"] == "exception" =>
                {
                    Some(body.to_string())
                }
                _ => None,
            })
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
    let pause = script.step_into().await;
    assert_eq!(
        pause.stack(),
        [("<top-level>", 9)],
        "{:?}: {:#?}",
        script.exceptions(),
        pause.all_frames
    );
    assert!(script.dumps().is_empty());
    let pause = script.step_into().await;
    assert_eq!(
        pause.stack(),
        [("<top-level>", 10)],
        "{:?}: {:#?}",
        script.exceptions(),
        pause.all_frames
    );
    assert_eq!(script.dumps()[0]["v"], 23);
    assert_eq!(script.step_over().await.stack(), [("<top-level>", 11)]);
    // The line's own breakpoint has further locations to step past.
    assert_eq!(script.step_over().await.stack(), [("<top-level>", 12)]);
    assert_eq!(script.output("stdout"), "[32, 14]\n");
    assert_eq!(script.step_over().await.stack(), [("<top-level>", 13)]);
    assert_eq!(script.exceptions(), [""; 0]);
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

impl Debugged {
    /// Rows of a container in the paused frame.
    async fn variables(
        &self,
        pause: &Pause,
        container: &Value,
        start: u32,
        count: u32,
    ) -> Result<Vec<Value>, String> {
        let reference = container["variablesReference"].as_i64().unwrap();
        self.supervisor
            .debug_variables(SCRIPT_ID, pause.generation, reference, start, count)
            .await
    }

    async fn scopes(&self, pause: &Pause) -> Vec<Value> {
        self.supervisor
            .debug_scopes(SCRIPT_ID, pause.generation, pause.frames[0].id)
            .await
            .unwrap()
    }

    async fn locals(&self, pause: &Pause) -> Vec<Value> {
        let scopes = self.scopes(pause).await;
        assert_eq!(scopes[0]["name"], "Local");
        self.variables(pause, &scopes[0], 0, 100).await.unwrap()
    }

    /// The name and value of each row of a container.
    async fn children(&self, pause: &Pause, container: &Value) -> Vec<(String, String)> {
        let rows = self.variables(pause, container, 0, 100).await.unwrap();
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        rows.iter()
            .map(|row| (text(&row["name"]), text(&row["value"])))
            .collect()
    }

    async fn ask(&self, pause: &Pause, expression: &str, hover: bool) -> Value {
        let frame = pause.frames[0].id;
        self.supervisor
            .debug_evaluate(SCRIPT_ID, pause.generation, frame, expression, hover)
            .await
            .unwrap()
    }

    async fn evaluate(&self, pause: &Pause, expression: &str) -> Value {
        self.ask(pause, expression, false).await
    }

    async fn set_breakpoints(&self, breakpoints: &[DebugBreakpoint]) {
        self.supervisor
            .debug_set_breakpoints(SCRIPT_ID, breakpoints)
            .await
            .unwrap();
    }

    fn breakpoint_errors(&self) -> Vec<(u32, &str)> {
        self.events
            .iter()
            .filter_map(|event| match event {
                DebugEvent::BreakpointError {
                    breakpoint,
                    message,
                } => Some((breakpoint.line, message.as_str())),
                _ => None,
            })
            .collect()
    }
}

fn row<'a>(rows: &'a [Value], name: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no {name} in {rows:#?}"))
}

fn pairs<const N: usize>(pairs: [(&str, &str); N]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[tokio::test]
async fn variables_show_rust_values_and_nothing_internal() {
    if skip_without_debug_adapter("variables_show_rust_values_and_nothing_internal") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "use std::collections::{BTreeMap, BTreeSet, HashMap};\n",
        "static LEVEL: i32 = 7;\n",
        "#[derive(Debug, Clone)] struct Point { x: i32, label: String }\n",
        "#[derive(Debug)] enum Shape { Unit, Circle(f64), Rect { w: u32 } }\n",
        "let owned = String::from(\"say \\\"hi\\\"\\n\\\\n\");\n",
        "let borrowed = \"héllo\";\n",
        "let point = Point { x: 3, label: \"pt\".into() };\n",
        "let shapes = [Shape::Unit, Shape::Circle(2.0), Shape::Rect { w: 4 }];\n",
        "let points = vec![point.clone(), point.clone()];\n",
        "let slice = &points[1..];\n",
        "let bytes = [1u8, 2];\n",
        "let some = Some(5); let none: Option<i32> = None;\n",
        "let failed: Result<i32, String> = Err(\"bad\".into());\n",
        "let hash = HashMap::from([(\"k\", 1)]);\n",
        "let ages: BTreeMap<String, u8> = (0..40).map(|n| (format!(\"{n:02}\"), n)).collect();\n",
        "let set = BTreeSet::from(['b', 'a']);\n",
        "let empty: BTreeMap<i32, i32> = BTreeMap::new();\n",
        "let letter = '\\n'; let tenth = 0.1f32;\n",
        "let cell = std::cell::RefCell::new(5);\n",
        "println!(\"{owned}{borrowed}{point:?}{shapes:?}{slice:?}{bytes:?}{some:?}{none:?}{failed:?}\");\n",
        "println!(\"{hash:?}{ages:?}{set:?}{empty:?}{letter}{tenth}{cell:?}{LEVEL}\");\n", // 21
    );
    let mut script = Debugged::start(&supervisor, source, &[21]);
    let pause = script.pause().await;
    let scopes = script.scopes(&pause).await;
    // Registers and the libraries' globals would hide the script's own values.
    let names: Vec<_> = scopes.iter().map(|scope| &scope["name"]).collect();
    assert_eq!(names, ["Local", "Static"]);
    assert_eq!(scopes[1]["expensive"], true);
    assert_eq!(
        script.children(&pause, &scopes[1]).await,
        pairs([("LEVEL", "7")])
    );

    let locals = script.locals(&pause).await;
    let mut wrong = Vec::new();
    for name in ["__codingpad_panic_guard", "[raw]"] {
        assert!(locals.iter().all(|row| row["name"] != name), "{locals:#?}");
    }
    for (name, ty, value) in [
        ("owned", "String", r#""say \"hi\"\n\\n""#),
        ("borrowed", "&str", "\"héllo\""),
        ("some", "Option<i32>", "Some(5)"),
        ("none", "Option<i32>", "None"),
        ("failed", "Result<i32, String>", "Err(\"bad\")"),
        ("letter", "char", "'\\n'"),
        ("tenth", "f32", "0.1"),
        ("bytes", "[u8; 2]", "size=2"),
        ("points", "Vec<Point>", "size=2"),
        ("slice", "&[Point]", "size=1"),
        #[cfg(not(windows))]
        ("hash", "HashMap<&str, i32>", "size=1"),
        #[cfg(not(windows))]
        ("ages", "BTreeMap<String, u8>", "size=40"),
        #[cfg(not(windows))]
        ("set", "BTreeSet<char>", "size=2"),
        #[cfg(not(windows))]
        ("empty", "BTreeMap<i32, i32>", "size=0"),
    ] {
        let row = row(&locals, name);
        if (&row["type"], &row["value"]) != (&json!(ty), &json!(value)) {
            wrong.push(row.to_string());
        }
    }
    // A string is one value, not a list of bytes.
    assert_eq!(row(&locals, "owned")["variablesReference"], 0);
    assert_eq!(row(&locals, "points")["indexedVariables"], 2);

    for (name, children) in [
        ("point", pairs([("x", "3"), ("label", "\"pt\"")])),
        ("some", pairs([("0", "5")])),
        ("none", pairs([])),
        ("failed", pairs([("0", "\"bad\"")])),
        ("bytes", pairs([("[0]", "1"), ("[1]", "2")])),
        (
            "shapes",
            pairs([
                ("[0]", "Unit"),
                ("[1]", "Circle(2.0)"),
                ("[2]", "Rect{w:4}"),
            ]),
        ),
        #[cfg(not(windows))]
        ("hash", pairs([("[0]", "(\"k\", 1)")])),
        #[cfg(not(windows))]
        ("set", pairs([("[0]", "'a'"), ("[1]", "'b'")])),
        #[cfg(not(windows))]
        ("empty", pairs([])),
    ] {
        let mut found = script.children(&pause, row(&locals, name)).await;
        if cfg!(windows) && name == "point" {
            // Fields are in the order they have in memory there.
            found.sort_by_key(|(name, _)| name != "x");
        }
        if found != children {
            wrong.push(format!("{name}: {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // Entries of a map in order, across its nodes.
    #[cfg(not(windows))]
    {
        let ages = script.children(&pause, row(&locals, "ages")).await;
        let expected: Vec<_> = (0..40)
            .map(|n| (format!("\"{n:02}\""), n.to_string()))
            .collect();
        assert_eq!(ages, expected);
    }
    let points = script
        .variables(&pause, row(&locals, "points"), 0, 100)
        .await
        .unwrap();
    let mut fields = script.children(&pause, &points[1]).await;
    fields.sort_by_key(|(name, _)| name != "x");
    assert_eq!(fields, pairs([("x", "3"), ("label", "\"pt\"")]));
    // The toolchain's formatter can't read this one, so its members are shown.
    let cell = script
        .variables(&pause, row(&locals, "cell"), 0, 100)
        .await
        .unwrap();
    let members = script.children(&pause, &cell[0]).await;
    assert!(
        members.contains(&("value".into(), "{value:5}".into())),
        "{members:?}"
    );

    script.resume().await;
    assert!(script.finish().await.unwrap().ok);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn collections_come_in_bounded_pages() {
    if skip_without_debug_adapter("collections_come_in_bounded_pages") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    // CodeLLDB alone gives up on the longest of these after 5 seconds, and with the
    // toolchain's formatters `hash` also costs it the variables after it.
    let source = concat!(
        "use std::collections::{BTreeMap, HashMap, HashSet};\n",
        "struct Holder { many: Vec<Vec<u32>> }\n",
        "let some: Vec<u32> = (0..150).collect();\n",
        "let holder = Holder { many: vec![vec![], (0..1_000_000).collect()] };\n",
        "let tree: BTreeMap<u32, String> = (0..5_000).map(|n| (n * 2, format!(\"v{n}\"))).collect();\n",
        "let hash: HashMap<u32, u32> = (0..200_000).map(|n| (n, n + 1)).collect();\n",
        "let named: HashMap<String, u32> = (0..10_000).map(|n| (format!(\"k{n}\"), n)).collect();\n",
        "let mut set: HashSet<u16> = (0..300).collect(); set.retain(|n| n % 100 == 7);\n",
        "println!(\"{} {} {} {}\", some.len(), holder.many.len(), tree.len(), hash.len());\n", // 9
        "println!(\"{} {}\", named.len(), set.len());\n",
    );
    // The toolchain's formatter, which stays in place on Windows, is too slow for that.
    #[cfg(windows)]
    let source = &source.replace("200_000", "200");
    let mut script = Debugged::start(&supervisor, source, &[9]);
    let pause = script.pause().await;
    let locals = script.locals(&pause).await;

    let some = row(&locals, "some");
    let first = script.variables(&pause, some, 0, 100).await.unwrap();
    assert_eq!(first.len(), 100);
    assert_eq!(first[99]["value"], "99");
    let second = script.variables(&pause, some, 100, 100).await.unwrap();
    assert_eq!(second.len(), 50);
    assert_eq!(second[49]["value"], "149");

    let holder = script
        .variables(&pause, row(&locals, "holder"), 0, 100)
        .await
        .unwrap();
    let many = script.variables(&pause, &holder[0], 0, 100).await.unwrap();
    assert_eq!(many[1]["indexedVariables"], 1_000_000);
    let evaluated = script.evaluate(&pause, "holder.many[1]").await;
    for million in [&many[1], &evaluated] {
        for (start, length) in [(0, 100), (999_950, 50), (1_000_000, 0)] {
            let page = script.variables(&pause, million, start, 100).await.unwrap();
            assert_eq!(page.len(), length);
            for (offset, item) in page.iter().enumerate() {
                let index = start as usize + offset;
                assert_eq!(item["name"], format!("[{index}]"));
                assert_eq!(item["value"], index.to_string());
                assert_eq!(item["type"], "u32");
            }
        }
    }

    #[cfg(not(windows))]
    large_maps_can_be_paged_and_searched(&script, &pause, &locals).await;
    #[cfg(windows)]
    for expression in ["hash[&777]", "named[\"k9999\"]", "tree[&9998]"] {
        let result = script.evaluate(&pause, expression).await;
        assert_eq!(result["message"], NO_MAP_SEARCH, "{expression}: {result}");
    }

    script.resume().await;
    assert!(script.finish().await.unwrap().ok);
    supervisor.shutdown().await;
}

#[cfg(not(windows))]
async fn large_maps_can_be_paged_and_searched(script: &Debugged, pause: &Pause, locals: &[Value]) {
    let tree = script
        .variables(pause, row(locals, "tree"), 4_990, 100)
        .await
        .unwrap();
    assert_eq!(tree.len(), 10);
    assert_eq!(tree[9]["name"], "9998");
    assert_eq!(tree[9]["value"], "\"v4999\"");
    let hash = script
        .variables(pause, row(locals, "hash"), 199_900, 100)
        .await
        .unwrap();
    assert_eq!(hash.len(), 100);
    let entry = script.children(pause, &hash[0]).await;
    let number = |(_, value): &(String, String)| value.parse::<u32>().unwrap();
    assert_eq!(number(&entry[0]) + 1, number(&entry[1]));
    let mut set = script.children(pause, row(locals, "set")).await;
    set.sort_by_key(|(_, value)| value.len());
    let set: Vec<_> = set.iter().map(|(_, value)| value.as_str()).collect();
    assert!(matches!(set[..], ["7", "107" | "207", "107" | "207"]));

    for (expression, value) in [
        ("hash.len()", "200000"),
        ("hash[&777]", "778"),
        ("named[\"k9999\"]", "9999"),
        ("tree[&9998]", "\"v4999\""),
    ] {
        let result = script.evaluate(pause, expression).await;
        assert_eq!(result["value"], value, "{expression}: {result}");
    }
    let missing = script.evaluate(pause, "named[\"nope\"]").await;
    assert_eq!(missing["message"], "There is no entry with that key.");
}

#[tokio::test]
async fn conditional_breakpoints_pause_only_when_true() {
    if skip_without_debug_adapter("conditional_breakpoints_pause_only_when_true") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "#[derive(PartialEq)] enum State { Even, Odd }\n", // 1
        "let names = vec![\"zero\", \"one\", \"two\", \"three\", \"four\"];\n", // 2 <- breakpoint
        "for i in 0..5usize {\n",                          // 3
        "    let state = if i % 2 == 0 { State::Even } else { State::Odd };\n", // 4
        "    let last = i == 4;\n",                        // 5
        "    let letter = names[i].chars().next().unwrap();\n", // 6
        "    println!(\"{i} {last} {letter} {}\", state == State::Odd);\n", // 7
        "}\n",                                             // 8
    );
    // Each of these gives CodeLLDB's own evaluator trouble, but the first.
    for (condition, matching) in [
        ("i == 3", vec!["3"]),
        ("last", vec!["4"]),
        ("!last && i / 2 == 1", vec!["2", "3"]),
        ("letter == 't'", vec!["2", "3"]),
        (
            "names[i] == \"four\" || state == State::Odd",
            vec!["1", "3", "4"],
        ),
        ("i > 10", vec![]),
    ] {
        let mut script = Debugged::start(&supervisor, source, &[2]);
        assert_eq!(script.pause().await.line, Some(2));
        script
            .set_breakpoints(&[DebugBreakpoint {
                condition: Some(condition.into()),
                ..DebugBreakpoint::from(7)
            }])
            .await;
        script.resume().await;
        for value in matching {
            // println! has several locations, but the line runs once.
            let pause = script.pause().await;
            assert_eq!((pause.line, pause.reason.as_str()), (Some(7), "breakpoint"));
            let i = script.evaluate(&pause, "i").await;
            assert_eq!(i["value"], value, "{condition}");
            script.resume().await;
        }
        assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);
        assert_eq!(script.output("stdout").lines().count(), 5);
        assert_eq!(script.breakpoint_errors(), []);
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn a_condition_that_fails_is_reported_and_the_script_goes_on() {
    if skip_without_debug_adapter("a_condition_that_fails_is_reported_and_the_script_goes_on") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "let start = 1;\n",                 // 1 <- breakpoint
        "for i in start..5 {\n",            // 2
        "    let twice = i * 2;\n",         // 3 <- the condition
        "    println!(\"{i} {twice}\");\n", // 4
        "}\n",                              // 5
        "println!(\"done\");\n",            // 6 <- breakpoint
    );
    for (condition, message) in [
        ("nope == 1", "Cannot find `nope` in this scope."),
        ("i ==", "The expression is incomplete."),
        ("i = 3", "Values can't be changed"),
        ("i", "Expected a `bool`, found `i32`."),
        ("i.pow(2) == 9", "Can't call `pow`."),
        // Only once the first values have passed.
        ("i < 3 || nope", "Cannot find `nope` in this scope."),
    ] {
        let mut script = Debugged::start(&supervisor, source, &[1]);
        assert_eq!(script.pause().await.line, Some(1));
        let failing = DebugBreakpoint {
            condition: Some(condition.into()),
            ..DebugBreakpoint::from(3)
        };
        script
            .set_breakpoints(&[failing.clone(), DebugBreakpoint::from(6)])
            .await;
        script.resume().await;
        let mut pause = script.pause().await;
        if condition.starts_with("i <") {
            for i in ["1", "2"] {
                assert_eq!(pause.line, Some(3));
                assert_eq!(script.evaluate(&pause, "i").await["value"], i);
                assert_eq!(script.breakpoint_errors(), []);
                script.resume().await;
                pause = script.pause().await;
            }
        }
        assert_eq!(pause.line, Some(6), "{condition}: {:#?}", script.events);
        let errors = script.breakpoint_errors();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].0, 3);
        assert!(errors[0].1.contains(message), "{errors:?}");
        assert_eq!(script.output("stdout").lines().count(), 4);
        // The session is as usable as before.
        assert_eq!(script.evaluate(&pause, "start + 1").await["value"], "2");
        script.resume().await;
        assert!(script.finish().await.unwrap().ok);
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn hover_reads_locals_and_runs_nothing() {
    if skip_without_debug_adapter("hover_reads_locals_and_runs_nothing") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "struct Counter { count: i32 }\n",                 // 1
        "impl Counter {\n",                                // 2
        "    fn add(&mut self, amount: i32) -> i32 {\n",   // 3
        "        self.count += amount;\n",                 // 4 <- breakpoint
        "        println!(\"ran\"); self.count\n",         // 5
        "    }\n",                                         // 6
        "}\n",                                             // 7
        "static LIMIT: i32 = 9;\n",                        // 8
        "let mut counter = Counter { count: 1 };\n",       // 9
        "let r#type = \"shadowed\"; let value = 1;\n",     // 10
        "let value = vec![value, 2];\n",                   // 11
        "println!(\"{} {LIMIT} {:?}\", r#type, value);\n", // 12 <- breakpoint
        "counter.add(2);\n",                               // 13
    );
    let mut script = Debugged::start(&supervisor, source, &[4, 12]);
    let pause = script.pause().await;
    assert_eq!(pause.line, Some(12));

    // Before Variables has been read, and after.
    for _ in 0..2 {
        let value = script.ask(&pause, "value", true).await;
        assert_eq!(value["kind"], "value");
        assert_eq!(value["value"], "size=2");
        assert_eq!(value["type"], "Vec<i32>");
        assert_eq!(value["indexedVariables"], 2);
        assert_eq!(
            script.children(&pause, &value).await,
            pairs([("[0]", "1"), ("[1]", "2")])
        );
        script.locals(&pause).await;
    }
    for name in ["type", "r#type"] {
        assert_eq!(
            script.ask(&pause, name, true).await["value"],
            "\"shadowed\""
        );
    }
    for nothing in [
        "nope",
        "counter.count",
        "counter.add(1)",
        "value[0]",
        "1 + 1",
        "LIMIT",
        "__codingpad_panic_guard",
        "/nat 1",
        "",
    ] {
        assert_eq!(script.ask(&pause, nothing, true).await, Value::Null);
    }
    assert_eq!(script.output("stdout"), "");
    let count = script.evaluate(&pause, "counter.count").await;
    assert_eq!(count["value"], "1");

    script.resume().await;
    let inside = script.pause().await;
    // Windows debug information names methods as C++ does.
    let method = if cfg!(windows) {
        "Counter::add"
    } else {
        "<Counter>::add"
    };
    assert_eq!(inside.stack()[0], (method, 4));
    assert_eq!(script.ask(&inside, "amount", true).await["value"], "2");
    let this = script.ask(&inside, "self", true).await;
    assert_eq!(
        script.children(&inside, &this).await,
        pairs([("count", "1")])
    );
    // The earlier pause is over.
    let frame = pause.frames[0].id;
    for hover in [true, false] {
        supervisor
            .debug_evaluate(SCRIPT_ID, pause.generation, frame, "value", hover)
            .await
            .unwrap_err();
    }
    script.resume().await;
    assert!(script.finish().await.unwrap().ok);
    assert_eq!(script.output("stdout").matches("ran").count(), 1);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn evaluate_follows_the_rules_of_rust() {
    if skip_without_debug_adapter("evaluate_follows_the_rules_of_rust") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "use std::{collections::{BTreeMap, HashMap}, rc::Rc};\n",
        "static LEVEL: i32 = 7;\n",
        "mod inner { pub static LEVEL: i32 = 8; }\n",
        "#[derive(Debug, Clone)] struct Point { x: i32, tags: Vec<String> }\n",
        "#[derive(Debug, Clone, Copy)] enum Color { Red, Green }\n",
        "#[derive(Debug)] enum Shape { Unit, Circle(i32) }\n",
        "impl Point { fn len(&self) -> i32 { println!(\"ran\"); 1 } }\n",
        "let point = Point { x: 3, tags: vec![\"a\".into(), \"é\".into()] };\n",
        "let shared = Rc::new(point.clone()); let borrowed = &point; let boxed = Box::new(5);\n",
        "let numbers = vec![10, 20, 30]; let pair = (1, (2.5, 'x'));\n",
        "let yes = true; let byte = 250u8; let index = 1usize; let small = -7i8;\n",
        "let some = Some(4); let none: Option<i32> = None;\n",
        "let color = Color::Green; let shape = Shape::Circle(1); let unit = Shape::Unit;\n",
        "let hash = HashMap::from([(\"k\", vec![1, 2])]); let tree = BTreeMap::from([(5, 'z')]);\n",
        "let third = 0.1f32; let huge = u128::MAX;\n",
        "println!(\"{point:?}{shared:?}{borrowed:?}{boxed}{numbers:?}{pair:?}{yes}{byte}{index}{small}\");\n",
        "println!(\"{some:?}{none:?}{color:?}{:?}{shape:?}{unit:?}{hash:?}{tree:?}{third}{huge}{LEVEL}{}\", Color::Red, inner::LEVEL);\n",
        "println!(\"{}\", point.len());\n", // 18
    );
    let mut script = Debugged::start(&supervisor, source, &[18]);
    let pause = script.pause().await;
    let before = script.output("stdout");
    let mut wrong = Vec::new();
    for (expression, ty, value) in [
        ("point.x", "i32", "3"),
        (" point . tags [ index ] ", "String", "\"é\""),
        ("borrowed.tags[0]", "String", "\"a\""),
        ("shared.x + *boxed", "i32", "8"),
        ("pair.1.0", "f64", "2.5"),
        ("pair.1.1 == 'x'", "bool", "true"),
        ("numbers[numbers.len() - 1]", "i32", "30"),
        ("numbers.len()", "u64", "3"),
        ("point.tags[1].len()", "u64", "2"),
        ("yes", "bool", "true"),
        ("!yes", "bool", "false"),
        ("yes == true && !none.is_some()", "bool", "true"),
        ("small / 2", "i8", "-3"),
        ("small % 4", "i8", "-3"),
        ("7 / 2", "i32", "3"),
        ("7.0 / 2.0", "f64", "3.5"),
        ("1 + 2 * 3 - 4 << 1", "i32", "6"),
        ("1 | 6 & 3 ^ 1", "i32", "3"),
        ("byte as i8", "i8", "-6"),
        ("byte as i32 + 10", "i32", "260"),
        ("b'a' as char", "char", "'a'"),
        ("-1 as f64 / 4.0", "f64", "-0.25"),
        ("0xff_u8", "u8", "255"),
        ("1_000 == 1e3 as i32", "bool", "true"),
        ("third == 0.1", "bool", "true"),
        ("huge > 1", "bool", "true"),
        ("huge", "u128", "340282366920938463463374607431768211455"),
        ("some.unwrap() + 1", "i32", "5"),
        ("some.is_some()", "bool", "true"),
        ("none == None", "bool", "true"),
        ("None.is_none()", "bool", "true"),
        ("None.is_some()", "bool", "false"),
        ("Option::None.is_none()", "bool", "true"),
        ("color == Color::Green", "bool", "true"),
        ("color as i32", "i32", "1"),
        ("shape == Shape::Unit", "bool", "false"),
        ("unit == Shape::Unit", "bool", "true"),
        #[cfg(not(windows))]
        ("hash[\"k\"][1]", "i32", "2"),
        #[cfg(not(windows))]
        ("tree[&5]", "char", "'z'"),
        ("point.tags[0] == r#\"a\"#", "bool", "true"),
        ("LEVEL", "i32", "7"),
        ("inner::LEVEL + 1", "i32", "9"),
        ("'\\u{e9}'", "char", "'é'"),
        ("\"a\\\"b\"", "&str", "\"a\\\"b\""),
        ("\"a\\0b\"", "&str", "\"a\\u0000b\""),
        ("\"a\\0b\".len()", "u64", "3"),
        ("\"é\\\\0\\u{1}\\n\"", "&str", "\"é\\\\0\\u0001\\n\""),
        // Literals take the other side's type. A usize looks like a u64.
        ("1i64 + 2", "i64", "3"),
        ("byte & !1", "u8", "250"),
        ("byte == 1 << 3", "bool", "false"),
        ("1 << small + 9", "i32", "4"),
        ("index + numbers.len()", "u64", "4"),
        ("numbers.len() + index as u64", "u64", "4"),
        ("small as isize + 1i64", "i64", "-6"),
        // The right side isn't reached.
        ("yes || nope", "bool", "true"),
    ] {
        let result = script.evaluate(&pause, expression).await;
        let expected =
            json!({ "kind": "value", "type": ty, "value": value, "variablesReference": 0 });
        if result != expected {
            wrong.push(format!("{expression}: {result}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // LLDB cuts off a long string, so the helper does it first.
    for (character, most) in [("a", 1_000), ("é", 170)] {
        let literal = format!("\"{}\"", character.repeat(1_900));
        let result = script.evaluate(&pause, &literal).await;
        let text: String = serde_json::from_str(result["value"].as_str().unwrap()).unwrap();
        let shown = text.strip_suffix('…').unwrap();
        assert!(shown.chars().all(|found| character.contains(found)));
        assert!((most / 2..most).contains(&shown.chars().count()), "{text}");
    }

    // Results expand like variables, one level at a time.
    let result = script.evaluate(&pause, "&shared").await;
    let result = script.variables(&pause, &result, 0, 100).await.unwrap();
    let tags = script.variables(&pause, &result[0], 0, 100).await.unwrap();
    let tags = row(&tags, "tags");
    assert_eq!(tags["type"], "Vec<String>");
    assert_eq!(
        script.children(&pause, tags).await,
        pairs([("[0]", "\"a\""), ("[1]", "\"é\"")])
    );

    for (expression, message) in [
        ("nope", "Cannot find `nope` in this scope."),
        ("LIMIT", "can't see constants"),
        ("point.nope", "There is no field `nope`"),
        (
            "numbers[3]",
            "index out of bounds: the len is 3 but the index is 3",
        ),
        #[cfg(not(windows))]
        ("hash[\"z\"]", "There is no entry with that key."),
        #[cfg(windows)]
        ("hash[\"k\"]", NO_MAP_SEARCH),
        #[cfg(windows)]
        ("tree[&5]", NO_MAP_SEARCH),
        ("byte + 10", "attempt to add with overflow"),
        ("index / 0", "attempt to divide by zero"),
        ("index + 1.5", "Mismatched types"),
        ("small + 1i64", "Mismatched types: `i8` and `i64`."),
        ("byte + 10i32", "Mismatched types: `u8` and `i32`."),
        ("byte == small", "Mismatched types: `u8` and `i8`."),
        (
            "numbers.len() + 1i64",
            "Mismatched types: `usize` and `i64`.",
        ),
        (
            "numbers.len() + 1u32",
            "Mismatched types: `usize` and `u32`.",
        ),
        ("third + pair.1.0", "Mismatched types: `f32` and `f64`."),
        (
            "None.unwrap()",
            "unwrap() would panic: the value is `None`.",
        ),
        ("None.len()", "Can't call `len`."),
        (
            "Color::Red.is_some()",
            "Can't call `is_some` on `Color::Red`: the debugger has no value for it.",
        ),
        ("inner::LIMIT.len()", "can't see constants"),
        ("point.x == \"3\"", "Mismatched types"),
        ("point == point", "can be compared"),
        ("color == Color::Blue", "There is no variant `Color::Blue`."),
        ("none.unwrap()", "unwrap() would panic"),
        ("point.len()", "Can't call `len`."),
        ("numbers.push(4)", "Can't call `push`."),
        ("println!(\"ran\")", "Can't call `println!`."),
        ("std::process::exit(3)", "Can't call `exit`."),
        ("point.x = 5", "Values can't be changed"),
        ("point.x += 5", "Values can't be changed"),
        ("point.", "The expression is incomplete."),
        ("(1", "The expression is incomplete."),
        ("1 2", "Syntax error"),
        ("'ab'", "Syntax error"),
        // CodeLLDB's own syntax, which can run code and LLDB commands.
        ("/nat point.len()", "Syntax error"),
        ("/cmd process kill", "Syntax error"),
        ("`process kill", "Syntax error"),
        ("${point.x}", "Syntax error"),
        ("", "Type an expression"),
    ] {
        let result = script.evaluate(&pause, expression).await;
        let found = result["message"].as_str().unwrap_or_default();
        if result["kind"] != "error" || !found.contains(message) {
            wrong.push(format!("{expression}: {result}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    let long = script.evaluate(&pause, &"1+".repeat(3_000)).await;
    assert_eq!(long["kind"], "error");
    // Rust gives no dumps to expand.
    let expanded = supervisor
        .debug_evaluate_expand(
            SCRIPT_ID,
            pause.generation,
            pause.frames[0].id,
            "1",
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(expanded["kind"], "error");

    // None of that ran or changed the script, or ended the pause.
    assert_eq!(script.evaluate(&pause, "point.x").await["value"], "3");
    assert_eq!(script.output("stdout"), before);
    script.resume().await;
    assert!(script.finish().await.unwrap().ok);
    assert_eq!(script.output("stdout").matches("ran").count(), 1);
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

/// The Windows uninstaller leaves files behind that it didn't install.
#[tokio::test]
async fn debugging_adds_no_files_to_the_adapters_folder() {
    if skip_without_debug_adapter("debugging_adds_no_files_to_the_adapters_folder") {
        return;
    }
    fn files(folder: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .flat_map(|path| match path.is_dir() {
                true => files(&path),
                false => vec![path],
            })
            .collect()
    }
    let adapter = resolve_rust_debug_adapter(None).unwrap();
    let folder = adapter.parent().unwrap().parent().unwrap();
    let before = files(folder);
    let supervisor = Arc::new(Supervisor::default());
    let source = "println!(\"{:?}\", std::env::var(\"PYTHONDONTWRITEBYTECODE\"));\n";
    let mut script = Debugged::start(&supervisor, source, &[]);
    assert!(script.finish().await.unwrap().ok, "{:#?}", script.events);
    assert_eq!(files(folder), before);
    // That setting is for the adapter's Python. The script gets CodingPad's own
    // value or none, as with Run.
    let inherited = std::env::var("PYTHONDONTWRITEBYTECODE");
    assert_eq!(script.output("stdout"), format!("{inherited:?}\n"));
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
    let exception = pause.exception.unwrap();
    assert_eq!(exception.id, "Signal");
    assert!(exception.description.contains("SIGABRT"), "{exception:?}");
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

#[tokio::test]
async fn panics_pause_at_the_script_line_that_panicked() {
    if skip_without_debug_adapter("panics_pause_at_the_script_line_that_panicked") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "fn pick(items: &[i32], n: usize) -> i32 {\n", // 1
        "    items[n]\n",                              // 2 <- panics
        "}\n",                                         // 3
        "let items = vec![1, 2];\n",                   // 4
        "let caught = std::panic::catch_unwind(|| pick(&[1], 5));\n", // 5
        "println!(\"caught {}\", caught.is_err());\n", // 6
        "println!(\"{}\", pick(&items, 7));\n",        // 7
    );
    let mut script = Debugged::start_breaking_on_panics(&supervisor, source);
    for (index, line, output) in [(5, 5, ""), (7, 7, "caught true\n")] {
        let pause = script.pause().await;
        assert_eq!(pause.reason, "exception");
        assert_eq!(pause.line, Some(2));
        assert_eq!(pause.frames[0].name, "pick");
        assert_eq!(pause.frames.last().unwrap().name, "<top-level>");
        assert_eq!(pause.frames.last().unwrap().line, Some(line));
        assert!(!pause.all_frames[0].script);
        let exception = pause.exception.as_ref().unwrap();
        assert_eq!(exception.id, "Rust panic");
        assert!(
            exception
                .description
                .contains(&format!("the index is {index}")),
            "{exception:?}"
        );
        assert_eq!(script.output("stdout"), output);
        assert!(!script.output("stderr").contains("The script received"));
        // The paused frame can be looked into.
        assert_eq!(
            script.evaluate(&pause, "n").await["value"],
            index.to_string()
        );
        script.resume().await;
    }
    // The run then reports the panic as it does without the debugger.
    assert!(!script.finish().await.unwrap().ok);
    let error = script.dumps()[0].clone();
    assert_eq!(error["type"], "Rust panic", "{:#?}", script.events);
    assert_eq!(error["traceback"][0]["line"], 2);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn panic_breaks_can_be_changed_while_paused() {
    if skip_without_debug_adapter("panic_breaks_can_be_changed_while_paused") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "let attempt = |n: i32| std::panic::catch_unwind(move || panic!(\"number {n}\"));\n",
        "let _ = attempt(1);\n",
        "println!(\"between\");\n", // 3 <- breakpoint
        "let _ = attempt(2);\n",
        "let _ = attempt(3);\n",
        "let _ = std::thread::spawn(|| { panic!(\"elsewhere\") }).join();\n",
        "println!(\"end\");\n", // 7 <- breakpoint
        "let _ = attempt(4);\n",
    );
    let mut script = Debugged::start(&supervisor, source, &[3, 7]);
    assert_eq!(script.pause().await.line, Some(3));
    let choose = |filters: Vec<String>| {
        let supervisor = Arc::clone(&supervisor);
        async move {
            supervisor
                .debug_set_exception_breakpoints(SCRIPT_ID, &filters)
                .await
        }
    };
    choose(vec![RUST_PANIC.into()]).await.unwrap();
    for number in [2, 3] {
        script.resume().await;
        let exception = script.pause().await.exception.unwrap();
        assert_eq!(exception.description, format!("number {number}"));
    }
    // The hook that knows the message only covers the main thread.
    script.resume().await;
    let pause = script.pause().await;
    assert_eq!(pause.line, Some(6));
    let exception = pause.exception.unwrap();
    assert_eq!(exception.id, "Rust panic");
    assert!(!exception.description.contains("number"), "{exception:?}");
    assert!(script.output("stderr").contains("elsewhere"));

    script.resume().await;
    let pause = script.pause().await;
    assert_eq!((pause.line, pause.reason.as_str()), (Some(7), "breakpoint"));
    assert_eq!(pause.exception, None);
    let unknown = choose(vec!["all".into()]).await.unwrap_err();
    assert_eq!(unknown, "The debugger can't break on 'all'.");
    choose(Vec::new()).await.unwrap();
    script.resume().await;
    assert!(script.finish().await.unwrap().ok);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn panics_pause_whatever_hook_the_script_has() {
    if skip_without_debug_adapter("panics_pause_whatever_hook_the_script_has") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "fn twice(n: i32) -> i32 {\n",
        "    n * 2\n", // 2 <- breakpoint, once paused
        "}\n",
        "let _ = std::panic::catch_unwind(|| std::panic::resume_unwind(Box::new(1)));\n", // 4
        "std::panic::set_hook(Box::new(|_| ()));\n",
        "let _ = std::panic::catch_unwind(|| panic!(\"quiet\"));\n", // 6
        "println!(\"{}\", twice(21));\n",
    );
    let mut script = Debugged::start_breaking_on_panics(&supervisor, source);
    let pause = script.pause().await;
    assert_eq!(
        (pause.line, pause.reason.as_str()),
        (Some(4), "exception"),
        "no hook is called"
    );
    // Breaking on panics must restore `target.skip-prologue` to `true` after
    // setting the panic breakpoint.
    let skip_prologue = supervisor
        .debug_dap_request(
            SCRIPT_ID,
            "evaluate",
            Some(json!({ "expression": "settings show target.skip-prologue", "context": "_command" })),
        )
        .await
        .unwrap();
    assert!(
        skip_prologue["result"]
            .as_str()
            .is_some_and(|text| text.contains("true")),
        "expected target.skip-prologue to be restored to true, got {skip_prologue}"
    );
    supervisor
        .debug_set_breakpoints(SCRIPT_ID, &[DebugBreakpoint::from(2)])
        .await
        .unwrap();
    script.resume().await;
    let pause = script.pause().await;
    assert_eq!((pause.line, pause.reason.as_str()), (Some(6), "exception"));
    assert_eq!(pause.exception.unwrap().id, "Rust panic");

    script.resume().await;
    let pause = script.pause().await;
    assert_eq!(pause.reason, "breakpoint");
    assert_eq!(pause.frames[0].name, "twice");
    let evaluated = script.evaluate(&pause, "n").await;
    assert_eq!(evaluated["value"], "21", "got {evaluated}");
    script.resume().await;
    assert!(script.finish().await.unwrap().ok);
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
