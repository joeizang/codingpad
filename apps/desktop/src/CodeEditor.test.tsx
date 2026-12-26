import { act, render, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import type * as monaco from "monaco-editor/editor/editor.api.js";
import CodeEditor from "./CodeEditor";
import { MEMBER_HINT } from "./DebugHover";
// @ts-expect-error Monaco's internal filter has no public type declarations.
import { fuzzyScore } from "monaco-editor/base/common/filters.js";

const { invoke, mounted, completionProvider, hoverProvider } = vi.hoisted(() => ({
  invoke: vi.fn(),
  mounted: {
    callback: undefined as undefined | ((editor: unknown) => void),
    options: undefined as undefined | monaco.editor.IStandaloneEditorConstructionOptions,
  },
  completionProvider: { dispose: vi.fn(), current: undefined as undefined | { resolveCompletionItem: (item: unknown) => Promise<{ tags?: number[] }>; provideCompletionItems: (model: unknown, position: unknown) => { suggestions: {label: string; insertText: string; filterText?: string}[] }; } },
  hoverProvider: { current: undefined as monaco.languages.HoverProvider | undefined },
}));
const disposable = () => ({ dispose: vi.fn() });
const initialPosition = { lineNumber: 1, column: 5 };
function mountEditor(model?: unknown) {
  let onEdit = () => {};
  let onMouseDown = (_event: unknown) => {};
  let onContextMenu = (_event: unknown) => {};
  let version = 1;
  let position = initialPosition;
  let decorations: unknown[] = [];
  const decorationCollection = {
    set: vi.fn((next: unknown[]) => {
      decorations = next;
    }),
    clear: vi.fn(() => {
      decorations = [];
    }),
  };
  const textModel = model ?? {
    getVersionId: () => version,
    getWordUntilPosition: ({ column }: monaco.Position) => ({ startColumn: column, endColumn: column }),
  };
  const editor = {
    addCommand: vi.fn(),
    addAction: vi.fn((_action: monaco.editor.IActionDescriptor) => disposable()),
    createContextKey: vi.fn((_key: string, initial: boolean) => ({
      value: initial,
      set(value: boolean) { this.value = value; },
      reset() { this.value = initial; },
    })),
    trigger: vi.fn(),
    revealLineInCenter: vi.fn(),
    getModel: () => textModel,
    getPosition: () => position,
    getDomNode: () => document.body, getOption: () => false,
    getValue: vi.fn(() => ""),
    createDecorationsCollection: vi.fn((initial: unknown[]) => {
      decorations = initial;
      return decorationCollection;
    }),
    onMouseDown: (listener: (event: unknown) => void) => {
      onMouseDown = listener;
      return disposable();
    },
    onContextMenu: (listener: (event: unknown) => void) => {
      onContextMenu = listener;
      return disposable();
    },
    onDidChangeModelContent: (listener: () => void) => {
      onEdit = listener;
      return disposable();
    },
  };
  act(() => mounted.callback?.(editor));
  return {
    editor,
    getDecorations: () => decorations,
    mouseDown: (event: unknown) => act(() => onMouseDown(event)),
    contextMenu: (event: unknown) => act(() => onContextMenu(event)),
    edit: (source: string, cursor = position) => {
      version += 1;
      position = cursor;
      editor.getValue.mockReturnValue(source);
      onEdit();
    },
  };
}
vi.mock("@tauri-apps/api/core", () => ({
  invoke,
  Channel: class { onmessage = () => {}; },
}));
vi.mock("./MonacoEditor", () => ({
  default: ({
    onMount,
    options,
  }: {
    onMount: (editor: unknown) => void;
    options: monaco.editor.IStandaloneEditorConstructionOptions;
  }) => {
    mounted.callback = onMount;
    mounted.options = options;
    return <div />;
  },
}));
vi.mock("monaco-editor/editor/editor.api.js", () => ({
  editor: {
    setModelMarkers: vi.fn(),
    EditorOption: { readOnly: 1 },
    MouseTargetType: { GUTTER_GLYPH_MARGIN: 2, CONTENT_TEXT: 6 },
  },
  KeyMod: { CtrlCmd: 2048, Shift: 1024 }, KeyCode: { Enter: 3, Period: 89, F5: 63, F9: 67 },
  Range: class {
    constructor(
      readonly startLineNumber: number, readonly startColumn: number,
      readonly endLineNumber: number, readonly endColumn: number,
    ) {}
  },
  languages: {
    CompletionItemTag: { Deprecated: 1 },
    CompletionItemKind: { Struct: 22, Field: 5, Keyword: 17 },
    CompletionTriggerKind: { Invoke: 0, TriggerCharacter: 1, TriggerForIncompleteCompletions: 2 },
    registerCompletionItemProvider: (_: string, provider: unknown) => {
      completionProvider.current = provider as typeof completionProvider.current;
      return { dispose: completionProvider.dispose };
    },
    registerHoverProvider: (_: string, provider: monaco.languages.HoverProvider) => {
      hoverProvider.current = provider;
      return disposable();
    },
  },
  MarkerSeverity: { Error: 8 },
}));
vi.mock("monaco-editor/languages/definitions/python/register.js", () => ({}));
vi.mock("monaco-editor/languages/definitions/csharp/register.js", () => ({}));
vi.mock("monaco-editor/languages/definitions/sql/register.js", () => ({}));
vi.mock("monaco-editor/languages/definitions/typescript/register.js", () => ({}));
vi.mock("monaco-editor/languages/definitions/rust/register.js", () => ({}));
vi.mock("monaco-editor/editor/editor.worker.js?worker", () => ({ default: class {} }));

test.each(["python", "sql", "plaintext"])("Ctrl+. opens suggestions in %s", (language) => {
  const view = render(<CodeEditor id="shortcut" language={language} source="" onChange={vi.fn()} onRun={vi.fn()} />);
  const { editor } = mountEditor();
  const action = editor.addAction.mock.calls
    .map(([action]) => action)
    .find((action) => action.id === "codingpad.triggerSuggest")!;
  expect(action.keybindings).toEqual([2048 | 89]);
  action.run(editor as unknown as monaco.editor.ICodeEditor);
  expect(editor.trigger).toHaveBeenCalledWith("keyboard", "editor.action.triggerSuggest", {});
  const registration = editor.addAction.mock.results[0].value;
  view.unmount();
  expect(registration.dispose).toHaveBeenCalledOnce();
});

test("prepares the latest TypeScript snapshot and starts the language server", async () => {
  invoke.mockClear();
  invoke.mockImplementation(async (command) =>
    command === "prepare_typescript_project" || command === "start_language_server"
      ? { uri: "file:///typescript/script.ts" }
      : undefined,
  );
  const props = { id: "typescript", language: "typescript", onChange: vi.fn(), onRun: vi.fn() };
  const view = render(<CodeEditor {...props} source="import 'zod@3';" />);
  expect(invoke).not.toHaveBeenCalledWith("prepare_typescript_project", expect.anything());
  mountEditor();
  view.rerender(<CodeEditor {...props} source="import 'zod@4';" />);
  await waitFor(() => expect(invoke).toHaveBeenCalledWith(
    "prepare_typescript_project",
    expect.objectContaining({ scriptId: "typescript", source: "import 'zod@4';" }),
  ));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith(
    "start_language_server",
    expect.objectContaining({ scriptId: "typescript", source: "import 'zod@4';" }),
  ), { timeout: 2500 });
  expect(invoke.mock.calls.filter(([command]) => command === "prepare_typescript_project")).toHaveLength(1);
  invoke.mockClear();
});

test("retries a failed language server after uv installation using the latest source", async () => {
  let installed = false;
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") {
      if (!installed) throw "uv was not found";
      return { uri: "file:///script.py" };
    }
  });
  const diagnostics = vi.fn();
  const props = { id: "one", source: "41", onChange: vi.fn(), onRun: vi.fn(), onDiagnostics: diagnostics };
  const view = render(<CodeEditor {...props} toolchainVersion={0} />);
  expect(invoke).not.toHaveBeenCalledWith("start_language_server", expect.anything());
  mountEditor();
  await waitFor(() => expect(diagnostics).toHaveBeenCalledWith(expect.objectContaining({
    message: expect.stringContaining("uv was not found"),
  })));
  installed = true;
  view.rerender(<CodeEditor {...props} source="42" toolchainVersion={1} />);
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("start_language_server", expect.objectContaining({ scriptId: "one", source: "42" })));
  expect(invoke.mock.calls.filter(([command]) => command === "start_language_server")).toHaveLength(2);
  await waitFor(() => expect(diagnostics).toHaveBeenLastCalledWith(expect.objectContaining({ message: "Checking types…" })));
});


test("C# reports compiler diagnostics and starts Roslyn for the same script", async () => {
  invoke.mockClear();
  invoke.mockImplementation(async (command) =>
    command === "start_language_server" ? { uri: "file:///Program.cs" } : undefined,
  );
  const diagnostics = vi.fn();
  const props = { id: "csharp", language: "csharp", source: "missing();", onChange: vi.fn(), onRun: vi.fn(), onDiagnostics: diagnostics };
  const view = render(<CodeEditor {...props} compileDiagnostics={[{ message: "CS0103", line: 1, column: 1, endLine: 1, endColumn: 8 }]} />);
  mountEditor();
  await waitFor(() => expect(diagnostics).toHaveBeenCalledWith(expect.objectContaining({ errors: 1 })));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "start_language_server",
      expect.objectContaining({ scriptId: "csharp", language: "csharp", path: null }),
    ),
  );
  view.rerender(<CodeEditor {...props} source="42.Dump();" />);
  await waitFor(() => expect(diagnostics).toHaveBeenCalledWith(expect.objectContaining({ errors: 0 })));
});


test("Rust keeps compiler errors when rust-analyzer reports no diagnostics", async () => {
  const uri = "file:///shadow/src/main.rs";
  let publish: ((event: unknown) => void) | undefined;
  invoke.mockImplementation(async (command, args) => {
    if (command === "start_language_server") {
      publish = (event) => args.onEvent.onmessage(event);
      return { uri };
    }
  });
  const diagnostics = vi.fn();
  const props = {
    id: "rust",
    language: "rust" as const,
    source: "missing();",
    onChange: vi.fn(),
    onRun: vi.fn(),
    onDiagnostics: diagnostics,
  };
  const compilerError = {
    message: "E0425: cannot find function", line: 1, column: 1, endLine: 1, endColumn: 8,
  };
  const view = render(<CodeEditor {...props} compileDiagnostics={[compilerError]} />);
  mountEditor();
  await waitFor(() => expect(publish).toBeDefined());
  view.rerender(<CodeEditor {...props} compileDiagnostics={[]} />);
  expect(diagnostics).toHaveBeenLastCalledWith({ errors: 0, warnings: 0, message: undefined });
  view.rerender(<CodeEditor {...props} compileDiagnostics={[compilerError]} />);
  act(() => publish?.({ method: "textDocument/publishDiagnostics", params: { uri, diagnostics: [] } }));
  expect(diagnostics).toHaveBeenLastCalledWith({ errors: 1, warnings: 0, message: undefined });
  act(() => publish?.({
    method: "textDocument/publishDiagnostics",
    params: {
      uri,
      diagnostics: [{
        code: "E0425",
        severity: 1,
        message: "different wording from rustc",
        range: { start: { line: 0, character: 2 }, end: { line: 0, character: 7 } },
      }],
    },
  }));
  expect(diagnostics).toHaveBeenLastCalledWith({ errors: 1, warnings: 0, message: undefined });
});

test("TypeScript starts the TS7 language server on the script", async () => {
  invoke.mockClear();
  invoke.mockImplementation(async (command) =>
    command === "start_language_server" || command === "prepare_typescript_project"
      ? { uri: "file:///typescript/script.ts" }
      : undefined,
  );
  const diagnostics = vi.fn();
  render(
    <CodeEditor
      id="typescript"
      language="typescript"
      source={'import { dump } from "codingpad";\ndump(42);'}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onDiagnostics={diagnostics}
    />,
  );
  mountEditor();
  await waitFor(
    () =>
      expect(invoke).toHaveBeenCalledWith(
        "start_language_server",
        expect.objectContaining({
          scriptId: "typescript",
          language: "typescript",
          path: null,
        }),
      ),
    { timeout: 2500 },
  );
  await waitFor(
    () =>
      expect(diagnostics).toHaveBeenLastCalledWith(
        expect.objectContaining({ message: "Checking types…" }),
      ),
    { timeout: 2500 },
  );
});

test("reports editor readiness before starting intelligence and preserves resolved deprecation tags", async () => {
  invoke.mockClear();
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") return { uri: "file:///script.py" };
    if (command === "request_language_server") return { label: "old", tags: [1] };
  });
  render(<CodeEditor id="tags" source="old" onChange={vi.fn()} onRun={vi.fn()} />);
  expect(invoke).not.toHaveBeenCalled();
  mountEditor();
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("start_language_server", expect.anything()));
  const commands = invoke.mock.calls.map(([command]) => command);
  expect(commands.indexOf("ui_ready")).toBeLessThan(commands.indexOf("start_language_server"));
  const resolved = await completionProvider.current!.resolveCompletionItem({ label: "old", data: {} });
  expect(resolved.tags).toEqual([1]);
});

const COMPLETION_URI = "file:///script.py";
const activeToken: monaco.CancellationToken = {
  isCancellationRequested: false,
  onCancellationRequested: disposable,
};

function mountCompletionEditor() {
  const diagnostics = vi.fn();
  const props = { id: "completion", source: "obj.", onChange: vi.fn(), onRun: vi.fn(), onDiagnostics: diagnostics };
  const view = render(<CodeEditor {...props} />);
  const mounted = mountEditor();
  const provider = completionProvider.current as unknown as monaco.languages.CompletionItemProvider;
  const model = mounted.editor.getModel() as monaco.editor.ITextModel;
  return {
    ...mounted,
    diagnostics,
    restart: () => view.rerender(<CodeEditor {...props} toolchainVersion={1} />),
    ready: () => waitFor(() => expect(diagnostics).toHaveBeenLastCalledWith(
      expect.objectContaining({ message: "Checking types…" }),
    )),
    complete: (context: monaco.languages.CompletionContext = { triggerKind: 0 }, token = activeToken) =>
      provider.provideCompletionItems(
        model,
        mounted.editor.getPosition() as monaco.Position,
        context,
        token,
      ),
    hover: () => hoverProvider.current!.provideHover(model, initialPosition as monaco.Position, activeToken),
  };
}

function deferred<T>() {
  let resolve!: (result: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

afterEach(() => vi.useRealTimers());

test.each(["csharp", "python"])("while %s is paused, a name with a value replaces the language server's hover", async (language) => {
  invoke.mockReset();
  invoke.mockImplementation(async (command, args) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "debug_evaluate") {
      return args.expression === "total"
        ? { kind: "value", type: "int", value: "3", variablesReference: 0 }
        : null;
    }
    if (command === "request_language_server") return { contents: "type docs" };
  });
  const diagnostics = vi.fn();
  const inspection = { scriptId: "paused", generation: 1, frameId: 2 };
  render(
    <CodeEditor id="paused" language={language} source="" inspection={inspection}
      onChange={vi.fn()} onRun={vi.fn()} onDiagnostics={diagnostics} />,
  );
  const source = "total Guid x.total";
  const model = {
    getVersionId: () => 1,
    getValue: () => source,
    getOffsetAt: ({ column }: monaco.Position) => column - 1,
  } as unknown as monaco.editor.ITextModel;
  mountEditor(model);
  await waitFor(() => expect(diagnostics).toHaveBeenLastCalledWith(
    expect.objectContaining({ message: "Checking types…" }),
  ));
  const hover = (column: number) => hoverProvider.current!.provideHover(
    model, { lineNumber: 1, column } as monaco.Position, activeToken,
  );

  expect(await hover(1)).toBeNull();
  expect(await hover(7)).toEqual({ contents: [{ value: "type docs" }] });
  // A member named like the local keeps its documentation, with the hint.
  expect(await hover(14)).toEqual({
    contents: [{ value: "type docs" }, { value: MEMBER_HINT }],
  });
  expect(invoke.mock.calls.filter(([command]) => command === "debug_evaluate")).toHaveLength(2);
});

test("while paused, a Rust name with a value replaces rust-analyzer's hover", async () => {
  invoke.mockReset();
  invoke.mockImplementation(async (command, args) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "debug_evaluate") {
      return args.expression === "total"
        ? { kind: "value", type: "i32", value: "3", variablesReference: 0 }
        : null;
    }
    if (command === "request_language_server") return { contents: "type docs" };
  });
  const diagnostics = vi.fn();
  render(
    <CodeEditor id="paused" language="rust" source=""
      inspection={{ scriptId: "paused", generation: 1, frameId: 2 }}
      onChange={vi.fn()} onRun={vi.fn()} onDiagnostics={diagnostics} />,
  );
  const source = "f::<'static>(total, other, x.total)";
  const model = {
    getVersionId: () => 1,
    getValue: () => source,
    getOffsetAt: ({ column }: monaco.Position) => column - 1,
  } as unknown as monaco.editor.ITextModel;
  mountEditor(model);
  const hover = (text: string) => hoverProvider.current!.provideHover(
    model, { lineNumber: 1, column: source.indexOf(text) + 1 } as monaco.Position, activeToken,
  );
  await waitFor(async () => expect(await hover("other")).toEqual({ contents: [{ value: "type docs" }] }));

  expect(await hover("total")).toBeNull();
  expect(await hover("total)")).toEqual({
    contents: [{ value: "type docs" }, { value: MEMBER_HINT }],
  });
});

test.each([
  [{ triggerKind: 0 }, { triggerKind: 1 }],
  [{ triggerKind: 1, triggerCharacter: "." }, { triggerKind: 2, triggerCharacter: "." }],
  [{ triggerKind: 2 }, { triggerKind: 3 }],
] as const)("translates Monaco completion context %o to LSP context %o", async (context, expected) => {
  invoke.mockReset();
  invoke.mockImplementation(async (command) =>
    command === "start_language_server" ? { uri: COMPLETION_URI } : { items: [], isIncomplete: false },
  );
  const { ready, complete } = mountCompletionEditor();
  await ready();
  expect(await complete(context)).toEqual({ suggestions: [], incomplete: false });
  expect(invoke).toHaveBeenCalledWith("request_language_server", {
    scriptId: "completion",
    method: "textDocument/completion",
    params: {
      textDocument: { uri: COMPLETION_URI },
      position: { line: 0, character: 4 },
      context: expected,
    },
  });
});

test("returns completions requested before language server startup finishes", async () => {
  invoke.mockReset();
  const startup = deferred<{ uri: string }>();
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") return startup.promise;
    if (command === "request_language_server") return [{ label: "member" }];
  });
  const { complete, edit } = mountCompletionEditor();
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("start_language_server", expect.anything()));
  vi.useFakeTimers();
  const result = complete();
  edit("obj.member", { lineNumber: 1, column: 11 });
  await vi.advanceTimersByTimeAsync(5000);
  expect(invoke).not.toHaveBeenCalledWith("request_language_server", expect.anything());
  startup.resolve({ uri: COMPLETION_URI });
  expect(await result).toMatchObject({
    suggestions: [{ label: "member", range: { startLineNumber: 1, startColumn: 11 } }],
  });
  expect(invoke).toHaveBeenCalledWith("change_language_server", { scriptId: "completion", source: "obj.member" });
  expect(invoke).toHaveBeenCalledWith("request_language_server", expect.objectContaining({
    params: expect.objectContaining({ position: { line: 0, character: 10 } }),
  }));
});

test("returns immediately after language server startup fails", async () => {
  invoke.mockReset();
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") throw new Error("toolchain missing");
  });
  const { complete, diagnostics } = mountCompletionEditor();
  await waitFor(() => expect(diagnostics).toHaveBeenLastCalledWith(expect.objectContaining({
    message: expect.stringContaining("toolchain missing"),
  })));
  vi.useFakeTimers();
  const settled = vi.fn();
  void Promise.resolve(complete()).then(settled);
  await vi.advanceTimersByTimeAsync(0);
  expect(settled).toHaveBeenCalledWith({ suggestions: [] });
  expect(invoke).not.toHaveBeenCalledWith("request_language_server", expect.anything());
});

test("settles pending completions when the language server effect restarts", async () => {
  invoke.mockReset();
  const original = deferred<{ uri: string }>();
  const replacement = deferred<{ uri: string }>();
  const start = vi.fn().mockReturnValueOnce(original.promise).mockReturnValueOnce(replacement.promise);
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") return start();
    if (command === "request_language_server") return [{ label: "member" }];
  });
  const { complete, ready, restart } = mountCompletionEditor();
  await waitFor(() => expect(start).toHaveBeenCalledOnce());
  const settled = vi.fn();
  void Promise.resolve(complete()).then(settled);
  restart();
  await waitFor(() => expect(start).toHaveBeenCalledTimes(2));
  expect(settled).toHaveBeenCalledWith({ suggestions: [] });
  original.resolve({ uri: "file:///stale.py" });
  replacement.resolve({ uri: COMPLETION_URI });
  await ready();
  expect(invoke).not.toHaveBeenCalledWith("request_language_server", expect.anything());
  expect(await complete()).toMatchObject({ suggestions: [{ label: "member" }] });
});

test("ends the startup wait at the safety cap", async () => {
  invoke.mockReset();
  const startup = deferred<{ uri: string }>();
  invoke.mockImplementation(async (command) =>
    command === "start_language_server" ? startup.promise : undefined,
  );
  const { complete } = mountCompletionEditor();
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("start_language_server", expect.anything()));
  vi.useFakeTimers();
  const result = complete();
  await vi.runOnlyPendingTimersAsync();
  expect(await result).toEqual({ suggestions: [] });
  expect(invoke).not.toHaveBeenCalledWith("request_language_server", expect.anything());
});

test("cancels a completion waiting for startup", async () => {
  invoke.mockReset();
  const startup = deferred<{ uri: string }>();
  invoke.mockImplementation(async (command) =>
    command === "start_language_server" ? startup.promise : undefined,
  );
  const { complete, ready } = mountCompletionEditor();
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("start_language_server", expect.anything()));
  let cancel = () => {};
  const listener = disposable();
  const token = {
    isCancellationRequested: false,
    onCancellationRequested: (callback: () => void) => {
      cancel = () => {
        token.isCancellationRequested = true;
        callback();
      };
      return listener;
    },
  };
  const result = complete({ triggerKind: 0 }, token);
  cancel();
  expect(listener.dispose).toHaveBeenCalledOnce();
  expect(await result).toEqual({ suggestions: [] });
  startup.resolve({ uri: COMPLETION_URI });
  await ready();
  expect(invoke).not.toHaveBeenCalledWith("request_language_server", expect.anything());
});

test("retries a null reply after an edit at the current cursor", async () => {
  invoke.mockReset();
  const firstReply = deferred<null>();
  const request = vi.fn().mockReturnValueOnce(firstReply.promise).mockReturnValueOnce([{ label: "member" }]);
  invoke.mockImplementation(async (command, args) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "request_language_server") return request(args.params.position);
  });
  const { ready, edit, complete } = mountCompletionEditor();
  await ready();
  const result = complete();
  await waitFor(() => expect(request).toHaveBeenCalledWith({ line: 0, character: 4 }));
  edit("obj.me", { lineNumber: 1, column: 7 });
  firstReply.resolve(null);
  expect(await result).toMatchObject({
    suggestions: [{ label: "member", range: { startLineNumber: 1, startColumn: 7 } }],
  });
  expect(request.mock.calls).toEqual([[{ line: 0, character: 4 }], [{ line: 0, character: 6 }]]);
  expect(invoke.mock.calls.slice(-2)).toEqual([
    ["change_language_server", { scriptId: "completion", source: "obj.me" }],
    ["request_language_server", expect.objectContaining({
      params: expect.objectContaining({ position: { line: 0, character: 6 } }),
    })],
  ]);
});

test("stops after two retries if edits keep superseding the replies", async () => {
  invoke.mockReset();
  const request = vi.fn();
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "request_language_server") return request();
  });
  const { ready, edit, complete } = mountCompletionEditor();
  await ready();
  request.mockImplementation(() => {
    edit(`obj.${"m".repeat(request.mock.calls.length)}`);
    return null;
  });
  expect(await complete()).toEqual({ suggestions: [] });
  expect(request).toHaveBeenCalledTimes(3);
});

test("bounds re-flushes when every flush is superseded by another edit", async () => {
  invoke.mockReset();
  const changes = vi.fn();
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "change_language_server") return changes();
    if (command === "request_language_server") return [{ label: "member" }];
  });
  const { ready, edit, complete } = mountCompletionEditor();
  await ready();
  edit("obj.");
  changes.mockImplementation(() => edit(`obj.${"m".repeat(changes.mock.calls.length)}`));
  expect(await complete()).toEqual({ suggestions: [] });
  expect(changes).toHaveBeenCalledTimes(3);
  expect(invoke).not.toHaveBeenCalledWith("request_language_server", expect.anything());
});

test("does not request completions when an edit moved the cursor to another line", async () => {
  invoke.mockReset();
  const request = vi.fn().mockReturnValueOnce(null);
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "request_language_server") return request();
  });
  const { ready, edit, complete } = mountCompletionEditor();
  await ready();
  const result = complete();
  await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
  edit("obj.\nnext", { lineNumber: 2, column: 5 });
  expect(await result).toEqual({ suggestions: [] });
  expect(request).toHaveBeenCalledTimes(1);
});

test.each(["null", "rejected"])("does not retry a %s reply for an unchanged document", async (reply) => {
  invoke.mockReset();
  invoke.mockImplementation(async (command) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "request_language_server") {
      if (reply === "rejected") throw new Error("request failed");
      return null;
    }
  });
  const { ready, complete } = mountCompletionEditor();
  await ready();
  const firstResult = await complete();
  expect(firstResult).toEqual({ suggestions: [] });
  expect(invoke.mock.calls.filter(([command]) => command === "request_language_server")).toHaveLength(1);
  expect(await complete()).not.toBe(firstResult);
});

test("requests completion and hover even when document sync fails", async () => {
  invoke.mockReset();
  invoke.mockImplementation(async (command, args) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "change_language_server") throw new Error("document sync failed");
    if (command === "request_language_server") {
      return args.method === "textDocument/hover"
        ? { contents: "member docs" }
        : [{ label: "member" }];
    }
  });
  const { ready, edit, complete, hover } = mountCompletionEditor();
  await ready();
  edit("obj.me");
  expect(await complete()).toMatchObject({ suggestions: [{ label: "member" }] });
  expect(await hover()).toEqual({ contents: [{ value: "member docs" }] });
  expect(invoke.mock.calls.slice(-4).map(([command]) => command)).toEqual([
    "change_language_server", "request_language_server",
    "change_language_server", "request_language_server",
  ]);
});

test("flushes edits in order and refreshes the cursor when the document changes during a flush", async () => {
  invoke.mockReset();
  const firstChange = deferred<void>();
  const changes = vi.fn((source: string) => source === "obj" ? firstChange.promise : undefined);
  invoke.mockImplementation(async (command, args) => {
    if (command === "start_language_server") return { uri: COMPLETION_URI };
    if (command === "change_language_server") return changes(args.source);
    if (command === "request_language_server") return [{ label: "member" }];
  });
  const { ready, edit, complete } = mountCompletionEditor();
  await ready();
  vi.useFakeTimers();
  edit("obj");
  await vi.advanceTimersByTimeAsync(120);
  expect(changes.mock.calls).toEqual([["obj"]]);
  edit("obj.");
  const result = complete({ triggerKind: 1, triggerCharacter: "." });
  await vi.advanceTimersByTimeAsync(0);
  expect(changes.mock.calls).toEqual([["obj"]]);
  expect(invoke).not.toHaveBeenCalledWith("request_language_server", expect.anything());
  edit("obj.m", { lineNumber: 1, column: 6 });
  firstChange.resolve();
  expect(await result).toMatchObject({ suggestions: [{ label: "member" }] });
  expect(changes.mock.calls).toEqual([["obj"], ["obj."], ["obj.m"]]);
  expect(invoke).toHaveBeenCalledWith("request_language_server", expect.objectContaining({
    params: expect.objectContaining({ position: { line: 0, character: 5 } }),
  }));
});


test("SQL provider reads live snapshots locally, isolates its model, and disposes on unmount", () => {
  invoke.mockClear();
  completionProvider.dispose.mockClear();
  const props = { id: "sql", language: "sql", source: "SELECT u. FROM main.users u", onChange: vi.fn(), onRun: vi.fn() };
  const schema = { kind: "sqlite" as const, tables: [{ schema: "main", name: "users", columns: [{name:"email",dataType:"TEXT",references:[]}]}] };
  const view = render(<CodeEditor {...props} sqlSchema={schema} />);
  const model = { getValue: () => props.source, getOffsetAt: () => 9, getPositionAt: (offset: number) => ({lineNumber:1,column:offset+1}) };
  mountEditor(model);
  const provider = completionProvider.current!;
  expect(provider.provideCompletionItems(model, {} as never).suggestions.map((s) => s.label)).toEqual(["email"]);
  expect(provider.provideCompletionItems({}, {} as never).suggestions).toEqual([]);
  view.rerender(<CodeEditor {...props} sqlSchema={{ ...schema, tables: [{ ...schema.tables[0], columns: [{name:"refreshed",dataType:"TEXT",references:[]}]}] }} />);
  expect(provider.provideCompletionItems(model, {} as never).suggestions.map((s) => s.label)).toEqual(["refreshed"]);
  view.rerender(<CodeEditor {...props} />);
  expect(provider.provideCompletionItems(model, {} as never).suggestions).toEqual([]);
  expect(invoke.mock.calls.filter(([command]) => command !== "ui_ready")).toEqual([]);
  view.unmount();
  expect(completionProvider.dispose).toHaveBeenCalledOnce();
});


test.each(['"', '[', '`'])("SQL quoted suggestions survive Monaco's real filter for %s", (opener) => {
  const closer = opener === '[' ? ']' : opener;
  const schema = {
    kind: opener === '[' ? "sqlserver" as const : "sqlite" as const,
    tables: [{ schema: "main", name: "users", columns: [{ name: "email", dataType: "TEXT", references: [] }] }],
  };
  const props = { id: "quoted-sql", language: "sql", source: "", onChange: vi.fn(), onRun: vi.fn() };
  const view = render(<CodeEditor {...props} sqlSchema={schema} />);
  let source = "", offset = 0;
  const model = {
    getValue: () => source,
    getOffsetAt: () => offset,
    getPositionAt: (offset: number) => ({ lineNumber: 1, column: offset + 1 }),
  };
  mountEditor(model);
  // Use Monaco's production matcher; the editor shell alone is mocked.
  const score = (pattern: string, word: string) => fuzzyScore(
    pattern, pattern.toLowerCase(), 0, word, word.toLowerCase(), 0,
    { firstMatchCanBeWeak: false, boostFullMatch: true },
  );
  for (const qualifier of ["", "u."]) {
    for (const prefix of ["", "em"]) {
      for (const suffix of [`ail${closer}`, ""]) {
        const typed = opener + prefix;
        source = suffix
          ? `SELECT ${qualifier}${typed}${suffix} FROM main.users u`
          : `SELECT * FROM main.users u WHERE ${qualifier}${typed}`;
        offset = source.indexOf(typed) + typed.length;
        const item = completionProvider.current!.provideCompletionItems(model, {}).suggestions.find((s) => s.label === "email")!;
        expect(item).toBeDefined();
        expect(score(typed, item.label)).toBeUndefined();
        expect(score(typed, item.filterText ?? item.label)).toBeDefined();
        expect(item.insertText).toBe(opener === '[' ? '[email]' : '"email"');
      }
    }
  }
  source = `SELECT * FROM main.${opener}us${closer}`;
  offset = source.length - 1;
  const table = completionProvider.current!.provideCompletionItems(model, {}).suggestions.find((s) => s.label === "users")!;
  expect(table).toBeDefined();
  expect(score(opener + "us", table.filterText ?? table.label)).toBeDefined();
  view.unmount();
});

test.each([
  ["csharp", true],
  ["rust", true],
  ["python", true],
  ["typescript", true],
  ["sql", false],
])("breakpoints in a %s editor: %s", (language, debuggable) => {
  const onToggleBreakpoint = vi.fn();
  render(
    <CodeEditor
      id="debuggable"
      language={language}
      source={"one\ntwo\nthree\n"}
      breakpoints={[{ line: 1 }]}
      pausedLine={2}
      inspectedLine={3}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onToggleBreakpoint={onToggleBreakpoint}
    />,
  );
  expect(mounted.options?.glyphMargin).toBe(debuggable);
  const { editor, getDecorations, mouseDown } = mountEditor();
  const glyphs = debuggable ? ["debug-breakpoint-glyph", "debug-paused-glyph", "debug-frame-glyph"] : [];
  expect(getDecorations()).toEqual(glyphs.map((glyphMarginClassName, index) => expect.objectContaining({
    range: expect.objectContaining({ startLineNumber: index + 1 }),
    options: expect.objectContaining({ glyphMarginClassName }),
  })));
  mouseDown({ event: { leftButton: true }, target: { type: 2, position: { lineNumber: 3 } } });
  expect(onToggleBreakpoint).toHaveBeenCalledTimes(debuggable ? 1 : 0);
  const actions = editor.addAction.mock.calls.map(([action]) => action.id);
  expect(actions.includes("codingpad.toggleBreakpoint")).toBe(debuggable);
});

test.each(["csharp", "rust", "python", "typescript"])("%s editor enables the glyph margin, toggles breakpoints on margin click, and highlights the paused line", (language) => {
  const onToggleBreakpoint = vi.fn();
  const onDebug = vi.fn();
  const view = render(
    <CodeEditor
      id="debug"
      language={language}
      source={"var a = 1;\nvar b = 2;\nvar c = 3;\n"}
      breakpoints={[{ line: 2 }, { line: 4 }]}
      pausedLine={null}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onDebug={onDebug}
      onToggleBreakpoint={onToggleBreakpoint}
    />,
  );
  expect(mounted.options?.glyphMargin).toBe(true);
  const { editor, getDecorations, mouseDown } = mountEditor();

  // Clicking the glyph margin toggles the breakpoint on that line.
  mouseDown({ event: { leftButton: true }, target: { type: 2, position: { lineNumber: 3 } } });
  expect(onToggleBreakpoint).toHaveBeenCalledWith(3);

  // Clicking the editor text body does not toggle breakpoints.
  onToggleBreakpoint.mockClear();
  mouseDown({ event: { leftButton: true }, target: { type: 6, position: { lineNumber: 3 } } });
  expect(onToggleBreakpoint).not.toHaveBeenCalled();

  // Breakpoints render glyph decorations.
  expect(getDecorations()).toEqual([
    expect.objectContaining({
      range: expect.objectContaining({ startLineNumber: 2 }),
      options: expect.objectContaining({ glyphMarginClassName: "debug-breakpoint-glyph" }),
    }),
    expect.objectContaining({
      range: expect.objectContaining({ startLineNumber: 4 }),
      options: expect.objectContaining({ glyphMarginClassName: "debug-breakpoint-glyph" }),
    }),
  ]);

  // Pausing on line 2 highlights the whole line and scrolls it into view.
  view.rerender(
    <CodeEditor
      id="debug"
      language={language}
      source={"var a = 1;\nvar b = 2;\nvar c = 3;\n"}
      breakpoints={[{ line: 2 }, { line: 4 }]}
      pausedLine={2}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onDebug={onDebug}
      onToggleBreakpoint={onToggleBreakpoint}
    />,
  );
  expect(editor.revealLineInCenter).toHaveBeenCalledWith(2);
  expect(getDecorations()).toEqual(
    expect.arrayContaining([
      expect.objectContaining({
        range: expect.objectContaining({ startLineNumber: 2 }),
        options: expect.objectContaining({
          isWholeLine: true,
          className: "debug-paused-line",
          glyphMarginClassName: "debug-breakpoint-glyph debug-paused-glyph",
        }),
      }),
    ]),
  );

  // F5 inside Monaco triggers onDebug.
  const f5Call = editor.addCommand.mock.calls.find(([key]) => key === 63);
  expect(f5Call).toBeDefined();
  f5Call![1]();
  expect(onDebug).toHaveBeenCalledOnce();

  // Inspecting a different call-stack frame highlights and reveals that line without removing the paused line.
  editor.revealLineInCenter.mockClear();
  view.rerender(
    <CodeEditor
      id="debug"
      language={language}
      source={"var a = 1;\nvar b = 2;\nvar c = 3;\n"}
      breakpoints={[{ line: 2 }, { line: 4 }]}
      pausedLine={2}
      inspectedLine={3}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onDebug={onDebug}
      onToggleBreakpoint={onToggleBreakpoint}
    />,
  );
  expect(editor.revealLineInCenter).toHaveBeenCalledWith(3);
  expect(getDecorations()).toEqual(
    expect.arrayContaining([
      expect.objectContaining({
        range: expect.objectContaining({ startLineNumber: 2 }),
        options: expect.objectContaining({
          isWholeLine: true,
          className: "debug-paused-line",
        }),
      }),
      expect.objectContaining({
        range: expect.objectContaining({ startLineNumber: 3 }),
        options: expect.objectContaining({
          isWholeLine: true,
          className: "debug-frame-line",
          glyphMarginClassName: "debug-frame-glyph",
        }),
      }),
    ]),
  );

  view.unmount();
});

test("editors without a debugger disable the glyph margin and ignore margin clicks", () => {
  const onToggleBreakpoint = vi.fn();
  const view = render(
    <CodeEditor
      id="sql-nodebug"
      language="sql"
      source="SELECT 1;\n"
      breakpoints={[{ line: 1 }]}
      pausedLine={1}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onToggleBreakpoint={onToggleBreakpoint}
    />,
  );
  expect(mounted.options?.glyphMargin).toBe(false);
  const { getDecorations, mouseDown } = mountEditor();
  mouseDown({ event: { leftButton: true }, target: { type: 2, position: { lineNumber: 1 } } });
  expect(onToggleBreakpoint).not.toHaveBeenCalled();
  expect(getDecorations()).toEqual([]);
  view.unmount();
});

test("a TypeScript editor has breakpoints without conditions, and leaves hover to the language server", () => {
  const onEditBreakpoint = vi.fn();
  render(
    <CodeEditor
      id="typescript"
      language="typescript"
      source="const total = 1;"
      breakpoints={[{ line: 1 }]}
      pausedLine={1}
      inspection={{ scriptId: "typescript", generation: 1, frameId: 1 }}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onEditBreakpoint={onEditBreakpoint}
    />,
  );
  const { editor, contextMenu } = mountEditor();
  contextMenu({ event: { preventDefault: vi.fn() }, target: { type: 2, position: { lineNumber: 1 } } });
  expect(onEditBreakpoint).not.toHaveBeenCalled();
  const actions = editor.addAction.mock.calls.map(([action]) => action.id);
  expect(actions).toContain("codingpad.toggleBreakpoint");
  expect(actions).not.toContain("codingpad.editBreakpointCondition");
  expect(actions).not.toContain("codingpad.addConditionalBreakpoint");
  expect(invoke).not.toHaveBeenCalledWith("debug_scopes", expect.anything());
});

test.each(["csharp", "python"])("%s conditional and errored glyphs expose the expression and error while paused", (language) => {
  const onEditBreakpoint = vi.fn();
  const onToggleBreakpoint = vi.fn();
  render(
    <CodeEditor
      id="conditions"
      language={language}
      source={"var a = 1;\nvar b = 2;\n"}
      breakpoints={[
        { line: 1, condition: "a == 50" },
        { line: 2, condition: "unknownName", error: "Unknown name" },
      ]}
      pausedLine={2}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onEditBreakpoint={onEditBreakpoint}
      onToggleBreakpoint={onToggleBreakpoint}
    />,
  );
  const { getDecorations, contextMenu, mouseDown } = mountEditor();
  expect(getDecorations()).toEqual([
    expect.objectContaining({
      options: expect.objectContaining({
        glyphMarginClassName: "debug-breakpoint-glyph debug-conditional-glyph",
        glyphMarginHoverMessage: { value: expect.stringContaining("a == 50") },
      }),
    }),
    expect.objectContaining({
      options: expect.objectContaining({
        glyphMarginClassName: "debug-breakpoint-glyph debug-conditional-glyph debug-breakpoint-error-glyph debug-paused-glyph",
        glyphMarginHoverMessage: { value: expect.stringContaining("Unknown name") },
      }),
    }),
  ]);
  const target = { type: 2, position: { lineNumber: 2 } };
  mouseDown({ event: { leftButton: false }, target });
  expect(onToggleBreakpoint).not.toHaveBeenCalled();
  contextMenu({ event: { preventDefault: vi.fn() }, target });
  expect(onEditBreakpoint).toHaveBeenLastCalledWith(2);
});

test.each([
  { language: "csharp", breakpoints: [], label: "Add Conditional Breakpoint…" },
  { language: "csharp", breakpoints: [{ line: 1 }], label: "Edit Breakpoint Condition…" },
  { language: "python", breakpoints: [], label: "Add Conditional Breakpoint…" },
  { language: "python", breakpoints: [{ line: 1 }], label: "Edit Breakpoint Condition…" },
])("$language offers $label in the context menu and via Shift+F9", ({ language, breakpoints, label }) => {
  const onEditBreakpoint = vi.fn();
  render(
    <CodeEditor
      id="conditions"
      language={language}
      source="var a = 1;"
      breakpoints={breakpoints}
      onChange={vi.fn()}
      onRun={vi.fn()}
      onEditBreakpoint={onEditBreakpoint}
    />,
  );
  const { editor } = mountEditor();
  const [[key]] = editor.createContextKey.mock.calls;
  const [{ value: hasBreakpoint }] = editor.createContextKey.mock.results.map((result) => result.value);
  const precondition = hasBreakpoint ? key : `!${key}`;
  const menuActions = editor.addAction.mock.calls
    .map(([action]) => action)
    .filter((action) => action.contextMenuGroupId === "debug" && action.precondition === precondition);
  expect(menuActions).toHaveLength(1);
  const [action] = menuActions;
  expect(action.label).toBe(label);
  expect(action.keybindings).toEqual([1024 | 67]);
  action.run(editor as unknown as monaco.editor.ICodeEditor);
  expect(onEditBreakpoint).toHaveBeenCalledWith(1);
});
