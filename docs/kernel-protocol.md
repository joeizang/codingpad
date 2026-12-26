# Kernel protocol v1

Python, C# and TypeScript use JSON-RPC 2.0 over UTF-8, one JSON object per line.
The supervisor writes their requests to stdin. It reads responses from stdout for Python and C#
and from a dedicated loopback connection for TypeScript. Each open Python, C#
or TypeScript script keeps one warm kernel process. Rust starts a fresh process
for each run, sends runtime events over an authenticated loopback connection
and retains dump snapshots in the supervisor.
The kernel and its runtime are embedded in the Rust build and extracted to a
private temporary directory for the process lifetime; installed apps do not need
the source checkout or a registry package. Python starts with `-I -u -X utf8` and adds only
the bundled runtime path explicitly. Before starting a kernel, the supervisor
parses PEP 723 metadata and asks `uv` to prepare a cached script environment. Only
the metadata and a fixed interpreter-discovery command are passed to `uv`; user
source still runs through the kernel protocol. Metadata changes replace the kernel.
Preparation progress uses `stream` notifications with `runId: 0`, reserved for
supervisor output before a kernel request exists. Startup failures reject the Run
invocation after streaming diagnostics. Stop/Close also cancel preparation.

## Run

The supervisor allocates monotonically increasing integer request IDs per kernel:

```json
{"jsonrpc":"2.0","id":1,"method":"run","params":{"source":"print('hello')\ndump([1, 2])\n42","secrets":{"token":"value"}}}
```

`params.secrets` is an optional object of named secret values resolved by the
host from the OS password vault before each run. The kernel keeps them in memory;
Python and TypeScript expose them through `secret("name")`, C# through
`Secret("name")`. Secret values are never written to stdout/stderr or included
in dumps unless a script chooses to do so.

`params.secret_errors` is an optional object of vault read errors keyed by
secret name for Python, C# and TypeScript.
`params.connection` is null or an object with `settings` (the saved connection)
and `password` (a resolved vault password or null). Reserved connection
passwords are excluded from `params.secrets`.

`params.eager` is an optional boolean for hosts without an expand gesture, such
as `cpad run`. When true, kernels materialise values they would otherwise leave
lazy: C# properties are read during the dump (a getter failure becomes an error
node), non-scalar table cells are inspected, and Python's depth limit rises from
six to twenty levels. Cycle detection, node budgets, table pages and path
expansion are unchanged. The desktop omits the flag and keeps deferred dumps.

A new globals dictionary includes `dump`, `cache`, `__name__ = "__main__"`, a virtual
`__file__` and a copy of builtins. Imported modules remain cached in the process.
The script is registered as `__main__` for dataclasses and other module-aware
libraries. The final expression is instrumented through the AST so it is evaluated once,
with original source locations preserved. A final `None` result is suppressed;
an explicit final `dump(...)` is not emitted twice. `input()` raises an actionable
script error rather than consuming protocol input.

Python and native/subprocess writes share one pipe per output stream, preserving
write order within that stream and naturally grouping fragments into read chunks.
Before a dump, explicit flush, or run completion, a private fence is written to
each pipe and acknowledged by its reader after preceding text has been sent.
Each fence includes a monotonically increasing sequence number; a waiter checks
that its own sequence has been acknowledged. A late acknowledgement of a timed-out
fence cannot release a newer flush.

Python-level writes are serialized. On a switch between stdout and stderr, the
previous stream is drained before writing to the next one, preserving their
relative write order. Both streams are also drained before a structured error is
reported. Ordering gates are acquired without waiting. Reentrant writes (including
signal handlers and finalizers) and writes on kernel I/O workers use a reentrant
[`SimpleQueue`](https://docs.python.org/3/library/queue.html#queue.SimpleQueue.put)
and a separate dispatcher instead of taking gates or writing to a
pipe the caller might itself be responsible for reading. A thread-local busy
guard also covers protocol serialization, fence waits and run cleanup. Queued
callback/concurrent output has best-effort ordering; ordinary sequential script
writes retain their ordering checks. Worker roles are identifiable before thread
startup and remain identifiable across run boundaries. Deferred sends are stopped
under the protocol lock before the run ends, so they cannot leak stale run IDs.

Native-only writes on separate streams still have independent readers
and no total ordering guarantee. Drain acknowledgements and reader joins each
wait at most 500 ms per stream if the reader stalls or a script changes descriptors
or leaves background work; ordering is best-effort after a timeout. Background
work that outlives a run is not supported.

Both protocol input and output use private, non-inheritable duplicate descriptors.
Fds 0 and 1 are permanently pointed at the null device outside capture, so child
stdin immediately sees EOF and delayed stdout cannot corrupt protocol framing.
During a run, fds 1 and 2 are redirected to capture pipes; Windows standard handles
are updated too. All message strings (including dump labels) replace lone
surrogates before JSON encoding so Rust can decode them. Notifications include:

```json
{"jsonrpc":"2.0","method":"stream","params":{"runId":1,"stream":"stdout","text":"hello"}}
{"jsonrpc":"2.0","method":"stream","params":{"runId":1,"stream":"stdout","text":"\n"}}
{"jsonrpc":"2.0","method":"dump","params":{"runId":1,"node":{"id":"n1","kind":"list","type":"list","items":[{"id":"n2","kind":"primitive","v":1},{"id":"n3","kind":"primitive","v":2}],"total":2,"next":null,"truncated":false}}}
{"jsonrpc":"2.0","method":"dump_update","params":{"runId":1,"nodeId":"n4","node":{"id":"n5","kind":"primitive","v":2}}}
{"jsonrpc":"2.0","method":"dump","params":{"runId":1,"node":{"id":"n6","kind":"primitive","v":42}}}
{"jsonrpc":"2.0","method":"run_finished","params":{"runId":1,"ok":true}}
{"jsonrpc":"2.0","id":1,"result":{"ok":true}}
```

Python exceptions, including `SystemExit` and `KeyboardInterrupt`, produce a
structured `error` dump node (see below), followed by `run_finished` and a response
with `ok: false`. A script failure does not discard the warm process. Unhandled
execution or cleanup exceptions are contained at the request boundary and return
error `-32603` with the exception type. The Rust supervisor displays the failure
and completes the run with `ok: false`, retaining the same Python process for the
next request. Interval timers are stopped before restoring idle streams so a
script's timer handlers cannot continue firing during later requests. Other
imported/module state remains warm.

A process crash or malformed protocol discards the kernel; the next run creates a
fresh one. Unknown methods return error `-32601`; invalid requests return `-32600`.

The desktop uses a Tauri IPC channel per invocation so notifications cannot be
missed between listener registration and execution. Each script serializes its
runs; different script kernels can run independently. Closing a tab drops/kills
its child process. Application exit signals all active runs to finish and kills
their children before leaving the event loop. Frontend notifications are batched
per animation frame and flushed at run completion. Stable output IDs are retained
when the 500-block limit evicts old output. Per-run generation checks discard late
notifications from an earlier invocation.

## Stop, Reset and cache

The supervisor sends cancellation as a notification targeting the active run ID:

```json
{"jsonrpc":"2.0","method":"cancel","params":{"runId":1}}
```

A dedicated Python input thread receives notifications while the main thread
executes a script. Cancellation sets an event registered when the run request is
received, so a Stop arriving before execution starts is retained. Wrong or
expired run IDs are ignored. While a script executes, cancellation signals the
main thread with `pthread_kill(SIGINT)` on Unix, or `interrupt_main()` elsewhere.
The SIGINT handler raises `KeyboardInterrupt("Run stopped")` only when the active
run's cancellation is pending and the stack still contains a script frame. Late
interrupts during cleanup are ignored. One entry check handles cancellation that
arrives before `exec` begins. Ordinary runs install no trace hook, preserving user
tracers and avoiding per-call/per-line overhead. Imported Python code is covered;
Unix signals also interrupt `sleep()`. Scripts may catch or ignore SIGINT, and
some native calls (including Windows sleep) may delay signal handling.

After two seconds without a run response, the supervisor kills the process and
discards it; the next Run starts a fresh kernel. The desktop `run_script` result
adds `stopped` and `cacheCleared` booleans to the kernel's `ok` result. A forced
stop sets `stopped` and retains output already received. It also sets
`cacheCleared` when it discards a warm kernel or clears a Rust disk cache.
Cooperative Stop sets only `stopped`, retaining the cache. A successful response remains
Finished even when Stop was requested concurrently. Idle Stop cannot cancel a
later run because new watch subscribers start with the current version consumed.

`reset_script` stops any active run and discards the kernel, clearing all handles,
imports and cached values. Kernel startup is deferred until the next Run, so a
missing toolchain cannot turn a completed Stop or Reset into a startup error.
The desktop offers Reset when idle and clears old output and pending updates. Stop and Reset operate on one script only.

The built-in `cache(key, factory)` helper stores successful factory results by
hashable key in the warm process. Cached `None` values count as hits. Exceptions
are never cached. Factories run outside the shared lock; concurrent misses may
compute more than once and the first stored result wins. Each script's process
owns its cache, which survives clean execution scopes and cooperative Stop, but ends on Reset, close or restart.

## Expanding values

Lazy nodes and pages use handles created by the kernel. Expand when the user
clicks or scrolls:

```json
{"jsonrpc":"2.0","id":9,"method":"expand","params":{"handle":"h2","cursor":"100","limit":100}}
{"jsonrpc":"2.0","id":9,"result":{"node":{"id":"n90","kind":"table","type":"list","columns":[{"name":"name"}],"rows":[[{"id":"n91","kind":"string","v":"row 100"}]],"total":100000,"next":"200","handle":"h2"}}}
```

- `handle` is required. `cursor` is an opaque string; for the current Python kernel
  it is a decimal row/child offset. `limit` is capped at 1,000 and defaults to 100.
- The result is a node of the same kind as the container, containing the requested
  page. Merge `items`, `fields` or `rows` and continue with its `next` cursor.
- A lazy node expands at depth zero, so a deep object shows another six useful
  levels with another lazy node at the end.
- Handles stay valid until the next run begins or the kernel is reset/restarted.
  C# live contents also expire when replaced by a live update.
  An unknown or expired handle returns error `-32001` with a message telling the
  user to run the script again. The desktop shows that message in place of the
  preview. Python caches handles per value within a run. C# caches them per dump,
  so paging and repeated cells share a registry entry without later dumps reusing
  earlier inspection results.
- If user code raises while a preview is built (for example a broken `__repr__`),
  the kernel answers `-32603` ("Could not expand this value: RuntimeError") and
  keeps serving. `BaseException` is contained too, so a preview cannot `sys.exit`
  the kernel.
- Expansion requests are answered when no run is active; the frontend only offers
  expansion for output from the most recent run.

## Dump nodes

Every node has an `id` string. IDs are prefixed with the run number (`3:n12`) so
values kept between runs cannot collide; the examples below abbreviate the
prefix. The desktop uses IDs to apply live updates without rebuilding the rest of
the tree.

- `null`: Python `None`.
- `primitive`: JSON-safe boolean or number.
- `string`: text in `v` (also used for non-finite floats, oversized integers,
  depth/cycle markers, and bounded `repr()` fallbacks for values without an
  instance dictionary).
- `list`: list/tuple/set/frozenset with `type`, `items`, `total`, `next` and
  `truncated`. A page holds at most 100 children; `next` (and `handle`) is present
  when more remain.
- `object`: dictionary or instance attributes with `type`, `fields` containing
  `{name, value}`, `total`, `next` and `truncated`. Objects with more than 100
  fields are paged the same way as lists.
- `table`: a sequence of records. `columns` is the union of the first 100 rows'
  keys (at most 32), `rows` contains up to 100 rows of cell nodes, `total` is the
  sequence length, and `next`/`handle` page through the rest. A record is a
  `dict` or an object with `vars()`. Cells are scalars, or `lazy` nodes when a
  value needs its own tree (for example a list column).
- `lazy`: `type`, `preview` and `handle`. Emitted when a value is deeper than six
  levels or the node budget runs out; expanding starts a fresh six-level view.
- `live`: wraps the current node of a `live()` value. `dump_update` notifications
  target the wrapped node's ID (not the wrapper), so the live badge and styling
  stay in place while the inner value changes.
- `image`: `mime`, `name` when it came from a file, and a `src` data URI. The
  desktop renders it with a bounded height.
- `html`: markup in `html`. The desktop renders it in an iframe with an empty
  `sandbox` attribute, so scripts and same-origin access are blocked.
- `error`: `type`, `message`, `traceback` and `causes`. `traceback` is a list of
  `{file, line, column, function, text, script}` frames. `script` frames point
  into the current script; clicking one moves the editor to that line. Imported
  library frames are shown but are not clickable. `causes` lists up to five
  `{type, message}` entries from `raise ... from ...` or an implicit context.

Strings are limited to 10,000 characters (1,000 in table cells), container pages
to 100 children, tables to 100 rows and 32 columns, HTML to 200,000 characters,
images to 4 MiB, nesting to six levels, and each dump or page to 1,000 nodes and
about 4 MiB of JSON text and image data (ASCII counts 1, other BMP characters 6
and astral characters 12, matching `ensure_ascii`). Images, HTML and strings that
do not fit become lazy nodes, so expanding starts with a fresh budget. Strings
cut at the 10,000-character (or 1,000 in a table cell) limit carry
`truncated: true` and `total`, and the desktop shows the marker. Repeated references
are allowed; only cycles in the current path are marked. The Python kernel does not evaluate properties or arbitrary
iterators; C# inspection and iterator rules are described below. Outside the app, `dump()` falls back to terminal
pretty-printing, and `html()` prints its markup.

The runtime library provides four helpers:

```python
from codingpad import dump, html, image, live

dump({"name": "Ada"})
dump(html("<b>trusted markup</b>"))
dump(image("plot.png"))          # or bytes/bytearray
status = live("starting")
dump(status)                     # the results panel shows "starting"
status.value = "done"            # updates that same block
```

A 100,000-row table sends only its first page, so the first rows appear well under
a second; scrolling fetches pages by offset. Browsers cap element height in the
tens of millions of pixels, so tables beyond roughly 500,000 rows cannot be
scrolled to the end in one webview; split or filter larger data. Cancellation
arrives in #3.


## C# kernel (M2.0–M2.3)

C# reuses `run`, `stream`, `dump`, `run_finished` and the final response. The host
selects the language explicitly and replaces the kernel when a tab changes
language. C# runs use fresh collectible assemblies inside a warm .NET process.
The compiler and `CodingPad` library are embedded in the Rust executable at build
time. At startup the host discovers and explicitly selects the newest installed
stable .NET runtime, 10 or later. Successful discovery and the extracted C# assets
are shared for the supervisor lifetime, including across kernel restarts. Failed
or cancelled preparation can be retried.

Each compile sends a `diagnostics` notification, including an empty array on
success, before any script output:

```json
{"jsonrpc":"2.0","method":"diagnostics","params":{"runId":1,"diagnostics":[{"message":"CS0103: The name 'missing' does not exist in the current context","line":2,"column":1,"endLine":2,"endColumn":8}]}}
```

Locations are one-based (end exclusive). Diagnostics also appear as `error` dump
nodes with script frames. Invalid source never executes; runtime errors produce
an error node and `ok: false`. Compile diagnostics belong to the submitted source
snapshot and must be discarded in the editor when the text changes. Python does
not emit this notification. The final value-returning top-level invocation is
instrumented only after the unmodified C# has passed validation; final `.Dump()`
calls, void calls, ref-struct results, and pointer results are excluded. Top-level
await is supported. Empty or type-only scripts are validated and complete as
successful no-ops when there is no explicit entry point. Script references contain
only the selected shared framework and the public CodingPad helper, excluding the
kernel and its private Roslyn dependencies.

C# supports lazy `expand` requests using the same run-scoped handles and expired
handle error (`-32001`). A new run disposes unfinished iterators and clears all
handles, even if compilation fails. Reset/close terminate the process and release
its resources. Each dump/live update starts an independent cache for handles,
sequences and property reads; paging or expanding a child reuses that dump's cache.
Lazy property handles cache both their first value and evaluation failure;
expansion failures are returned as `error` nodes so script stack frames remain
clickable. Object fields are paged in groups of at most 100, with six levels per
expansion. Public instance fields and readable non-indexed properties are inspected;
fields are read at dump time, while properties evaluate when first expanded,
possibly after the script has mutated the object. Static members and custom `ToString` are
not invoked. Cycles in the current field path become a string marker.

Every C# `IEnumerable` (except strings) becomes a table. At most 100 items are read
per request, without a lookahead item. The same enumerator and already-read items
are retained until the next run. Repeated pages do not advance it again; cursors
beyond the cached frontier are rejected as error nodes rather than traversing an
arbitrary number of items. Iterator failures are appended as a final error row,
and the iterator is disposed on completion, failure or the next run. A record
table uses up to 32 public members from the first item as its stable columns;
scalar/nested-sequence tables use a single `Value` column. Record properties are
evaluated and cached for requested rows within that dump; nested cells use lazy
handles. A new dump of the same enumerable creates a fresh iterator. Mutations
can invalidate an older dump's retained iterator, but not the fresh dump's cache.

The supervisor races each expansion request against Stop, Close (including
shutdown), and a ten-second timeout. Reset signals Stop before taking the kernel
lock. Cancellation or timeout drops the process, releases waiting operations, and
returns an actionable preview error; the next Run starts a fresh kernel. Queued
previews also subscribe to cancellation before acquiring the kernel lock.

For tables with an unknown length, C# adds `totalKnown: false`: `total` is the
number of cached rows **plus one placeholder row**. The viewer uses that row to
request the next page when scrolling and grows the viewport as new pages arrive.
When enumeration finishes, `totalKnown: true` and `total` is the exact row count.
An exact multiple of 100 requires one final empty request to discover completion.
The existing Python tables omit `totalKnown` and retain their known-length and
random-access behavior. Table page offsets remain aligned to 100 in the desktop.

C# strings are limited to 10,000 characters (1,000 in cells), with a shared
200,000-character text budget per dump/page. Object traversal stops near 1,000
nodes and remains pageable; a table can contain up to 100 × 32 bounded cell
nodes. Scalars and null remain visible even when the depth/node budget is
exhausted; the cut-off applies only to expandable values. Error messages and each
of five inner-exception summaries are capped at 10,000 characters; tracebacks
retain up to 100 script frames, using the script's path (or `script.cs` when
unsaved) and one-based line numbers.
Internal kernel/runtime frames and their build paths are omitted.

The `CodingPad` library also provides `HtmlValue(markup)`,
`ImageValue(bytes, mime = "image/png", name = null)`, and `LiveValue(value)`.
Dump these with `.Dump()`. HTML uses the shared text budget and the viewer's
sandboxed iframe. Images accept PNG, JPEG, GIF, WebP and BMP with a 4 MiB limit
per image and per dump/page. Assigning `LiveValue.Value` emits `dump_update` for
each displayed instance during its originating run. Each displayed live target
owns a separate view for its current contents. Replacement disposes that view's
unfinished iterators, drops its page/property caches and handles, and unsubscribes
nested live values. Only the latest view can be expanded. Sibling values and
independent dumps retain their own handles and iterators. Iterator cleanup may
itself trigger an update; only the newest replacement is emitted. Remaining
subscriptions and views are released with the session. Background writes/updates are discarded after run completion.
C# `run.params.path` is an optional canonical saved-file path. The host
canonicalizes the path once (expanding Windows 8.3 short components and
stripping `\\?\`) and forwards it on each run, including after Save As; the
kernel uses the host-supplied path verbatim for syntax-tree compilation (so
embedded Portable PDB symbols, error frames, and DAP `setBreakpoints` share the
exact same string) and uses its parent for standard NuGet configuration
discovery. An absent/null path uses the host working directory and compiles as
`script.cs`. An optional `run.params.source_path` overrides the compilation
document path verbatim without changing NuGet discovery (used when debugging an
unsaved scratch tab).

The C# adapter defaults to dncdbg 1.4.1 (D84). In development,
`just fetch-dncdbg` verifies the pinned archive and installs it in
`target/tools/dncdbg`. The supervisor checks `CODINGPAD_NETCOREDBG` first
for the explicit netcoredbg fallback, then `CODINGPAD_DNCDBG`, then
`tools/dncdbg` in the installed app's resources (#184), then the development
directory and finally `tools/dncdbg` under the app data directory. The Intel
Mac build bundles no adapter (D83); there the error says C# debugging is not
included in that build.
An invalid environment override reports an error. To stop, the host bounds the
DAP disconnect, closes adapter stdin and kills the process tree if needed.

When launched under a debug adapter (M9.1), the C# kernel inherits the same
working directory as normal Run and supports an authenticated loopback TCP
channel instead of stdio: the supervisor passes a `127.0.0.1` port and a
one-time 32-byte hex token in `CODINGPAD_KERNEL_PORT` and
`CODINGPAD_KERNEL_TOKEN`, which the kernel reads and clears before user code
runs, then sends the raw 32-byte token on connect and speaks the same
line-delimited JSON-RPC 2.0 protocol over that socket. This keeps the debug
adapter's DAP stdio traffic completely separate from kernel protocol messages.
The supervisor keeps every accepted connection open until one sends the token;
a slow or silent connection never closes or delays another. (Rust and
TypeScript share this handshake.) If the debugger pauses the C# kernel on an
exception before it connects, the supervisor resumes it, and a startup failure
reports the kernel's exit code and console output.
Breakpoint updates toggled while a debug session is starting are queued and
applied before `configurationDone`. After a debug run finishes, the debug
kernel stays alive for lazy preview expansion, table paging, and export until
the next Run or Debug in that tab, Reset, tab close, or shutdown; debug-run
handles are never routed to the warm kernel.

Stepping and Just My Code (M9.2) build on the same DAP session. While paused on
a thread, the host accepts `debug_step_over` (DAP `next`), `debug_step_into`
(DAP `stepIn`), `debug_step_out` (DAP `stepOut`), and `debug_continue` (DAP
`continue`). Each control request requires the session to be currently paused
and any supplied `threadId` to match the paused thread, returning
`"The debugger is not currently paused."` otherwise.

**dncdbg: resuming after a thread has exited.** Before every resume, dncdbg
1.4.x sets the debug state of every thread it enumerates, and abandons the
command if one call fails. A thread that has exited, but whose exit the runtime
has not reported yet, is still enumerated and fails with
`CORDBG_E_BAD_THREAD_STATE` (`0x8013132d`), so `continue` or a step is refused.
The report only arrives while the debuggee runs. On that error the host
evaluates `""`, which creates a string by function evaluation and so runs the
debuggee without running script code, then sends the command again. The
evaluation can finish before the exiting thread has had a turn, so the host
repeats the pair for up to five seconds. It stops sooner if the evaluation
fails, and then returns the adapter's error as for any other failed command.
This covers the user's Continue and steps and the host's own resumes (false
breakpoint conditions and Just My Code). netcoredbg needs none of it.

When the host's own resume after a breakpoint condition fails, the script stays
paused and a stderr note says so, with the adapter's error.

dncdbg can also write the `continued` event of one resume after the `stopped`
event that ends it, which would clear the new pause. The host drops a
`continued` that follows that stop. It holds one that arrives while a resume is
awaiting its response until the response reports success, and drops it if the
resume failed. A failed resume leaves the previous stop in force.

Just My Code is enforced across three layers:
1. The debug adapter is launched with `"justMyCode": true` (keeping its default
   property/operator step filtering).
2. The bundled `CodingPad` runtime (`CodingPad` assembly), `CodingPad.Kernel`,
   and generated data-context models are annotated with
   `[DebuggerNonUserCode]`, so steps skip over `.Dump()`, runtime helpers,
   kernel dispatch, and generated EF Core context/model code.
3. On every DAP `stopped` event, the supervisor fetches `stackTrace` (retrying
   once on error; if `stackTrace` still fails, it pauses at an unknown location
   with empty frames rather than continuing). When the top frame is outside the
   user's script while at least one script frame remains on the stack (for
   example stepping into a NuGet package with PDBs), the supervisor
   automatically issues DAP `stepOut` up to a bound of 64 auto-steps, guarded
   against repeating the same external stop signature (source, line, name, and
   stack depth). When a user `stepIn` returns from external code to the exact
   same script line and script stack depth, the supervisor issues one follow-up
   `stepIn` so stepping over an external helper either enters a subsequent
   script call on that line or advances to the next script line. If the 64-step
   bound is reached, the stuck-frame check fires, or `stepOut` fails while
   script frames remain, the supervisor pauses at the topmost script frame
   (reporting its line and source), emits a short stderr run-output note
   (`Stepped over code outside your script`), and starts the next user step
   from that state with a `stepOut` from the actual top frame; if that returns
   to the original script line and script stack depth, it completes the user's
   requested action with one follow-up request (`next` for step over, `stepOut`
   for step out, or `stepIn` for step into, counted against the 64-step bound)
   and pauses wherever it lands (applying the same Just My Code handling if it
   lands outside the script). The supervisor automatically issues DAP `continue`
   only when `stackTrace` succeeds and no script frames remain on the stack (for
   example stepping out of top-level statements or stepping over the last line
   into kernel cleanup).

Each `Paused` debug event includes `frames` (script-only frames for the default
call stack view, with Roslyn compiler-generated names such as `<Main>$`,
`>g__` local functions, `>b__` lambdas, and `>d__` async state machines cleaned
for display, with parameter signatures normalized to `()`) and `allFrames`
(the adapter's call stack, with external .NET, package, runtime and kernel
frames). dncdbg can collapse groups of non-script frames into `[External Code]`.
Each frame carries `id`, `name`, `line`, `column`, `source`, and `script`.

For Variables (M9.3), `Paused` also carries a `generation` identifying that
pause, unique across debug runs in the host. The desktop sends
`debug_scopes({scriptId, generation, frameId})` for the selected script frame
and receives the DAP `scopes` array. It sends
`debug_variables({scriptId, generation, reference, start, count})` for a scope
or expandable value and receives the DAP `variables` array. References must
come from responses in that pause. These commands reject external frames and
check the generation both when queuing requests and after each adapter reply.
While a step or Continue is in progress, inspection reports that variables
are unavailable. A new pause or frame selection loads that frame's scopes
and discards the previous tree and any pending replies.

The host exposes a zero-based `start` and a positive `count` of at most 100.
dncdbg provides collection entries through `DebuggerTypeProxy` for lists,
dictionaries and hash sets, and chains pages through a `[More]` reference.
The host follows that chain and records page offsets for the current pause.
For a distant offset in a one-dimensional array or a `List<T>`, the host reads
the page directly when its `evaluateName` is a local (or parameter or `this`)
followed only by fields. It captures the local and the kernel helper follows
the fields by reflection, then copies up to 100 items, so none of the script's
code runs. Every other case chains `[More]`: a collection reached through a
property (auto-properties included), an array element, a static member or a
debugger proxy, and dictionaries, hash sets and other collection types. A
distant page then takes one request per 100 items before it, about 20 seconds
for the end of a 100,000-item array. The
Variables tree shows the logical collection total and loads another page on
demand. With netcoredbg 3.2.0, which honors DAP offsets, the Variables tree
groups large collections into lazy ranges and uses the list's `_size` and
`_items` fields to page its backing array up to the logical size. Other
collections use the members returned by the adapter.

A DAP value of `null` is a leaf even when the adapter supplies a reference.
String previews use the dump tree's 10,000-character cap and truncation marker.
When showing CLR members, the view keeps `Static members` collapsed until
expanded, hides compiler-generated names and indexers that return
`TargetParameterCountException`, and displays captures exposed under their
source names.

For conditional breakpoints (M9.5), the desktop sends C# breakpoints as
`{ line, condition?, revision? }` objects when starting Debug and when editing
an active session. These edits use the same startup queue as plain breakpoints.
An empty condition in the editor clears it. Adding a conditional breakpoint
creates nothing until Save. Cancel or Escape leaves no breakpoint.
Breakpoints and their conditions live only while the tab is open (D79).

Conditions must produce a Boolean in the adapter's expression evaluator.
The adapter's expression evaluator has limited C# support, including no
lambdas. dncdbg 1.4.x aborts on an unknown name in a native breakpoint
condition, so CodingPad binds the source line once and uses DAP `evaluate`
on each matching hit. Evaluating a condition adds one DAP round trip per hit
under dncdbg. False hits also need a resume request and never reach the
desktop. Conditions share Evaluate's timeout and abort handling. The
netcoredbg fallback receives `condition` in `setBreakpoints` and emits a
changed-breakpoint event followed by a stop when evaluation fails.

CodingPad emits `{ kind: "breakpointError", breakpoint, message }` with the
failed condition and its editor revision. The editor marks the breakpoint
and displays the error. CodingPad disables the failed condition for the run.
With dncdbg, it resumes unless another enabled breakpoint at that stop is
unconditional, its condition is true, or the error interrupted a step.
With netcoredbg, a shared native binding can report a stop alongside the error.
The host uses `hitBreakpointIds` when present and writes a one-line note when
it resumes. Editing the condition or starting another run retries it.

### Breaking on exceptions

`debug_script` takes `exceptionFilters`, and
`debug_set_exception_breakpoints({scriptId, filters})` replaces them while
debugging, through the same startup queue as breakpoints. They are the adapter's
own filter names: `user-unhandled` and `all` for C#, `uncaught` and `all` for
TypeScript, and `rust_panic` for Rust.
The desktop offers none for Python yet.
The host sends DAP `setExceptionBreakpoints` after `setBreakpoints` and before
`configurationDone`, and only when the filters differ from the last ones sent. It
refuses a filter the adapter hasn't advertised.

The desktop sends `["all"]` alone when both choices are on: with both filters,
dncdbg pauses twice on one uncaught exception.

On a stop with reason `exception`, the host pauses at the topmost script frame
without `stepOut`, which would let the exception go. With no script frame left it
continues. It then asks for `exceptionInfo` and waits up to 20 seconds, since
reading a message can run the script's code. Unlike a slow Evaluate, a slow answer
is used and doesn't count as an aborted evaluation. dncdbg's `stopped` event has
no text, so this is the only source there. `Paused` carries the answer as
`exception: { id, description, details? }`: the type, the message, and up to five
inner exceptions, one to a line. If the request fails, `description` is the text
of the `stopped` event, and without any the field is left out.

- `user-unhandled` never fires for an exception an async state machine catches
  into its task, in both adapters. That includes all top-level code of a script
  that uses `await`.
- Both adapters refuse a step from an exception with `0x80004005`: always on .NET
  11, and on .NET 10 if library code threw. The host explains this and keeps the
  pause.
- When the script ends, the host clears both kinds of breakpoint and resumes a
  thread that had already stopped. The retained kernel has nobody to resume it, so
  later edits aren't sent.

### Hover and Evaluate (M9.4)

The desktop sends `debug_evaluate({scriptId, generation, frameId, expression,
hover})` for the selected script frame. The reply is null, when a hover has
nothing to show, or one of:

| `kind` | Fields | Meaning |
|---|---|---|
| `value` | `value`, `type`, `variablesReference`, `namedVariables`, `indexedVariables` | A hovered local, parameter or `this`, or an Evaluate result for Rust and TypeScript. It expands through `debug_variables`, like the Variables view. |
| `dump` | `node` | An Evaluate result. `node` is a dump node with the usual budgets. |
| `message` | `message` | The expression ran and returned no value: `(no value)`. |
| `error` | `message` | The expression did not compile, or threw, or could not be run. The session continues. |

The command itself fails only when the request no longer applies: the pause or
frame has gone, or the session has had to end. Lazy members and further pages of
a `dump` result use `debug_evaluate_expand({scriptId, generation, frameId,
handle, cursor, limit})`, with `limit` from 1 to 100. Handles last for one pause.

**Hover reads locals.** The host looks up a single local, parameter or `this`
in the selected frame. Member expressions such as `a.b` have no hover value.
Under dncdbg, listing Locals formats `DebuggerDisplay` once per frame and the
host keeps the rows. Hover uses those cached rows and adds no evaluations. A
hover before Locals arrives has no value yet. Running or expanding an Evaluate
result can change anything, so it discards the pause's cached rows. The next
hover or Locals read of a discarded frame fetches them again, formatting
`DebuggerDisplay` anew. After each evaluation the desktop also reloads the
Variables view and collapses what was expanded, so a node can't keep showing,
or paging, an object the evaluation replaced. Implicit `ToString()` summaries
are disabled.
Expanding an object in `debug_variables` can run its getters.

**Evaluate is Roslyn first.** Every expression in the Evaluate box is compiled
by Roslyn inside the paused kernel and run at most once. The debug adapter
invokes the helper and hands it the frame's locals. It also serves the Variables
view, hover and breakpoint conditions.

An expression that does not compile runs nothing, and the reply is the
compiler's diagnostics, such as `CS0103: The name 'nope' does not exist in the
current context`. An expression that throws replies with the exception's type and
message.

**What is in scope**, as far as the script sees it:

- every `global using` (the implicit ones, and CodingPad's, including its script
  globals such as `db`, `Cancel`, `Cache` and `Secret`) and the script's own
  `using` directives;
- `#:package` references, and the script's types, including internal and private
  members;
- the selected frame's locals and parameters, including variables a lambda or
  local function captured, and `this`, whose members can be written bare;
- the static members and nested types of the paused class and the classes around
  it, written bare.

Output written during an evaluation (`Console.WriteLine`, `Dump`) goes to
Results with the rest of the script's output, at the time it is written. Its
`stream` and `dump` events carry `"origin": "evaluate"`, which the script's own
output does not have, and Results shows it under an "Evaluate:" label (also in
copied text). Only what is written while the evaluation runs is marked: work it
leaves to run after the script resumes is not.

**The Roslyn helper.** `CodingPad.Kernel.DebugEval` is compiled into the kernel
and configured only in the debug kernel, while a script is running; a normal Run
never calls it. The host hands over locals one at a time:

1. It reads the frame's `Locals` and picks the names that appear in the
   expression's text, plus `this`.
2. With dncdbg, the helper captures most values with a generic method whose
   type argument comes from the local itself. An extension captures enumerable
   references such as arrays. A typed temporary field transfers values that
   can't be passed directly, such as struct `this` and anonymous objects.
3. With netcoredbg, references go through `DebugEval.Current.Stash(name)`, using
   its extension argument matching. Value types are assigned to
   `DebugEval.Box<T>.Value` with DAP `setExpression` and collected by `Take<T>()`.
4. `DebugEval.Current.Compile(pause, expression, locals, frame)` compiles
   against the script's assembly and returns base64 JSON containing a handle or
   diagnostics. Expression text, locals and the frame name are sent as base64
   UTF-8 to avoid differences in C# string literal parsing.
5. `DebugEval.Current.Run(handle)` runs what was compiled once and returns
   base64 JSON containing the dump. The separate request gives the script's
   code its own five-second function-evaluation budget.

If the first helper call fails, the reply says CodingPad can't run code in
this frame and includes the adapter's reason. Only script frames can be selected, so external and native frames are
never asked. A local that cannot be read is still declared to Roslyn, so that a
member or type of the same name is never used in its place. If the expression
binds to it, nothing is run and the reply names it. The same word in a string or
comment, as a member name, or as a lambda's own parameter is not that local.

netcoredbg 3.2.0 can no longer find extension methods, such as `Stash`, after a
module has been unloaded. The helper therefore keeps the assembly of every
evaluation loaded until the script ends.

A local's type is the type of its value, not its declaration. Where C# cannot
name that type (an anonymous type in a list), the helper uses a near one, and
binds at run time if the expression needs a member of the value's own type, such
as `.Count`.

When the script ends, the helper drops the captured values, its dump handles, the
evaluation assemblies and any `Box<T>.Value` that a stopped evaluation left
filled.

Expressions cannot use `await`, and cannot assign to one of the frame's locals or
pass one as `ref` or `out`, because locals are copies. A lambda's own locals and
parameters can be changed, even under the same name. A struct local is a copy
throughout, so the same goes for its fields and properties and for structs nested
in them (`pair.Item1 = 5`, `outer.Inner.X++`, and `this.X = 1` in a struct's
method): nothing is run, and the reply says the change would only affect a copy.
Calling a method that could change such a struct is refused too: one that is not
`readonly`, or a `this ref` extension. `ToString`, `Equals`, `GetHashCode` and
`CompareTo` run, as does a call on a cast, `((Point)point).Length()`, which asks
for a copy. A `readonly` setter runs: it can't change the struct, only what the
struct refers to, as `ArraySegment<T>`'s indexer does. Anything reached through a
reference (`person.Age = 31`, `points[0].X = 1`) really changes the paused
script, as do other side effects, such as adding to a list.

The helper and the generated code are
`[DebuggerNonUserCode]`, emit no symbols, and are never stopping points.
The adapter ignores breakpoints during an evaluation. The debug kernel compiles a
small expression at start-up, so the first evaluation at a breakpoint does not
pay for Roslyn's start-up.

**What the Evaluate box cannot do.**

- Call the script's top-level local functions.
- Read a `Span<T>` or other `ref struct`, or an `nint` local.
- See an outer variable from a local function that the adapter lists no variable
  for (a capture that no lambda or `async` method shares).
- Use a tuple's element names: write `Item1`.
- Use a method's type parameter, such as `typeof(T)`.
- Tell whether a method that is not `readonly` changes its struct, so it refuses
  some that don't. It can't see a change made through an interface, a delegate
  or a `ref` local inside a lambda, or through a `ref` that a static method
  returns (`Unsafe.AsRef(in point).X = 5`), which only the copy gets.
- Read object locals after the script itself unloads a module (a collectible
  `AssemblyLoadContext`), because of the netcoredbg limit above.

**Limits and failures.**

- The adapters run function evaluation with the other threads suspended and
  abort it after five seconds. The host uses elapsed adapter time to identify
  an abort because the reply may describe it as a lookup error. Time queued behind another request does
  not count. This applies to each function evaluation on its own. The reply is
  then "The evaluation took too long and was stopped.", or, when it was the
  compile, "Compiling the expression took too long and was stopped, so nothing
  was run." Nothing is retried. A page of variables still arrives, with
  `<error>` for the getter, and counts when it has such a row.
- A second abort in a session ends it and says why in the run output.
  netcoredbg 3.2.0 hangs on one. The session also ends when an adapter cannot abort a
  blocked call (`Thread.Sleep(-1)`, an unset wait handle).
- An evaluation that ends the process (`Environment.Exit`, a stack overflow,
  which also crashes netcoredbg) ends the session with its own message.
- An expression that needs another thread (a contended lock, `Task.Result`,
  `Parallel`) returns an error.
- The adapters can cancel a running evaluation when a resume command arrives, so
  Continue and Step wait for it to finish. Stop does not wait.

**In the app.** Resting the pointer on a local, parameter or `this` while paused
shows its value in a popover. A list or array shows its items at once; other
values expand on a click. Hover tells lists and arrays apart by their type name,
so a script that declares its own types in `System.*` namespaces can defeat that
and have their getters run on hover. A member (`a.b`, or a name set in an object
initializer) shows no value: the language server's hover appears with a line
pointing to the Evaluate box. Calls, keywords, comments, literals and other names
get the language server's hover alone. The Evaluate box sits in the debug side
panel. A result belongs to the pause and frame it was asked in; replies for an
earlier one are discarded. Step and Continue keys do nothing while the box has
focus.

The Watch list has no command of its own. The panel sends each expression as
`debug_evaluate` with `hover: false`, and the next only after the reply to the
one before. Selecting another frame, resuming or closing the tab discards the
reply still to come and sends nothing more for the old pause or frame.

Directives are parsed before restore/compile, using a shared model intended for
M2.4's shadow project. Invalid directives send line-based `diagnostics` and an
error node without executing source. NuGet restore uses the bundled client
libraries, standard settings/credentials/caches, and cancellation. Cache misses
immediately emit “Restoring C# packages…” in a stderr `stream` event, before
resolution or downloads. Installs/warnings also use stderr `stream` events;
failures are error nodes with
`ok: false` without duplicating restore errors in stderr. Successful restores
are memoised for the kernel lifetime by packages, Web SDK choice, directory,
configuration contents, environment credentials, and runtime. Hits validate that
resolved files still exist and emit no restore progress; failures/cancellation
are never memoised. Ranges/floating versions stay pinned until invalidation or
Reset. Unknown distro RIDs use portable platform/architecture (including musl)
fallbacks from the bundled graph. Dependency load contexts are allocated only
after successful asset discovery and only for previously unseen resolved graphs.
No `dotnet restore` or MSBuild process is launched for a script.
Resolved compile assets become Roslyn references; runtime/native/resource assets
load in a dependency context shared across unchanged graphs. Script assemblies
remain collectible. Web SDK scripts load the installed matching ASP.NET Core
shared framework without making it a prerequisite for ordinary C# scripts.

C# uses a synchronous stdin reader on the main thread and a serial dispatcher on
a dedicated worker thread, independent of the thread pool. Parsed JSON documents
are transferred to the worker and disposed after dispatch. The reader registers
a cancellation source as each run arrives. Notifications without an `id` are
handled immediately; wrong/expired run IDs are ignored. A `cancel` request with
an `id` goes through normal dispatch and receives error `-32601`. Roslyn parsing,
diagnostics, semantic queries and emit receive the same token as scripts' `Cancel`.
The supervisor retains its two-second forced-stop fallback.

Cancellation uses reusable dedicated workers, outside stdin and the thread pool.
A blocked callback can occupy one worker while another signals a later run;
excess workers retire after 30 seconds idle. New workers suppress execution-context
flow so they cannot retain the originating run's AsyncLocals. At completion,
including failures, the helper scope closes and the token cancels before
`run_finished` and its response. The request worker waits only for the cancellation
flag, never for callback completion. Sources are not explicitly disposed while
scripts may retain tokens or wait handles; GC reclaims released resources.
On stdin EOF all queued/active tokens cancel, dispatch drains for up to two seconds,
and an uncooperative dispatcher causes process exit. Dispatcher faults are observed
and terminate the process even when stdin is still open.

`Cache(key, factory)` lives in the shared CodingPad assembly. After compilation
succeeds, a small index of known collectible root types is purged; failed compiles
leave entries untouched. All other entries are inspected on first lookup in the
new run, never merely because an unrelated script executes. A generation marker
avoids repeated checks within that run. Inspection runs outside the cache lock;
results are applied only if the entry still matches. Previously unused nested
script values can keep their old assembly alive until lookup, Reset or close.

Storage is inspected without invoking properties or user iterators. Type proofs
propagate unsafe leaves through all parents before publishing their verdicts;
recursive sealed storage with no unsafe leaf is safe. This prevents an optimistic
cycle verdict from hiding an unsafe mutually recursive dependency. Type proofs
that grow beyond 1,024 nodes fall back to examining actual values. Per-run metadata
is released with the scope. There is no object-count cutoff: arrays are walked
incrementally, scalar/proven-safe values need no traversal, copies of struct
storage do not fill the identity registry, and reference cycles are tracked.
Every traversal honors cancellation. Collectible assemblies, including emitted
collectible assemblies, are recognized as script types.

Evicted keys record their reason in the active scope: script types, opaque
handles/callbacks or inspection failure. A successful store consumes and emits
its note exactly once. Failed factories leave it pending for a retry; scope
disposal clears unused notes. Concurrent misses run factories outside the lock,
with the first store winning; incompatible types never evict that winner.

`Task<T>` and `ValueTask<T>` factories use a strongly typed adapter cached per
factory return type. Reflection builds that delegate once, with no per-call
argument array or invocation. Scope and type checks run synchronously before an
awaitable is returned. Only a successful awaited payload is stored; a pooled
ValueTask source is consumed once, and hits wrap its retained result afresh.
Keeping the original `Cache<T>(string, Func<T>)` signature avoids ambiguous null
or throw-only factories. Pending completions must still pass the originating
scope's active check before storing. Hosted calls without an active scope fail,
including idle previews and late callbacks; standalone consumers need no scope.
Reset and forced Stop discard all cached values.

The package's `build/CodingPad.targets` adds global namespace/static imports for
direct consumers by default. Setting `CodingPadImplicitUsings=false` opts out,
including when declared in the consumer project itself: targets are evaluated
after its properties. Indirect dependents receive no imports. Host integration
APIs are internal, with unsigned friend access keyed by the assembly name
`CodingPad.Kernel`; this organizes the API and does not authenticate assemblies
using that name. Outside the kernel, `Cancel` is `CancellationToken.None` and
`Cache` lasts for that process. `Secret(name)` throws a clear
`KeyNotFoundException` when no value was supplied. Package acceptance checks build a local feed
and use `#:package CodingPad@0.1.0`, disabling AOT publishing to avoid downloading
an AOT compiler. Registry publication is a separate release action.

## TypeScript kernel

The Bun kernel sends the same `stream`, `dump`, `dump_update`, and
`run_finished` notifications and run response. On startup the supervisor passes
Bun a loopback port and a one-time token over stdin. Bun authenticates the response connection with the
token. Raw writes to file descriptors 1 and 2 go to the application's inherited
stdout and stderr and cannot corrupt the protocol.

Each open script keeps a warm Bun process. Each run gets a fresh worker in that
process. Since M5.5, the supervisor resolves Bun from `PATH`, `BUN_INSTALL/bin`
and `~/.bun/bin`, then from CodingPad's private copy under the app data folder.
The user's own Bun always wins, a one-click install is picked up by the next run
without restarting the app, and an interrupted private install is replaced on
retry. On x86-64 CPUs without AVX2 the installer chooses Bun's baseline build,
and a private copy that cannot start is removed so the next run can reinstall it.
The run completes after the top-level module settles and the initial
pages of any dumped iterables are ready. A worker with preview handles stays
available for `expand` and `export_rows`. The next run asks unfinished iterators
to close, then terminates the worker with a bounded wait and starts a fresh
one. Handles also expire on Reset and Close. Background work such as timers
and open sockets can remain active in a retained worker until the next run,
Reset or Close. Results receive output and live updates during the run, so
await asynchronous work whose output you want to see. Stop targets the active
worker and waits for it to exit. If the worker cannot exit within two seconds,
the Rust supervisor kills the kernel. Reset and Close also discard the process. An overlapping run request receives
error `-32000` ("Run already in progress").

`cache(key, factory)` is importable from `codingpad`. The Bun kernel, not the
per-run worker, owns the cache, so a value survives reruns while globals start
fresh each run. Keys and values must be structured-cloneable, and values are
cloned on every run including the first, so class prototypes, methods and
accessors are not preserved. Factory calls must return synchronously, failed
factories are not cached, and a cached `undefined` counts as a hit. Each worker
asks the kernel for a key over a `MessageChannel` and blocks on `Atomics.wait`
until the reply is queued. Cooperative Stop keeps the kernel and its cache;
Reset, Close, and a forced restart clear both.

The bundled `codingpad` module is available inside each worker. `run.params.path`
sets the base for file-relative imports from a saved tab. Unsaved tabs resolve
relative to a private scratch subdirectory. Run uses the editor snapshot without
writing to the script file.

The worker exposes the run's `db` and `secret()` as globals and exports from
`codingpad`. It opens the attached database on first use and closes it when the
run finishes. For SQL Server, `run.params.sql_server_driver` names the private
project directory from which the worker resolves `mssql`. The field is null for
other connections. The worker removes the credential fields from `workerData`
before loading user modules. `run.params.final_expression` supplies the optional
source range for the automatic dump.

Query dumps retain column headers for empty results. Duplicate names gain the
first unused suffix starting at `_2`, including collisions with earlier
suffixed names. Results keep 10,000 rows and mark the table `truncated` when an
additional row is present. SQLite iterates rows and PostgreSQL fetches up to
10,001 rows through a cursor. PostgreSQL statements that cannot run in a
cursor, such as `INSERT … RETURNING`, may still buffer their result. SQL Server
streams its result sets and discards rows beyond the limit while the request
finishes.

Since M5.3, scripts can use Bun's versioned npm imports, such as
`import { z } from "zod@3"`, with the same syntax in CodingPad and standalone Bun.
CodingPad reads imports, re-exports, and literal `import()` and `require()`
specifiers in the script snapshot. Declare any versioned dependencies used by
local helper modules in the main script too. CodingPad installs these packages
into a per-script shadow project when the editor opens the script or runs it. The
package names retain their versions so several versions can coexist and the
TypeScript language server can resolve their declarations. Bun uses its shared
package cache across projects and prefers cached packages when installing. A
rerun or Reset with unchanged dependencies reuses the installed packages.
Changing dependencies creates a new shadow project and restarts the kernel on
Run. Runs report when package installation starts. Install errors identify the
requested packages and include Bun's error output. Package lifecycle scripts
are skipped during installation. Use version strings that work across platforms,
such as `3`, `3.x`, `^3.20.0`, `~3.20.0` or `next`.
A versioned subpath defined only in a package's exports map may fail to
resolve in Bun workers.

Bun executes TypeScript with top-level `await` and runs scripts with type errors.
M5.4 attaches the TypeScript 7 native language server (`tsgo`) through the same
language-server bridge and pull-diagnostics loop as Roslyn. It opens the staged
document from the shared M5.3 shadow project, maps the bundled `codingpad`
declarations, and resolves the installed versioned packages directly. A new
shared project (a changed import set) restarts the server. A package install
failure falls back to a package-free project so helper types and plain
TypeScript still work. Type errors are editor-only and never block a run.
Console output and JavaScript writes to
`process.stdout` and
`process.stderr` become stream notifications. The host identifies the final
top-level expression, which the worker evaluates once. Automatic dumps skip
`undefined`. Syntax and runtime failures produce structured `error` nodes and
`ok: false`. Stack frames in the editor snapshot use the original source
locations, including for exceptions in the automatically dumped expression.

Arrays of records become tables with up to 32 columns inferred from the first
100 rows. Other arrays and object fields page in groups of at most 100, with
lazy nodes for deeper values and nested table cells. Object fields are read
from property descriptors. Accessor fields show an `[Accessor]` marker.
Built-in values such as dates and maps use bounded text previews.

Custom synchronous and asynchronous iterables become tables. Each dump reserves
its place in Results and sends a `dump_update` when the first page is ready.
Each preview pulls at most 100 items without lookahead, retains the iterator
and caches the items already read so a repeated page reuses those items.
Columns are fixed from the first page. Export uses those columns for iterables and discovers all
columns for arrays. The table uses the same unknown-total placeholder as C# until
the iterator finishes. Iterator failures appear as a final error row.

```typescript
import { dump, html, image, live } from "codingpad";

dump(html("<strong>Ready</strong>"));
dump(image("plot.png")); // Also accepts a Uint8Array or ArrayBuffer.
const status = live("Starting");
dump(status);
status.value = "Ready";
```

### Debugging TypeScript (M12.1, M12.2)

Bun has no debug adapter, so CodingPad embeds one. `debugBridge.ts` speaks DAP
on stdio to the supervisor and Bun's WebKit inspector protocol to a debug kernel,
`debugKernel.ts`, which it starts. Both run on the same Bun as Run, so there is
nothing to download. The [M12.0 spike](m12-typescript-debug-spike.md) has the
measurements behind this design.

- **Runtime.** Bun's inspector can't see into workers. Each debug run therefore
  gets its own process, which runs the script on its main thread (D81). The warm
  kernel used by Run and its `cache()` are left alone, and a debug run starts with
  an empty cache. The kernel connects to the same authenticated channel as Run,
  so dumps, `db`, `secret()`, the automatic dump and npm packages work, and
  results stay expandable after the script ends.
- **Transport.** On Linux the inspector connects to a `0600` Unix socket in a
  `0700` temporary directory, and nothing secret is on a command line. Bun can't
  do this on Windows, where it listens on a loopback WebSocket with a random port
  and path. The kernel receives its port and token over stdin on both.
- **Lines.** Bun reports lines of the JavaScript that it made from the script. The
  bridge maps them both ways with Bun's inline source map. A breakpoint on a line
  without code moves to the next line with code. Bun also ends a line at U+2028 and
  U+2029. The bridge and the error frames of Run and Debug count as the editor does.
- **Path.** Bun reports a script under its real path, so Run and Debug resolve
  symbolic links in a saved script's path first.
- **First breakpoints.** The staged script starts with a `debugger;` statement, on
  the first line after any shebang. Run and Debug leave out a byte order mark,
  because Bun refuses a shebang after one. The bridge sets the
  breakpoints at that pause and resumes, so even line 1 is hit.
- **Just My Code.** Frames outside the script are external, and steps skip them.
- **Stepping.** Bun ends a step at an `await` that has to wait. The bridge then
  pauses at each microtask until the same function goes on. It does the same for
  steps out of an async function or a generator. A step also leaves a line that
  Bun would pause on repeatedly, but shows a one-line loop every 1,000 repeats.
  Bun loses a step where a function ends in `return call()`, or is async or a
  generator, and would run on through its caller. For such a step the bridge puts
  temporary breakpoints in the calling functions, and stops at one only with the
  call stack that the step started from. `debugSyntax.ts` reads what a statement
  does from the JavaScript that Bun printed, and ignores text and comments.
- **Scope positions.** Bun 1.4 counts them from 1 and Bun 1.5 from 0. The kernel
  pauses once in a known function before the script so the bridge can measure this.
- **After the run.** The debugger lets go before results are expanded, so neither a
  breakpoint nor an exception in a getter or an iterator pauses there.
- **Variables.** Bun lists a function's variables, but not those of a module's top
  level. `debugSyntax.ts` finds the names that the script declares there, and the
  bridge reads each in the paused frame. That expression uses no other name, as a
  script can declare `Object` or `globalThis`. Scopes are Local, Closure and Top
  level, which starts folded in a function. Names that Bun or CodingPad made up are
  left out, as are a variable before its declaration and one that another of its
  name hides. `debugValues.ts` describes values and reads them a page at a time.
  An accessor shows as `[Accessor]`, and listing runs neither getters nor a proxy's
  traps. An error is the exception: Bun describes it with its own `toString`.
- **Hover** looks a name up in the variables read for the frame.
- **Evaluate** removes types with Bun's transpiler and runs the expression in the
  frame. It can use `dump`, but not `await` or statements. Neither a breakpoint nor
  an exception pauses in it. A promise that a call in it returns doesn't end the run
  when it is rejected, but one that is only read, as in `p` or `a.p`, still does. An
  evaluation that takes over 15 seconds can't be interrupted, so it ends the
  debug session. As in C# and Python, the `stream` and `dump` events of what
  Evaluate or Watch writes carry `"origin": "evaluate"`. The kernel's helper sets this
  around the expression itself, so what the expression leaves for later, such as a
  timer or the code after an `await`, isn't marked.
- **Conditions.** Bun checks them itself and ignores one that throws. So it is given
  a call to `debugHelper.ts` in the kernel, which reports the failure as
  `breakpoint_error` and doesn't try that condition again. The helper is a global
  with a random name that isn't enumerable. A step stops on a line whose condition
  is false, though Bun allows only one breakpoint at a place: the helper lets the
  step's own pauses through.
- **Exceptions.** `all` pauses where an error is thrown. `uncaught` does so if Bun
  finds no `catch` on the stack. The callers of an async function are no longer there
  once it has waited, so its error pauses at the `await` that lets it go. Each error
  is shown once on its way, though every `await` it passes throws it again. A `catch`
  ends that way: the same value thrown once more is another exception, as is the same
  promise awaited again. If nothing in the script catches it, as with `.catch()`, one
  at the same place is another unless fewer functions are left waiting for it. An
  error that other code catches itself isn't shown. Bun's own Just My Code loses the
  error, so it is off while a filter is on, except for a step into a call.

Limits:

- A script's own workers can't be debugged.
- `isMainThread` and `Bun.main` differ from Run.
- Stepping over an `await` slows the script by about 0.1 ms for each microtask.
  Stepping in an async function that calls itself does so for each statement of
  those calls, up to the first `await` that waits.
- The inspector doesn't tell concurrent calls of one async function apart, so a
  step can end in another of them.
- A breakpoint set while the script is in a busy loop applies once it yields.
- Variables and hover leave out what a script imports. Evaluate can read it if the
  script uses it, as Bun drops other imports.
- An array of over 100 items doesn't list what it has besides them.
- Evaluate can't tell a promise that a call makes from one that it only returns, as in
  `getPromise()`, so neither ends the run when it is rejected.
- Evaluate can't read a private `#name`, though Variables shows it.
- `uncaught` doesn't pause for a promise that is rejected later and never awaited.
  It does for an async function that throws before it has waited, even if only the
  promise's `catch()` handles that.
- While stepping into a call, an exception thrown by code outside the script isn't
  shown.

## Rust kernel

CodingPad builds the editor snapshot in a Cargo shadow project. It uses
the installed stable Rust toolchain (1.85 or later for edition 2024) and a
bundled, dependency-free `codingpad` crate. Each run uses an offline debug
build to retain source information. Cargo shares compiled dependencies across
Rust scripts, and small edits reuse the open script's shadow project and
lockfile. A successful Rust run schedules idle precompilation for anyhow, regex, serde, and serde_json. The
job compiles crates already available in Cargo's local package cache without
network access. A foreground build or Clear cancels the job. **Build cache…** in the Rust context actions shows
and clears the compiled artifacts in the shared target directory. Cargo's
registry package downloads are managed separately by Cargo. A Clear request
while the cache stays in use returns a message to finish or stop the active
Rust scripts. Other hosts share a temporary target
directory across their scripts. Reset and forced Stop can clear the script
values stored by `cache()`. Saved scripts run with their directory as the
working directory, and the script on disk is untouched.

```rust
use codingpad::dump;

println!("Hello from Rust");
dump("An explicit dump");
6 * 7
```

Declare crates in cargo-script frontmatter after any shebang and before the
optional `// codingpad:` script header. Use the explicit `---cargo` fence when
a script header follows it. The script header is a Rust comment
after the closing fence, so the same file works under Cargo.
CodingPad fetches missing crates before building offline. Cargo reuses
downloaded crates in its local package cache. CodingPad supplies its bundled
runtime library for a declared codingpad dependency, including an alias.
A bare fence accepted by Cargo can declare dependencies too. Use the explicit
marker to associate a CodingPad script header with the block. Malformed frontmatter is
reported at its script line. Relative path
dependencies are resolved from the saved script's directory.

```rust
---cargo
[package]
edition = "2024"

[dependencies]
serde_json = "1"
---

fn main() {
    println!("{}", serde_json::json!({ "ready": true }));
}
```

Save this example as `example.rs` and run it with
`cargo +nightly -Zscript example.rs` outside CodingPad.

Install the toolchain's `rust-analyzer` and `rust-src` components to enable
completions, hover and live diagnostics. The language server sees the same
generated source and dependencies as the Rust kernel. CodingPad translates
its UTF-16 ranges back to the script, including edits and diagnostics after
cargo-script frontmatter. `CODINGPAD_RUST_LSP` can point to a specific
rust-analyzer executable. CodingPad reuses the editor shadow project while its
Cargo manifest stays the same. It uses its own Cargo target directory so
background checks cannot block Run on Cargo's target-directory lock. Cargo's
registry cache is shared, so the project can reuse previously downloaded crates.

`codingpad::secret("name")` is available for Rust completion and type checking.
The Rust database and secrets milestone adds vault access.

An explicit `fn main()` runs as a normal Rust program. In a top-level script,
CodingPad automatically dumps a final expression without a semicolon if it
returns a non-unit value. Dumped values need Rust's `Debug` implementation.
Compiler errors block execution and are sent as `diagnostics` and error dumps
with ranges mapped to the original editor snapshot. Stdout and stderr use
`stream` notifications. Dump messages travel over a separate authenticated
loopback connection, so native output can contain arbitrary text.

Use `codingpad::cache("key", || value)` to reuse a value across runs of
this script. The `codingpad` runtime library supports numeric types, booleans,
strings, vectors and options, and custom types can implement `CacheValue`.
Each script keeps up to 32 stored keys of at most 96 UTF-8 bytes, with up to
1 MiB per entry. A vector holds at most 1,048,576 elements. The limits bound storage even when scripts generate new keys
on each run. Oversize keys fail the script and report the actual size and limit.
Oversize values, encoding failures, and filesystem errors include the key.
Reset removes these values, and closing the script attempts the same cleanup.

Desktop cache entries belong to the open tab and survive reruns in that tab.
Reopening a saved script or restarting CodingPad starts with an empty cache.
Hosts configured with a data directory can keep entries across host launches
when they reuse the same script ID. These hosts manage cleanup for retired
script IDs.

Stop makes `codingpad::is_cancelled()` return true so scripts can release
resources and exit. A script that completes without acknowledging Stop keeps
its exit result. After two seconds, CodingPad forcibly stops the process tree
and detaches that script's cache when it exists. Detached entries are no longer
available to the script. A filesystem error during final deletion is reported
in Results.

Derived `Debug` values render as structured data. Structs and data-bearing enum
variants show their fields, `None` appears as null, and collections of records
become paged tables. Other collections appear as lists or maps. Custom
`Debug` output that has no recognizable structure appears as text. The host
keeps captured values available for expansion and table export after the process
exits. Live updates appear during the run. Expansion and paging wait for the
run to finish. Handles expire on rerun, Reset, or Close. Large previews are bounded,
and a table or list shows a truncation marker if only a prefix could be captured.

```rust
use codingpad::{dump, html, image, live};

dump(html("<strong>Ready</strong>"));
dump(image("plot.png").unwrap()); // Use image_bytes for encoded image data.
let status = live("Starting");
dump(&status);
status.set("Ready");
```

`html` uses the existing sandboxed viewer. Images accept PNG, JPEG, GIF, WebP,
BMP and SVG up to 4 MiB. To update a Results block during the run, dump a
`Live` value by reference as its own block, then call `set`. Updates keep the
original block and replace its contents, including its preview handles.
Panics that fail the run appear as structured errors with clickable script
frames mapped back to the editor snapshot. Panics from worker threads and
recovered main-thread panics are visible on stderr.

### Debugging Rust (M11.1)

Debug compiles the script exactly as Run does, then starts it under CodeLLDB
1.12.3, which speaks DAP on stdio. In development, `just fetch-codelldb`
verifies the pinned release and installs it in `target/tools/codelldb`. The
supervisor checks `CODINGPAD_CODELLDB`, then `tools/codelldb` in the installed
app's resources, then the development directory, then `tools/codelldb` under the
app data directory.

- **Runtime.** The script gets the same authenticated channel as with Run, so
  dumps, panics, `db` and `secret()` work and results stay expandable after it
  exits. `CODINGPAD_RUST_CACHE` is a new, empty directory for each debug run.
- **Output.** LLDB can attach a program's streams only to paths. On Unix these
  are named pipes, so a script that prints without end waits for the host. On
  Windows they are files that the host reads as they grow.
- **Lines.** The adapter sees the generated `src/main.rs`. The host translates
  lines both ways, so events and commands use editor lines only. Frontmatter
  has no counterpart, and breakpoints there are left out. Frames in the
  generated `main` around a top-level script are external.
- **Repeated locations.** LLDB gives a line such as `println!("{x}")` several
  breakpoint locations. The host resumes from the later ones, so a line pauses
  once each time it runs.
- **Generated code.** A step that ends in the generated start of `main`
  continues, and finishes the user's action if it returns to the same line.
- **Signals.** The debugger pauses at the script line that led to a signal such
  as SIGSEGV or SIGABRT, with reason `exception`.
- **Panics.** The `rust_panic` filter
  ([Breaking on exceptions](#breaking-on-exceptions)) pauses on every panic, caught
  or not. CodeLLDB advertises it in a `capabilities` event after `launch`, and
  reports a panic as a hit on the breakpoint whose ID `setExceptionBreakpoints`
  returned. The host turns that into reason `exception` with the ID `Rust panic`.
  Its message comes from the runtime's panic hook, which covers the main thread
  only. For other threads the description refers to the output.
  LLDB puts a breakpoint on a function past what it takes for the start. With
  Windows debug information that is past the call in `rust_panic` that unwinds, so
  no panic gets there. The host therefore sets `target.skip-prologue` to false
  around `setExceptionBreakpoints`, through CodeLLDB's `_command` evaluate context.
  It isn't left off: a line breakpoint on the start of a function would then pause
  before its arguments can be read.
  Without the filter, panics are reported as with Run.
- **Stop.** LLDB puts its server and the script in process groups of their own.
  On Linux the host ends every descendant of the adapter, and on Windows the
  adapter runs in a job object that ends with everything in it. So nothing
  survives even a Stop that arrives while the script is starting.

#### Inspecting a paused script (M11.2)

CodeLLDB's own expressions give wrong answers for Rust: a `bool` variable used as
a condition is always false, `7 / 2` is 3.5, and an index past the end of a `Vec`
reads whatever is there. So each run loads `codingpad_debug.py` into CodeLLDB's
Python. It evaluates Rust syntax by Rust's rules, only reads memory, and never
runs code in the script.

- **Variables.** `debug_scopes` returns `Local` and `Static`. CodingPad's panic
  guard, registers and CodeLLDB's `[raw]` rows are left out. Types are written as
  in Rust, with two exceptions, which LLDB can't tell apart: before Rust 1.101 a
  `usize` shows as `u64` and an `isize` as `i64`, and references other than
  `&str` and slices, `Box` values and raw pointers show in LLDB's pointer syntax,
  so both `&i32` and `Box<i32>` are `i32 *`.
  Collections of more than 1,000 items are read item by item for the page asked
  for, because CodeLLDB cuts off a list that takes over 5 seconds.
- **Maps on Windows.** Windows debug information doesn't give the types of a
  map's entries. So there `HashMap` and `HashSet` keep the Rust toolchain's
  formatters, which are slow for large maps and can cost the variables after
  them, and the entries of a `BTreeMap` or `BTreeSet` may be missing. Evaluate
  and conditions can't look up a key in any map, and answer "Maps can't be
  searched on Windows."
- **Hover.** `debug_evaluate` with `hover: true` looks a name up among the paused
  frame's locals and evaluates nothing. It returns `value` or null.
- **Evaluate.** Fields, indexes, map keys (not on Windows), statics, comparisons,
  arithmetic with Rust's overflow rules, `as`, `&`, `*`, and the methods `len`,
  `is_empty`, `is_some`, `is_none`, `is_ok`, `is_err` and `unwrap`. Numbers of
  different types can't be mixed without `as`, except that a `usize` goes with a
  `u64` and an `isize` with an `i64`. Other calls, macros and assignments are
  refused with a message. The result is a `value`, which expands
  through `debug_variables`; `debug_evaluate_expand` is for C# only.
- **Conditions.** The adapter evaluates a condition at each hit and stops if it is
  true or fails. The host then evaluates it again to tell which: a failure sends
  `breakpointError`, turns that breakpoint off, and the script goes on.
