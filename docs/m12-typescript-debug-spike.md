# M12.0 spike: debugging TypeScript in Bun

Findings for [#186](https://github.com/joeizang/codingpad/issues/186), measured on
25 and 26 December 2026. Terms follow the [glossary](../GLOSSARY.md); decisions are in the
[decision log](04-open-questions.md).

## Recommendation

1. **Run debug sessions on the main thread of a disposable Bun kernel.** Bun's
   inspector can't see code in a `Worker`, so a debug session can't reuse the
   worker that each normal run gets (D5). A disposable kernel is what D81 already
   requires. `run.ts` keeps its job, so `dump()`, `console.log`, `db`, `secret()`
   and expanding results after the run stay the same.
2. **Write our own small adapter: a TypeScript script in `kernels/typescript/`,
   embedded like the kernel and run by the user's Bun.** It speaks DAP on stdio to
   the existing `DapSession` and the WebKit inspector protocol to the debug
   kernel. Nothing is downloaded, pinned or licensed, so D80 has nothing to bundle
   for TypeScript.
3. **Don't embed Bun's adapter.** It is MIT and can be bundled, but it leaves the
   Variables view empty for top-level code, loses a step over `await` and has no
   Just My Code. Those are most of the work, and we would own a fork of a
   2,835-line file.

Every debugger capability in D79 is reachable on Bun 1.4.5. Four of them need the
adapter to do more than translate messages:

| Gap in Bun's inspector | What the adapter does |
|---|---|
| Lines are those of the generated JavaScript | Map them with the inline source map |
| A breakpoint can't be mapped until the script is parsed, and by then it is already running | Pause on an injected `debugger;` first |
| Top-level `const`, `let`, `class` and functions are in no scope | Read them by name, from a list the supervisor makes |
| Step over `await` runs to the end | Also pause on microtasks during the step |

## How it was tested

- Bun `1.4.5+a7733435c` on Linux x64, and the 1.4.5 Windows x64 build on
  Windows 11. The Windows run covered the rows marked **W** below.
- Raw inspector messages over Bun's WebSocket.
- "Debug kernel" means a prototype: `run.ts` with its `parentPort` replaced by the
  authenticated loopback socket from the
  [kernel protocol](kernel-protocol.md). Its scripts had a path that wasn't on
  disk, as for an unsaved tab.
- The probes are not in the repository. Commands and messages are given where they
  are needed to repeat a result.

## 1. Workers can't be debugged

`child.ts` has a function with a breakpoint on its first statement. `main.ts` only
runs `new Worker(new URL("./child.ts", import.meta.url))`.

```sh
bun --inspect-wait=ws://127.0.0.1:0/<secret> child.ts   # main thread
bun --inspect-wait=ws://127.0.0.1:0/<secret> main.ts    # in a worker
```

Bun prints the chosen port on stderr. The same messages were sent to both:

```json
{"id":1,"method":"Inspector.enable"}
{"id":2,"method":"Runtime.enable"}
{"id":3,"method":"Debugger.enable"}
{"id":4,"method":"Debugger.setBreakpointsActive","params":{"active":true}}
{"id":5,"method":"Debugger.setBreakpointByUrl","params":{"url":"/abs/child.ts","lineNumber":3}}
{"id":6,"method":"Inspector.initialized"}
```

| | Main thread | Worker |
|---|---|---|
| `Debugger.scriptParsed` for `child.ts` | Yes | Never; only `main.ts` |
| `Debugger.paused` | Yes, `"reason":"Breakpoint"` | Never; the script runs to the end |
| `Debugger.stepNext` | Pauses on the next statement | Nothing to step |

No other way in was found:

| Tried | Result |
|---|---|
| `debugger;` in the worker, with `setPauseOnDebuggerStatements` | Ignored |
| `Worker.enable`, `Target.setAutoAttach`, `Target.getTargets` | `-32601`, `'Worker' domain was not found` (or `'Target'`) |
| `node:inspector`'s `open()` in the worker | `ERR_WORKER_UNSUPPORTED_OPERATION: inspector.open() is not supported in workers` |
| `execArgv: ["--inspect-wait=…"]` or `env: { BUN_INSPECT }` on the worker | Ignored |
| `startRemoteDebugger()` from `bun:jsc` in the worker | Listens, but never answered a request for its targets. The main thread was the same |

Bun's source agrees: a process creates one debugger, for one context
([`Debugger.rs`](https://github.com/oven-sh/bun/blob/bun-v1.4.5/src/jsc/Debugger.rs),
`HAS_CREATED_DEBUGGER`). The bug is open and confirmed upstream
([oven-sh/bun#23603](https://github.com/oven-sh/bun/issues/23603)), and Bun 1.5.0
behaves the same.

## 2. Execution models

| | (a) Worker in a debug kernel | **(b) Main thread of a debug kernel** | (c) Script as its own Bun process |
|---|---|---|---|
| Breakpoints and stepping | **None** | Yes | Yes |
| `dump()`, `db`, `secret()`, auto-dump | Yes | Yes, from the same `run.ts` | Needs the kernel's setup injected some other way |
| Expanding results after the run | Yes | Yes | No: the process ends with the script |
| Unsaved script | Yes | Yes, through the same `Bun.plugin` hook | Needs a file on disk |
| Stop (D81) | Kill | Kill | Kill |

(a) is ruled out by section 1. (c) gains nothing over (b) and has to rebuild the
kernel's features. With (b), the prototype went from spawning Bun to being paused at
the script's first statement in 34–44 ms.

What differs between (b) and a normal run:

| | Run (worker) | Debug (main thread) | For M12.1 |
|---|---|---|---|
| Error in a timer, or an unhandled rejection | Ends the run, `ok: false` | Printed to raw stderr; run ends `ok: true` | Handle `uncaughtException` and `unhandledRejection` and fail the run once. Pausing on uncaught exceptions still works with those handlers |
| `process.exit(3)` | Ends the worker; the kernel reports it | Ends the kernel with no reply | Report the process's exit as the end of the run |
| `child_process.fork()` | Works | **Hangs**: the child inherits `--inspect-wait` through `process.execArgv` | Clear `process.execArgv` at startup (checked: it then works) |
| `cache()` | Kept in the kernel | Works for that run | Pass no `cachePort`; matches D81 |
| `isMainThread`, `parentPort`, `Bun.main` | `false`, set, `run.ts` | `true`, `null`, the debug kernel | Accept and document |
| A `Worker` the script starts | Runs | Runs, but its breakpoints never hit | Document |
| Speed | 62 ms for a 20-million-step loop | About 1,760 ms with no breakpoints | Expected: Run stays the fast path (D78) |

## 3. Adapter

### Bun's own adapter

- `packages/bun-debug-adapter-protocol` in `oven-sh/bun` holds a
  `WebSocketDebugAdapter` class. The VS Code extension (`oven.bun-vscode` 0.0.32)
  runs it inside the editor. There is no standalone program, and the package isn't
  on npm.
- **Licence: MIT** (Bun's `LICENSE.md`, and the extension's `package.json`). The
  adapter package has no licence file or field of its own. Bundling pulls in
  `source-map-js` (BSD-3-Clause) and, for Node, `ws` (MIT).
- **It can be bundled.** `bun build --minify` gives one 67 KB file, which ran under
  plain Bun with no VS Code. We would write the stdio framing.
- **Platforms:** it has code for both, using a Unix socket on Linux and TCP on
  Windows. Only Linux was run.

Driven over DAP on Linux, on a script whose first statement follows two type
declarations:

| Check | Result |
|---|---|
| Breakpoint on later lines, with type stripping | Correct line |
| Breakpoint on the first statement | Never hit (4 of 4 tries) |
| Variables at top level | No variables at all |
| Variables in a function | Correct |
| Step over `await Bun.sleep(5)` | The step is lost; the run continues |
| Just My Code | None: it never sends `setShouldBlackboxURL` |

### Our bridge

| | **TypeScript script run by Bun** | Rust module in `kernel-core` |
|---|---|---|
| Fit with `DapClient::spawn` and its kill handling | Unchanged; it is one more adapter program | Uses `from_streams`; process handling is new code |
| Inspector transport | Bun's built-in WebSocket | No new crate if Bun connects back over `--inspect-wait=tcp://127.0.0.1:<port>`: a 4-byte big-endian length, then JSON (checked) |
| Removing types from an expression | `Bun.Transpiler`, built in | New crates, or ask the debuggee |
| Cost | One more Bun process (26 MB resident, 2 MB of it private, for a minimal client) | None |

Both work. The script is less code and leaves `dap.rs` mostly alone. Rust is the
fallback if a second process turns out to matter.

The bridge starts the kernel with a random path in
`--inspect-wait=ws://127.0.0.1:0/<random>`. Bun refused a connection with the wrong
path, and one with a web page's `Origin`. A flag is better than `BUN_INSPECT`, which
the script's own child processes would inherit.

```mermaid
sequenceDiagram
    participant S as Supervisor (dap.rs)
    participant B as Bridge (Bun)
    participant K as Debug kernel (Bun, main thread)
    S->>B: DAP initialize, launch
    B->>K: spawn bun --inspect-wait, then attach
    S->>B: setBreakpoints, configurationDone
    B->>K: Inspector.initialized
    K->>S: loopback TCP and token
    S->>K: run
    K-->>B: scriptParsed (source map), then paused at the injected debugger;
    B->>K: mapped breakpoints, then resume
    K-->>B: Debugger.paused
    B-->>S: DAP stopped
```

`setBreakpoints` is answered before the script exists, so breakpoints start
unverified and the bridge sends DAP `breakpoint` events once they are mapped.

## 4. D79 capabilities on Bun 1.4.5

All of these ran in the debug kernel.

| Capability | Result | Notes |
|---|---|---|
| Breakpoints on `.ts` lines **W** | Works with mapping | Two scripts, 81 lines, one session per line. A line that starts a statement bound to itself and was hit; other lines moved to the next one. Exceptions are below |
| Step into, step out **W** | Works | |
| Step over **W** | Works, with the `await` fix below | |
| Continue **W** | Works | `Debugger.resume` |
| Call stack **W** | Works | `callFrames` with a script URL each; after an `await`, a function's callers are gone, and `setAsyncStackTraceDepth` didn't bring them back |
| Just My Code **W** | Works | One `setShouldBlackboxURL` with the regex `^(?!<script url>$).*$`. Step into `dump()` or `console.log()` then goes to the next script line |
| Variables in functions and blocks | Works | |
| Variables at top level | **Missing from every scope**; readable by name | See below |
| Expanding objects | Works | `Runtime.getProperties`, including `#private` fields. Listing doesn't run getters |
| Paging arrays | Works | `fetchStart` and `fetchCount`, on 5,000 items |
| `Map` and `Set` | Works | `Runtime.getCollectionEntries`, with the same paging |
| Conditional breakpoints **W** | Works | 100,000 checks of a false condition took about 0.9 s |
| Evaluate, hover **W** | Works | `Debugger.evaluateOnCallFrame`, including assignment. No `await`, no TypeScript syntax, no `#private` names |
| Uncaught exceptions **W** | Works | Including those the kernel itself catches to dump |
| All exceptions | Works | |
| Output while paused **W** | Works | `console.log` and `dump()` from before the pause arrive at once (`dump()` checked on Linux only). Timers stand still |
| Stop while paused **W** | Works | The kernel was gone 3–8 ms after the kill |
| npm packages from a shadow project | Works | `NODE_PATH`, as today; versioned imports resolved |
| `db` (SQLite) and `secret()` | Works | A row set could be inspected at the next line |

### Lines need the source map

Bun removes types and prints the script again, so generated lines drift from the
editor's as soon as there is an `interface`. It also lowers `enum` and `namespace`,
folds constants (`a + 1` became `2`) and drops unused imports.

Each script's `Debugger.scriptParsed` carries its map as a `data:` URL in
`sourceMapURL`. With it, header comments, blank lines, top-level `await`, CRLF, a
byte order mark, emoji and the auto-dump wrapper all mapped to the right line. Rules
that were needed:

- For a breakpoint, take the first mapping at or after the editor line. Send column
  0 if it is the first on its generated line, otherwise its own column.
- Skip a mapping at column 0 that repeats the one before it. Bun adds these. If kept,
  the auto-dumped last expression gets no breakpoint, because no location binds
  inside the wrapper.
- Several editor lines can map to one location. Bun then answers with an error,
  `Breakpoint for given location already exists.`, or with an empty `locations`. Send
  one breakpoint per location and combine the conditions.

Lines that don't stop where the user might expect:

- `function`, `class … extends` and `try` lines move to the next statement, which for
  a function is in its body.
- A simple `class` is never hit, though its methods are: Bun moves the declaration to
  the top of the module, before the injected pause.
- A statement that Bun removes as dead code moves to the next one.

### Pausing before the first statement

Breakpoints sent when `scriptParsed` arrived were hit in **0 of 30** runs: the script
had already gone past. With `debugger;` put in front of the source, on the same line,
and `Debugger.setPauseOnDebuggerStatements` enabled, it was **30 of 30**. The
kernel must still use the original source for error frames, and move columns on line 1
back by nine. The injected pause must never reach the UI.

A syntax error or a missing package ends the run before that pause, so the bridge
can't wait for it without a way out.

### CommonJS scripts

Bun treats a script as CommonJS if it uses `require` and has no `import`, `export`
or top-level `await`. The injected pause then never fires. Adding `export {};` on a
new last line fixes it, and `require` still works. A script that assigns
`module.exports` fails with it. Auto-dump adds an `await`, so this only affects
scripts that don't end in an expression. (A normal run has a problem here too: see
[below](#also-found-in-normal-runs).)

### Top-level variables

A scratchpad script is mostly top-level code, so this matters more here than in an
editor. In a module, Bun's scope chain listed the imports used and nothing else.
Block and function scopes were complete.

`evaluateOnCallFrame` does see these names. The supervisor already parses the script
with oxc, so it can pass the declared top-level names to the bridge, which reads them
all in one expression that catches each error:

```js
(() => { const o = Object.create(null); try { o.a = a; } catch {} /* … */ return o; })()
```

Reading six took under 1 ms, and a name that wasn't initialised yet was left out. In
function scopes, such a variable is listed as `undefined`.

### Stepping over `await`

If the awaited value isn't ready, `stepNext` and `stepOver` both ran to the end of
the script. This works:

1. Send `Debugger.setPauseOnMicrotasks` with `enabled: true`, then the step.
2. If the pause is in a function that wasn't on the stack when the step began, send
   `Debugger.resume` and wait again. For step out, the function being left also
   doesn't count.
3. Turn it off when the step is done.

It passed over `Bun.sleep`, `Promise.all` and `fetch`, and stepped out of a resumed
async function into its awaiter. Skipping 2,000 unrelated microtasks took 0.7 s.
Functions were told apart by their location, so a step can end in another running
call of the same async function.

### Exceptions

| Case | `uncaught` pauses at | `all` pauses at |
|---|---|---|
| `throw`, at top level or in a function | The `throw` | The `throw` |
| Caught by the script | Nowhere | The `throw` |
| An `async` function that rejects, awaited at top level | The `await` | The `throw`, then again at the `await` |
| Timer callback, or a rejection nobody handles | The `throw` | The `throw` |
| Missing import, syntax error | Nowhere | Nowhere |

`Debugger.paused` gives the error object in `data`.

## 5. For the M12 issues

**M12.1, core**

- `run_debug_session` passes `all_secrets: false`. TypeScript needs
  `script.uses_require`, as in a normal run.
- Turn breakpoints off when the run finishes. A breakpoint in a generator paused the
  kernel while its results were being expanded afterwards.
- If the bridge disconnects while paused, the script resumes. Stop has to kill.
- On Linux, killing only the kernel left a process the script had started. Killing
  the bridge's process group ended all three.
- On Windows the kernel lower-cases the drive letter, and `scriptParsed` reports
  `c:\…`. Use the reported URL for breakpoints and the Just My Code pattern.
- A breakpoint added while the script is in a busy synchronous loop isn't applied
  until the loop ends. During an `await` it took under 1 ms.

**M12.2, inspection**

- A condition that throws or doesn't parse is silently false. Wrap it in a
  `try`/`catch` that reports to the kernel, so that `breakpoint_error` works as in
  Python. This raised 100,000 checks to 2.2 s.
- Remove types from conditions and expressions with `Bun.Transpiler`, with
  `deadCodeElimination: false` and the text in parentheses. It also catches syntax
  errors before the breakpoint is set.
- `dump(value)` evaluated while paused reaches Results at once, but only if the
  script uses `dump`; otherwise the import is gone. Give the evaluator its own
  reference.
- Expanding a dump while paused can't go through the kernel's socket, which isn't
  read until the script resumes. It needs a synchronous call through
  `evaluateOnCallFrame`.
- Restrict hover to names and data properties, as now. The protocol has no option to
  refuse side effects. An endless loop in an expression never answers, so the only
  way out is Stop.
- Very large output waits: a 300 KB line arrived while paused, a 20 MB line only
  after resuming.

**M12.3, installers and CI**

- Nothing to fetch, bundle or add to `THIRD_PARTY_NOTICES.md`.
- **The Bun version is the user's.** CodingPad prefers it over its private copy,
  now pinned to 1.4.4. The core checks (breakpoints, stepping, `await`, uncaught
  exceptions, conditions, paging) gave the same results on Linux with 1.4.4, 1.4.5
  and 1.5.0. On 1.3.14 the kernel doesn't start even for a normal run, for lack of
  `node:sqlite`.
- The inspector protocol has no compatibility promise, so CI should run the debugger
  tests on the pinned Bun, on Linux and Windows.

## Also found in normal runs

Both were seen by driving today's `kernel.ts` directly, not through the app, and
neither is changed here:

- **A CommonJS script does nothing.** `const p = require("node:path");` followed by
  `for (const x of [1]) console.log(p.sep);` prints nothing and reports `ok: true`.
  With `import p from "node:path"` it prints `/`.
- **A script containing U+2028 never starts.** ``console.log(`a<U+2028>b`.length);``
  gave no reply in 4 s. `node:readline` also ends lines at U+2028, which splits the
  JSON request. The debug kernel should split on `\n` only.

## Not tested

- Linux and Windows on arm64.
- PostgreSQL and SQL Server while debugging.
- Bun's own adapter on Windows.
- The real desktop app: the supervisor side was a stand-in.

## For the owner to decide

1. **Approve the approach:** a disposable main-thread kernel with our own bridge
   script. This would be a new decision that amends D80, since TypeScript would have
   no bundled adapter.
2. **Bridge in TypeScript or Rust?** The recommendation is TypeScript.
3. **Accept that breakpoints in a script's own workers don't work**, until Bun
   supports them.
