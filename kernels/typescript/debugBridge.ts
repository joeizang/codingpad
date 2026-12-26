// The debug adapter for TypeScript. It speaks the Debug Adapter Protocol on stdio
// to the supervisor and Bun's WebKit inspector protocol to the debug kernel, which
// it starts. See docs/m12-typescript-debug-spike.md for what Bun leaves to it.
import { chmodSync } from "node:fs";
import { createServer, type Socket } from "node:net";
import { resolve } from "node:path";
import { inspectorUrl, withoutBanner } from "./debugBanner.ts";
import { SourceMap, externalScripts, sameScript } from "./debugSource.ts";
import { Syntax, returnsCall, type Declaration } from "./debugSyntax.ts";
import { Values, type Row, type Variable } from "./debugValues.ts";

const WINDOWS = process.platform === "win32";
const THREAD = 1;
/** How often a step may pause on the line it began on before it is shown there. */
const MAX_REPEATS = 1_000;
const MAX_ERROR_TEXT = 4_096;
/** How long the kernel gets to close by itself once the supervisor has let go. */
const EXIT_GRACE = 400;

type Json = Record<string, any>;

type Launch = {
  kernel: string;
  /** The script's path, as breakpoints and call stacks name it. */
  script: string;
  /** How many lines the editor has. The kernel adds code after them. */
  lines: number;
  cwd: string;
  env: Record<string, string>;
  /** What the kernel connects to the supervisor with. */
  hello: { port: number; token: string };
  /** The Unix socket to be reached on, or null for a WebSocket on loopback. */
  socket: string | null;
};

type Location = { scriptId: string; lineNumber: number; columnNumber: number };

/** A breakpoint that Bun has set. */
type Breakpoint = { breakpointId: string; location: Location };

/** A breakpoint as the editor has it. The supervisor gets it back if its condition fails. */
type EditorBreakpoint = { line: number; condition?: string };

/** What `typescript::line_condition` sends as the condition of a line, for all of its breakpoints. */
type LineCondition = { version: number; breakpoints: EditorBreakpoint[] };

/** The breakpoints that go to one place in the generated code. */
type Wanted = {
  target: { line: number; column: number };
  breakpoints: EditorBreakpoint[];
  version: number;
};

/** What was asked of Bun for one place, and what it has set there, or null if it refused. */
type Applied = {
  id: number;
  /** Tells apart the breakpoints that it was set for. */
  key: string;
  conditional: boolean;
  breakpoint: Breakpoint | null;
};

type ExceptionFilter = "none" | "uncaught" | "all";

/** An error that the script is paused on. */
type Thrown = { type: string; message: string; causes: { type: string; message: string }[] };

type CallFrame = {
  callFrameId: string;
  functionName: string;
  location: Location;
  scopeChain: { type: string; name?: string; location?: Location; object: { objectId: string } }[];
  this: Json;
};

type Scope = {
  name?: string;
  location: Location;
  /** Whether it is that of the function that Bun makes to set a class's fields. */
  fields: boolean;
};

/** The function in debugKernel.ts that pauses before the script is loaded. */
const PROBE = "probe";

/** The kernel's debugHelper is a global of this name, which no script can guess. */
const HELPER = `__codingpad_${Buffer.from(crypto.getRandomValues(new Uint8Array(8))).toString("hex")}`;

/** A message to the debug kernel's inspector was refused. */
class InspectorError extends Error {}

/** The debug kernel exited before it answered a message. */
class KernelExited extends InspectorError {
  constructor() { super("The debug kernel has exited."); }
}

/** Bun's inspector. Bun connects to a Unix socket, or is connected to over a WebSocket. */
class Inspector {
  #nextId = 0;
  #pending = new Map<number, PromiseWithResolvers<Json>>();
  #write: (text: string) => void;
  #closed = false;

  constructor(write: (text: string) => void, private readonly onEvent: (method: string, params: Json) => void) {
    this.#write = write;
  }

  send(method: string, params: Json = {}): Promise<Json> {
    if (this.#closed) return Promise.reject(new KernelExited());
    const id = ++this.#nextId;
    const reply = Promise.withResolvers<Json>();
    this.#pending.set(id, reply);
    this.#write(JSON.stringify({ id, method, params }));
    return reply.promise;
  }

  receive(text: string) {
    const message = JSON.parse(text) as Json;
    if (message.id === undefined) {
      this.onEvent(message.method, message.params ?? {});
      return;
    }
    const reply = this.#pending.get(message.id);
    this.#pending.delete(message.id);
    if (message.error) reply?.reject(new InspectorError(message.error.message));
    else reply?.resolve(message.result ?? {});
  }

  close() {
    this.#closed = true;
    for (const reply of this.#pending.values()) reply.reject(new KernelExited());
    this.#pending.clear();
  }

  /** Wait for a kernel started with `--inspect-wait=unix://<path>`. */
  static listen(path: string, onEvent: Inspector["onEvent"]): { ready: Promise<void>; connected: Promise<Inspector> } {
    const ready = Promise.withResolvers<void>();
    const connected = Promise.withResolvers<Inspector>();
    const server = createServer((socket: Socket) => {
      server.close();
      // Each message is its length, in four bytes, and then JSON.
      const inspector = new Inspector((text) => {
        const body = Buffer.from(text);
        const length = Buffer.alloc(4);
        length.writeUInt32BE(body.length);
        socket.write(Buffer.concat([length, body]));
      }, onEvent);
      let chunks: Buffer[] = [];
      let size = 0;
      socket.on("data", (chunk: Buffer) => {
        chunks.push(chunk);
        size += chunk.length;
        if (size < 4) return;
        let data = Buffer.concat(chunks, size);
        while (data.length >= 4 && data.length >= 4 + data.readUInt32BE(0)) {
          const end = 4 + data.readUInt32BE(0);
          inspector.receive(data.toString("utf8", 4, end));
          data = data.subarray(end);
        }
        chunks = [data];
        size = data.length;
      });
      socket.on("error", () => {});
      socket.on("close", () => inspector.close());
      connected.resolve(inspector);
    });
    server.on("error", ready.reject);
    server.listen(path, () => {
      // Whoever connects can run code as the user (D65). The folder is private too.
      chmodSync(path, 0o600);
      ready.resolve();
    });
    return { ready: ready.promise, connected: connected.promise };
  }

  static connect(url: string, onEvent: Inspector["onEvent"]): Promise<Inspector> {
    const connected = Promise.withResolvers<Inspector>();
    const socket = new WebSocket(url);
    const inspector = new Inspector((text) => socket.send(text), onEvent);
    socket.onopen = () => connected.resolve(inspector);
    socket.onmessage = ({ data }) => inspector.receive(String(data));
    socket.onerror = () => connected.reject(new Error("Could not connect to Bun's inspector."));
    socket.onclose = () => inspector.close();
    return connected.promise;
  }
}

/** A function on the call stack. Bun runs an async function's body as a function of its own. */
type Frame = {
  id: number;
  raw: CallFrame;
  /** Identifies the function, whether this is its body or the call that started it. */
  key: string;
  name: string;
  script: boolean;
  /** An async function's body, which runs again from the event loop after an `await`. */
  body: boolean;
  /** The call that started the async body above it, or has just returned from it. */
  wrapper: boolean;
  /** The closures it can see, from its own, where the script has them. */
  scopes: Scope[];
  /** Those of the function itself. */
  own: Scope[];
  source?: string;
  line: number;
  column: number;
};

type Script = {
  id: string;
  map: SourceMap;
  /** The JavaScript that Bun runs, without the comments that it ends with. */
  lines: string[];
  syntax: Syntax;
  /** What its top level declares, which Bun leaves out of every scope. */
  declared: Declaration[];
};

type Step = {
  action: "next" | "stepIn" | "stepOut";
  /** The script's functions on the stack, from the one being stepped in. */
  origin: { key: string; line: number }[];
  /** The names of the functions awaiting these, as far as Bun knows. */
  awaiting: Set<string>;
  /** Whether the function being stepped in has returned, or is to be left anyway. */
  finished: boolean;
  /** Whether Bun has paused at its end. After that it can only have been called again. */
  returned: boolean;
  /** Whether to leave a generator by stepping into whatever comes next, up to what reads from it. */
  leaves: boolean;
  /** Whether an exception was just thrown in it, which it may still catch. */
  threw: boolean;
  /** Whether the statement being stepped over can wait for something, which leaves the function too. */
  awaits: boolean;
  /** Whether it can give a value to whatever reads from the generator. */
  yields: boolean;
  /** Whether to wait for the event loop to get back to the script. */
  waiting: boolean;
  /** Functions of this step to break on too, should it be interrupted. */
  unwatched: Frame[];
  /** Whether to pause at every exception, whichever the user wants to see. */
  catchesAll: boolean;
  repeats: number;
};

/** The variables of a frame, as they were when they were first read. */
type FrameScope = { name: string; rows: Row[]; expensive: boolean };

class Bridge {
  #inspector!: Inspector;
  #kernel?: ReturnType<typeof Bun.spawn>;
  #launch!: Launch;
  #sequence = 0;
  #urls = new Map<string, { url: string; sourceMapURL?: string; map?: SourceMap | null; syntax?: Promise<Syntax> }>();
  #script?: Script;
  /** What Bun counts the positions of scopes from: 1 up to version 1.4, then 0. */
  #scopeBase = 0;
  /** Where the pause before the first statement is, once the script has got there. */
  #firstPause?: Location;
  #paused?: Frame[];
  /** The error that the script is paused on. */
  #thrown?: Thrown;
  #values = new Values((method, params) => this.#inspector.send(method, params), HELPER);
  /** By frame, until something can have changed them. */
  #scopes = new Map<number, Promise<FrameScope[]>>();
  #nextFrameId = 1;
  #step?: Step;
  /** Functions seen to run their body as a function of its own. */
  #asyncFunctions = new Set<string>();

  /** The breakpoints of the editor, by line. */
  #wanted = new Map<number, LineCondition>();
  #breakpointIds = new Map<number, number>();
  /** By generated location. */
  #applied = new Map<string, Applied>();
  #nextAppliedId = 1;
  /** What Bun has set for the current step only. */
  #watched: Breakpoint[] = [];
  /** The conditional breakpoints that the current step pauses at whatever their conditions. */
  #watchedConditions: number[] = [];
  /** The exceptions that the user wants to see. */
  #filter: ExceptionFilter = "none";
  /** What Bun has been told last. */
  #exceptionState = "none";
  #blackboxed = false;
  /** The errors that will be thrown again, by `#identify`. Each has the places it has paused at, with how deep the stack was. */
  #propagating = new Map<string, Map<string, number>>();
  /** The changes to breakpoints still being made. Nothing resumes before them. */
  #applying: Promise<void> = Promise.resolve();

  // --- Debug Adapter Protocol -------------------------------------------------

  #write(message: Json) {
    const body = Buffer.from(JSON.stringify({ seq: ++this.#sequence, ...message }));
    process.stdout.write(Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n\r\n`), body]));
  }

  #event(event: string, body: Json = {}) {
    this.#write({ type: "event", event, body });
  }

  async handle(request: Json) {
    const answer = (result: Json) =>
      this.#write({ type: "response", request_seq: request.seq, command: request.command, ...result });
    try {
      const body = await this.#request(request.command, request.arguments ?? {});
      answer({ success: true, body });
      if (request.command === "launch") this.#event("initialized");
    } catch (error) {
      answer({ success: false, message: error instanceof Error ? error.message : String(error) });
    }
  }

  async #request(command: string, args: Json): Promise<Json> {
    switch (command) {
      case "initialize":
        return {
          supportsConfigurationDoneRequest: true,
          supportsConditionalBreakpoints: true,
          supportsEvaluateForHovers: true,
          supportsExceptionInfoRequest: true,
          exceptionBreakpointFilters: [
            { filter: "uncaught", label: "Uncaught exceptions" },
            { filter: "all", label: "All exceptions" },
          ],
        };
      case "launch":
        await this.#start(args as Launch);
        return {};
      case "setBreakpoints":
        return this.#setBreakpoints(args.breakpoints ?? []);
      case "setExceptionBreakpoints":
        return this.#setExceptionBreakpoints(args.filters ?? []);
      case "configurationDone":
        await this.#inspector.send("Inspector.initialized");
        return {};
      case "threads":
        return { threads: [{ id: THREAD, name: "main" }] };
      case "stackTrace":
        return this.#stackTrace(args);
      case "scopes":
        return { scopes: await this.#describeScopes(this.#pausedFrame(args.frameId)) };
      case "variables":
        this.#requirePause();
        return { variables: await this.#values.page(args.variablesReference, args.start, args.count || undefined) };
      case "evaluate":
        return this.#evaluate(this.#pausedFrame(args.frameId), args.expression, args.context);
      case "exceptionInfo":
        return this.#exceptionInfo();
      case "continue":
        this.#requirePause();
        await this.#endStep();
        await this.#resume("resume");
        return { allThreadsContinued: true };
      case "next":
      case "stepIn":
      case "stepOut":
        await this.#beginStep(command);
        return {};
      case "disconnect":
        this.#kernel?.kill("SIGKILL");
        return {};
      default:
        throw new Error(`Debugging TypeScript doesn't support '${command}' yet.`);
    }
  }

  // --- The debug kernel -------------------------------------------------------

  async #start(launch: Launch) {
    this.#launch = launch;
    const onEvent = (method: string, params: Json) => this.#inspectorEvent(method, params);
    const incoming = launch.socket === null ? undefined : Inspector.listen(launch.socket, onEvent);
    await incoming?.ready;
    // The path of a WebSocket keeps out web pages and anyone who doesn't know it.
    const secret = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("hex");
    const address = launch.socket === null ? `ws://127.0.0.1:0/${secret}` : `unix://${launch.socket}`;
    const kernel = Bun.spawn({
      cmd: [process.execPath, "--no-env-file", `--inspect-wait=${address}`, launch.kernel],
      cwd: launch.cwd,
      env: { ...process.env, ...launch.env },
      stdin: "pipe", stdout: "pipe", stderr: "pipe",
      windowsHide: true,
    });
    this.#kernel = kernel;
    kernel.stdin.write(JSON.stringify({ ...launch.hello, helper: HELPER }));
    await kernel.stdin.end();

    const url = Promise.withResolvers<string>();
    // The script's output doesn't come this way, but through the kernel's own
    // connection to the supervisor. What does is dropped, as in Run, unless it
    // explains a kernel that fails before it gets to the script.
    let errors = "";
    const drained = Promise.all([
      drain(kernel.stdout, () => {}),
      drain(kernel.stderr, (text) => {
        if (errors.length < MAX_ERROR_TEXT) errors += text;
        const found = inspectorUrl(errors);
        if (found) url.resolve(found);
      }),
    ]);
    const exited = kernel.exited.then(async (exitCode) => {
      // A process that the script started can hold these open for longer.
      await Promise.race([drained, Bun.sleep(EXIT_GRACE)]);
      return exitCode;
    });

    const connected = incoming?.connected ?? url.promise.then((address) => Inspector.connect(address, onEvent));
    const inspector = await Promise.race([
      connected,
      exited.then((exitCode) => {
        throw new Error(`Bun exited while starting (${exitCode}).\n${withoutBanner(errors)}`.trim());
      }),
    ]);
    this.#inspector = inspector;
    void exited.then((exitCode) => {
      inspector.close();
      if (!this.#script) this.#event("output", { category: "stderr", output: withoutBanner(errors) });
      this.#event("exited", { exitCode });
      this.#event("terminated");
    });
    this.#event("process", { name: launch.script, systemProcessId: kernel.pid, startMethod: "launch" });
    for (const [method, params] of [
      ["Inspector.enable", {}],
      ["Debugger.enable", {}],
      ["Debugger.setBreakpointsActive", { active: true }],
      ["Debugger.setPauseOnDebuggerStatements", { enabled: true }],
    ] as const) {
      await inspector.send(method, params);
    }
  }

  /** The supervisor is gone or has let go of the session. */
  async close() {
    const kernel = this.#kernel;
    if (kernel) {
      await Promise.race([kernel.exited, Bun.sleep(EXIT_GRACE)]);
      kernel.kill("SIGKILL");
    }
    if (!WINDOWS) {
      // The supervisor made this process the leader of a group, so this also ends
      // what the script left running, and then this process.
      try { process.kill(-process.pid, "SIGKILL"); } catch { /* It isn't the leader. */ }
    }
    process.exit(0);
  }

  // --- Breakpoints ------------------------------------------------------------

  async #setBreakpoints(breakpoints: { line: number; condition?: string }[]): Promise<Json> {
    this.#wanted = new Map(breakpoints.map(({ line, condition }) =>
      [line, condition ? JSON.parse(condition) as LineCondition : { version: 0, breakpoints: [{ line }] }]));
    this.#applyBreakpoints();
    // A running script can be in a loop that it never answers from.
    if (this.#paused) await this.#applying;
    return { breakpoints: breakpoints.map(({ line }) => this.#describeBreakpoint(line)) };
  }

  #breakpointId(line: number) {
    let id = this.#breakpointIds.get(line);
    if (id === undefined) this.#breakpointIds.set(line, id = this.#breakpointIds.size + 1);
    return id;
  }

  #describeBreakpoint(line: number): Json {
    const id = this.#breakpointId(line);
    const target = this.#script?.map.toGenerated(line);
    const applied = target && this.#applied.get(locationKey(target.line, target.column))?.breakpoint;
    if (!applied) return { id, verified: false, line };
    const bound = this.#script!.map.toEditor(applied.location.lineNumber, applied.location.columnNumber);
    return { id, verified: true, line: bound?.line ?? line };
  }

  /** Change Bun's breakpoints once earlier changes are made. */
  #changeBreakpoints(change: () => Promise<void>) {
    return this.#applying = this.#applying.then(change).catch(() => { /* The kernel has exited. */ });
  }

  /** Bring Bun's breakpoints in line with the wanted ones, once the script is known. */
  #applyBreakpoints() {
    void this.#changeBreakpoints(async () => {
      const script = this.#script;
      if (!script || !this.#firstPause) return;
      const wanted = new Map<string, Wanted>();
      for (const [line, { version, breakpoints }] of this.#wanted) {
        const target = script.map.toGenerated(line);
        if (!target) continue;
        // Several editor lines can share a location, and Bun takes each one once.
        const key = locationKey(target.line, target.column);
        const others = wanted.get(key)?.breakpoints ?? [];
        wanted.set(key, { target, version, breakpoints: [...others, ...breakpoints] });
      }
      for (const [key, applied] of this.#applied) {
        const breakpoints = wanted.get(key)?.breakpoints;
        if (breakpoints && applied.key === JSON.stringify(breakpoints)) continue;
        this.#applied.delete(key);
        const { breakpoint } = applied;
        if (breakpoint) await this.#inspector.send("Debugger.removeBreakpoint", { breakpointId: breakpoint.breakpointId });
      }
      for (const [key, place] of wanted) {
        // One that was refused may only have been waiting for another to go.
        if (this.#applied.get(key)?.breakpoint) continue;
        this.#applied.set(key, await this.#apply(place));
      }
      for (const line of this.#wanted.keys()) {
        this.#event("breakpoint", { reason: "changed", breakpoint: this.#describeBreakpoint(line) });
      }
    });
  }

  async #apply(place: Wanted): Promise<Applied> {
    const { target, breakpoints } = place;
    const id = this.#nextAppliedId++;
    const conditional = breakpoints.every(({ condition }) => condition?.trim());
    const condition = conditional ? conditionFor(id, place) : undefined;
    let breakpoint = await this.#setBreakpoint(target, condition);
    if (!breakpoint) {
      breakpoint = this.#takeWatched(target);
      if (breakpoint && condition !== undefined) {
        // The step still has to pause there.
        await this.#inspector.send("Debugger.removeBreakpoint", { breakpointId: breakpoint.breakpointId });
        breakpoint = await this.#setBreakpoint(target, condition);
        await this.#watchConditions([...this.#watchedConditions, id]);
      }
    }
    return { id, key: JSON.stringify(breakpoints), conditional, breakpoint };
  }

  async #setBreakpoint(
    { line, column }: { line: number; column: number }, condition?: string,
  ): Promise<Breakpoint | null> {
    try {
      const { breakpointId, actualLocation } = await this.#inspector.send("Debugger.setBreakpoint", {
        location: { scriptId: this.#script!.id, lineNumber: line, columnNumber: column },
        ...(condition === undefined ? {} : { options: { condition } }),
      });
      return { breakpointId, location: actualLocation };
    } catch (error) {
      if (error instanceof KernelExited) throw error;
      // Another breakpoint is already where Bun would move this one.
      return null;
    }
  }

  /** Keep what a step has set where Bun refused a breakpoint, if that is why. */
  #takeWatched({ line, column }: { line: number; column: number }): Breakpoint | null {
    // Bun moves a breakpoint to the next place that can have one.
    const next = [...this.#watched, ...this.#applied.values().map(({ breakpoint }) => breakpoint)]
      .filter((other) => other !== null)
      .filter(({ location }) => location.lineNumber > line || location.lineNumber === line && location.columnNumber >= column)
      .sort(({ location: left }, { location: right }) =>
        left.lineNumber - right.lineNumber || left.columnNumber - right.columnNumber)[0];
    const index = this.#watched.indexOf(next);
    return index < 0 ? null : this.#watched.splice(index, 1)[0];
  }

  #appliedAt({ lineNumber, columnNumber }: Location): Applied | undefined {
    // Bun pauses after the brace that ends a function, where it has set it before.
    const brace = this.#script!.lines[lineNumber]?.[columnNumber - 1] === "}";
    return this.#applied.values().find(({ breakpoint }) => breakpoint?.location.lineNumber === lineNumber
      && (breakpoint.location.columnNumber === columnNumber || brace && breakpoint.location.columnNumber === columnNumber - 1));
  }

  /** Whether the script is at a breakpoint of the user's that it should pause at. */
  async #hitsBreakpoint(reason: string, { callFrameId, location }: CallFrame): Promise<boolean> {
    const applied = this.#appliedAt(location);
    if (!applied) return false;
    if (!applied.conditional) return true;
    // Bun checks the condition however it got here, and gives this reason if it held.
    if (reason !== "Breakpoint") return false;
    if (!this.#watchedConditions.includes(applied.id)) return true;
    const { result } = await this.#inspector.send("Debugger.evaluateOnCallFrame", {
      callFrameId, expression: `${HELPER}.held`, returnByValue: true,
    });
    return result.value === true;
  }

  // --- Exceptions -------------------------------------------------------------

  async #setExceptionBreakpoints(filters: string[]): Promise<Json> {
    this.#filter = filters.includes("all") ? "all" : filters.includes("uncaught") ? "uncaught" : "none";
    const applied = this.#applyExceptions();
    // As for breakpoints.
    if (this.#paused) await applied;
    return { breakpoints: filters.map(() => ({ verified: true })) };
  }

  /** Tell Bun which exceptions to pause at, once the script is known. */
  async #applyExceptions() {
    if (!this.#script || !this.#firstPause) return;
    const state = this.#step?.catchesAll ? "all" : this.#filter;
    // Bun puts off a pause in blackboxed code, and then no longer has the error.
    // Stepping into a call needs it, to get to a callback through other code.
    const blackbox = this.#filter === "none" || this.#step?.action === "stepIn";
    const changes: Promise<unknown>[] = [];
    if (state !== this.#exceptionState) {
      this.#exceptionState = state;
      changes.push(this.#inspector.send("Debugger.setPauseOnExceptions", { state }));
    }
    if (blackbox !== this.#blackboxed) {
      this.#blackboxed = blackbox;
      const { url } = this.#urls.get(this.#script.id)!;
      changes.push(this.#inspector.send("Debugger.setShouldBlackboxURL", {
        url: externalScripts(url), shouldBlackbox: blackbox, caseSensitive: !WINDOWS, isRegex: true,
      }));
    }
    await Promise.all(changes).catch(ignoreExit);
  }

  /** Whether to show the user an exception that Bun has paused at. */
  async #showsException(script: Script, frames: Frame[], error: Json): Promise<boolean> {
    const stack = frames.filter((frame) => frame.script && !frame.wrapper);
    // Outside the script, it is on its way through the kernel.
    if (this.#filter === "none" || !stack.length) return false;
    if (this.#filter === "all") {
      // What other code catches itself never gets to the script.
      for (const { raw: { location } } of frames.slice(0, frames.indexOf(stack[0]))) {
        if ((await this.#externalSyntax(location.scriptId))?.catches(location.lineNumber, location.columnNumber)) return false;
      }
    } else if (this.#exceptionState === "all" && !escapes(script, stack)) {
      return false;
    }
    const { callFrameId, location: { lineNumber, columnNumber } } = stack[0].raw;
    const place = locationKey(lineNumber, columnNumber);
    const [id, depth, continues] = await Promise.all([
      this.#identify(error), this.#stackDepth(callFrameId), this.#isThrownAgain(frames),
    ]);
    // An `await` throws again what the function it waits for has thrown. In a
    // function that calls itself it does so at one place after another, each with
    // less left to wait for it. Otherwise the same place has a new exception, even
    // if the script throws the same value.
    const places = this.#propagating.get(id);
    const previous = places?.get(place);
    const again = places !== undefined && (previous === undefined || depth < previous);
    if (continues) this.#propagating.set(id, (again ? places : new Map<string, number>()).set(place, depth));
    else this.#propagating.delete(id);
    return !again || frames[0].script && script.syntax.statement(lineNumber, columnNumber).throws;
  }

  /** What is the same only for the same object, or for equal values that aren't objects. */
  async #identify(error: Json): Promise<string> {
    if (error.objectId && error.type !== "symbol") return `object ${(await this.#values.call("identify", error, [], true)).value}`;
    return JSON.stringify([error.type, error.value, error.description]);
  }

  /** How many functions are on the stack or waiting for those that are. */
  async #stackDepth(callFrameId: string): Promise<number> {
    const { result } = await this.#inspector.send("Debugger.evaluateOnCallFrame", {
      callFrameId, expression: `${HELPER}.stackDepth()`, returnByValue: true, doNotPauseOnExceptionsAndMuteConsole: true,
    });
    return result.value;
  }

  /** Whether an exception will be thrown again, by what awaits a function or reads from a generator, rather than be caught. */
  async #isThrownAgain(frames: Frame[]): Promise<boolean> {
    for (const [index, { raw: { functionName, location: { scriptId, lineNumber, columnNumber } } }] of frames.entries()) {
      if (!this.#urls.get(scriptId)?.url) {
        // Bun's own. The first two make a rejected promise of it.
        if (functionName === "Promise" || functionName === "try" || index > 0 && functionName === "generatorResume") return true;
        continue;
      }
      const syntax = scriptId === this.#script!.id ? this.#script!.syntax : await this.#externalSyntax(scriptId);
      if (syntax?.catches(lineNumber, columnNumber)) return false;
      if (syntax?.functionAt(lineNumber, columnNumber)?.async) return true;
    }
    return true;
  }

  async #externalSyntax(scriptId: string): Promise<Syntax | undefined> {
    const parsed = this.#urls.get(scriptId);
    // Native functions have no source.
    if (!parsed) return undefined;
    return parsed.syntax ??= this.#inspector.send("Debugger.getScriptSource", { scriptId })
      .then(({ scriptSource }) => new Syntax(scriptSource));
  }

  async #describeError(error: Json): Promise<Thrown> {
    if (error.objectId) {
      const thrown = await this.#values.call("describe", error, [], true).catch(() => undefined);
      if (thrown?.value) {
        const { type, message, causes } = thrown.value as Thrown;
        // A class that extends Error seldom sets a name.
        return { type: type === "Error" ? error.className ?? type : type, message, causes };
      }
    }
    const { value } = await this.#values.describe({ name: "", remote: error });
    return { type: "Thrown value", message: value, causes: [] };
  }

  #exceptionInfo(): Json {
    this.#requirePause();
    if (!this.#thrown) throw new Error("The script isn't paused on an exception.");
    const { type, message, causes } = this.#thrown;
    const details = (thrown: { type: string; message: string }, rest: Thrown["causes"]): Json => ({
      fullTypeName: thrown.type,
      message: thrown.message,
      innerException: rest.length ? [details(rest[0], rest.slice(1))] : [],
    });
    return {
      exceptionId: type,
      description: message,
      breakMode: this.#filter === "all" ? "always" : "unhandled",
      details: details({ type, message }, causes),
    };
  }

  // --- Pauses -----------------------------------------------------------------

  #inspectorEvent(method: string, params: Json) {
    if (method === "Debugger.scriptParsed") this.#scriptParsed(params);
    else if (method === "Debugger.paused") {
      this.#onPause(params.reason, params.callFrames, params.data).catch((error: unknown) => {
        if (!(error instanceof InspectorError)) throw error;
      });
    }
  }

  #scriptParsed({ scriptId, url, sourceMapURL }: Json) {
    this.#urls.set(scriptId, { url, sourceMapURL });
    if (this.#script || !sameScript(url, resolve(this.#launch.script), WINDOWS)) return;
    const map = SourceMap.fromUrl(sourceMapURL);
    if (map) this.#script = { id: scriptId, map, lines: [], syntax: new Syntax(""), declared: [] };
  }

  /** The script has reached the pause that the kernel put before its first statement. */
  async #enterScript(script: Script, location: Location) {
    this.#firstPause = location;
    const [{ scriptSource }] = await Promise.all([
      this.#inspector.send("Debugger.getScriptSource", { scriptId: script.id }),
      this.#applyExceptions(),
    ]);
    const lines: string[] = scriptSource.split("\n");
    const end = lines.findLastIndex((line) => line.startsWith("//# sourceMappingURL="));
    script.lines = end < 0 ? lines : lines.slice(0, end);
    script.syntax = new Syntax(script.lines.join("\n"));
    // Bun adds names of its own, for decorators for example.
    script.declared = script.syntax.topLevel().filter(({ name }) => script.map.mentions(name));
    this.#applyBreakpoints();
  }

  /** The probe starts on the line before its only statement, where Bun has paused. */
  #measureScopes({ location, scopeChain }: CallFrame) {
    const line = scopeChain.find((scope) => scope.location)?.location?.lineNumber;
    if (line !== undefined) this.#scopeBase = line - (location.lineNumber - 1);
  }

  async #onPause(reason: string, callFrames: CallFrame[], data?: Json) {
    const top = callFrames[0]?.location;
    const script = this.#script;
    if (!script || !this.#firstPause) {
      if (callFrames[0]?.functionName === PROBE) this.#measureScopes(callFrames[0]);
      // Otherwise something that the script imports has a `debugger` statement.
      if (script && top?.scriptId === script.id && reason === "DebuggerStatement") await this.#enterScript(script, top);
      return this.#resume("resume");
    }
    const frames = callFrames.map((frame) => this.#frame(script, frame));
    frames.forEach((frame, index) => {
      const above = frames[index - 1];
      frame.wrapper = frame.script && !frame.body && this.#asyncFunctions.has(frame.key)
        && (index === 0 || above.body && above.key === frame.key);
    });
    // The pause itself is left again at once, however often it is reported.
    if (top?.scriptId === script.id && locationKey(top.lineNumber, top.columnNumber)
      === locationKey(this.#firstPause.lineNumber, this.#firstPause.columnNumber)) return this.#resume("resume");

    const inScript = frames[0]?.script;
    if (reason === "exception") {
      if (data && await this.#showsException(script, frames, data)) {
        this.#thrown = await this.#describeError(data);
        return this.#stop("exception", frames);
      }
    } else if (inScript && await this.#hitsBreakpoint(reason, callFrames[0])) {
      return this.#stop("breakpoint", frames);
    }
    const watched = reason === "Breakpoint" && this.#watched.length + this.#watchedConditions.length > 0;
    if (inScript && reason === "Breakpoint" && !watched) return this.#stop("breakpoint", frames);
    if (inScript && reason === "DebuggerStatement") return this.#stop("pause", frames);
    if (!this.#step) return this.#resume("resume");
    if (watched && !this.#isWatched(this.#step, frames)) {
      // This pause has ended Bun's own step.
      if (this.#step.unwatched.length) await this.#watchFunctions(this.#step.unwatched.splice(0));
      return this.#resume("resume");
    }
    const next = this.#continueStep(this.#step, script, reason, frames);
    if (next === "stop") return this.#stop("step", frames);
    // The event loop gets back to the script by a microtask, which is a pause too.
    if (this.#step.waiting) await this.#unwatchFunctions();
    return this.#resume(next);
  }

  async #stop(reason: string, frames: Frame[]) {
    await this.#endStep();
    this.#paused = frames;
    const description = this.#thrown && [this.#thrown.type, this.#thrown.message].filter(Boolean).join(": ");
    this.#event("stopped", { reason, description, threadId: THREAD, allThreadsStopped: true });
  }

  async #resume(command: "resume" | "stepOver" | "stepInto" | "stepOut") {
    // A breakpoint changed while paused counts from here on.
    await this.#applying;
    if (this.#paused) {
      this.#paused = this.#thrown = undefined;
      this.#scopes.clear();
      void this.#values.release().catch(ignoreExit);
      this.#event("continued", { threadId: THREAD, allThreadsContinued: true });
    }
    // The rest of the script can be over before the answer is out.
    await this.#inspector.send(`Debugger.${command}`).catch(ignoreExit);
  }

  #requirePause(): Frame[] {
    if (!this.#paused) throw new Error("The script isn't paused.");
    return this.#paused;
  }

  #pausedFrame(frameId: number): Frame {
    const frame = this.#requirePause().find(({ id, script }) => id === frameId && script);
    if (!frame) throw new Error("That frame isn't part of the current pause.");
    return frame;
  }

  // --- Call stack -------------------------------------------------------------

  #frame(script: Script, raw: CallFrame): Frame {
    const { scriptId, lineNumber, columnNumber } = raw.location;
    const id = this.#nextFrameId++;
    const parsed = this.#urls.get(scriptId);
    if (parsed && parsed.map === undefined) {
      parsed.map = scriptId === script.id ? script.map : SourceMap.fromUrl(parsed.sourceMapURL);
    }
    const position = parsed?.map?.toEditor(lineNumber, columnNumber) ?? { line: lineNumber + 1, column: columnNumber };
    // Past the editor's last line is only what the kernel added.
    const inScript = scriptId === script.id && position.line <= this.#launch.lines;
    const scopes = inScript ? this.#closures(raw) : [];
    // A function's scopes start at its parameter list, but the body of an async
    // function or generator has some inside those, which start where it does.
    const list = scopes.findIndex((scope) => this.#startsWith(script, scope, "("));
    const body = list > 0 && scopes.slice(0, list + 1).every((scope) =>
      // Only an arrow function has a body without its name.
      !scope.fields && (scope.name === scopes[list].name || this.#startsWith(script, scope, "=> ", 3)));
    const own = body ? scopes[list] : scopes[0];
    const key = own ? (own.fields ? "fields " : "") + locationKey(own.location.lineNumber, own.location.columnNumber) : "";
    if (body) this.#asyncFunctions.add(key);
    return {
      id, raw, key, body, scopes, own: body ? scopes.slice(0, list + 1) : scopes.slice(0, 1),
      name: raw.functionName === "module code" ? "<top-level>" : raw.functionName || own?.name || "<anonymous>",
      script: inScript,
      wrapper: false,
      source: inScript ? this.#launch.script : parsed?.url || undefined,
      line: position.line,
      column: position.column + 1,
    };
  }

  #scopeLocation({ scriptId, lineNumber, columnNumber }: Location): Location {
    return { scriptId, lineNumber: lineNumber - this.#scopeBase, columnNumber: columnNumber - this.#scopeBase };
  }

  #closures({ scopeChain }: CallFrame): Scope[] {
    const place = ({ location }: CallFrame["scopeChain"][number]) =>
      location && locationKey(location.lineNumber, location.columnNumber);
    return scopeChain.flatMap((scope, index) => {
      if (scope.type !== "closure" || !scope.location) return [];
      const next = scopeChain[index + 1];
      return [{
        name: scope.name,
        location: this.#scopeLocation(scope.location),
        // It is said to start where the scope around it does.
        fields: next?.type === "nestedLexical" && place(next) === place(scope),
      }];
    });
  }

  /** Whether a scope's code starts with some text, or has it some characters earlier. */
  #startsWith(script: Script, { location }: Scope, text: string, before = 0) {
    return script.lines[location.lineNumber]?.startsWith(text, location.columnNumber - before) ?? false;
  }

  #stackTrace({ startFrame = 0, levels = 0 }: Json): Json {
    const frames = this.#requirePause().filter((frame) => !frame.wrapper);
    return {
      totalFrames: frames.length,
      stackFrames: frames.slice(startFrame, levels ? startFrame + levels : undefined).map((frame) => ({
        id: frame.id,
        name: frame.name,
        line: frame.line,
        column: frame.column,
        ...(frame.source ? { source: { name: frame.source.split(/[\\/]/).at(-1), path: frame.source } } : {}),
      })),
    };
  }

  // --- Variables --------------------------------------------------------------

  #readScopes(frame: Frame): Promise<FrameScope[]> {
    let scopes = this.#scopes.get(frame.id);
    if (!scopes) this.#scopes.set(frame.id, scopes = this.#frameScopes(frame));
    return scopes;
  }

  async #frameScopes({ raw, own, key }: Frame): Promise<FrameScope[]> {
    const inFunction = key !== "";
    // Only what the module imports, which isn't the script's data, has no location.
    const chain = raw.scopeChain.filter(({ type, location }) => location && !type.startsWith("global"))
      .map(({ type, object, location }) => {
        const { lineNumber, columnNumber } = this.#scopeLocation(location!);
        return { type, object, place: locationKey(lineNumber, columnNumber) };
      });
    const places = new Set(own.map(({ location }) => locationKey(location.lineNumber, location.columnNumber)));
    const locals = inFunction ? chain.findLastIndex(({ type, place }) => type === "closure" && places.has(place)) + 1 : chain.length;
    const sections = [new Map<string, Row>(), new Map<string, Row>()];
    if (inFunction && raw.this.type !== "undefined") sections[0].set("this", { name: "this", remote: raw.this });

    const read = await Promise.all(chain.map(({ object }) => this.#values.properties(object.objectId, () => true)(Infinity)));
    const declared = new Map(this.#script!.declared.map(({ name, kind }) => [name, kind]));
    read.forEach((rows, index) => {
      const section = sections[index < locals ? 0 : 1];
      const { type, place } = chain[index];
      for (const row of rows) {
        // Bun also has numbered variables of its own there, and private names.
        if (!/^[\p{ID_Start}$_]/u.test(row.name) || row.name === "arguments") continue;
        // Those for decorators have names such as `_dec$3`, which a script could have too.
        if (/^_.*\$\d+$/u.test(row.name) && !this.#script!.map.mentions(row.name)) continue;
        // A class at the top level is once more in a scope around its methods.
        const repeated = type === "nestedLexical" && place === locationKey(0, 0)
          && row.remote?.subtype === "class" && declared.get(row.name) === "class";
        if (!repeated && !section.has(row.name)) section.set(row.name, row);
      }
    });
    // Another variable of the same name can't be read from this frame.
    const names = [...declared.keys()].filter((name) => !sections.some((section) => section.has(name)));
    const topLevel = await this.#readTopLevel(raw.callFrameId, names);
    const isData = ({ name }: Row) => declared.get(name) === "variable";
    return [
      { name: "Local", rows: [...sections[0].values()], expensive: false },
      { name: "Closure", rows: [...sections[1].values()], expensive: false },
      {
        name: "Top level",
        rows: [...topLevel.filter(isData), ...topLevel.filter((row) => !isData(row))],
        // Collapsed at first.
        expensive: inFunction,
      },
    ].filter(({ rows }) => rows.length > 0);
  }

  /** Read variables by name, without those that have no value yet. */
  async #readTopLevel(callFrameId: string, names: string[]): Promise<Row[]> {
    if (!names.length) return [];
    // The script can declare any name, `Object` and `globalThis` included. So this
    // uses none but the one being read, which nothing here can hide.
    const reads = names.map((name, index) => `...(() => { try { return [${index}, ${name}]; } catch { return []; } })()`);
    const { result, wasThrown } = await this.#values.evaluate(callFrameId, `[${reads.join(", ")}]`);
    if (wasThrown) throw new Error("CodingPad can't read this frame.");
    const values = await this.#values.elements(result);
    return Array.from({ length: values.length / 2 }, (_, index) =>
      ({ name: names[values[index * 2].value], remote: values[index * 2 + 1] }));
  }

  async #describeScopes(frame: Frame): Promise<Json[]> {
    return (await this.#readScopes(frame)).map(({ name, rows, expensive }) => ({
      name, expensive, variablesReference: this.#values.list(rows), namedVariables: rows.length,
    }));
  }

  /** The variable of a name, read without running anything, or the value of an expression. */
  async #evaluate(frame: Frame, expression: string, context: string): Promise<Json> {
    const answer = ({ value, ...variable }: Variable) => ({ ...variable, result: value });
    if (context === "hover") {
      const row = (await this.#readScopes(frame)).flatMap(({ rows }) => rows).find(({ name }) => name === expression);
      return row ? answer(await this.#values.describe(row)) : {};
    }
    const code = toJavaScript(expression);
    const { result, wasThrown } = await this.#values.evaluate(
      frame.raw.callFrameId, `${HELPER}.evaluating(() => ${withDump(code)})`,
    );
    // It can have changed anything.
    this.#scopes.clear();
    if (wasThrown) {
      const { type, message } = await this.#describeError(result);
      throw new Error(message ? `${type}: ${message}` : type);
    }
    // One that the script has must still end the run if nothing handles it.
    if (result.className === "Promise" && returnsCall(code)) await this.#values.call("handle", result);
    return answer(await this.#values.describe({ name: expression, remote: result }));
  }

  // --- Stepping ---------------------------------------------------------------

  async #beginStep(action: Step["action"]) {
    const frames = this.#requirePause();
    // The supervisor first leaves other code that an exception was thrown in. The
    // exception does so by itself, and then goes on to what catches it.
    if (action === "stepOut" && !frames[0].script) action = "next";
    const origin = frames.filter((frame) => frame.script && !frame.wrapper);
    const left = action === "stepOut";
    // Nothing of the script comes after its top level.
    if (left && origin.length === 1 && origin[0].key === "") return this.#resume("resume");
    const { lineNumber, columnNumber } = origin[0].raw.location;
    const statement = this.#script!.syntax.statement(lineNumber, columnNumber);
    const step: Step = {
      action,
      origin: origin.map(({ key, line }) => ({ key, line })),
      awaiting: await this.#awaitingFunctions(frames),
      // Only an async function, or the top level, can stop without having returned.
      finished: left || origin[0].key !== "" && !origin[0].body,
      returned: false,
      // Bun's own steps over a `yield` or out of a generator miss what reads from it.
      leaves: isGenerator(frames) && (left || statement.yields),
      threw: this.#thrown !== undefined,
      awaits: statement.awaits,
      yields: statement.yields,
      waiting: left && origin.length === 1,
      unwatched: [],
      catchesAll: false,
      repeats: 0,
    };
    // Bun ends a step at an `await` that has to wait. The script then goes on in a
    // microtask, so pause at each of those until it is the one being stepped in.
    await this.#inspector.send("Debugger.setPauseOnMicrotasks", { enabled: true });
    // Leaving an async function by an exception looks the same as an `await`.
    step.catchesAll = !step.finished && origin[0].body;
    if (action !== "stepIn" && !step.leaves) {
      const losing = origin.findIndex((frame) => this.#losesSteps(frame));
      if (losing >= 0 && losing + 1 < origin.length) {
        await this.#watchFunctions(origin.slice(losing + 1));
        step.unwatched = origin.slice(left ? 1 : 0, losing + 1);
      }
    }
    this.#step = step;
    await this.#applyExceptions();
    if (step.waiting) return this.#resume("resume");
    return this.#resume(step.leaves || action === "stepIn" ? "stepInto" : left ? "stepOut" : "stepOver");
  }

  async #endStep() {
    if (!this.#step) return;
    this.#step = undefined;
    await Promise.all([
      this.#unwatchFunctions(),
      this.#inspector.send("Debugger.setPauseOnMicrotasks", { enabled: false }),
      this.#applyExceptions(),
    ]);
  }

  /**
   * Whether Bun can lose a step when a function returns, and then runs on through
   * whatever called it: at the end of an async function that never had to wait, at
   * the end of a generator, and in `return call()`, which replaces the function.
   */
  #losesSteps({ body, raw: { location: { lineNumber, columnNumber } } }: Frame) {
    const { syntax } = this.#script!;
    return body || syntax.functionAt(lineNumber, columnNumber)?.async
      || syntax.statement(lineNumber, columnNumber).tailCalls;
  }

  /** Break everywhere in the functions of some frames, until the step is done. */
  async #watchFunctions(frames: Frame[]) {
    const { id: scriptId, syntax, lines } = this.#script!;
    const functions = new Set(frames.map(({ raw: { location } }) =>
      syntax.functionAt(location.lineNumber, location.columnNumber)));
    const { locations } = await this.#inspector.send("Debugger.getBreakpointLocations", {
      start: { scriptId, lineNumber: 0, columnNumber: 0 },
      end: { scriptId, lineNumber: lines.length, columnNumber: 0 },
    }) as { locations: Location[] };
    await this.#changeBreakpoints(async () => {
      const isWatched = ({ lineNumber, columnNumber }: Location) =>
        functions.has(syntax.functionAt(lineNumber, columnNumber));
      // Bun takes no second breakpoint where a conditional one is.
      const conditional = this.#applied.values()
        .filter(({ conditional, breakpoint }) => conditional && breakpoint && isWatched(breakpoint.location));
      await this.#watchConditions([...this.#watchedConditions, ...conditional.map(({ id }) => id)]);
      const watched = await Promise.all(locations
        .filter(isWatched)
        .map(({ lineNumber: line, columnNumber: column }) => this.#setBreakpoint({ line, column })));
      this.#watched.push(...watched.filter((breakpoint) => breakpoint !== null));
    });
  }

  async #watchConditions(ids: number[]) {
    if (!ids.length && !this.#watchedConditions.length) return;
    this.#watchedConditions = ids;
    await this.#inspector.send("Runtime.evaluate", { expression: `${HELPER}.watch(${JSON.stringify(ids)})` });
  }

  #unwatchFunctions() {
    if (!this.#watched.length && !this.#watchedConditions.length) return this.#applying;
    return this.#changeBreakpoints(async () => {
      await this.#watchConditions([]);
      await Promise.all(this.#watched.splice(0).map(({ breakpointId }) =>
        this.#inspector.send("Debugger.removeBreakpoint", { breakpointId })));
    });
  }

  /** Whether a step has got to one of the calls that it started in, and not to another of the same function. */
  #isWatched({ action, origin }: Step, frames: Frame[]) {
    const stack = frames.filter((frame) => frame.script && !frame.wrapper);
    return stack.length <= origin.length - (action === "stepOut" ? 1 : 0)
      && stack.every(({ key }, index) => key === origin[origin.length - stack.length + index].key);
  }

  /** The names of the async functions waiting for the current one. They aren't on the stack. */
  async #awaitingFunctions(frames: Frame[]): Promise<Set<string>> {
    // Uses no name that the script could have declared.
    const expression = "(() => { try { (void 0)(); } catch (error) { return error.stack; } })()";
    const { result } = await this.#inspector.send("Debugger.evaluateOnCallFrame", {
      callFrameId: (frames.find((frame) => frame.script) ?? frames[0]).raw.callFrameId, expression, returnByValue: true,
      doNotPauseOnExceptionsAndMuteConsole: true,
    });
    const stack = typeof result?.value === "string" ? result.value as string : "";
    // "at async name (file:line:column)", or "at async file:line:column".
    return new Set(stack.matchAll(/^\s+at async (?:(.+?) \()?/gm).map(([, name]) => name ?? "<anonymous>"));
  }

  /** Whether a function that the event loop resumes can have waited for the one being stepped in. */
  #mayAwait({ origin, awaiting, yields }: Step, { key, name, body }: Frame) {
    if (key === "" || awaiting.has(name) || origin.slice(1).some((caller) => caller.key === key)) return true;
    // Bun doesn't say what reads from an async generator.
    return yields && origin.length === 1 && body;
  }

  /** What to do about a pause that a step has led to. */
  #continueStep(step: Step, script: Script, reason: string, frames: Frame[]): "stop" | "resume" | "stepOver" | "stepInto" | "stepOut" {
    const wait = () => {
      step.waiting = true;
      return "resume" as const;
    };
    const again = step.leaves || step.action === "stepIn" ? "stepInto" : "stepOver";
    const top = frames[0];
    const origin = step.origin[0];
    const stack = frames.filter((frame) => frame.script && !frame.wrapper);
    if (!top?.script) {
      // In code that has no URL to be told apart by, such as `new Function()`.
      return !step.waiting && stack.length ? "stepOut" : wait();
    }
    const inOrigin = top.key === origin.key;
    // Bun reports a pause it put off in other code at the next line of the script,
    // which can be long after the code being stepped in has returned.
    const elsewhere = reason === "BlackboxedScript"
      && !stack.some(({ key }) => step.origin.some((frame) => frame.key === key));
    if (reason === "exception") {
      if (inOrigin) step.threw = true;
      else if (step.waiting) return "resume";
      return again;
    }
    // Bun doesn't always pause at the end of the function being stepped in: not for
    // an exception or a `yield`, nor if it had put off a pause in other code.
    const resumed = reason === "Microtask" || elsewhere;
    const left = resumed || top.wrapper || !frames.some(({ key }) => key === origin.key);
    if (left && (step.threw || !step.awaits || step.yields && !resumed)) step.finished = true;
    step.threw = false;
    if (resumed) step.waiting = true;
    else if (left && !step.finished) return wait();
    if (step.waiting) {
      // What the event loop has resumed can be in another call by its first pause.
      const bottom = stack.at(-1) ?? top;
      const expected = bottom.key === origin.key && !step.finished
        || (step.finished || step.yields) && this.#mayAwait(step, bottom);
      if (!expected) return "resume";
      step.waiting = false;
      if (stack.length > 1 && step.action !== "stepIn") return "stepOut";
    }

    if (top.wrapper) {
      // The call has returned. With no caller on the stack, whatever awaits the
      // function goes on later.
      return stack.length === 0 ? wait() : again;
    }
    // Bun pauses before and after it sets a class's fields, but not at each.
    if (top.scopes[0]?.fields) return again;
    if (this.#hasReturned(script, top)) {
      if (inOrigin && stack.length <= step.origin.length) step.finished = step.returned = true;
      return stack.length === 1 ? wait() : again;
    }
    if (step.leaves) {
      // Out of any function that it calls on the way.
      if (stack.length > step.origin.length) return isGenerator(frames) ? again : "stepOut";
      if (inOrigin && step.action === "stepOut") return again;
    }
    // Bun steps into what `return` calls, as that replaces the function.
    if (step.action === "next" && stack.length > step.origin.length) return "stepOut";
    const repeats = inOrigin && !step.returned && top.line === origin.line && stack.length <= step.origin.length;
    if (repeats && step.action !== "stepOut") {
      return ++step.repeats > MAX_REPEATS ? "stop" : again;
    }
    return "stop";
  }

  /** Whether a frame is at the end of its function, where Bun pauses once more. */
  #hasReturned(script: Script, { raw, body, scopes: [own] }: Frame) {
    const { lineNumber, columnNumber } = raw.location;
    if (lineNumber >= script.lines.length || script.lines[lineNumber][columnNumber - 1] === "}") return true;
    // An async arrow function whose body is an expression has one other pause.
    return body && !this.#startsWith(script, own, "{")
      && (own.location.lineNumber !== lineNumber || own.location.columnNumber !== columnNumber);
  }
}

/** Whether an exception leaves the functions it is thrown in, or else is one that an `await` will throw again. */
function escapes({ syntax }: Script, stack: Frame[]) {
  for (const { body, raw: { location } } of stack) {
    if (body || syntax.catches(location.lineNumber, location.columnNumber)) return false;
  }
  return true;
}

const transpiler = new Bun.Transpiler({ loader: "ts", target: "bun", deadCodeElimination: false });

/** An expression without its types, or an error that says what is wrong with it. */
function toJavaScript(expression: string): string {
  let code: string;
  try {
    // In a function `this` keeps its meaning, and `await` is refused.
    code = transpiler.transformSync(`(function () { return (${expression.trim().replace(/[;\s]+$/, "")}\n); })`);
  } catch (error) {
    const { errors, message } = error as { errors?: { message: string }[]; message: string };
    throw new Error(`SyntaxError: ${errors?.[0]?.message ?? message}`);
  }
  const value = /^\(function\(\) \{\s*return ?([^]*);\s*\}\);\s*$/.exec(code)?.[1];
  if (value === undefined) throw new Error("SyntaxError: This isn't an expression.");
  // `return undefined` is printed without its value.
  return `(${value || "void 0"})`;
}

/** Let an expression use `dump`, whose import Bun drops if the script doesn't use it. */
function withDump(code: string) {
  return /\bdump\b/.test(code)
    ? `((dump) => ${code})(typeof dump === "undefined" ? ${HELPER}.dump : dump)`
    : code;
}

/** What Bun is to check at a breakpoint. The kernel reports a condition that fails, which Bun would ignore. */
function conditionFor(id: number, { version, breakpoints }: Wanted) {
  const tests = breakpoints.map(({ condition = "" }) => {
    let code: string;
    try {
      code = toJavaScript(condition);
    } catch (error) {
      code = `${HELPER}.invalid(${literal((error as Error).message)})`;
    }
    return `() => ${code}`;
  });
  return `${HELPER}.stops(${id}, [${tests.join(", ")}], () => (${literal({ version, breakpoints })}))`;
}

/** Data as JavaScript, without the characters that JSON allows and code around it could take for its own. */
function literal(data: unknown) {
  return JSON.stringify(data)
    .replace(/[<>\u2028\u2029]/g, (character) => `\\u${character.charCodeAt(0).toString(16).padStart(4, "0")}`);
}

/** The answer no longer matters once the kernel has exited. */
function ignoreExit(error: unknown) {
  if (!(error instanceof KernelExited)) throw error;
}

/** Whether the function that is running is a generator, resumed by what reads from it. */
function isGenerator(frames: Frame[]) {
  return frames[1]?.name === "generatorResume" && frames[1].source === undefined;
}

async function drain(stream: ReadableStream<Uint8Array>, onText: (text: string) => void) {
  const decoder = new TextDecoder();
  for await (const chunk of stream) onText(decoder.decode(chunk, { stream: true }));
}

function locationKey(line: number, column: number) {
  return `${line}:${column}`;
}

const bridge = new Bridge();
let input = Buffer.alloc(0);
let requests = Promise.resolve();
for await (const chunk of process.stdin as AsyncIterable<Buffer>) {
  input = Buffer.concat([input, chunk]);
  for (;;) {
    const headerEnd = input.indexOf("\r\n\r\n");
    if (headerEnd < 0) break;
    const length = Number(/Content-Length: *(\d+)/i.exec(input.toString("latin1", 0, headerEnd))?.[1]);
    const end = headerEnd + 4 + length;
    if (input.length < end) break;
    const request = JSON.parse(input.toString("utf8", headerEnd + 4, end)) as Json;
    input = input.subarray(end);
    // In order, except that stopping never waits for the script to answer.
    if (request.command === "disconnect") void bridge.handle(request);
    else requests = requests.then(() => bridge.handle(request));
  }
}
await bridge.close();
