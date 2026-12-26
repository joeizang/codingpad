//! Debugging TypeScript scripts with Bun. Skipped when Bun isn't installed, unless
//! `CODINGPAD_REQUIRE_TYPESCRIPT_DEBUGGER=1`.
use codingpad_kernel_core::{
    canonical_script_path,
    databases::{Connection, ConnectionStore, DatabaseKind, TlsMode},
    secrets::{SecretStore, Vault},
    DebugBreakpoint, DebugEvent, DebugExceptionInfo, DebugStackFrame, KernelEvent, Language,
    RunResult, Supervisor,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{process::Command, sync::mpsc, task::JoinHandle, time::timeout};

const WAIT: Duration = Duration::from_secs(30);

/// The Bun that a default `Supervisor` finds, looking where it does.
fn installed_bun() -> Option<PathBuf> {
    let name = if cfg!(windows) { "bun.exe" } else { "bun" };
    let path = std::env::var_os("PATH").unwrap_or_default();
    #[allow(deprecated)]
    let home = std::env::home_dir().map(|home| home.join(".bun/bin"));
    std::env::split_paths(&path)
        .chain(home)
        .map(|directory| directory.join(name))
        .find(|bun| bun.is_file())
}

fn skip_without_bun(test_name: &str) -> bool {
    if installed_bun().is_some() {
        return false;
    }
    assert!(
        std::env::var("CODINGPAD_REQUIRE_TYPESCRIPT_DEBUGGER").as_deref() != Ok("1"),
        "{test_name}: Bun was not found"
    );
    eprintln!("SKIPPING {test_name}: Bun was not found");
    true
}

/// What a kernel has sent so far, in order.
#[derive(Default)]
struct Output {
    stdout: String,
    stderr: String,
    dumps: Vec<Value>,
    /// The text of each `stream` and `dump` event, with its `origin`.
    written: Vec<(String, Option<String>)>,
    /// How often the adapter paused, including any pause that wasn't shown.
    stops: usize,
    /// The breakpoints whose conditions failed, with why.
    failed: Vec<(u32, String)>,
    ok: bool,
}

impl Output {
    fn add(&mut self, event: &KernelEvent) {
        let text = match event.method.as_str() {
            "stream" => &event.params["text"],
            "dump" => &event.params["node"]["v"],
            _ => &Value::Null,
        };
        if let Some(text) = text.as_str() {
            let origin = event.params.get("origin");
            let origin = origin.map(|origin| origin.as_str().unwrap().to_owned());
            self.written.push((text.trim_end().to_owned(), origin));
        }
        match event.method.as_str() {
            "stream" => {
                let text = event.params["text"].as_str().unwrap();
                match event.params["stream"].as_str() {
                    Some("stdout") => self.stdout.push_str(text),
                    _ => self.stderr.push_str(text),
                }
            }
            "dump" => self.dumps.push(event.params["node"].clone()),
            "dump_update" => {
                let updated = &event.params["nodeId"];
                let node = self.dumps.iter_mut().find(|node| node["id"] == *updated);
                *node.unwrap() = event.params["node"].clone();
            }
            _ => {}
        }
    }

    /// Take in an event that isn't a pause.
    fn note(&mut self, event: DebugEvent) {
        match event {
            DebugEvent::Kernel { event } => self.add(&event),
            DebugEvent::Dap { event, .. } if event == "stopped" => self.stops += 1,
            DebugEvent::BreakpointError {
                breakpoint,
                message,
            } => self.failed.push((breakpoint.line, message)),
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
    exception: Option<DebugExceptionInfo>,
}

impl Pause {
    /// The script's functions on the call stack, with their lines.
    fn stack(&self) -> Vec<(&str, u32)> {
        self.frames
            .iter()
            .map(|frame| (frame.name.as_str(), frame.line.unwrap()))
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
        Self::start_with(supervisor, id, source, path, &breakpoints, &[])
    }

    /// `start` with conditions, and the exceptions to pause on.
    fn start_with(
        supervisor: &Arc<Supervisor>,
        id: &'static str,
        source: &str,
        path: Option<&Path>,
        breakpoints: &[DebugBreakpoint],
        exceptions: &[&str],
    ) -> Self {
        let (tx, events) = mpsc::unbounded_channel();
        let run = tokio::spawn({
            let supervisor = Arc::clone(supervisor);
            let source = source.to_owned();
            let path = path.map(|path| path.to_string_lossy().into_owned());
            let breakpoints = breakpoints.to_vec();
            let exceptions: Vec<_> = exceptions.iter().map(ToString::to_string).collect();
            async move {
                let result = async {
                    let reservation = supervisor
                        .reserve_debug_session_with_breakpoints(
                            id,
                            Language::Typescript,
                            &breakpoints,
                            &exceptions,
                        )
                        .await?;
                    supervisor
                        .debug_reserved_language_at_with_data(
                            reservation,
                            &source,
                            path.as_deref(),
                            None,
                            move |event| {
                                let _ = tx.send(event);
                            },
                        )
                        .await
                }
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
                        exception,
                    } => {
                        return Some(Pause {
                            thread_id,
                            generation,
                            line,
                            source,
                            reason,
                            frames,
                            all_frames,
                            exception,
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

    /// Step over and check the line it ends on.
    async fn step_over_to(&mut self, from: &Pause, line: u32) -> Pause {
        self.step_over(from).await;
        self.pause_at(line).await
    }

    async fn step_into_to(&mut self, from: &Pause, line: u32) -> Pause {
        self.step_into(from).await;
        self.pause_at(line).await
    }

    async fn step_out_to(&mut self, from: &Pause, line: u32) -> Pause {
        self.step_out(from).await;
        self.pause_at(line).await
    }

    async fn set_breakpoints(&self, lines: &[u32]) {
        let breakpoints: Vec<_> = lines.iter().copied().map(Into::into).collect();
        self.supervisor
            .debug_set_breakpoints(self.id, &breakpoints)
            .await
            .expect("setting breakpoints failed");
    }

    async fn set_exceptions(&self, filters: &[&str]) {
        let filters: Vec<_> = filters.iter().map(ToString::to_string).collect();
        self.supervisor
            .debug_set_exception_breakpoints(self.id, &filters)
            .await
            .expect("setting exception breakpoints failed");
    }

    async fn scopes(&self, pause: &Pause, frame: usize) -> Vec<Value> {
        self.supervisor
            .debug_scopes(self.id, pause.generation, pause.frames[frame].id)
            .await
            .expect("reading scopes failed")
    }

    async fn page(&self, pause: &Pause, of: &Value, start: u32, count: u32) -> Vec<Value> {
        let reference = of["variablesReference"].as_i64().unwrap();
        self.supervisor
            .debug_variables(self.id, pause.generation, reference, start, count)
            .await
            .unwrap_or_else(|error| panic!("reading {of} failed: {error}"))
    }

    /// The first rows of a scope or a variable, as `name = value`.
    async fn rows(&self, pause: &Pause, of: &Value) -> Vec<String> {
        texts(&self.page(pause, of, 0, 100).await)
    }

    /// The scopes of a frame, each with its variables.
    async fn variables(&self, pause: &Pause, frame: usize) -> Vec<(String, Vec<String>)> {
        let mut found = Vec::new();
        for scope in self.scopes(pause, frame).await {
            let name = scope["name"].as_str().unwrap().to_owned();
            found.push((name, self.rows(pause, &scope).await));
        }
        found
    }

    async fn ask(&self, pause: &Pause, frame: usize, expression: &str, hover: bool) -> Value {
        timeout(
            WAIT,
            self.supervisor.debug_evaluate(
                self.id,
                pause.generation,
                pause.frames[frame].id,
                expression,
                hover,
            ),
        )
        .await
        .expect("an evaluation never answered")
        .unwrap_or_else(|error| panic!("evaluating {expression} failed: {error}"))
    }

    async fn evaluate(&self, pause: &Pause, expression: &str) -> Value {
        self.ask(pause, 0, expression, false).await
    }

    async fn hover(&self, pause: &Pause, name: &str) -> Value {
        self.ask(pause, 0, name, true).await
    }

    /// Evaluate something that has a value, and give its text.
    async fn value(&self, pause: &Pause, expression: &str) -> String {
        let result = self.evaluate(pause, expression).await;
        assert_eq!(result["kind"], "value", "{expression}: {result}");
        result["value"].as_str().unwrap().to_owned()
    }

    /// Evaluate something that fails, and give the message.
    async fn failure(&self, pause: &Pause, expression: &str) -> String {
        let result = self.evaluate(pause, expression).await;
        assert_eq!(result["kind"], "error", "{expression}: {result}");
        result["message"].as_str().unwrap().to_owned()
    }

    /// The run must end by itself, without another pause.
    async fn finish(mut self) -> Output {
        if let Some(pause) = self.pause_or_end().await {
            panic!("Unexpected pause: {pause:?}");
        }
        let result = timeout(WAIT, self.run)
            .await
            .expect("Timed out waiting for the debug run to end")
            .expect("debug task panicked")
            .expect("debug run returned an error");
        assert!(!result.stopped);
        self.output.ok = result.ok;
        self.output
    }

    async fn finish_ok(self) -> Output {
        let output = self.finish().await;
        assert!(output.ok, "stderr: {}", output.stderr);
        output
    }
}

fn texts(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            let text = |key: &str| row[key].as_str().unwrap().to_owned();
            format!("{} = {}", text("name"), text("value"))
        })
        .collect()
}

fn when(line: u32, condition: &str) -> DebugBreakpoint {
    DebugBreakpoint {
        line,
        condition: Some(condition.into()),
        revision: Some(u64::from(line)),
    }
}

/// An ordinary run in the warm kernel.
async fn run(supervisor: &Supervisor, id: &str, source: &str, path: Option<&Path>) -> Output {
    let mut output = Output::default();
    let path = path.map(|path| path.to_string_lossy().into_owned());
    let result = timeout(
        WAIT,
        supervisor.run_language_at(id, source, Language::Typescript, path.as_deref(), |event| {
            output.add(&event)
        }),
    )
    .await
    .expect("run timed out")
    .expect("run failed");
    output.ok = result.ok;
    output
}

fn save(folder: &Path, name: &str, source: &str) -> std::path::PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, source).unwrap();
    // As the debugger reports it, without a short Windows name.
    canonical_script_path(&path).unwrap()
}

/// The line of `text` in `source`, from 1.
fn line_of(source: &str, text: &str) -> u32 {
    let index = source.find(text).unwrap_or_else(|| panic!("no {text:?}"));
    source[..index].matches('\n').count() as u32 + 1
}

/// Exercises everything that moves lines: a shebang, types that Bun removes, and
/// a final expression that the kernel wraps.
const TYPED: &str = r#"#!/usr/bin/env bun
// A comment
import { dump } from "codingpad";
interface Item {
  name: string;
  price: number;
}
type Names = string[];

const items: Item[] = [{ name: "pen", price: 2 }, { name: "ink", price: 5 }];
function total(list: Item[]): number {
  let sum: number = 0;
  for (const item of list) {
    sum += item.price;
  }
  return sum;
}
console.log("before");
const sum = total(items) as number;
console.error("after");
dump(Array.from({ length: 250 }, (_, index) => ({ index })));
sum * 2
"#;

#[tokio::test]
async fn typescript_debug_pauses_at_breakpoints_and_keeps_results() {
    if skip_without_bun("typescript_debug_pauses_at_breakpoints_and_keeps_results") {
        return;
    }
    // Everything here is special in the pattern that Just My Code uses.
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().join("a+b (1) [x] #é");
    std::fs::create_dir(&folder).unwrap();
    // Debug uses the editor's text, not the file's.
    let path = save(
        &folder,
        "two+two %20.ts",
        "throw new Error('saved copy ran')",
    );
    let supervisor = Arc::new(Supervisor::default());

    let first = line_of(TYPED, "const items");
    let inner = line_of(TYPED, "sum += ");
    let last = line_of(TYPED, "sum * 2");
    let mut session = Session::start(
        &supervisor,
        "typed",
        TYPED,
        Some(&path),
        &[first, inner, last],
    );
    let pause = session.pause_at(first).await;
    assert_eq!(pause.reason, "breakpoint");
    assert_eq!(pause.stack(), [("<top-level>", first)]);
    assert_eq!(pause.source.as_deref(), path.to_str());
    assert_eq!(session.output.stdout, "");
    session.resume().await;

    let pause = session.pause_at(inner).await;
    let call = line_of(TYPED, "const sum = total");
    assert_eq!(pause.stack(), [("total", inner), ("<top-level>", call)]);
    // Output from before the pause has arrived.
    session
        .wait_for_output(|output| output.stdout == "before\n")
        .await;
    session.resume().await;
    session.pause_at(inner).await;
    session.resume().await;
    session.pause_at(last).await;
    session.resume().await;
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "before\n");
    assert_eq!(output.stderr, "after\n");
    assert_eq!(output.stops, 4);
    assert_eq!(output.dumps[1]["v"], 14);

    // The kernel is kept for its results.
    let table = &output.dumps[0];
    assert_eq!(table["rows"].as_array().unwrap().len(), 100);
    let page = supervisor
        .expand(
            "typed",
            table["handle"].as_str().unwrap(),
            Some("200"),
            None,
        )
        .await
        .unwrap()
        .node;
    assert_eq!(page["rows"].as_array().unwrap().len(), 50);
    assert_eq!(page["rows"][0][0]["v"], 200);
    let export = supervisor
        .export_page("typed", table["handle"].as_str().unwrap(), None, 100)
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(export).unwrap()["total"], 250);

    // Run sends the same, and pauses at nothing.
    let plain = run(&supervisor, "typed", TYPED, Some(&path)).await;
    assert!(plain.ok);
    assert_eq!(plain.stdout, output.stdout);
    assert_eq!(plain.stderr, output.stderr);
    assert_eq!(plain.values(), output.values());
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_steps_over_into_and_out_within_the_script() {
    if skip_without_bun("typescript_debug_steps_over_into_and_out_within_the_script") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"import { dump } from "codingpad";
type Count = number;
function leaf(n: Count): Count {
  const doubled = n * 2;
  return doubled;
}
function middle(n: Count): Count {
  const value = leaf(n);
  dump(value);
  return value + 1;
}
console.log("start");
const first = middle(1);
const second = [first, 5].map((n) => leaf(n));
class Point {
  constructor(readonly x: Count) {
    console.log(x);
  }
  get double(): Count { return leaf(this.x); }
}
const point = new Point(second[0]);
dump(point.double);
"#;
    let line = |text| line_of(source, text);
    let mut session = Session::start(
        &supervisor,
        "steps",
        source,
        None,
        &[line("console.log(\"start\")")],
    );
    let start = session.pause_at(line("console.log(\"start\")")).await;
    assert_eq!(start.reason, "breakpoint");
    // Nothing to step into.
    let call = session.step_into_to(&start, line("const first")).await;
    assert_eq!(call.reason, "step");

    let middle = session.step_into_to(&call, line("const value")).await;
    assert_eq!(
        middle.stack(),
        [
            ("middle", line("const value")),
            ("<top-level>", line("const first"))
        ]
    );
    let leaf = session.step_into_to(&middle, line("const doubled")).await;
    assert_eq!(leaf.stack().len(), 3);
    let leaf = session.step_over_to(&leaf, line("return doubled")).await;
    // The call has returned, and its result is in `value`.
    let middle = session.step_out_to(&leaf, line("dump(value)")).await;
    // `dump` isn't the script's own code.
    let middle = session.step_into_to(&middle, line("return value")).await;
    // Stepping on from a function's end goes back to its caller.
    let top = session.step_over_to(&middle, line("const second")).await;
    assert_eq!(top.stack(), [("<top-level>", line("const second"))]);

    // Into a callback, though `map` isn't the script's own code.
    let callback = session.step_into_to(&top, line("const second")).await;
    assert_eq!(callback.stack().len(), 2, "{callback:?}");
    let leaf = session.step_into_to(&callback, line("const doubled")).await;
    assert_eq!(leaf.stack()[0].0, "leaf");
    session.set_breakpoints(&[line("const point")]).await;
    session.resume().await;

    let top = session.pause_at(line("const point")).await;
    // The parameter is also a property, which is a step of its own.
    let constructor = session.step_into_to(&top, line("constructor(")).await;
    assert_eq!(constructor.stack()[0].0, "Point");
    let constructor = session
        .step_over_to(&constructor, line("console.log(x)"))
        .await;
    let top = session
        .step_out_to(&constructor, line("dump(point.double)"))
        .await;
    let getter = session.step_into_to(&top, line("get double")).await;
    let leaf = session.step_into_to(&getter, line("const doubled")).await;
    assert_eq!(leaf.stack().len(), 3);
    session.resume().await;
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "start\n6\n");
    assert_eq!(output.values(), [2, 12]);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_steps_over_await() {
    if skip_without_bun("typescript_debug_steps_over_await") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"const noise = setInterval(() => {
  Math.random();
}, 1);
async function inner(n: number): Promise<number> {
  await Bun.sleep(5);
  const value = n * 2;
  return value;
}
async function outer(): Promise<number> {
  const one = await inner(1);
  const two = await inner(one);
  return one + two;
}
const quick = async (n: number) => n + 1;
console.log("start");
await Bun.sleep(5);
const total = await outer();
const more = await quick(total);
const both = await Promise.all([inner(1), inner(2)]);
for await (const item of [quick(1), quick(2)]) {
  console.log(item);
}
clearInterval(noise);
[total, more, both.length]
"#;
    let line = |text| line_of(source, text);
    let mut session = Session::start(
        &supervisor,
        "await",
        source,
        None,
        &[line("console.log(\"start\")")],
    );
    let pause = session.pause_at(line("console.log(\"start\")")).await;
    let pause = session
        .step_over_to(&pause, line("await Bun.sleep(5);\nconst total"))
        .await;
    let pause = session.step_over_to(&pause, line("const total")).await;

    // Into an async function, over its awaits, and out of its end.
    let outer = session.step_into_to(&pause, line("const one")).await;
    assert_eq!(
        outer.stack(),
        [
            ("outer", line("const one")),
            ("<top-level>", line("const total"))
        ]
    );
    let inner = session
        .step_into_to(&outer, line("await Bun.sleep(5);\n  const"))
        .await;
    assert_eq!(inner.stack().len(), 3, "{inner:?}");
    let inner = session.step_over_to(&inner, line("const value")).await;
    // What called it isn't on the stack any more, now that it was resumed.
    assert_eq!(inner.stack(), [("inner", line("const value"))]);
    let inner = session.step_over_to(&inner, line("return value")).await;
    let outer = session.step_over_to(&inner, line("const two")).await;
    assert_eq!(outer.stack()[0].0, "outer");
    // Over all of a call that waits.
    let outer = session.step_over_to(&outer, line("return one")).await;
    let pause = session.step_over_to(&outer, line("const more")).await;
    assert_eq!(pause.stack(), [("<top-level>", line("const more"))]);
    let pause = session.step_over_to(&pause, line("const both")).await;
    let pause = session.step_over_to(&pause, line("for await")).await;
    let mut pause = session
        .step_over_to(&pause, line("console.log(item)"))
        .await;
    // The loop's own line may or may not be shown between its rounds.
    let mut rounds = 1;
    while pause.line != Some(line("clearInterval")) {
        session.step_over(&pause).await;
        pause = session.pause().await;
        if pause.line == Some(line("console.log(item)")) {
            rounds += 1;
        }
    }
    assert_eq!(rounds, 2);
    let pause = session.step_over_to(&pause, line("[total")).await;
    session.step_over(&pause).await;
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "start\n2\n3\n");
    assert_eq!(output.dumps[0]["items"][0]["v"], 6);
    supervisor.shutdown().await;
}

/// The event loop resumes in the middle of a statement, which can call a function.
#[tokio::test]
async fn typescript_debug_steps_through_async_arrow_functions_and_calls_after_an_await() {
    if skip_without_bun(
        "typescript_debug_steps_through_async_arrow_functions_and_calls_after_an_await",
    ) {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"function double(n: number) {
  return n * 2;
}
const load = async (n: number) => {
  const sum = (await Bun.sleep(1), double(n));
  return sum;
};
const short = async (n: number) => await load(n);
console.log("start");
const result = await short(1);
console.log(result);
"#;
    let line = |text| line_of(source, text);
    let sum = line("const sum");
    let mut session = Session::start(&supervisor, "arrow", source, None, &[9]);
    let pause = session.pause_at(9).await;
    let pause = session.step_over_to(&pause, line("const result")).await;
    let pause = session.step_into_to(&pause, line("const short")).await;
    let load = session.step_into_to(&pause, sum).await;
    let callers = [
        ("load", sum),
        ("short", line("const short")),
        ("<top-level>", line("const result")),
    ];
    assert_eq!(load.stack(), callers);
    let double = session.step_into_to(&load, line("return n * 2")).await;
    assert_eq!(double.stack(), [("double", 2), ("load", sum)]);
    session.resume().await;
    session.finish_ok().await;

    let mut session = Session::start(&supervisor, "arrow", source, None, &[sum]);
    let load = session.pause_at(sum).await;
    let load = session.step_over_to(&load, line("return sum")).await;
    assert_eq!(load.stack(), [("load", line("return sum"))]);
    let pause = session
        .step_over_to(&load, line("console.log(result)"))
        .await;
    session.step_over(&pause).await;
    session.finish_ok().await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_steps_out_of_async_functions() {
    if skip_without_bun("typescript_debug_steps_out_of_async_functions") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"async function inner(n: number) {
  const before = n;
  await Bun.sleep(5);
  const value = before * 2;
  return value;
}
async function outer() {
  const one = await inner(1);
  const two = await inner(one);
  return one + two;
}
const total = await outer();
console.log(total);
"#;
    let line = |text| line_of(source, text);
    for (breakpoint, stack) in [("const before", 3), ("const value", 1)] {
        let mut session = Session::start(&supervisor, "out", source, None, &[line(breakpoint)]);
        let inner = session.pause_at(line(breakpoint)).await;
        assert_eq!(inner.stack().len(), stack, "{inner:?}");
        session.set_breakpoints(&[]).await;
        let outer = session.step_out_to(&inner, line("const two")).await;
        assert_eq!(outer.stack(), [("outer", line("const two"))]);
        let top = session.step_out_to(&outer, line("console.log")).await;
        assert_eq!(top.stack(), [("<top-level>", line("console.log"))]);
        session.step_out(&top).await;
        assert_eq!(session.finish_ok().await.stdout, "6\n");
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_steps_through_async_generators_and_exceptions() {
    if skip_without_bun("typescript_debug_steps_through_async_generators_and_exceptions") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"async function* numbers() {
  await Bun.sleep(1);
  yield 1;
}
async function fail() {
  await Bun.sleep(1);
  throw new Error("late");
}
async function guard() {
  try {
    await fail();
  } catch {
    console.log("caught");
  }
}
console.log("start");
for await (const number of numbers()) {
  console.log(number);
}
await guard();
console.log("end");
"#;
    let line = |text| line_of(source, text);
    let mut session = Session::start(
        &supervisor,
        "leave",
        source,
        None,
        &[line("console.log(\"start\")")],
    );
    let pause = session.pause_at(line("console.log(\"start\")")).await;
    let pause = session.step_over_to(&pause, line("for await")).await;
    let pause = session
        .step_into_to(&pause, line("await Bun.sleep(1);\n  yield"))
        .await;
    // Neither an await nor a yield is mistaken for the other.
    let pause = session.step_over_to(&pause, line("yield 1")).await;
    let pause = session
        .step_over_to(&pause, line("console.log(number)"))
        .await;
    let pause = session.step_over_to(&pause, line("for await")).await;
    let pause = session.step_over_to(&pause, line("await guard()")).await;
    let pause = session.step_into_to(&pause, line("await fail()")).await;
    let pause = session
        .step_into_to(&pause, line("await Bun.sleep(1);\n  throw"))
        .await;
    let pause = session.step_over_to(&pause, line("throw new Error")).await;
    let pause = session.step_over_to(&pause, line("await fail()")).await;
    assert_eq!(pause.stack(), [("guard", line("await fail()"))]);
    let pause = session
        .step_over_to(&pause, line("console.log(\"caught\")"))
        .await;
    let pause = session
        .step_over_to(&pause, line("console.log(\"end\")"))
        .await;
    session.step_over(&pause).await;
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "start\n1\ncaught\nend\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_steps_through_classes_and_generators() {
    if skip_without_bun("typescript_debug_steps_through_classes_and_generators") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"class Shape {
  size = this.measure();
  static count = 0;
  measure() {
    return 4;
  }
  area = () => this.size * this.size;
}
function* sizes() {
  yield 1;
  yield 2;
}
console.log("start");
const shape = new Shape();
shape.area();
let total = 0;
for (const size of sizes()) {
  total += size;
}
console.log(total);
"#;
    let line = |text| line_of(source, text);
    let mut session = Session::start(
        &supervisor,
        "class",
        source,
        None,
        &[line("console.log(\"start\")")],
    );
    let pause = session.pause_at(line("console.log(\"start\")")).await;
    let pause = session.step_over_to(&pause, line("const shape")).await;
    let method = session.step_into_to(&pause, line("return 4")).await;
    assert_eq!(method.stack()[0].0, "measure");
    assert_eq!(method.stack().len(), 3, "{method:?}");
    let pause = session.step_out_to(&method, line("shape.area()")).await;
    let arrow = session.step_into_to(&pause, line("area = ")).await;
    let pause = session.step_out_to(&arrow, line("let total")).await;
    let pause = session.step_over_to(&pause, line("for (const size")).await;
    let pause = session.step_into_to(&pause, line("yield 1")).await;
    let pause = session.step_over_to(&pause, line("total += size")).await;
    let pause = session.step_over_to(&pause, line("for (const size")).await;
    session.step_into_to(&pause, line("yield 2")).await;
    session.resume().await;
    assert_eq!(session.finish_ok().await.stdout, "start\n3\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_breakpoints_can_change_while_paused() {
    if skip_without_bun("typescript_debug_breakpoints_can_change_while_paused") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "let total: number = 0;\n",
        "for (let i = 0; i < 4; i++) {\n",
        "  total += i;\n",     // 3 <- set, then cleared
        "  console.log(i);\n", // 4 <- added, then cleared
        "}\n",
        "console.log('done');\n",  // 6 <- added
        "// Nothing runs here.\n", // 7 <- moves to 9
        "\n",
        "console.log('last');\n",
    );
    let mut session = Session::start(&supervisor, "toggle", source, None, &[3]);
    session.pause_at(3).await;
    session.set_breakpoints(&[3, 4]).await;
    session.resume().await;
    session.pause_at(4).await;
    session.set_breakpoints(&[4]).await;
    session.resume().await;
    session.pause_at(4).await;
    session.set_breakpoints(&[6, 7]).await;
    session.resume().await;
    session.pause_at(6).await;
    session.resume().await;
    session.pause_at(9).await;
    // Clearing the breakpoint that a script is paused at doesn't resume it.
    session.set_breakpoints(&[]).await;
    session.resume().await;
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "0\n1\n2\n3\ndone\nlast\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_binds_breakpoints_changed_while_running() {
    if skip_without_bun("typescript_debug_binds_breakpoints_changed_while_running") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "let rounds = 0;\n",
        "console.log('running');\n",
        "while (rounds < 100_000) {\n",
        "  await Bun.sleep(5);\n",
        "  rounds++;\n", // 5
        "}\n",
    );
    let mut session = Session::start(&supervisor, "running", source, None, &[]);
    session
        .wait_for_output(|output| output.stdout == "running\n")
        .await;
    session.set_breakpoints(&[5]).await;
    session.pause_at(5).await;
    supervisor.stop("running").await;
    assert!(session.run.await.unwrap().unwrap().stopped);
    supervisor.shutdown().await;
}

/// Neither a header, a shebang, a byte order mark nor Windows line endings move a
/// breakpoint, and the first statement can have one.
#[tokio::test]
async fn typescript_debug_breaks_on_the_first_statement_whatever_comes_before_it() {
    if skip_without_bun("typescript_debug_breaks_on_the_first_statement_whatever_comes_before_it") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    for (source, line, column) in [
        ("console.log(1);\n", 1, 1),
        ("\u{feff}console.log(1);\n", 1, 1),
        ("#!/usr/bin/env bun\nconsole.log(1);\n", 2, 1),
        ("#!/usr/bin/env bun\r\nconsole.log(1);\r\n", 2, 1),
        ("\u{feff}#!/usr/bin/env bun\nconsole.log(1);\n", 2, 1),
        (
            "\u{feff}#!/usr/bin/env bun\r\ninterface A { a: 1 }\r\n\r\nconsole.log(1);\r\n",
            4,
            1,
        ),
        (
            "#!/usr/bin/env bun\n// codingpad: tag=test\ntype A = 1;\n\n  console.log(1);\n",
            5,
            3,
        ),
        (
            "import type { A } from './a.ts';\nconsole.log(1 as A);",
            2,
            1,
        ),
        ("'use strict';\nconsole.log(1);", 2, 1),
        ("/* a */ console.log(1);", 1, 9),
        ("await 0;\nconsole.log(1)", 2, 1),
        ("const fs = require('node:fs');\nconsole.log(1)", 2, 1),
        ("import fs = require('node:fs');\nfs;\nconsole.log(1)", 3, 1),
        ("console.log(1); module;", 1, 1),
    ] {
        let mut session = Session::start(&supervisor, "first", source, None, &[line]);
        let pause = session.pause_at(line).await;
        assert_eq!(pause.frames[0].column, Some(column), "{source:?}");
        assert_eq!(session.output.stdout, "", "{source:?}");
        session.resume().await;
        let output = session.finish().await;
        assert_eq!(output.stdout, "1\n", "{source:?} {}", output.stderr);
        assert_eq!(output.stops, 1, "{source:?}");
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_errors_and_exits_match_run() {
    if skip_without_bun("typescript_debug_errors_and_exits_match_run") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let path = save(folder.path(), "script.ts", "");
    let supervisor = Arc::new(Supervisor::default());
    for source in [
        "",
        "#!/usr/bin/env bun",
        "// nothing\n",
        "type A = 1;",
        "export {};",
        "const = 1;",
        "import { missing } from './missing.ts';\nmissing;",
        "import { missing } from 'node:fs';\nmissing;",
        "throw new Error('boom', { cause: 1 });",
        "console.log(1);\nawait Promise.reject(new TypeError('no'));",
        "setTimeout(() => { throw new Error('timer') });\nawait Bun.sleep(1_000);",
        "Promise.reject('rejected');\nawait Bun.sleep(1_000);",
        "Promise.reject(new Error('after'));\n1",
        "console.log('before');\nprocess.exit(3);",
        "process.exitCode = 4;\nconsole.error('x')",
    ] {
        let plain = run(&supervisor, "plain", source, Some(&path)).await;
        let mut debug = Session::start(&supervisor, "debugged", source, Some(&path), &[1, 2, 3]);
        while debug.pause_or_end().await.is_some() {
            debug.resume().await;
        }
        let debug = debug.finish().await;
        assert_eq!(debug.ok, plain.ok, "{source:?}");
        assert_eq!(debug.stdout, plain.stdout, "{source:?}");
        assert_eq!(debug.stderr, plain.stderr, "{source:?}");
        assert_eq!(debug.dumps.len(), plain.dumps.len(), "{source:?}");
        for (debug, plain) in debug.dumps.iter().zip(&plain.dumps) {
            assert_eq!(debug["message"], plain["message"], "{source:?}");
            assert_eq!(debug["type"], plain["type"], "{source:?}");
            // Whatever else is on the stack belongs to the kernel.
            let frames = |node: &Value| {
                let mut frames = node["traceback"].as_array().cloned().unwrap_or_default();
                frames.retain(|frame| frame["script"] == true);
                frames
            };
            assert_eq!(frames(debug), frames(plain), "{source:?}");
        }
    }
    supervisor.shutdown().await;
}

/// A script that starts with a byte order mark and a shebang is still an ordinary one.
#[tokio::test]
async fn typescript_debug_dumps_after_a_byte_order_mark_and_a_shebang_like_run() {
    if skip_without_bun("typescript_debug_dumps_after_a_byte_order_mark_and_a_shebang_like_run") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    for start in ["\u{feff}", "\u{feff}#!/usr/bin/env bun\r\n"] {
        let source = format!("{start}const é: number = 20;\r\né * 2 + 2");
        let line = source.matches('\n').count() as u32 + 1;
        let plain = run(&supervisor, "mark", &source, None).await;
        assert!(plain.ok, "{source:?}");
        assert_eq!(plain.values(), [42], "{source:?}");
        let mut session = Session::start(&supervisor, "mark", &source, None, &[line]);
        let pause = session.pause_at(line).await;
        assert_eq!(pause.frames[0].column, Some(1), "{source:?}");
        session.resume().await;
        assert_eq!(session.finish_ok().await.values(), [42], "{source:?}");
    }
    supervisor.shutdown().await;
}

/// Bun ends a line at U+2028 and U+2029, but the editor doesn't.
#[tokio::test]
async fn typescript_debug_counts_lines_as_the_editor_does() {
    if skip_without_bun("typescript_debug_counts_lines_as_the_editor_does") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "const text: string = \"a\u{2028}b\u{2029}c\"; /* \u{2028} */\n",
        "function size() {\n",
        "  return text.length;\n", // 3
        "}\n",
        "console.log(size());\n",       // 5
        "throw new Error(\"last\");\n", // 6
    );
    let mut session = Session::start(&supervisor, "lines", source, None, &[1, 3, 6]);
    session.pause_at(1).await;
    session.resume().await;
    let pause = session.pause_at(3).await;
    assert_eq!(pause.stack(), [("size", 3), ("<top-level>", 5)]);
    let pause = session.step_over_to(&pause, 5).await;
    session.step_over_to(&pause, 6).await;
    session.resume().await;
    let output = session.finish().await;
    assert_eq!(output.stdout, "5\n");
    let frame = &output.dumps[0]["traceback"][0];
    assert_eq!(frame["line"], 6);
    assert_eq!(frame["text"], "throw new Error(\"last\");");
    assert_eq!(frame["script"], true);
    supervisor.shutdown().await;
}

/// Bun reports a script under its real path, whichever one it was opened by.
#[cfg(unix)]
#[tokio::test]
async fn typescript_debug_pauses_in_a_script_opened_through_a_symlink() {
    if skip_without_bun("typescript_debug_pauses_in_a_script_opened_through_a_symlink") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let real = folder.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, folder.path().join("link")).unwrap();
    let saved = save(&real, "script.ts", "console.log('saved copy ran');");
    std::os::unix::fs::symlink(&saved, folder.path().join("script.ts")).unwrap();
    let supervisor = Arc::new(Supervisor::default());
    let source = "console.log('editor');\nthrow new Error('here');\n";
    for path in ["link/script.ts", "script.ts"] {
        let path = folder.path().join(path);
        let plain = run(&supervisor, "link", source, Some(&path)).await;
        let mut session = Session::start(&supervisor, "link", source, Some(&path), &[2]);
        let pause = session.pause_at(2).await;
        assert_eq!(pause.stack(), [("<top-level>", 2)]);
        assert_eq!(pause.source.as_deref(), saved.to_str());
        session.resume().await;
        for output in [plain, session.finish().await] {
            assert_eq!(output.stdout, "editor\n");
            let frame = &output.dumps[0]["traceback"][0];
            assert_eq!(frame["script"], true, "{frame}");
            assert_eq!(frame["file"].as_str(), saved.to_str());
        }
    }
    supervisor.shutdown().await;
}

/// Step over from a breakpoint in `source`, and return the lines it leads to.
async fn lines_stepped_over(
    supervisor: &Arc<Supervisor>,
    source: &str,
    breakpoint: u32,
    steps: usize,
) -> Vec<u32> {
    let mut session = Session::start(supervisor, "over", source, None, &[breakpoint]);
    let mut pause = session.pause_at(breakpoint).await;
    session.set_breakpoints(&[]).await;
    let mut lines = Vec::new();
    for _ in 0..steps {
        session.step_over(&pause).await;
        match session.pause_or_end().await {
            Some(next) => pause = next,
            None => return lines,
        }
        lines.extend(pause.line);
    }
    session.resume().await;
    session.finish_ok().await;
    lines
}

/// Bun by itself loses a step at the end of an async function or a generator, and
/// runs on through what called it.
#[tokio::test]
async fn typescript_debug_steps_out_of_calls_that_nothing_awaits() {
    if skip_without_bun("typescript_debug_steps_out_of_calls_that_nothing_awaits") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let after =
        "console.log(\"after\");\nconsole.log(\"next\");\nawait p;\nconsole.log(\"end\");\n";
    for (name, source, breakpoint, expected) in [
        (
            "return",
            "async function f() {\n  return \"x\";\n}\nconst p = f();\n",
            2,
            vec![5, 6, 7, 8],
        ),
        (
            "return before an await",
            "async function f(n: number) {\n  if (n) {\n    return \"x\";\n  }\n  await n;\n}\nconst p = f(1);\n",
            3,
            vec![8, 9, 10, 11],
        ),
        (
            "no return",
            "async function f() {\n  let n = 1;\n}\nconst p = f();\n",
            2,
            vec![5, 6],
        ),
        (
            "a call in return, whose callbacks aren't stepped in",
            "async function f() {\n  return Array.from({ length: 100_000 }, (_, i) => {\n    return i;\n  });\n}\nconst p = f();\n",
            2,
            vec![7, 8],
        ),
        (
            "an exception from further in",
            "function g() {\n  throw new Error();\n}\nasync function f() {\n  g();\n  return 1;\n}\nconst p = f().catch(() => 1);\n",
            5,
            vec![9, 10],
        ),
        (
            "a function that ends an async one",
            "function g() {\n  let n = 1;\n}\nasync function f() {\n  g();\n}\nconst p = f();\n",
            2,
            vec![8, 9],
        ),
        (
            "another call of the same function",
            "async function f(n: number) {\n  if (n) f(n - 1);\n  return n;\n}\nconst p = f(3);\n",
            2,
            vec![3, 6, 7],
        ),
        (
            "a generator",
            "function* f() {\n  return \"x\";\n}\nconst p = f().next();\n",
            2,
            vec![5, 6],
        ),
        (
            "an async generator",
            "async function* f() {\n  return \"x\";\n}\nconst p = f().next();\n",
            2,
            vec![5, 6, 7, 8],
        ),
        (
            "a call that replaces the function",
            "function f(n: number) {\n  return n ? [n].map((x) => x) : [];\n}\nconst p = f(1);\n",
            2,
            vec![5, 6],
        ),
        (
            "a call of the script's own that replaces the function",
            "const g = (n: number) => n;\nfunction f() {\n  return g(1);\n}\nconst p = f();\n",
            3,
            vec![6, 7],
        ),
        // It goes on where the function was awaited, once it has waited itself.
        (
            "return of an await",
            "async function f() {\n  return await Bun.sleep(1);\n}\nconst p = f();\n",
            2,
            vec![8],
        ),
    ] {
        let source = format!("{source}{after}");
        let lines = lines_stepped_over(&supervisor, &source, breakpoint, expected.len()).await;
        assert_eq!(lines, expected, "{name}");
    }

    // The same for a step out.
    let source = format!(
        "async function g() {{\n  let n = 1;\n}}\nasync function f() {{\n  g();\n}}\nconst p = f();\n{after}"
    );
    let mut session = Session::start(&supervisor, "over", &source, None, &[2]);
    let pause = session.pause_at(2).await;
    let pause = session.step_out_to(&pause, 8).await;
    session.step_over_to(&pause, 9).await;
    session.resume().await;
    session.finish_ok().await;
    supervisor.shutdown().await;
}

/// Where a step ends depends on the code, not on the words in its text.
#[tokio::test]
async fn typescript_debug_steps_ignore_await_and_yield_in_text() {
    if skip_without_bun("typescript_debug_steps_ignore_await_and_yield_in_text") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    for value in [
        "\"x\"",
        "\"yield\"",
        "\"await\" /* yield */",
        "`await\\nyield`",
        "/await yield/",
        "[1].map(async (n) => await n)",
    ] {
        for kind in ["function", "function*", "async function", "async function*"] {
            let read = if kind.ends_with('*') { ".next()" } else { "" };
            let source = format!(
                "{kind} f() {{\n  return {value};\n}}\nconst p = f(){read};\nconsole.log(5);\nconsole.log(6);\n"
            );
            let lines = lines_stepped_over(&supervisor, &source, 2, 2).await;
            assert_eq!(lines, [5, 6], "{kind} returning {value}");
        }
    }
    supervisor.shutdown().await;
}

/// A step over the end of an async function has breakpoints of its own where the
/// user's belong. They don't take those over, and none stay behind.
#[tokio::test]
async fn typescript_debug_breakpoints_can_change_during_a_step() {
    if skip_without_bun("typescript_debug_breakpoints_can_change_during_a_step") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = concat!(
        "async function f() {\n",
        "  console.log('stepping');\n", // 2
        "  Bun.sleepSync(500);\n",      // 3
        "  return 1;\n",                // 4
        "}\n",
        "const p = f();\n",
        "for (let i = 0; i < 3; i++) {\n",
        "  console.log(i);\n", // 8
        "}\n",
        "console.log('end');\n",
    );
    let mut session = Session::start(&supervisor, "during", source, None, &[2]);
    let pause = session.pause_at(2).await;
    let pause = session.step_over_to(&pause, 3).await;
    session.step_over(&pause).await;
    session.set_breakpoints(&[8]).await;
    let pause = session.pause_at(4).await;
    assert_eq!(pause.reason, "step");
    session.resume().await;
    for _ in 0..3 {
        assert_eq!(session.pause_at(8).await.reason, "breakpoint");
        session.resume().await;
    }
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "stepping\n0\n1\n2\nend\n");
    supervisor.shutdown().await;
}

/// Its imports and the kernel's own frames are on the stack, but aren't the script's.
#[tokio::test]
async fn typescript_debug_shows_only_the_scripts_frames_as_its_own() {
    if skip_without_bun("typescript_debug_shows_only_the_scripts_frames_as_its_own") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    // As a pattern, this name would match other files and not itself.
    let folder = folder.path().join("a+b");
    std::fs::create_dir(&folder).unwrap();
    let helper = "export function twice<T>(run: (n: number) => T) {\n  run(1);\n  debugger;\n  return run(2);\n}\n";
    let helper_path = save(&folder, "helper.ts", helper);
    let source = r#"import { twice } from "./helper.ts";
const result = twice((n) => {
  return n * 2;
});
console.log(result);
"#;
    let path = save(&folder, "script+.ts", source);
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "frames", source, Some(&path), &[2]);
    let pause = session.pause_at(2).await;
    // Past the helper's own `debugger` and lines, to what it calls.
    let pause = session.step_into_to(&pause, 3).await;
    assert_eq!(pause.stack(), [("<anonymous>", 3), ("<top-level>", 2)]);
    let names: Vec<_> = pause
        .all_frames
        .iter()
        .map(|frame| (frame.name.as_str(), frame.line, frame.script))
        .take(3)
        .collect();
    assert_eq!(
        names,
        [
            ("<anonymous>", Some(3), true),
            ("twice", Some(2), false),
            ("<top-level>", Some(2), true)
        ]
    );
    assert_eq!(pause.all_frames[1].source.as_deref(), helper_path.to_str());
    let pause = session.step_into_to(&pause, 3).await;
    session.step_out_to(&pause, 5).await;
    session.resume().await;
    assert_eq!(session.finish_ok().await.stdout, "4\n");
    supervisor.shutdown().await;
}

/// Results are read by running the script's code again, long after its breakpoints.
#[tokio::test]
async fn typescript_debug_expanding_results_never_pauses() {
    if skip_without_bun("typescript_debug_expanding_results_never_pauses") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"import { dump } from "codingpad";
function* rows() {
  for (let i = 0; i < 1000; i++) {
    if (i >= 100) debugger;
    yield { i };
  }
}
dump(rows());
"#;
    let plain = run(&supervisor, "rows", source, None).await;
    let line = line_of(source, "yield");
    let mut session = Session::start(&supervisor, "rows", source, None, &[line]);
    let pause = session.pause_at(line).await;
    assert_eq!(pause.stack(), [("rows", line), ("<top-level>", 8)]);
    // Left set, as when somebody continues past the last pause of the run.
    for _ in 1..100 {
        session.resume().await;
        session.pause_at(line).await;
    }
    session.resume().await;
    let output = session.finish_ok().await;
    let table = &output.dumps[0];
    assert_eq!(table["rows"].as_array().unwrap().len(), 100);
    assert_eq!(
        table["rows"][99][0]["v"],
        plain.dumps[0]["rows"][99][0]["v"]
    );
    let handle = table["handle"].as_str().unwrap();
    for start in [100, 200] {
        let page = timeout(
            WAIT,
            supervisor.expand("rows", handle, Some(&start.to_string()), None),
        )
        .await
        .expect("Expanding a result paused")
        .unwrap()
        .node;
        assert_eq!(page["rows"].as_array().unwrap().len(), 100);
        assert_eq!(page["rows"][0][0]["v"], start);
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_neither_reads_nor_writes_the_cache_of_run() {
    if skip_without_bun("typescript_debug_neither_reads_nor_writes_the_cache_of_run") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = |value: &str| {
        format!(
            "import {{ cache }} from 'codingpad';\n\
             cache('answer', () => '{value}') + cache('answer', () => 'again')"
        )
    };
    let warm = run(&supervisor, "cache", &source("run"), None).await;
    assert_eq!(warm.values(), ["runrun"]);
    for value in ["debug", "later"] {
        let output = Session::start(&supervisor, "cache", &source(value), None, &[])
            .finish_ok()
            .await;
        // As in a run, the second call finds what the first one stored.
        assert_eq!(output.values(), [format!("{value}{value}")]);
    }
    let warm = run(&supervisor, "cache", &source("after"), None).await;
    assert_eq!(warm.values(), ["runrun"]);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_reads_secrets_and_connections_and_binds_breakpoints_set_while_starting() {
    if skip_without_bun(
        "typescript_debug_reads_secrets_and_connections_and_binds_breakpoints_set_while_starting",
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
        "// codingpad: connection=sample\n",
        "import { db, dump, secret } from 'codingpad';\n",
        "const key = secret('api_key');\n",
        "dump(key);\n", // 4 <- set while starting
        "const rows = await db.query('select name from items');\n",
        "dump(rows);\n",
        "globalThis.db === db && globalThis.secret('api_key') === key\n",
    );
    let mut session = Session::start(&supervisor, "inputs", source, None, &[]);
    tokio::task::spawn_blocking(move || entered.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("The debug run never read its secrets");
    session.set_breakpoints(&[4]).await;
    release.send(()).unwrap();

    let pause = session.pause_at(4).await;
    let pause = session.step_over_to(&pause, 5).await;
    session.step_over_to(&pause, 6).await;
    session.resume().await;
    let output = session.finish_ok().await;
    assert_eq!(output.dumps[0]["v"], "value of api_key");
    assert_eq!(output.dumps[1]["kind"], "table");
    assert_eq!(output.dumps[1]["rows"][0][0]["v"], "Ada");
    assert_eq!(output.dumps[2]["v"], true);
    supervisor.shutdown().await;
}

/// A script that reports its processes and then waits.
const WAITING: &str = r#"import { dump } from "codingpad";
const child = Bun.spawn([process.execPath, "-e", "setInterval(() => {}, 1000)"]);
dump(process.pid);
dump(child.pid);
while (true) await Bun.sleep(600_000);
"#;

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

/// Start `WAITING`, which then either waits or is paused.
async fn start_waiting(
    supervisor: &Arc<Supervisor>,
    id: &'static str,
    paused: bool,
) -> (Session, Processes) {
    let breakpoints: &[u32] = if paused { &[5] } else { &[] };
    let mut session = Session::start(supervisor, id, WAITING, None, breakpoints);
    if paused {
        session.pause_at(5).await;
    }
    session
        .wait_for_output(|output| output.dumps.len() == 2)
        .await;
    let pid = |index: usize| session.output.dumps[index]["v"].as_u64().unwrap() as u32;
    let (kernel, child) = (pid(0), pid(1));
    let bridge = parent_process_id(kernel).await.unwrap();
    assert_eq!(parent_process_id(bridge).await, Some(std::process::id()));
    assert_eq!(parent_process_id(child).await, Some(kernel));
    let processes = Processes(vec![
        ("script's child", child, kernel),
        ("kernel", kernel, bridge),
        ("bridge", bridge, std::process::id()),
    ]);
    (session, processes)
}

async fn assert_stop_keeps_warm_kernel_intact(paused: bool) {
    let supervisor = Arc::new(Supervisor::default());
    let source =
        "import { cache } from 'codingpad';\n[process.pid, cache('pid', () => process.pid)]";
    let warm = run(&supervisor, "warm", source, None).await;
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

    let after = run(&supervisor, "warm", source, None).await;
    for index in 0..2 {
        let pid = |output: &Output| output.dumps[0]["items"][index]["v"].clone();
        assert_eq!(pid(&after), pid(&warm));
    }
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_stop_while_paused_ends_every_process() {
    if skip_without_bun("typescript_debug_stop_while_paused_ends_every_process") {
        return;
    }
    assert_stop_keeps_warm_kernel_intact(true).await;
}

#[tokio::test]
async fn typescript_debug_stop_while_running_ends_every_process() {
    if skip_without_bun("typescript_debug_stop_while_running_ends_every_process") {
        return;
    }
    assert_stop_keeps_warm_kernel_intact(false).await;
}

/// Neither the kernel nor its inspector can answer meanwhile.
#[tokio::test]
async fn typescript_debug_stop_ends_a_script_that_never_yields() {
    if skip_without_bun("typescript_debug_stop_ends_a_script_that_never_yields") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = "console.log(process.pid);\nwhile (true);\n";
    let mut session = Session::start(&supervisor, "busy", source, None, &[1]);
    let pause = session.pause_at(1).await;
    session.step_over(&pause).await;
    let pause = session.pause_at(2).await;
    session
        .wait_for_output(|output| !output.stdout.is_empty())
        .await;
    let kernel = session.output.stdout.trim().parse().unwrap();
    let bridge = parent_process_id(kernel).await.unwrap();
    session.step_over(&pause).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    timeout(Duration::from_secs(2), async {
        supervisor.stop("busy").await;
        assert!(session.run.await.unwrap().unwrap().stopped);
    })
    .await
    .expect("Stop hung");
    Processes(vec![("kernel", kernel, bridge)])
        .assert_exited()
        .await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_close_while_paused_ends_its_processes() {
    if skip_without_bun("typescript_debug_close_while_paused_ends_its_processes") {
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
async fn typescript_debug_shutdown_ends_active_and_retained_processes() {
    if skip_without_bun("typescript_debug_shutdown_ends_active_and_retained_processes") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let retained = Session::start(
        &supervisor,
        "retained",
        "[process.pid, process.ppid, { a: [{}] }]",
        None,
        &[],
    )
    .finish_ok()
    .await;
    let pid = |index: usize| retained.dumps[0]["items"][index]["v"].as_u64().unwrap() as u32;
    let (retained, retained_bridge) = (pid(0), pid(1));
    assert_eq!(parent_process_id(retained).await, Some(retained_bridge));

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
    Processes(vec![
        ("retained kernel", retained, retained_bridge),
        ("retained bridge", retained_bridge, std::process::id()),
    ])
    .assert_exited()
    .await;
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

/// Stop has to work at every point of the startup, including after the bridge has
/// started the kernel but before it is attached to it.
#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn typescript_debug_stop_while_starting_leaves_no_processes() {
    if skip_without_bun("typescript_debug_stop_while_starting_leaves_no_processes") {
        return;
    }
    // A copy of Bun that no other test uses identifies the processes.
    let folder = tempfile::Builder::new()
        .prefix("codingpad-starting-")
        .tempdir()
        .unwrap();
    let name = folder.path().file_name().unwrap().to_str().unwrap();
    let installed = installed_bun().unwrap();
    let bun = folder.path().join(installed.file_name().unwrap());
    std::fs::copy(&installed, &bun).unwrap();
    // A process that another test was just starting can still have the copy open,
    // and Linux doesn't run a file that is open for writing.
    timeout(WAIT, async {
        while Command::new(&bun).arg("--version").output().await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("The copy of Bun can't be run");

    let supervisor = Arc::new(Supervisor::with_bun(bun));
    let source = "await Bun.sleep(600_000);\n";
    let mut most = 0;
    for delay in (0..200).step_by(5) {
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
    assert_eq!(most, 2, "The bridge and the kernel must have started");
    supervisor.shutdown().await;
}

/// Whoever reaches the inspector can run code as the user, so nothing that other
/// users of the machine can read may lead them to it (D65).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn typescript_debug_inspector_is_only_reachable_by_the_user() {
    use std::os::unix::fs::PermissionsExt;
    if skip_without_bun("typescript_debug_inspector_is_only_reachable_by_the_user") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = "console.log(process.pid);\n1";
    let mut session = Session::start(&supervisor, "private", source, None, &[2]);
    session.pause_at(2).await;
    session
        .wait_for_output(|output| !output.stdout.is_empty())
        .await;
    let kernel = session.output.stdout.trim().parse().unwrap();
    let bridge = parent_process_id(kernel).await.unwrap();
    let arguments = |pid: u32| {
        let command = std::fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap();
        command
            .trim_end_matches('\0')
            .split('\0')
            .skip(1)
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>()
    };
    let bridge = arguments(bridge);
    assert_eq!(bridge.len(), 3, "{bridge:?}");
    let files = bridge[2].strip_suffix("/debugBridge.ts").unwrap();
    let socket = format!("{files}/inspector/bun.sock");
    assert_eq!(
        bridge[..2],
        ["--no-env-file".to_owned(), format!("--cwd={files}/scratch")]
    );
    assert_eq!(
        arguments(kernel),
        [
            "--no-env-file".to_owned(),
            format!("--inspect-wait=unix://{socket}"),
            format!("{files}/debugKernel.ts"),
        ]
    );
    let socket = Path::new(&socket);
    let folder = std::fs::metadata(socket.parent().unwrap()).unwrap();
    assert_eq!(folder.permissions().mode() & 0o777, 0o700);
    // The bridge stops listening as soon as the kernel has connected.
    assert!(!socket.exists());
    session.resume().await;
    session.finish_ok().await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_reports_a_missing_bun_like_run() {
    let folder = tempfile::tempdir().unwrap();
    let supervisor = Arc::new(Supervisor::with_bun(folder.path().join("bun")));
    let run = supervisor
        .run_language_at("missing", "1", Language::Typescript, None, |_| {})
        .await
        .unwrap_err();
    let session = Session::start(&supervisor, "missing", "1", None, &[]);
    assert_eq!(session.run.await.unwrap().unwrap_err(), run);
    assert!(run.starts_with("Bun was not found."), "{run}");
}

#[tokio::test]
async fn typescript_debug_shows_local_closure_and_top_level_variables() {
    if skip_without_bun("typescript_debug_shows_local_closure_and_top_level_variables") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"import { sep } from "node:path";
enum Color { Red, Green = "g" }
const o = 1;
const Object = 2;
const globalThis = "mine";
let count: number = 3;
var old = true;
const { a, "b-c": bc, [String("k")]: k = a ? 4 : 5, ...rest } = { a: 1, "b-c": 2, z: 9 } as any;
const [first, , third = (() => 7)(), ...[fourth]] = [1, 2, undefined, 8] as any[];
const text = `
const fake = 1;
`; // const comment = 1;
for (var index = 0; index < 1; index++) { var inBlock = index; let hidden = 1; }
const Alias = class Inner {};
class Point {
  #secret = 7;
  static origin = 0;
  constructor(public x: number) {}
  move(by: number) {
    const moved = this.x + by;
    return moved + this.#secret;
  }
}
function outer(captured: number) {
  const kept = [captured];
  return function inner(argument: string) {
    const count = "shadow";
    for (const item of kept) {
      const doubled = item * 2;
      console.log(argument, count, doubled, captured, sep);
    }
  };
}
new Point(1).move(2);
outer(5)("arg");
async function later(input: number) {
  await Bun.sleep(1);
  const output = input + 1;
  return output;
}
await later(1);
const last = Symbol("late");
console.log(o, Object, globalThis, count, old, bc, k, rest, first, third, fourth, text, Alias, Color, last);
"#;
    let lines = [
        line_of(source, "const { a"),
        line_of(source, "return moved"),
        line_of(source, "console.log(argument"),
        line_of(source, "return output"),
        line_of(source, "console.log(o,"),
    ];
    let mut session = Session::start(&supervisor, "variables", source, None, &lines);
    let scope = |name: &str, rows: &[&str]| {
        let rows: Vec<_> = rows.iter().map(ToString::to_string).collect();
        (name.to_owned(), rows)
    };

    // What has no value yet is left out.
    let pause = session.pause_at(lines[0]).await;
    let top = session.variables(&pause, 0).await;
    assert_eq!(
        top,
        [scope(
            "Top level",
            &[
                "Color = Object",
                "o = 1",
                "Object = 2",
                r#"globalThis = "mine""#,
                "count = 3",
                "old = true",
                "inBlock = undefined",
                "index = undefined",
                "Point = class Point",
                "outer = ƒ outer(captured)",
                "later = ƒ async later(input)",
            ]
        )]
    );
    session.resume().await;

    let pause = session.pause_at(lines[1]).await;
    let scopes = session.variables(&pause, 0).await;
    assert_eq!(
        scopes[0],
        scope("Local", &["this = Point", "moved = 3", "by = 2"])
    );
    assert_eq!(scopes[1].0, "Top level", "{scopes:?}");
    let listed = session.scopes(&pause, 0).await;
    assert_eq!(
        (&listed[0]["expensive"], &listed[1]["expensive"]),
        (&json!(false), &json!(true))
    );
    let this = &session.page(&pause, &listed[0], 0, 1).await[0];
    assert_eq!(session.rows(&pause, this).await, ["#secret = 7", "x = 1"]);
    // The caller's frame has its own variables.
    assert_eq!(session.variables(&pause, 1).await[0].0, "Top level");
    session.resume().await;

    let pause = session.pause_at(lines[2]).await;
    let scopes = session.variables(&pause, 0).await;
    assert_eq!(
        scopes[..2],
        [
            scope(
                "Local",
                &[
                    "doubled = 10",
                    "item = 5",
                    r#"count = "shadow""#,
                    r#"argument = "arg""#
                ]
            ),
            scope(
                "Closure",
                &[
                    "inner = ƒ inner(argument)",
                    "kept = Array(1)",
                    "captured = 5"
                ]
            ),
        ]
    );
    // The top level's `count` can't be seen from here.
    assert!(!scopes[2].1.iter().any(|row| row.starts_with("count")));
    session.resume().await;

    let pause = session.pause_at(lines[3]).await;
    let scopes = session.variables(&pause, 0).await;
    assert_eq!(scopes[0], scope("Local", &["output = 2", "input = 1"]));
    session.resume().await;

    let pause = session.pause_at(lines[4]).await;
    let scopes = session.variables(&pause, 0).await;
    let names: Vec<_> = scopes[0]
        .1
        .iter()
        .map(|row| row.split(" = ").next().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    let mut expected = [
        "Color",
        "o",
        "Object",
        "globalThis",
        "count",
        "old",
        "a",
        "bc",
        "k",
        "rest",
        "first",
        "third",
        "fourth",
        "text",
        "index",
        "inBlock",
        "Alias",
        "Point",
        "outer",
        "later",
        "last",
    ];
    expected.sort_unstable();
    assert_eq!(sorted, expected, "{scopes:?}");
    for row in [
        "k = 4",
        "rest = Object",
        "third = 7",
        "fourth = 8",
        r#"text = "\nconst fake = 1;\n""#,
        "Alias = class Inner",
        "Point = class Point",
        "last = Symbol(late)",
    ] {
        assert!(
            scopes[0].1.iter().any(|other| other == row),
            "{row}: {scopes:?}"
        );
    }
    session.resume().await;
    session.finish_ok().await;
    supervisor.shutdown().await;
}

/// The expressions are as Bun has them, whatever it does to the script's own.
#[tokio::test]
async fn typescript_debug_expands_values_in_pages_without_running_code() {
    if skip_without_bun("typescript_debug_expands_values_in_pages_without_running_code") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"let ran = 0;
class Shape { #id = 4; name = "box"; get area() { ran++; return 1; } }
class Odd {
  get [Symbol.toStringTag]() { ran++; return "x"; }
  get size() { ran++; return 1; }
  toString() { ran++; return "x"; }
}
class Bag extends Map<string, number> { label = "mine"; }
const trap = () => { ran++; return undefined as any; };
const sparse: number[] = [];
sparse[5] = 1; sparse[250] = 2;
const matched = "ab".match(/(?<letter>b)/)!;
const everything = {
  nothing: null, missing: undefined, yes: true, minus: -0, big: 12n, symbol: Symbol("s"),
  date: new Date(5), never: new Date(NaN), pattern: /a"b/g, bytes: new Uint8Array([7, 8]),
  error: new TypeError("bad", { cause: new RangeError("why") }), odd: new Odd(),
  shape: new Shape(), arrow: (x: number) => x + 1, "a-b": 1, "<div>": 2, [Symbol("key")]: 3,
  get accessor() { ran++; return 1; },
  promise: Promise.resolve(6),
  proxy: new Proxy({ inside: 1 }, { get: trap, ownKeys: trap, getOwnPropertyDescriptor: trap, getPrototypeOf: trap }),
  entries: new Map([["k", 1]]).entries(),
};
const long = Array.from({ length: 1234 }, (_, index) => index * 2);
const wide = Object.fromEntries(long.map((n) => [`p${n}`, n]));
const map = new Map<unknown, unknown>([["k", 1], [2, "two"], [{ deep: 1 }, [3]]]);
const set = new Set(long);
const bag = new Bag([["a", 1]]);
const huge = "x".repeat(50_000);
console.log(ran, everything, sparse, matched, wide, map, set, bag, huge);
"#;
    let line = line_of(source, "console.log(ran");
    let mut session = Session::start(&supervisor, "values", source, None, &[line]);
    let pause = session.pause_at(line).await;
    let scopes = session.scopes(&pause, 0).await;
    let rows = session.page(&pause, &scopes[0], 0, 100).await;
    let named = |name: &str| {
        rows.iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no {name}"))
            .clone()
    };

    let everything = session.page(&pause, &named("everything"), 0, 100).await;
    assert_eq!(
        texts(&everything),
        [
            "nothing = null",
            "missing = undefined",
            "yes = true",
            "minus = -0",
            "big = 12n",
            "symbol = Symbol(s)",
            "date = 1970-01-01T00:00:00.005Z",
            "never = Invalid Date",
            "pattern = /a\"b/g",
            "bytes = Uint8Array(2)",
            "error = TypeError: bad",
            "odd = Odd",
            "shape = Shape",
            "arrow = ƒ (x) => x + 1",
            "\"a-b\" = 1",
            "\"<div>\" = 2",
            "accessor = [Accessor]",
            "promise = Promise",
            "proxy = Proxy",
            "entries = Iterator",
            "[Symbol(key)] = 3",
        ]
    );
    let inside = |name: &str| everything.iter().find(|row| row["name"] == name).unwrap();
    assert_eq!(
        session.rows(&pause, inside("shape")).await,
        ["#id = 4", "name = \"box\""]
    );
    assert_eq!(
        session.rows(&pause, inside("promise")).await,
        ["[[status]] = \"fulfilled\"", "[[result]] = 6"]
    );
    assert_eq!(
        session.rows(&pause, inside("proxy")).await,
        ["[[target]] = Object", "[[handler]] = Object"]
    );
    assert_eq!(
        session.rows(&pause, inside("bytes")).await,
        ["[0] = 7", "[1] = 8"]
    );
    let error = session.rows(&pause, inside("error")).await;
    assert_eq!(error[..2], ["message = \"bad\"", "cause = RangeError: why"]);
    assert!(
        error[2].starts_with("stack = \"TypeError: bad"),
        "{error:?}"
    );
    assert_eq!(error.len(), 3, "{error:?}");

    // Pages have what their positions say, also where an array has holes.
    let long = named("long");
    assert_eq!(long["value"], "Array(1234)");
    assert_eq!(long["indexedVariables"], 1234);
    assert_eq!(
        texts(&session.page(&pause, &long, 1200, 100).await)[33],
        "[1233] = 2466"
    );
    assert_eq!(session.page(&pause, &long, 100, 7).await.len(), 7);
    let sparse = named("sparse");
    assert_eq!(
        texts(&session.page(&pause, &sparse, 0, 100).await),
        ["[5] = 1"]
    );
    assert_eq!(
        texts(&session.page(&pause, &sparse, 100, 100).await),
        [""; 0]
    );
    assert_eq!(
        texts(&session.page(&pause, &sparse, 200, 51).await),
        ["[250] = 2"]
    );
    let matched = named("matched");
    assert_eq!(matched["namedVariables"], 3);
    assert_eq!(
        session.rows(&pause, &matched).await,
        [
            "[0] = \"b\"",
            "[1] = \"b\"",
            "index = 1",
            "input = \"ab\"",
            "groups = Object"
        ]
    );
    let wide = named("wide");
    assert_eq!(
        texts(&session.page(&pause, &wide, 1200, 100).await)[33],
        "p2466 = 2466"
    );
    assert_eq!(
        texts(&session.page(&pause, &wide, 50, 2).await),
        ["p100 = 100", "p102 = 102"]
    );

    let map = session.page(&pause, &named("map"), 0, 100).await;
    assert_eq!(
        texts(&map),
        [
            "[\"k\"] = 1",
            "[2] = \"two\"",
            "entry 2 = Object => Array(1)"
        ]
    );
    let entry = session.page(&pause, &map[2], 0, 100).await;
    assert_eq!(texts(&entry), ["key = Object", "value = Array(1)"]);
    assert_eq!(session.rows(&pause, &entry[0]).await, ["deep = 1"]);
    let set = named("set");
    assert_eq!(set["indexedVariables"], 1234);
    assert_eq!(
        texts(&session.page(&pause, &set, 1230, 100).await),
        [
            "[1230] = 2460",
            "[1231] = 2462",
            "[1232] = 2464",
            "[1233] = 2466"
        ]
    );
    assert_eq!(
        session.rows(&pause, &named("bag")).await,
        ["[\"a\"] = 1", "label = \"mine\""]
    );
    let huge = named("huge");
    assert_eq!(huge["length"], 50_000);
    assert_eq!(huge["value"].as_str().unwrap().len(), 10_002);

    // Reading all of this ran neither a getter nor a proxy's trap.
    assert_eq!(session.value(&pause, "ran").await, "0");

    // Nothing of a pause can be read after it.
    session.resume().await;
    let late = supervisor
        .debug_variables("values", pause.generation, 1, 0, 100)
        .await;
    assert!(late.is_err(), "{late:?}");
    session.finish_ok().await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_evaluates_and_hovers_in_a_frame() {
    if skip_without_bun("typescript_debug_evaluates_and_hovers_in_a_frame") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"let calls = 0;
const settings = { get level() { calls++; return 5; }, tags: ["a", "b"] };
class Box {
  size = 3;
  grow(by: number) {
    const next = this.size + by;
    return next;
  }
}
function fail() {
  calls++;
  throw new RangeError("no good");
}
function stopAt(n: number) {
  return n * 2;
}
const box = new Box();
box.grow(1);
box.grow(2);
console.log("calls", calls, settings, typeof fail, typeof stopAt);
"#;
    let inner = line_of(source, "return next");
    let breakpoints = [inner.into(), line_of(source, "return n * 2").into()];
    let mut session = Session::start_with(
        &supervisor,
        "evaluate",
        source,
        None,
        &breakpoints,
        &["all"],
    );
    let pause = session.pause_at(inner).await;

    // Hover only looks names up.
    let hovered = session.hover(&pause, "next").await;
    assert_eq!(
        (&hovered["kind"], &hovered["value"]),
        (&json!("value"), &json!("4"))
    );
    assert_eq!(hovered["type"], "number");
    let this = session.hover(&pause, "this").await;
    assert_eq!(session.rows(&pause, &this).await, ["size = 3"]);
    let hovered = session.hover(&pause, "settings").await;
    assert_eq!(
        session.rows(&pause, &hovered).await,
        ["level = [Accessor]", "tags = Array(2)"]
    );
    for nothing in [
        "nope",
        "settings.level",
        "fail()",
        "calls++",
        "console",
        "arguments",
    ] {
        assert_eq!(
            session.hover(&pause, nothing).await,
            Value::Null,
            "{nothing}"
        );
    }
    assert_eq!(session.value(&pause, "calls").await, "0");

    for (expression, value) in [
        ("next + by", "5"),
        ("this.size", "3"),
        ("arguments[0]", "1"),
        ("settings.level", "5"),
        ("(next as number)! + 1;", "5"),
        ("<any>next satisfies number // why not", "4"),
        ("{ next, by }", "Object"),
        ("[next, by]", "Array(2)"),
        ("((x: number): string => `${x}!`)(next)", "\"4!\""),
        ("undefined", "undefined"),
        ("null", "null"),
        ("by = 40, next", "4"),
        ("by", "40"),
        ("typeof nowhere", "\"undefined\""),
        // A breakpoint in what is called doesn't count.
        ("stopAt(4)", "8"),
    ] {
        assert_eq!(
            session.value(&pause, expression).await,
            value,
            "{expression}"
        );
    }
    let list = session.evaluate(&pause, "settings.tags").await;
    assert_eq!(
        (&list["type"], &list["indexedVariables"]),
        (&json!("Array"), &json!(2))
    );
    assert_eq!(
        session.rows(&pause, &list).await,
        ["[0] = \"a\"", "[1] = \"b\""]
    );
    // Hover sees what an evaluation changed.
    assert_eq!(session.hover(&pause, "by").await["value"], "40");

    for (expression, message) in [
        ("nope", "ReferenceError: nope is not defined"),
        ("fail()", "RangeError: no good"),
        ("(() => { throw 5 })()", "Thrown value: 5"),
        (
            "next = 1",
            "TypeError: Attempted to assign to readonly property.",
        ),
        ("", "Type an expression to evaluate."),
    ] {
        assert_eq!(
            session.failure(&pause, expression).await,
            message,
            "{expression}"
        );
    }
    for expression in [
        "let x = 1",
        "a b",
        "await fail()",
        "1 +",
        "}) + (() => {",
        "return 1",
    ] {
        let message = session.failure(&pause, expression).await;
        assert!(
            message.starts_with("SyntaxError: "),
            "{expression}: {message}"
        );
    }
    // The script never handles this promise, and doesn't fail for it.
    assert_eq!(
        session.value(&pause, "(async () => fail())()").await,
        "Promise"
    );
    assert_eq!(
        session.value(&pause, "dump({ from: next })").await,
        "undefined"
    );

    // The caller's frame has other variables.
    let outer = session.ask(&pause, 1, "typeof next", false).await;
    assert_eq!(outer["value"], "\"undefined\"");
    let outer = session.ask(&pause, 1, "box", true).await;
    assert_eq!(session.rows(&pause, &outer).await, ["size = 3"]);

    // The pause is still there.
    let pause = session
        .step_over_to(&pause, line_of(source, "box.grow(2)"))
        .await;
    session.resume().await;
    let pause_again = session.pause_at(inner).await;
    let late = supervisor
        .debug_evaluate("evaluate", pause.generation, pause.frames[0].id, "1", false)
        .await;
    assert!(late.is_err(), "{late:?}");
    assert_eq!(session.value(&pause_again, "next").await, "5");
    session.resume().await;
    let output = session.finish_ok().await;
    assert_eq!(output.dumps.len(), 1, "{:?}", output.dumps);
    assert!(output.stdout.starts_with("calls 3 "), "{}", output.stdout);
    supervisor.shutdown().await;
}

/// Results shows what has the label under "Evaluate:".
#[tokio::test]
async fn typescript_debug_labels_what_an_evaluation_writes() {
    if skip_without_bun("typescript_debug_labels_what_an_evaluation_writes") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"import { dump } from "codingpad";
function work(n: number) {
  Promise.resolve().then(() => console.log("script microtask", n));
  console.log("script", n);
  dump("script dump " + n);
  return n;
}
work(1);
console.error("script stderr");
await Bun.sleep(5);
console.log("script end");
"#;
    let inner = line_of(source, "return n");
    let end = line_of(source, "script end");
    let mut session = Session::start(&supervisor, "labels", source, None, &[inner, end]);
    let pause = session.pause_at(inner).await;

    session.value(&pause, r#"console.log("box log")"#).await;
    session.value(&pause, r#"console.error("box error")"#).await;
    session.value(&pause, r#"dump("box dump")"#).await;
    session
        .value(&pause, r#"process.stdout.write("box direct")"#)
        .await;
    // The script's own functions count too, but not what they leave for later.
    session.value(&pause, "work(2)").await;
    session
        .value(
            &pause,
            r#"(async () => { console.log("box before"); await null; console.log("box later"); })()"#,
        )
        .await;
    // One that fails must not leave the label on what comes next.
    let failing = r#"(() => { console.log("box throws"); throw new Error("no"); })()"#;
    assert_eq!(session.failure(&pause, failing).await, "Error: no");
    session.failure(&pause, "nope").await;
    session.failure(&pause, "1 +").await;

    session.resume().await;
    let pause = session.pause_at(end).await;
    // Watches are sent one at a time, but nothing keeps two from being asked for at once.
    tokio::join!(
        session.value(&pause, r#"console.log("watch 1")"#),
        session.failure(&pause, r#"(() => { console.log("watch 2"); throw 1; })()"#),
    );
    session.resume().await;
    let output = session.finish_ok().await;

    let (labelled, own): (Vec<_>, Vec<_>) = output
        .written
        .iter()
        .partition(|(_, origin)| origin.is_some());
    assert!(labelled
        .iter()
        .all(|(_, origin)| origin.as_deref() == Some("evaluate")));
    let texts = |written: Vec<&(String, _)>| -> Vec<String> {
        written.into_iter().map(|(text, _)| text.clone()).collect()
    };
    let mut labelled = texts(labelled);
    // Either of the last two can be first.
    labelled[8..].sort();
    assert_eq!(
        labelled,
        [
            "box log",
            "box error",
            "box dump",
            "box direct",
            "script 2",
            "script dump 2",
            "box before",
            "box throws",
            "watch 1",
            "watch 2",
        ]
    );
    let mut own = texts(own);
    own.sort();
    assert_eq!(
        own,
        [
            "box later",
            "script 1",
            "script dump 1",
            "script end",
            "script microtask 1",
            "script microtask 2",
            "script stderr",
        ]
    );
    supervisor.shutdown().await;
}

const LOOP: &str = r#"type Item = { n: number };
let total = 0;
for (let i = 0; i < 100; i++) {
  const item: Item = { n: i };
  total += item.n;
}
console.log("total", total);
"#;

#[tokio::test]
async fn typescript_debug_conditional_breakpoints_pause_only_when_true() {
    if skip_without_bun("typescript_debug_conditional_breakpoints_pause_only_when_true") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let breakpoints = [when(5, "(item as Item).n === 50 // half"), when(7, "false")];
    let mut session = Session::start_with(
        &supervisor,
        "conditions",
        LOOP,
        None,
        &breakpoints,
        &["all"],
    );
    let pause = session.pause_at(5).await;
    assert_eq!(pause.reason, "breakpoint");
    assert_eq!(session.value(&pause, "i").await, "50");

    // Changed while paused, together with one that has no condition.
    let revised = DebugBreakpoint {
        revision: Some(9),
        ..when(5, "i >= 60")
    };
    supervisor
        .debug_set_breakpoints("conditions", &[revised, 4.into()])
        .await
        .unwrap();
    for (line, i) in [(4, "51"), (4, "52")] {
        session.resume().await;
        let pause = session.pause_at(line).await;
        assert_eq!(session.value(&pause, "i").await, i);
    }
    let revised = DebugBreakpoint {
        revision: Some(9),
        ..when(5, "i >= 60")
    };
    supervisor
        .debug_set_breakpoints("conditions", &[revised])
        .await
        .unwrap();
    for i in ["60", "61"] {
        session.resume().await;
        let pause = session.pause_at(5).await;
        assert_eq!(session.value(&pause, "i").await, i);
    }
    session.set_breakpoints(&[]).await;
    session.resume().await;
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "total 4950\n");
    assert_eq!(output.failed, []);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_reports_a_broken_condition_once_and_keeps_running() {
    if skip_without_bun("typescript_debug_reports_a_broken_condition_once_and_keeps_running") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    for exceptions in [&[][..], &["all"]] {
        for (condition, message) in [
            ("missing > 1", "ReferenceError: missing is not defined"),
            ("i ==", "SyntaxError: "),
            ("const x = 1", "SyntaxError: "),
            ("await item", "SyntaxError: "),
            ("}) + (() => {", "SyntaxError: "),
            ("(() => { throw 'text' })()", "Thrown value: 'text'"),
            ("i = 3, item = 1", "TypeError: "),
        ] {
            let breakpoint = when(5, condition);
            let session = Session::start_with(
                &supervisor,
                "broken",
                LOOP,
                None,
                std::slice::from_ref(&breakpoint),
                exceptions,
            );
            // Setting `i` first would never end if it was tried more than once.
            let output = session.finish_ok().await;
            assert_eq!(output.stops, 0, "{condition}");
            let [(5, text)] = &output.failed[..] else {
                panic!("{condition}: {:?}", output.failed);
            };
            assert!(text.starts_with(message), "{condition}: {text}");
            assert!(
                output
                    .stderr
                    .starts_with("Disabled the breakpoint on line 5"),
                "{}",
                output.stderr
            );
        }
    }

    // It holds until it fails, and the others stay as they are.
    let breakpoints = [when(5, "i < 1 || nothing.at.all"), when(7, "total > 0")];
    let mut session = Session::start_with(&supervisor, "broken", LOOP, None, &breakpoints, &[]);
    session.pause_at(5).await;
    session.resume().await;
    let pause = session.pause_at(7).await;
    let [(5, _)] = &session.output.failed[..] else {
        panic!("{:?}", session.output.failed);
    };
    assert_eq!(session.value(&pause, "total").await, "4950");
    session.resume().await;
    session.finish_ok().await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_steps_pause_at_lines_whose_conditions_are_false() {
    if skip_without_bun("typescript_debug_steps_pause_at_lines_whose_conditions_are_false") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"async function quick(n: number) {
  const doubled = n * 2;
  return doubled;
}
function direct(n: number) {
  return Math.max(n, 1);
}
const first = await quick(1);
const second = direct(2);
const third = await quick(3);
console.log(first, second, third);
"#;
    let breakpoints = [
        2.into(),
        when(3, "n === 3"),
        when(6, "false"),
        when(9, "false"),
        when(10, "false"),
        when(11, "first === 0"),
    ];
    let mut session = Session::start_with(&supervisor, "steps", source, None, &breakpoints, &[]);
    let pause = session.pause_at(2).await;
    let pause = session.step_over_to(&pause, 3).await;
    assert_eq!(pause.reason, "step");
    let pause = session.step_over_to(&pause, 9).await;
    assert_eq!(pause.reason, "step");
    let pause = session.step_into_to(&pause, 6).await;
    let pause = session.step_over_to(&pause, 10).await;
    // A step stops at a breakpoint on its way, if the condition holds.
    session.set_breakpoints(&[]).await;
    supervisor
        .debug_set_breakpoints("steps", &[when(2, "n === 1"), when(3, "n === 3")])
        .await
        .unwrap();
    let pause = session.step_over_to(&pause, 3).await;
    assert_eq!(pause.reason, "breakpoint");
    let pause = session.step_over_to(&pause, 11).await;
    session.step_over(&pause).await;
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "2 2 6\n");
    assert_eq!(output.failed, []);
    supervisor.shutdown().await;
}

const THROWING: &str = r#"class Refused extends Error {}
function parse(text: string): number {
  const value = Number(text);
  if (Number.isNaN(value)) {
    throw new Refused(`not a number: ${text}`, { cause: new TypeError("inner") });
  }
  return value;
}
let caught = 0;
for (const text of ["1", "x"]) {
  try {
    caught += parse(text);
  } catch {
    caught += 10;
  }
}
console.log("caught", caught);
parse("last");
"#;

#[tokio::test]
async fn typescript_debug_pauses_on_exceptions_where_they_are_thrown() {
    if skip_without_bun("typescript_debug_pauses_on_exceptions_where_they_are_thrown") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let line = line_of(THROWING, "throw new");
    let start = |filters: &[&str]| {
        Session::start_with(&supervisor, "exceptions", THROWING, None, &[], filters)
    };
    let output = start(&[]).finish().await;
    assert!(!output.ok);
    assert_eq!(output.stops, 0);

    let thrown = |text: &str| {
        Some(DebugExceptionInfo {
            id: "Refused".into(),
            description: format!("not a number: {text}"),
            details: Some("TypeError: inner".into()),
        })
    };
    let mut session = start(&["uncaught"]);
    let pause = session.pause_at(line).await;
    assert_eq!(pause.reason, "exception");
    assert_eq!(pause.exception, thrown("last"));
    assert_eq!(
        pause.stack(),
        [
            ("parse", line),
            ("<top-level>", line_of(THROWING, "parse(\"last"))
        ]
    );
    // The values are those of the moment it was thrown.
    assert_eq!(session.value(&pause, "text").await, "\"last\"");
    assert_eq!(session.value(&pause, "caught").await, "11");
    session.resume().await;
    let output = session.finish().await;
    assert!(!output.ok);
    assert!(output.stdout.contains("caught 11"));

    let mut session = start(&["all"]);
    let pause = session.pause_at(line).await;
    assert_eq!(pause.exception, thrown("x"));
    // A failing evaluation is no exception of the script's.
    assert!(session
        .failure(&pause, "parse('evaluated')")
        .await
        .starts_with("Refused: not a number: evaluated"));
    let pause = session
        .step_over_to(&pause, line_of(THROWING, "caught += 10"))
        .await;
    assert_eq!((pause.reason.as_str(), &pause.exception), ("step", &None));
    // Another choice counts from the next exception.
    session.set_exceptions(&[]).await;
    session.set_exceptions(&["uncaught"]).await;
    session.resume().await;
    let pause = session.pause_at(line).await;
    assert_eq!(pause.exception, thrown("last"));
    session.set_exceptions(&[]).await;
    session.resume().await;
    assert!(!session.finish().await.ok);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_pauses_on_exceptions_from_other_code_and_async_functions() {
    if skip_without_bun("typescript_debug_pauses_on_exceptions_from_other_code_and_async_functions")
    {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let folder = tempfile::tempdir().unwrap();
    save(
        folder.path(),
        "helper.ts",
        r#"export function tolerant() { try { null!.x; } catch { return 1; } }
export function strict(): never { throw new RangeError("from helper"); }
export function calls(back: () => void) { back(); }
"#,
    );
    let source = r#"import { tolerant, strict, calls } from "./helper.ts";
async function inner() {
  await Bun.sleep(1);
  throw new Error("async");
}
async function outer() {
  const value = await inner();
  return value;
}
tolerant();
try { JSON.parse("{"); } catch {}
try { strict(); } catch {}
try { calls(() => { throw 7; }); } catch {}
try { await outer(); } catch {}
try { await Promise.reject(new Error("rejected")); } catch {}
const nothing: any = null;
try { nothing.name; } catch {}
[1].forEach(() => { nothing(); });
"#;
    let path = save(folder.path(), "main.ts", source);
    let line = |text: &str| line_of(source, text);
    let mut session = Session::start_with(&supervisor, "other", source, Some(&path), &[], &["all"]);
    for (text, id, description) in [
        (
            "JSON.parse",
            "SyntaxError",
            "JSON Parse error: Expected '}'",
        ),
        ("strict()", "RangeError", "from helper"),
        ("throw 7", "Thrown value", "7"),
        ("throw new Error(\"async", "Error", "async"),
        ("await Promise.reject", "Error", "rejected"),
        ("nothing.name", "TypeError", "null is not an object"),
        ("nothing()", "TypeError", "nothing is not a function"),
    ] {
        let pause = session.pause().await;
        let exception = pause
            .exception
            .as_ref()
            .unwrap_or_else(|| panic!("{pause:?}"));
        assert_eq!(pause.frames[0].line, Some(line(text)), "{text}");
        assert_eq!(exception.id, id, "{text}");
        assert!(
            exception.description.starts_with(description),
            "{exception:?}"
        );
        session.resume().await;
    }
    assert!(!session.finish().await.ok);

    // Nothing catches the last one, and only that.
    let mut session = Session::start_with(
        &supervisor,
        "other",
        source,
        Some(&path),
        &[],
        &["uncaught"],
    );
    let mut seen = Vec::new();
    while let Some(pause) = session.pause_or_end().await {
        seen.push((
            pause.frames[0].line.unwrap(),
            pause.exception.unwrap().description,
        ));
        session.resume().await;
    }
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, line("nothing()"));

    // An error that no `await` has a `catch` for shows where the script lets go of it.
    let source = r#"async function fail(ms: number) {
  await Bun.sleep(ms);
  throw new Error("nobody");
}
async function middle() {
  await fail(1);
}
console.log("before");
await middle();
"#;
    for (filter, line) in [("uncaught", "await middle()"), ("all", "throw new")] {
        let mut session = Session::start_with(&supervisor, "awaited", source, None, &[], &[filter]);
        let mut seen = Vec::new();
        while let Some(pause) = session.pause_or_end().await {
            seen.push(pause.frames[0].line.unwrap());
            session.resume().await;
        }
        assert_eq!(seen, [line_of(source, line)], "{filter}");
    }
    // Before the function has waited, its callers are still on the stack.
    let source = source.replace("  await Bun.sleep(ms);\n", "");
    let mut session =
        Session::start_with(&supervisor, "awaited", &source, None, &[], &["uncaught"]);
    session.pause_at(line_of(&source, "throw new")).await;
    session.resume().await;
    assert!(!session.finish().await.ok);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_results_expand_after_breaking_on_exceptions() {
    if skip_without_bun("typescript_debug_results_expand_after_breaking_on_exceptions") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"import { dump } from "codingpad";
function* rows() {
  for (let i = 0; i < 300; i++) {
    try { if (i >= 100) throw new Error("later"); } catch {}
    yield { i };
  }
}
dump(rows());
"#;
    let session = Session::start_with(
        &supervisor,
        "retained",
        source,
        None,
        &[when(5, "i > 100 && missing")],
        &["all"],
    );
    let output = session.finish_ok().await;
    assert_eq!(output.stops, 0);
    let handle = output.dumps[0]["handle"].as_str().unwrap();
    let page = timeout(
        WAIT,
        supervisor.expand("retained", handle, Some("100"), None),
    )
    .await
    .expect("Expanding a result paused")
    .unwrap()
    .node;
    assert_eq!(page["rows"].as_array().unwrap().len(), 100);
    assert_eq!(page["rows"][99][0]["v"], 199);
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_steps_from_an_exception() {
    if skip_without_bun("typescript_debug_steps_from_an_exception") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"async function load(text: string) {
  await Bun.sleep(1);
  return JSON.parse(text);
}
function guarded(text: string) {
  try {
    JSON.parse(text);
  } catch (error) {
    return "bad";
  }
  return "good";
}
const one = guarded("{");
let two = "";
try {
  two = await load("{");
} catch {
  two = "failed";
}
console.log(one, two);
"#;
    let line = |text: &str| line_of(source, text);
    for step_out in [false, true] {
        let mut session = Session::start_with(&supervisor, "from", source, None, &[], &["all"]);
        let pause = session.pause().await;
        assert_eq!(pause.stack()[0], ("guarded", line("    JSON.parse")));
        assert_eq!(pause.exception.as_ref().unwrap().id, "SyntaxError");
        if step_out {
            session.step_out(&pause).await;
        } else {
            session.step_over(&pause).await;
        }
        let pause = session.pause_at(line("return \"bad\"")).await;
        let pause = session.step_over_to(&pause, line("let two")).await;
        let pause = session.step_over_to(&pause, line("two = await")).await;
        // Stepping over what throws shows the exception.
        session.step_over(&pause).await;
        let pause = session.pause().await;
        assert_eq!(pause.reason, "exception");
        assert_eq!(pause.stack()[0], ("load", line("return JSON.parse")));
        let pause = session.step_over_to(&pause, line("two = await")).await;
        assert_eq!(pause.reason, "step");
        session.step_over_to(&pause, line("two = \"failed\"")).await;
        session.resume().await;
        let output = session.finish_ok().await;
        assert_eq!(output.stdout, "bad failed\n");
    }

    // An ordinary step out of an async function doesn't show what nobody asked for.
    let mut session = Session::start_with(
        &supervisor,
        "from",
        source,
        None,
        &[line("return JSON.parse").into()],
        &["uncaught"],
    );
    let pause = session.pause_at(line("return JSON.parse")).await;
    let pause = session.step_over_to(&pause, line("two = await")).await;
    assert_eq!(pause.reason, "step");
    session.step_over_to(&pause, line("two = \"failed\"")).await;
    session.resume().await;
    session.finish_ok().await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_evaluations_that_never_answer_can_be_stopped() {
    if skip_without_bun("typescript_debug_evaluations_that_never_answer_can_be_stopped") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let mut session = Session::start(&supervisor, "endless", LOOP, None, &[5]);
    let pause = session.pause_at(5).await;
    let evaluation = tokio::spawn({
        let supervisor = Arc::clone(&supervisor);
        let (generation, frame) = (pause.generation, pause.frames[0].id);
        async move {
            supervisor
                .debug_evaluate(
                    "endless",
                    generation,
                    frame,
                    "(() => { for (;;); })()",
                    false,
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    supervisor.stop("endless").await;
    let result = timeout(WAIT, session.run).await.unwrap().unwrap();
    assert!(result.is_err() || result.is_ok_and(|result| result.stopped));
    let answer = timeout(WAIT, evaluation).await.unwrap().unwrap();
    assert!(
        answer.is_err() || answer.is_ok_and(|answer| answer["kind"] == "error"),
        "stopping gave a value"
    );

    // Ending the process ends the run.
    let mut session = Session::start(&supervisor, "endless", LOOP, None, &[5]);
    let pause = session.pause_at(5).await;
    let answer = timeout(
        WAIT,
        supervisor.debug_evaluate(
            "endless",
            pause.generation,
            pause.frames[0].id,
            "process.exit(3)",
            false,
        ),
    )
    .await
    .expect("the evaluation never answered");
    assert!(answer.is_err() || answer.is_ok_and(|answer| answer["kind"] == "error"));
    let result = timeout(WAIT, session.run).await.unwrap().unwrap();
    assert!(!result.is_ok_and(|result| result.ok));
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_exceptions_can_be_chosen_while_running() {
    if skip_without_bun("typescript_debug_exceptions_can_be_chosen_while_running") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"console.log("started");
for (;;) {
  await Bun.sleep(5);
  try { throw new Error("again"); } catch {}
}
"#;
    let mut session = Session::start(&supervisor, "chosen", source, None, &[]);
    session
        .wait_for_output(|output| output.stdout.contains("started"))
        .await;
    session.set_exceptions(&["uncaught"]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    session.set_exceptions(&["all"]).await;
    let pause = session.pause_at(4).await;
    assert_eq!(pause.exception.unwrap().description, "again");
    session.resume().await;
    session.pause_at(4).await;
    supervisor.stop("chosen").await;
    let _ = timeout(WAIT, session.run).await.unwrap();
    supervisor.shutdown().await;
}

/// Evaluate and Watch must not handle a rejection for the script.
#[tokio::test]
async fn typescript_debug_evaluating_a_promise_leaves_its_rejection_to_the_script() {
    if skip_without_bun("typescript_debug_evaluating_a_promise_leaves_its_rejection_to_the_script")
    {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"const p = Promise.reject(new Error("boom"));
const kept = { p, all: [p] };
const yes = () => true;
await Bun.sleep(20);
console.log("after", kept, yes);
"#;
    for expression in [
        None,
        Some("p"),
        Some("(p as Promise<never>)!"),
        Some("kept.p"),
        Some("kept.all[Number(false)]"),
        Some("yes() && p"),
        Some("yes() ? p : null"),
        Some("(yes(), p)"),
    ] {
        let mut session = Session::start(&supervisor, "rejected", source, None, &[4]);
        let pause = session.pause_at(4).await;
        if let Some(expression) = expression {
            assert_eq!(session.value(&pause, expression).await, "Promise");
        }
        session.resume().await;
        let output = session.finish().await;
        assert!(!output.ok, "{expression:?}");
        assert!(output.stderr.contains("boom"), "{expression:?}");
        assert_eq!(output.stdout, "", "{expression:?}");
    }

    // One that the evaluation makes is nobody else's to handle.
    let source = source.replace("Promise.reject(new Error(\"boom\"))", "Promise.resolve()");
    let mut session = Session::start(&supervisor, "rejected", &source, None, &[4]);
    let pause = session.pause_at(4).await;
    for expression in [
        "Promise.reject(1)",
        "new Promise((_, reject) => reject(2))",
        "p.then(() => { throw 3; })",
        "null ?? (async () => { throw 4; })()",
    ] {
        assert_eq!(session.value(&pause, expression).await, "Promise");
    }
    session.resume().await;
    let output = session.finish_ok().await;
    assert!(output.stdout.starts_with("after"), "{}", output.stdout);
    supervisor.shutdown().await;
}

/// Each exception pauses, even if the script throws the same value again. Only what
/// passes one on doesn't pause for it once more.
#[tokio::test]
async fn typescript_debug_pauses_on_every_exception_with_the_same_value() {
    if skip_without_bun("typescript_debug_pauses_on_every_exception_with_the_same_value") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"const shared = new Error("shared");
for (let i = 0; i < 3; i++) {
  try { await Promise.reject("same"); } catch {}
  try { await Promise.reject(42); } catch {}
  try { await Promise.reject(shared); } catch {}
}
async function rejects() {
  await Promise.reject(shared);
}
async function passes() {
  try { await rejects(); } finally { await 1; }
}
for (let i = 0; i < 2; i++) {
  try { await passes(); } catch {}
}
for (let i = 0; i < 2; i++) {
  await passes().catch(() => {});
}
async function recursive(depth: number) {
  await Bun.sleep(1);
  if (depth === 0) throw shared;
  await recursive(depth - 1);
}
for (let i = 0; i < 2; i++) {
  try { await recursive(14); } catch {}
}
function* generator() {
  yield 1;
  throw shared;
}
for (let i = 0; i < 2; i++) {
  try { for (const _ of generator()) {} } catch {}
}
for (let i = 0; i < 2; i++) {
  try { await new Promise(() => { throw shared; }); } catch {}
}
Error.prepareStackTrace = () => { console.log("ran the script's code"); };
try { await rejects(); } catch {}
console.log("done", Error.stackTraceLimit);
"#;
    let line = |text: &str| line_of(source, text);
    let mut expected = Vec::new();
    for _ in 0..3 {
        expected.extend([
            line("reject(\"same\")"),
            line("reject(42)"),
            line("reject(shared); }"),
        ]);
    }
    let rejects = line("  await Promise.reject(shared);");
    expected.extend([rejects; 4]);
    expected.extend([line("if (depth === 0)"); 2]);
    expected.extend([line("  throw shared;"); 2]);
    expected.extend([line("new Promise(() =>"); 2]);
    expected.push(rejects);

    let mut session = Session::start_with(&supervisor, "same", source, None, &[], &["all"]);
    let mut seen = Vec::new();
    while let Some(pause) = session.pause_or_end().await {
        assert_eq!(pause.reason, "exception");
        seen.push(pause.frames[0].line.unwrap());
        session.resume().await;
    }
    assert_eq!(seen, expected);
    assert_eq!(session.finish_ok().await.stdout, "done 10\n");
    supervisor.shutdown().await;
}

#[tokio::test]
async fn typescript_debug_hides_what_bun_adds_for_decorators_in_a_function() {
    if skip_without_bun("typescript_debug_hides_what_bun_adds_for_decorators_in_a_function") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let source = r#"function dec(..._: any[]): any {}
function f() {
  const _init$9 = "mine", $1 = 1, a$2 = 2;
  @dec
  class A {
    @dec method() {}
    @dec accessor size = 1;
    @dec static #hidden = 2;
  }
  const after = 1;
  const inner = () => {
    console.log(after, A, _init$9, $1, a$2);
  };
  inner();
}
f();
"#;
    let lines = [line_of(source, "inner();"), line_of(source, "console.log")];
    let mut session = Session::start(&supervisor, "decorators", source, None, &lines);
    for (line, scope) in lines.into_iter().zip(["Local", "Closure"]) {
        let pause = session.pause_at(line).await;
        let scopes = session.variables(&pause, 0).await;
        assert_eq!(scopes[0].0, scope);
        let mut names: Vec<_> = scopes[0]
            .1
            .iter()
            .map(|row| row.split(" = ").next().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["$1", "A", "_init$9", "a$2", "after", "inner"]);
        assert_eq!(session.hover(&pause, "_init$9").await["value"], "\"mine\"");
        session.resume().await;
    }
    session.finish_ok().await;
    supervisor.shutdown().await;
}

/// The bridge puts these in code of its own.
#[tokio::test]
async fn typescript_debug_conditions_can_have_any_text() {
    if skip_without_bun("typescript_debug_conditions_can_have_any_text") {
        return;
    }
    let supervisor = Arc::new(Supervisor::default());
    let odd = "</script> \u{2028}\u{2029} \\ \" ' ` ${1} */ //";
    let failing = format!("missing({})", json!(odd));
    let invalid = format!("{} +", json!(odd));
    let breakpoints = [when(4, &failing), when(5, &invalid)];
    let mut session = Session::start_with(&supervisor, "odd", LOOP, None, &breakpoints, &[]);
    assert!(session.pause_or_end().await.is_none());
    let output = session.finish_ok().await;
    assert_eq!(output.stdout, "total 4950\n");
    assert_eq!(output.failed.len(), 2, "{:?}", output.failed);
    assert_eq!(output.failed[0].0, 4);
    assert!(output.failed[0].1.starts_with("ReferenceError: "));
    assert_eq!(output.failed[1].0, 5);
    assert!(output.failed[1].1.starts_with("SyntaxError: "));
    supervisor.shutdown().await;
}
