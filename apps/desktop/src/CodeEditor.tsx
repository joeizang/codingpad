import { cargoScriptFrontmatter, parseHeader } from "./library";
import { useEffect, useMemo, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import Editor from "./MonacoEditor";
import * as monaco from "monaco-editor/editor/editor.api.js";
import "monaco-editor/languages/definitions/python/register.js";
import "monaco-editor/languages/definitions/csharp/register.js";
import "monaco-editor/languages/definitions/sql/register.js";
import "monaco-editor/languages/definitions/typescript/register.js";
import "monaco-editor/languages/definitions/rust/register.js";
import { scriptLanguageDetails, supportsDebugging, supportsDebugInspection } from "./scriptLanguages";
import { createSqlCompletions } from "./sqlCompletions";
import { editorOptionsForLanguage } from "./editorOptions";
import type { ConnectionSchema } from "./schema";
import type { CompileDiagnostic, EditorBreakpoint } from "./protocol";
import { createDebugLookup, DebugHover, MEMBER_HINT } from "./DebugHover";
import { debugExpressionAt } from "./debugExpression";
import type { VariableInspection } from "./DebugVariables";
import EditorWorker from "monaco-editor/editor/editor.worker.js?worker";
import {
  completionDocumentation,
  completionKind,
  completionLabel,
  csharpDirectiveKey,
  diagnosticMarkers,
  diagnosticsFor,
  hoverMarkdown,
  inlineDependencyKey,
  LSP_SESSION,
  summarizeDiagnostics,
  type DiagnosticsSummary,
  type LspCompletionItem,
  type LspCompletionList,
  type LspDiagnostic,
  type LspEvent,
  type LspHover,
  type LspRange,
} from "./lsp";

// Bundle Monaco and its worker locally; no CDN or runtime network dependency.
self.MonacoEnvironment = { getWorker: () => new EditorWorker() };

// Matches the app's dark tokens in styles.css so the editor and chrome read as one surface.
monaco.editor.defineTheme?.("codingpad-dark", {
  base: "vs-dark",
  inherit: true,
  rules: [
    { token: "comment", foreground: "7c8899", fontStyle: "italic" },
    { token: "keyword", foreground: "c5a3f4" },
    { token: "string", foreground: "badea9" },
    { token: "number", foreground: "efb57f" },
    { token: "type", foreground: "8fc6ff" },
    { token: "type.identifier", foreground: "8fc6ff" },
  ],
  colors: {
    "editor.background": "#15181d",
    "editor.foreground": "#edf0f5",
    "editor.lineHighlightBackground": "#1b2028",
    "editor.lineHighlightBorder": "#00000000",
    "editorLineNumber.foreground": "#5f6b7d",
    "editorLineNumber.activeForeground": "#edf0f5",
    "editorCursor.foreground": "#b9dfac",
    "editor.selectionBackground": "#2f3d4d",
    "editorIndentGuide.background1": "#252a32",
    "editorWidget.background": "#22272f",
    "editorWidget.border": "#383f49",
    "editorSuggestWidget.background": "#22272f",
    "editorSuggestWidget.border": "#383f49",
    "editorSuggestWidget.selectedBackground": "#293933",
    "editorHoverWidget.background": "#22272f",
    "editorHoverWidget.border": "#383f49",
    "scrollbarSlider.background": "#2e333b80",
    "scrollbarSlider.hoverBackground": "#383f49",
  },
});

function escapeHoverText(text: string) {
  return text.replace(/[\\`*_{}\[\]()#+.!<>|~:-]/g, "\\$&");
}

export type EditorHandle = {
  revealLineInCenter: (line: number) => void;
  setPosition: (position: { lineNumber: number; column: number }) => void;
  focus: () => void;
};

type Props = {
  id: string;
  language?: string;
  path?: string;
  compileDiagnostics?: CompileDiagnostic[];
  breakpoints?: EditorBreakpoint[];
  pausedLine?: number | null;
  inspectedLine?: number | null;
  /** Set while the debugger is paused on an inspectable frame: enables value hover. */
  inspection?: VariableInspection;
  toolchainVersion?: number;
  sqlSchema?: ConnectionSchema;
  dataRevision?: number;
  source: string;
  onChange: (source: string) => void;
  onRun: () => void;
  onDebug?: () => void;
  onToggleBreakpoint?: (line: number) => void;
  onEditBreakpoint?: (line: number) => void;
  onMount?: (editor: EditorHandle) => void;
  onCursor?: (line: number, column: number) => void;
  onDiagnostics?: (summary: DiagnosticsSummary) => void;
};

const EMPTY_DIAGNOSTICS: CompileDiagnostic[] = [];
const EMPTY_BREAKPOINTS: EditorBreakpoint[] = [];

const COMPLETION_TRIGGERS = [".", "'", '"', "/", "`", "@", "<"];

const COMPLETION_READY_TIMEOUT = 30_000;
const MAX_COMPLETION_ATTEMPTS = 3;

type LspState = "starting" | "ready" | "failed" | "unsupported";
type LspEndpoint = { id: string; uri: string; change: Promise<void> };

type MonacoCompletionItem = monaco.languages.CompletionItem & {
  data?: unknown;
};

function lspCompletionContext(context: monaco.languages.CompletionContext) {
  switch (context.triggerKind) {
    case monaco.languages.CompletionTriggerKind.TriggerCharacter:
      return { triggerKind: 2, triggerCharacter: context.triggerCharacter };
    case monaco.languages.CompletionTriggerKind.TriggerForIncompleteCompletions:
      return { triggerKind: 3 };
    default:
      return { triggerKind: 1 };
  }
}

function toRange(range: LspRange): monaco.Range {
  return new monaco.Range(
    range.start.line + 1,
    range.start.character + 1,
    range.end.line + 1,
    range.end.character + 1,
  );
}

function toCompletionItem(
  item: LspCompletionItem,
  fallback: monaco.Range,
): MonacoCompletionItem {
  const edit = item.textEdit;
  const range = edit
    ? "range" in edit
      ? toRange(edit.range)
      : { insert: toRange(edit.insert), replace: toRange(edit.replace) }
    : fallback;
  const documentation = completionDocumentation(item);
  return {
    label: completionLabel(item),
    tags: item.tags?.includes(1) ? [monaco.languages.CompletionItemTag.Deprecated] : undefined,
    data: item,
    kind: completionKind(item.kind) as monaco.languages.CompletionItemKind,
    detail: item.detail,
    documentation: documentation ? { value: documentation } : undefined,
    insertText: edit?.newText ?? item.insertText ?? completionLabel(item),
    insertTextRules:
      item.insertTextFormat === 2
        ? monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet
        : undefined,
    range,
    sortText: item.sortText,
    filterText: item.filterText,
    preselect: item.preselect,
    commitCharacters: item.commitCharacters,
    additionalTextEdits: item.additionalTextEdits?.map((additional) => ({
      range: toRange(additional.range),
      text: additional.newText,
    })),
  };
}

function matchesRustCompilerError(live: LspDiagnostic, compiled: CompileDiagnostic): boolean {
  if (live.severity !== 1) return false;
  const code = /^(E\d{4}): /.exec(compiled.message)?.[1];
  if (code ? live.code !== code : live.message.split("\n", 1)[0] !== compiled.message) {
    return false;
  }
  const { start, end } = live.range;
  const startLine = start.line + 1;
  const endLine = end.line + 1;
  return (
    (startLine < compiled.endLine ||
      (startLine === compiled.endLine && start.character + 1 <= compiled.endColumn)) &&
    (endLine > compiled.line ||
      (endLine === compiled.line && end.character + 1 >= compiled.column))
  );
}

const directiveKey = (source: string, language: string) => {
  if (language === "rust") return cargoScriptFrontmatter(source)?.key ?? "";
  if (language === "csharp") return csharpDirectiveKey(source);
  return inlineDependencyKey(source);
};

const supportsCodeIntelligence = (language: string) =>
  language === "python" ||
  language === "csharp" ||
  language === "typescript" ||
  language === "rust";

export default function CodeEditor({
  id,
  language = "python",
  path,
  compileDiagnostics = EMPTY_DIAGNOSTICS,
  breakpoints = EMPTY_BREAKPOINTS,
  pausedLine = null,
  inspectedLine = null,
  inspection,
  toolchainVersion = 0,
  sqlSchema,
  dataRevision = 0,
  source,
  onChange,
  onRun,
  onDebug,
  onToggleBreakpoint,
  onEditBreakpoint,
  onMount,
  onCursor,
  onDiagnostics,
}: Props) {
  const onCursorRef = useRef(onCursor);
  onCursorRef.current = onCursor;
  const onDebugRef = useRef(onDebug);
  onDebugRef.current = onDebug;
  const onToggleBreakpointRef = useRef(onToggleBreakpoint);
  onToggleBreakpointRef.current = onToggleBreakpoint;
  const onEditBreakpointRef = useRef(onEditBreakpoint);
  onEditBreakpointRef.current = onEditBreakpoint;
  const breakpointsRef = useRef(breakpoints);
  breakpointsRef.current = breakpoints;
  const pausedLineRef = useRef(pausedLine);
  pausedLineRef.current = pausedLine;
  const inspectedLineRef = useRef(inspectedLine);
  inspectedLineRef.current = inspectedLine;
  const debuggable = supportsDebugging(language);
  const debugInspectable = supportsDebugInspection(language);
  const debugLanguage = debugInspectable ? language : undefined;
  const inspectionKey = inspection && debugInspectable
    ? JSON.stringify([inspection.scriptId, inspection.generation, inspection.frameId])
    : null;
  const debugLookup = useMemo(
    () => (inspectionKey && inspection ? createDebugLookup(inspection) : null),
    [inspectionKey],
  );
  const debugLookupRef = useRef(debugLookup);
  debugLookupRef.current = debugLookup;
  const debugDecorations = useRef<monaco.editor.IEditorDecorationsCollection | null>(null);
  const refreshBreakpointContext = useRef<(() => void) | null>(null);
  const editorOptions = useMemo(() => editorOptionsForLanguage(language), [language]);
  const completeSql = useMemo(() => createSqlCompletions(sqlSchema), [sqlSchema]);
  const completeSqlRef = useRef(completeSql);
  completeSqlRef.current = completeSql;
  const generation = useRef(0);
  const [interactive, setInteractive] = useState(false);
  const connectionKey = parseHeader(source)?.settings.connection ?? "";
  const editorRef = useRef<monaco.editor.IStandaloneCodeEditor | null>(null);
  const lsp = useRef<LspEndpoint | null>(null);
  const lspState = useRef<LspState>("unsupported");
  const completionWaiters = useRef(new Set<(endpoint: LspEndpoint | null) => void>());
  const pendingDiagnostics = useRef<LspDiagnostic[] | null>(null);
  const pendingChange = useRef<string | null>(null);
  const changeTimer = useRef<number | null>(null);
  const seenDiagnostics = useRef(false);
  const hadCompilerDiagnostics = useRef(false);
  const rustDiagnostics = useRef<LspDiagnostic[] | null>(null);
  const compileDiagnosticsRef = useRef(compileDiagnostics);
  compileDiagnosticsRef.current = compileDiagnostics;
  const onDiagnosticsRef = useRef(onDiagnostics);
  const cleanup = useRef<(() => void) | null>(null);

  onDiagnosticsRef.current = onDiagnostics;

  const waitForLanguageServer = (token: monaco.CancellationToken) => {
    if (token.isCancellationRequested) return Promise.resolve(null);
    if (lspState.current !== "starting") return Promise.resolve(lsp.current);
    return new Promise<LspEndpoint | null>((resolve) => {
      const finish = (endpoint: LspEndpoint | null) => {
        window.clearTimeout(timer);
        cancellation.dispose();
        completionWaiters.current.delete(finish);
        resolve(endpoint);
      };
      const timer = window.setTimeout(() => finish(null), COMPLETION_READY_TIMEOUT);
      const cancellation = token.onCancellationRequested(() => finish(null));
      completionWaiters.current.add(finish);
    });
  };

  const flushChange = () => {
    if (changeTimer.current !== null) {
      window.clearTimeout(changeTimer.current);
      changeTimer.current = null;
    }
    const value = pendingChange.current;
    const endpoint = lsp.current;
    if (!endpoint || value === null) return endpoint?.change;
    pendingChange.current = null;
    // A debounce callback may already be sending a change. Queue newer
    // snapshots behind it, and let requests await the last queued snapshot.
    const change = endpoint.change.then(async () => {
      if (lsp.current !== endpoint) return;
      try {
        await invoke("change_language_server", { scriptId: endpoint.id, source: value });
      } catch {
        if (lsp.current === endpoint && endpoint.change === change && pendingChange.current === null) {
          pendingChange.current = value;
        }
      }
    });
    endpoint.change = change;
    return change;
  };

  const [dependencyKey, setDependencyKey] = useState(() =>
    directiveKey(source, language),
  );

  useEffect(() => {
    const next = directiveKey(source, language);
    if (next === dependencyKey) return;
    const timer = window.setTimeout(() => setDependencyKey(next), 1000);
    return () => window.clearTimeout(timer);
  }, [source, dependencyKey, language]);

  const [typescriptProject, setTypescriptProject] = useState<{
    id: string;
    uri: string;
  } | null>(null);
  const typescriptKey =
    language === "typescript" && typescriptProject?.id === id
      ? typescriptProject.uri
      : "";

  const applyDiagnostics = (diagnostics: LspDiagnostic[]) => {
    if (language === "rust") {
      rustDiagnostics.current = diagnostics;
      applyCompileDiagnostics();
    } else {
      onDiagnosticsRef.current?.(summarizeDiagnostics(diagnostics));
    }
    const model = editorRef.current?.getModel();
    if (!model) {
      pendingDiagnostics.current = diagnostics;
      return;
    }
    monaco.editor.setModelMarkers(
      model,
      "codingpad-lsp",
      diagnosticMarkers(
        diagnostics,
        language === "csharp"
          ? "csharp"
          : language === "typescript"
            ? "typescript"
            : language === "rust"
              ? "rust-analyzer"
              : "basedpyright",
      ) as monaco.editor.IMarkerData[],
    );
  };

  const applyCompileDiagnostics = () => {
    const live = language === "rust" ? rustDiagnostics.current : null;
    const compiled = compileDiagnosticsRef.current;
    const visible = compiled.filter((error) =>
      !live?.some((diagnostic) => matchesRustCompilerError(diagnostic, error)),
    );
    const clearedCompilerDiagnostics = hadCompilerDiagnostics.current && !compiled.length;
    hadCompilerDiagnostics.current = compiled.length > 0;
    const model = editorRef.current?.getModel();
    if (model) {
      monaco.editor.setModelMarkers(
        model,
        "codingpad-compiler",
        visible.map((diagnostic) => ({
          severity: monaco.MarkerSeverity.Error,
          message: diagnostic.message,
          startLineNumber: diagnostic.line,
          startColumn: diagnostic.column,
          endLineNumber: diagnostic.endLine,
          endColumn: diagnostic.endLine === diagnostic.line
            ? Math.max(diagnostic.column + 1, diagnostic.endColumn)
            : diagnostic.endColumn,
        })),
      );
    }
    if (live || visible.length || clearedCompilerDiagnostics || language === "csharp") {
      const summary = summarizeDiagnostics(live ?? []);
      onDiagnosticsRef.current?.({
        errors: summary.errors + visible.length,
        warnings: summary.warnings,
        message: language === "csharp" && !visible.length ? "Compile diagnostics on Run" : undefined,
      });
    }
  };

  useEffect(() => {
    if (language === "csharp" || language === "rust") applyCompileDiagnostics();
  }, [language, compileDiagnostics]);

  const applyDebugDecorations = () => {
    const currentEditor = editorRef.current;
    if (!currentEditor) return;
    const decorations: monaco.editor.IModelDeltaDecoration[] = [];
    const breakpoints = debuggable ? breakpointsRef.current : EMPTY_BREAKPOINTS;
    const byLine = new Map(breakpoints.map((breakpoint) => [breakpoint.line, breakpoint]));
    const paused = debuggable ? pausedLineRef.current : null;
    const inspected = debuggable ? inspectedLineRef.current : null;
    const lines = new Set([...byLine.keys(), paused, inspected]);
    for (const line of lines) {
      if (line == null || line < 1) continue;
      const breakpoint = byLine.get(line);
      const tooltip: string[] = [];
      const classes: string[] = [];
      if (breakpoint) {
        classes.push("debug-breakpoint-glyph");
        if (breakpoint.condition) classes.push("debug-conditional-glyph");
        if (breakpoint.error) classes.push("debug-breakpoint-error-glyph");
      }
      if (line === paused) classes.push("debug-paused-glyph");
      else if (line === inspected) classes.push("debug-frame-glyph");

      if (line === paused) tooltip.push(`Paused on line ${line}`);
      else if (line === inspected) tooltip.push(`Call stack frame on line ${line}`);
      if (breakpoint) {
        tooltip.push(breakpoint.condition ? `Condition: ${breakpoint.condition}` : "Breakpoint");
        if (breakpoint.error) tooltip.push(`Condition error: ${breakpoint.error}`);
        if (debugInspectable) {
          tooltip.push("Right-click or press Shift+F9 on this line to edit");
        }
      }
      decorations.push({
        range: new monaco.Range(line, 1, line, 1),
        options: {
          isWholeLine: line === paused || line === inspected,
          className: line === paused ? "debug-paused-line" : line === inspected ? "debug-frame-line" : undefined,
          glyphMarginClassName: classes.join(" "),
          glyphMarginHoverMessage: { value: tooltip.map(escapeHoverText).join("\n\n") },
        },
      });
    }
    if (debugDecorations.current) {
      debugDecorations.current.set(decorations);
    } else if (typeof currentEditor.createDecorationsCollection === "function") {
      debugDecorations.current = currentEditor.createDecorationsCollection(decorations);
    }
  };

  useEffect(() => {
    applyDebugDecorations();
    refreshBreakpointContext.current?.();
  }, [language, breakpoints, pausedLine, inspectedLine]);

  useEffect(() => {
    if (debuggable && pausedLine !== null && pausedLine !== undefined && pausedLine >= 1) {
      editorRef.current?.revealLineInCenter?.(pausedLine);
    }
  }, [language, pausedLine]);

  useEffect(() => {
    if (debuggable && inspectedLine !== null && inspectedLine !== undefined && inspectedLine >= 1) {
      editorRef.current?.revealLineInCenter?.(inspectedLine);
    }
  }, [language, inspectedLine]);

  useEffect(() => {
    if (!interactive || language !== "typescript") {
      setTypescriptProject(null);
      return;
    }
    let stopped = false;
    const timer = window.setTimeout(() => {
      const update = (uri: string) =>
        setTypescriptProject((current) =>
          current?.id === id && current.uri === uri ? current : { id, uri },
        );
      void invoke("begin_language_server_session", { session: LSP_SESSION })
        .then(() => {
          if (stopped) return null;
          return invoke<{ uri: string } | null>("prepare_typescript_project", {
            scriptId: id,
            source,
            session: LSP_SESSION,
          });
        })
        .then((result) => {
          if (!stopped) update(result?.uri ?? "unavailable");
        })
        .catch(() => {
          // Run reports package preparation errors in Results. Keep the LSP
          // path alive so plain TypeScript and helper types still work.
          if (!stopped) update("unavailable");
        });
    }, 400);
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  }, [id, source, language, interactive]);

  useEffect(() => {
    lspState.current = "unsupported";
    // Let the editor paint before starting the background language server.
    if (!interactive) return;
    if (!supportsCodeIntelligence(language)) {
      onDiagnosticsRef.current?.({
        errors: 0,
        warnings: 0,
        message: "Code intelligence unavailable",
      });
      return;
    }
    if (language === "typescript" && !typescriptKey) {
      onDiagnosticsRef.current?.({
        errors: 0,
        warnings: 0,
        message: "Preparing code intelligence…",
      });
      return;
    }
    const current = ++generation.current;
    let stopped = false;
    const initial = source;
    pendingChange.current = null;
    seenDiagnostics.current = false;
    rustDiagnostics.current = null;
    pendingDiagnostics.current = null;
    lsp.current = null;
    lspState.current = "starting";

    const channel = new Channel<LspEvent>();
    channel.onmessage = (event) => {
      if (stopped || current !== generation.current) return;
      if (event.method !== "textDocument/publishDiagnostics") return;
      const params = event.params as { uri: string };
      if (lsp.current && params.uri !== lsp.current.uri) return;
      seenDiagnostics.current = true;
      applyDiagnostics(diagnosticsFor(event));
    };

    onDiagnosticsRef.current?.({
      errors: 0,
      warnings: 0,
      message: "Starting code intelligence…",
    });
    invoke("begin_language_server_session", { session: LSP_SESSION })
      .catch(() => undefined)
      .then(() => {
        if (stopped || current !== generation.current) return null;
        return invoke<{ uri: string }>("start_language_server", {
          scriptId: id,
          source: initial,
          language,
          path: path ?? null,
          session: LSP_SESSION,
          onEvent: channel,
        });
      })
      .then((result) => {
        if (stopped || current !== generation.current) return;
        if (!result) throw new Error("Language server returned no document");
        const endpoint = { id, uri: result.uri, change: Promise.resolve() };
        lsp.current = endpoint;
        lspState.current = "ready";
        for (const finish of completionWaiters.current) finish(endpoint);
        if (!seenDiagnostics.current) {
          onDiagnosticsRef.current?.({
            errors: 0,
            warnings: 0,
            message: "Checking types…",
          });
        }
        void flushChange();
      })
      .catch((error) => {
        if (stopped || current !== generation.current) return;
        lsp.current = null;
        lspState.current = "failed";
        for (const finish of completionWaiters.current) finish(null);
        onDiagnosticsRef.current?.({
          errors: 0,
          warnings: 0,
          message: `Code intelligence unavailable: ${String(error)}`,
        });
      });

    return () => {
      stopped = true;
      lsp.current = null;
      lspState.current = "unsupported";
      for (const finish of completionWaiters.current) finish(null);
      if (changeTimer.current !== null) {
        window.clearTimeout(changeTimer.current);
        changeTimer.current = null;
      }
      pendingChange.current = null;
      const model = editorRef.current?.getModel();
      if (model) monaco.editor.setModelMarkers(model, "codingpad-lsp", []);
    };
  }, [
    id,
    dependencyKey,
    toolchainVersion,
    dataRevision,
    connectionKey,
    language,
    path,
    typescriptKey,
    interactive,
  ]);

  useEffect(
    () => () => {
      cleanup.current?.();
      cleanup.current = null;
      editorRef.current = null;
    },
    [],
  );

  return (
    <>
    <Editor
      path={`${id}.${scriptLanguageDetails(language)?.extension ?? "txt"}`}
      language={language}
      theme="codingpad-dark"
      value={source}
      onChange={(value) => onChange(value ?? "")}
      onMount={(editor) => {
        cleanup.current?.();
        editorRef.current = editor;
        const position = editor.getPosition?.();
        if (position) onCursorRef.current?.(position.lineNumber, position.column);
        const breakpointContextKey = "codingpadBreakpointAtCursor";
        const breakpointAtCursor = debugInspectable
          ? editor.createContextKey<boolean>(breakpointContextKey, false)
          : undefined;
        const hasBreakpoint = (line: number | undefined) =>
          breakpointsRef.current.some((item) => item.line === line);
        refreshBreakpointContext.current = () =>
          breakpointAtCursor?.set(hasBreakpoint(editor.getPosition()?.lineNumber));
        refreshBreakpointContext.current();
        const cursorChange = editor.onDidChangeCursorPosition?.((event) => {
          refreshBreakpointContext.current?.();
          onCursorRef.current?.(event.position.lineNumber, event.position.column);
        });
        const reportReady = () => {
          // Readiness means the mounted editor can receive input, with its run
          // command and completion/hover providers installed, after a paint.
          const mounted = performance.now();
          requestAnimationFrame(() => requestAnimationFrame(() => {
            if (editorRef.current !== editor || !editor.getModel() ||
                !editor.getDomNode()?.isConnected ||
                editor.getOption(monaco.editor.EditorOption.readOnly)) return;
            setInteractive(true);
            void invoke("ui_ready", { frontend: {
              timeOrigin: performance.timeOrigin,
              evaluated: performance.getEntriesByName("frontend-evaluated")[0]?.startTime,
              createStarted: performance.getEntriesByName("editor-create-started").at(-1)?.startTime,
              editorMounted: mounted,
              interactive: performance.now(),
            } }).catch(() => {});
          }));
        };
        editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.Enter, onRun);
        if (monaco.KeyCode?.F5 !== undefined) {
          editor.addCommand(monaco.KeyCode.F5, () => onDebugRef.current?.());
        }
        debugDecorations.current = null;
        applyDebugDecorations();
        const glyphTarget = monaco.editor.MouseTargetType?.GUTTER_GLYPH_MARGIN;
        const mouseDown = editor.onMouseDown?.((event) => {
          const line = event.target.position?.lineNumber;
          if (debuggable && event.target.type === glyphTarget && line && event.event.leftButton) {
            onToggleBreakpointRef.current?.(line);
          }
        });
        const editBreakpoint = (editor: monaco.editor.ICodeEditor) => {
          const position = editor.getPosition();
          if (position) onEditBreakpointRef.current?.(position.lineNumber);
        };
        const contextMenu = editor.onContextMenu?.((event) => {
          const line = event.target.position?.lineNumber;
          if (debugInspectable && event.target.type === glyphTarget && line && hasBreakpoint(line)) {
            event.event.preventDefault();
            onEditBreakpointRef.current?.(line);
          }
        });
        const breakpointActions = debuggable ? [
          editor.addAction({
            id: "codingpad.toggleBreakpoint",
            label: "Toggle Breakpoint",
            keybindings: [monaco.KeyCode.F9],
            run: (editor) => {
              const position = editor.getPosition();
              if (position) onToggleBreakpointRef.current?.(position.lineNumber);
            },
          }),
        ] : [];
        if (debugInspectable) breakpointActions.push(
          editor.addAction({
            id: "codingpad.editBreakpointCondition",
            label: "Edit Breakpoint Condition…",
            precondition: breakpointContextKey,
            keybindings: [monaco.KeyMod.Shift | monaco.KeyCode.F9],
            contextMenuGroupId: "debug",
            run: editBreakpoint,
          }),
          editor.addAction({
            id: "codingpad.addConditionalBreakpoint",
            label: "Add Conditional Breakpoint…",
            precondition: `!${breakpointContextKey}`,
            keybindings: [monaco.KeyMod.Shift | monaco.KeyCode.F9],
            contextMenuGroupId: "debug",
            run: editBreakpoint,
          }),
        );
        const suggest = editor.addAction({
          id: "codingpad.triggerSuggest",
          label: "Trigger Suggestions",
          keybindings: [monaco.KeyMod.CtrlCmd | monaco.KeyCode.Period],
          keybindingContext: "editorTextFocus",
          run: (editor) => editor.trigger("keyboard", "editor.action.triggerSuggest", {}),
        });
        const disposeBase = () => {
          suggest.dispose();
          mouseDown?.dispose();
          contextMenu?.dispose();
          cursorChange?.dispose();
          breakpointAtCursor?.reset();
          refreshBreakpointContext.current = null;
          breakpointActions.forEach((action) => action.dispose());
          debugDecorations.current?.clear();
          debugDecorations.current = null;
        };
        cleanup.current = disposeBase;
        if (language === "sql") {
          const completion = monaco.languages.registerCompletionItemProvider("sql", {
            triggerCharacters: ["."],
            provideCompletionItems: (model, position) => {
              if (model !== editor.getModel()) return { suggestions: [] };
              const source = model.getValue(), offset = model.getOffsetAt(position);
              const result = completeSqlRef.current(source, offset);
              // Monaco filters from the replacement range, including a typed quote.
              const first = source[result.start];
              const opener = result.start < offset && (first === '"' || first === "[" || first === "`") ? first : "";
              const start = model.getPositionAt(result.start), end = model.getPositionAt(result.end);
              const range = new monaco.Range(start.lineNumber, start.column, end.lineNumber, end.column);
              return {
                suggestions: result.suggestions.map((item) => ({ ...item, range,
                  filterText: opener + item.label,
                  kind: item.kind === "table" ? monaco.languages.CompletionItemKind.Struct
                    : item.kind === "column" ? monaco.languages.CompletionItemKind.Field
                    : monaco.languages.CompletionItemKind.Keyword,
                })),
                incomplete: result.incomplete,
              };
            },
          });
          cleanup.current = () => {
            disposeBase();
            completion.dispose();
          };
        }
        if (language === "csharp" || language === "rust") applyCompileDiagnostics();
        if (!supportsCodeIntelligence(language)) {
          onMount?.(editor);
          reportReady();
          return;
        }
        if (pendingDiagnostics.current) {
          const model = editor.getModel();
          if (model) {
            monaco.editor.setModelMarkers(
              model,
              "codingpad-lsp",
              diagnosticMarkers(pendingDiagnostics.current) as monaco.editor.IMarkerData[],
            );
          }
          pendingDiagnostics.current = null;
        }

        const change = editor.onDidChangeModelContent(() => {
          pendingChange.current = editor.getValue();
          if (changeTimer.current !== null) {
            window.clearTimeout(changeTimer.current);
          }
          changeTimer.current = window.setTimeout(() => {
            void flushChange();
          }, 120);
        });

        const completion = monaco.languages.registerCompletionItemProvider(
          language,
          {
            triggerCharacters: language === "rust" ? [".", ":"] : COMPLETION_TRIGGERS,
            provideCompletionItems: async (model, position, context, token) => {
              if (model !== editor.getModel()) return { suggestions: [] };
              const initialVersion = model.getVersionId();
              const endpoint = await waitForLanguageServer(token);
              if (!endpoint) return { suggestions: [] };
              const isCurrent = () =>
                !token.isCancellationRequested && lsp.current === endpoint &&
                editorRef.current === editor && editor.getModel() === model;
              const lspContext = lspCompletionContext(context);
              // Each pass (a re-flush after an edit, or a superseded request) uses an attempt.
              for (let attempts = 0; attempts < MAX_COMPLETION_ATTEMPTS && isCurrent(); attempts += 1) {
                const version = model.getVersionId();
                await flushChange();
                if (!isCurrent()) break;
                // An edit may have arrived while a queued snapshot was being sent.
                if (model.getVersionId() !== version) continue;
                const cursor = version === initialVersion ? position : editor.getPosition();
                // Monaco drops items whose range starts on another line than the request.
                if (!cursor || cursor.lineNumber !== position.lineNumber) break;
                const word = model.getWordUntilPosition(cursor);
                const fallback = new monaco.Range(
                  cursor.lineNumber,
                  word.startColumn,
                  cursor.lineNumber,
                  word.endColumn,
                );
                const result = await invoke<
                  LspCompletionList | LspCompletionItem[] | null
                >("request_language_server", {
                  scriptId: endpoint.id,
                  method: "textDocument/completion",
                  params: {
                    textDocument: { uri: endpoint.uri },
                    position: {
                      line: cursor.lineNumber - 1,
                      character: cursor.column - 1,
                    },
                    context: lspContext,
                  },
                }).catch(() => undefined);
                if (!isCurrent()) break;
                // The proxy can return null when an edit supersedes a request.
                if (result === null && model.getVersionId() !== version) continue;
                if (!result) break;
                const items = Array.isArray(result) ? result : (result.items ?? []);
                return {
                  suggestions: items.map((item) => toCompletionItem(item, fallback)),
                  incomplete: items.length > 0 && !Array.isArray(result) && !!result.isIncomplete,
                };
              }
              return { suggestions: [] };
            },
            resolveCompletionItem: async (item) => {
              const endpoint = lsp.current;
              const data = (item as MonacoCompletionItem).data;
              if (!endpoint || data === undefined) return item;
              const resolved = await invoke<LspCompletionItem>(
                "request_language_server",
                {
                  scriptId: endpoint.id,
                  method: "completionItem/resolve",
                  params: data,
                },
              ).catch(() => null);
              if (!resolved) return item;
              const documentation = completionDocumentation(resolved);
              if (documentation) item.documentation = { value: documentation };
              if (resolved.detail) item.detail = resolved.detail;
              if (resolved.tags) item.tags = resolved.tags.includes(1)
                ? [monaco.languages.CompletionItemTag.Deprecated] : [];
              if (resolved.additionalTextEdits) {
                item.additionalTextEdits = resolved.additionalTextEdits.map(
                  (additional) => ({
                    range: toRange(additional.range),
                    text: additional.newText,
                  }),
                );
              }
              return item;
            },
          },
        );

        const hover = monaco.languages.registerHoverProvider(language, {
          provideHover: async (model, position) => {
            if (model !== editor.getModel()) return null;
            // While paused, a name with a value shows the value hover instead.
            const lookup = debugLookupRef.current;
            const expression = lookup && debugExpressionAt(
              model.getValue(), model.getOffsetAt(position), debugLanguage,
            );
            if (lookup && expression && !expression.member && await lookup(expression.text)) return null;
            const hovered = (docs?: string) => {
              const texts = [docs, expression?.member ? MEMBER_HINT : undefined];
              const contents = texts.flatMap((value) => (value ? [{ value }] : []));
              return contents.length > 0 ? { contents } : null;
            };
            const endpoint = lsp.current;
            if (!endpoint) return hovered();
            const version = model.getVersionId();
            await flushChange();
            if (lsp.current !== endpoint || model !== editor.getModel() || model.getVersionId() !== version) return null;
            const result = await invoke<LspHover | null>(
              "request_language_server",
              {
                scriptId: endpoint.id,
                method: "textDocument/hover",
                params: {
                  textDocument: { uri: endpoint.uri },
                  position: {
                    line: position.lineNumber - 1,
                    character: position.column - 1,
                  },
                },
              },
            ).catch(() => null);
            if (lsp.current !== endpoint) return null;
            return hovered(hoverMarkdown(result) ?? undefined);
          },
        });

        cleanup.current = () => {
          disposeBase();
          change.dispose();
          completion.dispose();
          hover.dispose();
        };
        onMount?.(editor);
        reportReady();
      }}
      options={editorOptions}
    />
    {inspection && debugLookup && (
      <DebugHover
        key={inspectionKey}
        editor={editorRef}
        language={debugLanguage}
        inspection={inspection}
        lookup={debugLookup}
      />
    )}
    </>
  );
}
