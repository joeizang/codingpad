import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import {
  ArrowDownToDot,
  ArrowUpFromDot,
  Bug,
  Check,
  CircleAlert,
  CircleCheck,
  Copy,
  Database,
  Eraser,
  FileText,
  HardDrive,
  Package,
  PanelLeft,
  Play,
  Plus,
  RedoDot,
  RotateCcw,
  Save,
  Square,
  TriangleAlert,
  X,
} from "lucide-react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  ask,
  open as openDialog,
  save as saveDialog,
} from "@tauri-apps/plugin-dialog";
import { BreakpointConditionEditor } from "./BreakpointConditionEditor";
import CodeEditor, { type EditorHandle } from "./CodeEditor";
import { ConnectionsDialog, type Connection } from "./ConnectionsDialog";
import { CrashScreen } from "./CrashScreen";
import { DebugSidePanel, frameInspection } from "./DebugSidePanel";
import type { WatchExpression } from "./DebugWatch";
import { ExceptionsMenu, breaksOnExceptions, exceptionFilters } from "./ExceptionBreaks";
import { usePendingCrash } from "./crash";
import {
  DumpTree,
  type ExportFormat,
  type ExportSummary,
} from "./DumpTree";
import { uniqueId, type DiagnosticsSummary } from "./lsp";
import {
  appendOutputBatch,
  collectDumpUpdates,
  toggleBreakpointLine,
  putBreakpoint,
  type CompileDiagnostic,
  type DebugEvent,
  type DebugExceptionInfo,
  type DebugStackFrame,
  type EditorBreakpoint,
  type ExceptionFilter,
  type DumpNode,
  type KernelEvent,
  type Output,
  type OutputOrigin,
} from "./protocol";
import {
  NewScriptMenu,
  SAMPLE_CONNECTION,
} from "./NewScriptMenu";
import { RustBuildCacheDialog } from "./RustBuildCacheDialog";
import { SecretsDialog, type SecretEntry } from "./SecretsDialog";
import { SchemaPanel } from "./SchemaPanel";
import { UpdateNotice } from "./UpdateNotice";
import { useAvailableUpdate } from "./updates";
import { useConnectionSchema } from "./schema";
import { ConnectionList, Sidebar } from "./Sidebar";
import {
  headerSummary,
  joinPath,
  parentPath,
  parseHeader,
  scriptPackages,
  type LibrarySettings,
  type ScriptFile,
} from "./library";
import type { Sample } from "./samples";
import {
  SCRIPT_LANGUAGES, languageLabel, scriptLanguage, scriptLanguageDetails, type ScriptLanguage,
  supportsDebugging,
} from "./scriptLanguages";
import {
  formatResultsText,
  hasCopyableResults,
  type LoadedTableState,
} from "./resultsText";

const SAMPLE = `from codingpad import dump

print("Hello from CodingPad!")

dump({"name": "Ada", "languages": ["Python", "C#", "Rust"]})

# The last expression is displayed automatically.
6 * 7
`;

const CSHARP_SAMPLE = `Console.WriteLine("Hello from C#!");

new { Name = "Ada", Language = "C#" }.Dump();
await Task.Delay(10);

// A final value-returning call is displayed automatically.
Enumerable.Range(1, 10).Sum();
`;

const TYPESCRIPT_SAMPLE = `import { dump } from "codingpad";

console.log("Hello from TypeScript!");
dump({ name: "Ada", language: "TypeScript" });

// The last expression is displayed automatically.
await Promise.resolve(6 * 7);
`;

const SQL_SAMPLE = `-- codingpad: connection=codingpad-sample

SELECT 1 AS answer;
`;

const RUST_STARTER = `use codingpad::dump;

println!("Hello from Rust!");
dump("Hello from CodingPad!");

// Leave off the semicolon to display the final expression.
6 * 7
`;

const SCRIPT_FILTERS = [
  ...SCRIPT_LANGUAGES.map(({ name, extension }) => ({ name, extensions: [extension] })),
  { name: "All files", extensions: ["*"] },
];

type Script = {
  id: string;
  name: string;
  path?: string;
  sample?: string;
  source: string;
  dirty: boolean;
  output: Output[];
  running: boolean;
  status: string;
  version: number;
  updates: Record<string, DumpNode>;
  tablePages: Record<string, LoadedTableState>;
  controlling?: boolean;
  error?: string;
  missingToolchain?: Toolchain;
  /** How long the last finished run took, measured from the click. */
  elapsed?: number;
  compilation?: { source: string; diagnostics: CompileDiagnostic[] };
  /** Breakpoints and conditions live only while the tab is open (D79). */
  breakpoints: EditorBreakpoint[];
  /** The exceptions that pause the debugger, which live as long (D79). */
  exceptionBreaks?: ExceptionFilter[];
  /** Expressions evaluated at every pause, which live as long (D79). */
  watches?: WatchExpression[];
  debug?: {
    state: "starting" | "running" | "paused";
    pausedLine: number | null;
    pauseReason?: string;
    exception?: DebugExceptionInfo;
    threadId: number | null;
    continuing?: boolean;
    pauseSeq: number;
    pauseGeneration?: number;
    frames: DebugStackFrame[];
    allFrames: DebugStackFrame[];
    selectedFrameId: number | null;
  };
};
/** Step and Continue keys do nothing while an expression is being typed. */
function typingInDebugger(event: KeyboardEvent): boolean {
  return event.target instanceof Element && event.target.closest("[data-debug-input]") !== null;
}

function intelligenceLabel(summary: DiagnosticsSummary): string {
  if (summary.message) return summary.message;
  const parts: string[] = [];
  if (summary.errors)
    parts.push(`${summary.errors} error${summary.errors === 1 ? "" : "s"}`);
  if (summary.warnings)
    parts.push(
      `${summary.warnings} warning${summary.warnings === 1 ? "" : "s"}`,
    );
  return parts.length ? parts.join(" · ") : "No type problems";
}

const SCRIPT_STARTERS: Record<ScriptLanguage, string> = {
  python: SAMPLE,
  csharp: CSHARP_SAMPLE,
  typescript: TYPESCRIPT_SAMPLE,
  rust: RUST_STARTER,
  sql: SQL_SAMPLE,
};

type Toolchain = "uv" | "dotnet" | "bun" | "rust";

const TOOLCHAIN_INSTALL: Record<
  Toolchain,
  {
    command: string;
    name: string;
    downloading: string;
    description: string;
    notFoundPrefix: string;
  }
> = {
  uv: {
    command: "install_uv",
    name: "uv",
    downloading: "Downloading and verifying uv…",
    description:
      "Install uv privately for CodingPad to run Python scripts. This needs an internet connection.",
    notFoundPrefix: "uv was not found.",
  },
  dotnet: {
    command: "install_dotnet",
    name: ".NET",
    downloading: "Downloading and verifying the .NET install script…",
    description:
      "Install the .NET SDK privately for CodingPad to run C# scripts. This needs an internet connection.",
    notFoundPrefix: ".NET was not found.",
  },
  bun: {
    command: "install_bun",
    name: "Bun",
    downloading: "Downloading and verifying Bun…",
    description:
      "Install Bun privately for CodingPad to run TypeScript scripts. This needs an internet connection.",
    notFoundPrefix: "Bun was not found.",
  },
  rust: {
    command: "install_rust",
    name: "Rust",
    downloading: "Downloading and verifying rustup…",
    description:
      "Install Rust privately for CodingPad to run Rust scripts. This needs an internet connection.",
    notFoundPrefix: "Rust was not found.",
  },
};

const TOOLCHAINS = Object.keys(TOOLCHAIN_INSTALL) as Toolchain[];

/** The installable toolchain a run error says is missing. */
function missingToolchainFor(message: string): Toolchain | undefined {
  return TOOLCHAINS.find((toolchain) =>
    message.startsWith(TOOLCHAIN_INSTALL[toolchain].notFoundPrefix),
  );
}

/** Starter text for a new tab, with a header line when a connection is attached. */
function starterSource(language: ScriptLanguage, connection?: string): string {
  const starter = SCRIPT_STARTERS[language];
  if (!connection) return starter;
  const header = `${scriptLanguageDetails(language)!.comment} codingpad: connection=${connection}`;
  // The SQL starter already carries a header for the sample database; replace it.
  return parseHeader(starter)
    ? starter.replace(/^[^\n]*/, header)
    : `${header}\n\n${starter}`;
}

const newScript = (
  number: number,
  language: ScriptLanguage = "python",
  connection?: string,
): Script => ({
  id: uniqueId("scratch"),
  name: `Scratch ${number}.${scriptLanguageDetails(language)!.extension}`,
  source: starterSource(language, connection),
  dirty: false,
  output: [],
  running: false,
  status: "Ready",
  version: 0,
  updates: {},
  tablePages: {},
  breakpoints: [],
});

const EMPTY_DIAGNOSTICS: CompileDiagnostic[] = [];

const SPLIT_KEY = "codingpad.editorSplit";
const DEFAULT_SPLIT = 0.58;
const MIN_SPLIT = 0.2;
const MAX_SPLIT = 0.85;
const MIN_PANE_PX = 120;
const SPLITTER_LAYOUT_PX = 1;
const DEBUG_WIDTH_KEY = "codingpad.debugPanelWidth";
const DEFAULT_DEBUG_WIDTH = 300;
const MIN_DEBUG_WIDTH = 200;
const MAX_DEBUG_WIDTH = 640;
const MIN_DEBUG_EDITOR_WIDTH = 280;
const DEBUG_WIDTH_STEP = 20;
const LAST_CONNECTION_KEY = "codingpad.lastConnection";
const SIDEBAR_COLLAPSED_KEY = "codingpad.sidebarCollapsed";
const SIDEBAR_ID = "library-sidebar";

// The editor sits above Results; bounds keep both panes at least MIN_PANE_PX tall.
export function splitBoundsForAxis(axisLength: number): {
  min: number;
  max: number;
} {
  if (!Number.isFinite(axisLength) || axisLength <= 0) {
    return { min: MIN_SPLIT, max: MAX_SPLIT };
  }
  const minForEditor = MIN_PANE_PX / axisLength;
  const maxForResults =
    (axisLength - MIN_PANE_PX - SPLITTER_LAYOUT_PX) / axisLength;
  if (minForEditor > maxForResults) {
    return { min: 0.5, max: 0.5 };
  }
  const min = Math.max(MIN_SPLIT, minForEditor);
  const max = Math.min(MAX_SPLIT, maxForResults);
  if (min > max) {
    const mid = Math.min(MAX_SPLIT, Math.max(MIN_SPLIT, (min + max) / 2));
    return { min: mid, max: mid };
  }
  return { min, max };
}

// Pixel widths for the debug panel that leave the editor beside it usable.
export function debugWidthBounds(axisLength: number): {
  min: number;
  max: number;
} {
  if (!Number.isFinite(axisLength) || axisLength <= 0) {
    return { min: MIN_DEBUG_WIDTH, max: MAX_DEBUG_WIDTH };
  }
  const available = axisLength - SPLITTER_LAYOUT_PX;
  const max = Math.floor(available - MIN_DEBUG_EDITOR_WIDTH);
  if (max < MIN_DEBUG_WIDTH) {
    // Too narrow for both minimums: share the space in the same proportion.
    const shared = Math.max(
      0,
      Math.floor(
        (available * MIN_DEBUG_WIDTH) /
          (MIN_DEBUG_WIDTH + MIN_DEBUG_EDITOR_WIDTH),
      ),
    );
    return { min: shared, max: shared };
  }
  return { min: MIN_DEBUG_WIDTH, max: Math.min(MAX_DEBUG_WIDTH, max) };
}

const clampDebugWidth = (
  value: number,
  bounds: { min: number; max: number } = {
    min: MIN_DEBUG_WIDTH,
    max: MAX_DEBUG_WIDTH,
  },
) => Math.min(bounds.max, Math.max(bounds.min, Math.round(value)));

const clampSplit = (
  value: number,
  bounds: { min: number; max: number } = { min: MIN_SPLIT, max: MAX_SPLIT },
) => Math.min(bounds.max, Math.max(bounds.min, value));

// Browser storage can be unavailable; these are conveniences, never required.
function readStored(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}
function writeStored(key: string, value: string) {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // Keep working without remembering.
  }
}

function formatElapsed(ms: number): string {
  return ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1)} s`;
}

function plural(count: number, word: string): string {
  return `${count} ${word}${count === 1 ? "" : "s"}`;
}

/** Marks a block in Results that the Evaluate box caused, not the script itself. */
function ResultItem({ origin, children }: { origin?: OutputOrigin; children: ReactNode }) {
  if (origin !== "evaluate") return children;
  return (
    <div className="evaluate-output" role="group" aria-label="Evaluate output">
      <span className="evaluate-output-label">Evaluate:</span>
      {children}
    </div>
  );
}

export default function App() {
  const [scripts, setScripts] = useState<Script[]>(() => [newScript(1)]);
  const scriptsRef = useRef(scripts);
  scriptsRef.current = scripts;
  const [activeId, setActiveId] = useState(() => scripts[0].id);
  const [conditionTarget, setConditionTarget] = useState<{ scriptId: string; line: number } | null>(null);
  const breakpointRevision = useRef(0);
  const breakpointUpdates = useRef(new Map<string, Promise<void>>());
  const [intelligence, setIntelligence] = useState<DiagnosticsSummary>({
    errors: 0,
    warnings: 0,
  });
  const [settings, setSettings] = useState<LibrarySettings | null>(null);
  const [samples, setSamples] = useState<Sample[]>([]);
  const [samplesError, setSamplesError] = useState<string | undefined>();
  const [libraryError, setLibraryError] = useState<string | undefined>();
  const [refresh, setRefresh] = useState(0);
  const counter = useRef(1);
  const opening = useRef(new Set<string>());
  const [closing, setClosing] = useState(false);
  const [rustBuildCacheOpen, setRustBuildCacheOpen] = useState(false);
  const [secretsOpen, setSecretsOpen] = useState(false);
  const [connectionsOpen, setConnectionsOpen] = useState(false);
  const [pendingCrash, dismissPendingCrash] = usePendingCrash();
  const [connections, setConnections] = useState<Connection[]>([]);
  const [connectionsRevision, setConnectionsRevision] = useState(0);
  const [secrets, setSecrets] = useState<SecretEntry[]>([]);
  const [secretsRevision, setSecretsRevision] = useState(0);
  const [newScriptOpen, setNewScriptOpen] = useState(false);
  const [newScriptSource, setNewScriptSource] = useState<"topbar" | "sidebar">("topbar");
  const newScriptButton = useRef<HTMLButtonElement>(null);
  const newScriptAnchor = useRef<HTMLElement | null>(null);
  const [findFocusToken, setFindFocusToken] = useState(0);
  const findReturnFocus = useRef<HTMLElement | null>(null);
  const [lastConnection, setLastConnection] = useState(
    () => readStored(LAST_CONNECTION_KEY) ?? undefined,
  );
  const [narrowSidebarQuery] = useState(() => window.matchMedia?.("(max-width: 640px)"));
  const [isNarrow, setIsNarrow] = useState(() => narrowSidebarQuery?.matches ?? false);
  const [wideSidebarCollapsed, setWideSidebarCollapsed] = useState(
    () => readStored(SIDEBAR_COLLAPSED_KEY) === "true",
  );
  const [narrowSidebarOpen, setNarrowSidebarOpen] = useState(false);
  const sidebarCollapsed = isNarrow ? !narrowSidebarOpen : wideSidebarCollapsed;
  const sidebarToggle = useRef<HTMLButtonElement>(null);
  const findOpenedSidebar = useRef<"narrow" | "wide" | null>(null);
  const moveFocusFromSidebar = useCallback(() => {
    if (document.getElementById(SIDEBAR_ID)?.contains(document.activeElement)) {
      sidebarToggle.current?.focus();
    }
  }, []);
  const toggleSidebar = useCallback(() => {
    setNewScriptOpen(false);
    findOpenedSidebar.current = null;
    if (!sidebarCollapsed) moveFocusFromSidebar();
    if (isNarrow) {
      setNarrowSidebarOpen(sidebarCollapsed);
    } else {
      const nextCollapsed = !sidebarCollapsed;
      setWideSidebarCollapsed(nextCollapsed);
      writeStored(SIDEBAR_COLLAPSED_KEY, String(nextCollapsed));
    }
  }, [isNarrow, moveFocusFromSidebar, sidebarCollapsed]);
  const openFindScripts = useCallback(() => {
    setNewScriptOpen(false);
    const activeEl = document.activeElement;
    if (
      activeEl instanceof HTMLElement &&
      activeEl !== document.body &&
      activeEl !== document.documentElement &&
      !activeEl.closest(".sidebar-search") &&
      !activeEl.closest(".find-section") &&
      !activeEl.closest(".new-script")
    ) {
      findReturnFocus.current = activeEl;
    }
    if (sidebarCollapsed) {
      findOpenedSidebar.current = isNarrow ? "narrow" : "wide";
      if (isNarrow) {
        setNarrowSidebarOpen(true);
      } else {
        setWideSidebarCollapsed(false);
      }
    }
    setFindFocusToken((token) => token + 1);
  }, [isNarrow, sidebarCollapsed]);
  const returnFocusFromFind = useCallback(() => {
    const target = findReturnFocus.current;
    findReturnFocus.current = null;
    const openedIn = findOpenedSidebar.current;
    findOpenedSidebar.current = null;
    if (openedIn === "narrow") {
      setNarrowSidebarOpen(false);
    } else if (openedIn === "wide") {
      setWideSidebarCollapsed(true);
    }
    if (target?.closest(".monaco-editor")) {
      editor.current?.focus();
      return;
    }
    if (
      target &&
      target !== document.body &&
      target !== document.documentElement &&
      target.isConnected &&
      !target.closest("[hidden]")
    ) {
      target.focus();
      if (document.activeElement === target) {
        return;
      }
    }
    if (editor.current) {
      editor.current.focus();
      const active = document.activeElement;
      if (
        active &&
        active !== document.body &&
        !active.closest(".sidebar-search") &&
        !active.closest(".find-section")
      ) {
        return;
      }
    }
    const fallback = document.querySelector<HTMLElement>(".editor textarea");
    if (fallback) {
      fallback.focus();
    } else if (document.activeElement instanceof HTMLElement) {
      document.activeElement.blur();
    }
  }, []);
  const toggleNewScript = useCallback(
    (source: "topbar" | "sidebar", anchorEl: HTMLElement | null) => {
      if (newScriptOpen && newScriptSource === source) {
        setNewScriptOpen(false);
        return;
      }
      newScriptAnchor.current = anchorEl ?? newScriptButton.current;
      setNewScriptSource(source);
      setNewScriptOpen(true);
    },
    [newScriptOpen, newScriptSource],
  );
  const [cursor, setCursor] = useState({ line: 1, column: 1 });
  const [split, setSplit] = useState(() => {
    const stored = Number(readStored(SPLIT_KEY));
    return Number.isFinite(stored) && stored > 0
      ? clampSplit(stored)
      : DEFAULT_SPLIT;
  });
  const [debugWidth, setDebugWidth] = useState(() => {
    const stored = Number(readStored(DEBUG_WIDTH_KEY));
    return Number.isFinite(stored) && stored > 0
      ? clampDebugWidth(stored)
      : DEFAULT_DEBUG_WIDTH;
  });
  // The same width for a drag, whose handler outlives the render it began in.
  const chosenDebugWidth = useRef(debugWidth);
  const [workspaceSize, setWorkspaceSize] = useState({ width: 0, height: 0 });
  const [copyFeedback, setCopyFeedback] = useState<{
    scriptId: string;
    status: "copied" | "failed";
  } | null>(null);
  const copiedTimer = useRef<number | null>(null);
  const workspace = useRef<HTMLDivElement>(null);
  const [installProgress, setInstallProgress] = useState<string | null>(null);
  const installingToolchain = useRef(false);
  const [toolchainVersion, setToolchainVersion] = useState(0);
  const generation = useRef(new Map<string, number>());
  const running = useRef(new Set<string>());
  const editor = useRef<EditorHandle | null>(null);
  const frames = useRef(new Map<string, number>());
  const cancelFrame = (id: string) => {
    const frame = frames.current.get(id);
    if (frame !== undefined) cancelAnimationFrame(frame);
    frames.current.delete(id);
  };
  useEffect(() => {
    if (!narrowSidebarQuery) return;
    const onChange = (event: MediaQueryListEvent) => {
      if (event.matches ? !narrowSidebarOpen : wideSidebarCollapsed) {
        moveFocusFromSidebar();
      }
      setIsNarrow(event.matches);
    };
    narrowSidebarQuery.addEventListener("change", onChange);
    return () => narrowSidebarQuery.removeEventListener("change", onChange);
  }, [moveFocusFromSidebar, narrowSidebarOpen, narrowSidebarQuery, wideSidebarCollapsed]);
  useLayoutEffect(() => {
    const area = workspace.current;
    if (!area) return;
    const measure = () => {
      const rect = area.getBoundingClientRect();
      setWorkspaceSize((prev) =>
        Math.abs(prev.width - rect.width) < 0.5 &&
        Math.abs(prev.height - rect.height) < 0.5
          ? prev
          : { width: rect.width, height: rect.height },
      );
    };
    measure();
    if (typeof ResizeObserver === "function") {
      const observer = new ResizeObserver(measure);
      observer.observe(area);
      return () => observer.disconnect();
    }
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [sidebarCollapsed]);
  useEffect(() => {
    invoke<LibrarySettings | null>("load_library_settings")
      .then((loaded) => {
        if (
          loaded &&
          typeof loaded.libraryPath === "string" &&
          Array.isArray(loaded.pinnedFolders)
        ) {
          setSettings(loaded);
        }
      })
      .catch((error) => setLibraryError(String(error)));
  }, []);
  useEffect(() => {
    let cancelled = false;
    invoke<Sample[]>("list_samples")
      .then((loaded) => {
        if (!cancelled && Array.isArray(loaded)) {
          setSamples(loaded);
          setSamplesError(undefined);
        }
      })
      .catch((error) => {
        if (!cancelled) setSamplesError(String(error));
      });
    return () => {
      cancelled = true;
    };
  }, []);
  useEffect(() => {
    let cancelled = false;
    invoke<Connection[]>("list_connections")
      .then((loaded) => {
        if (!cancelled && Array.isArray(loaded)) setConnections(loaded);
      })
      .catch(() => {
        // The sidebar list is a convenience; the Connections dialog reports errors.
      });
    return () => {
      cancelled = true;
    };
  }, [connectionsRevision]);
  useEffect(() => {
    let cancelled = false;
    invoke<SecretEntry[]>("list_secrets")
      .then((loaded) => {
        if (!cancelled && Array.isArray(loaded)) setSecrets(loaded);
      })
      .catch(() => {
        // The sidebar list is a convenience; the Secrets dialog reports errors.
      });
    return () => {
      cancelled = true;
    };
  }, [secretsRevision]);
  useEffect(
    () => () => {
      for (const frame of frames.current.values()) cancelAnimationFrame(frame);
      frames.current.clear();
      generation.current.clear();
      running.current.clear();
      if (copiedTimer.current !== null) window.clearTimeout(copiedTimer.current);
    },
    [],
  );
  const active = scripts.find((script) => script.id === activeId)!;
  const language = scriptLanguage(active);
  const runnable = language !== "plaintext";
  const availableUpdate = useAvailableUpdate();
  const compileDiagnostics = active.compilation?.source === active.source
    ? active.compilation.diagnostics
    : EMPTY_DIAGNOSTICS;
  const activeHeader = parseHeader(active.source);
  const connectionName = runnable
    ? activeHeader?.settings.connection || undefined
    : undefined;
  const [schemaRevision, setSchemaRevision] = useState(0);
  const schemaState = useConnectionSchema(connectionName, schemaRevision);
  const update = (id: string, change: (script: Script) => Script) =>
    setScripts((all) =>
      all.map((script) => (script.id === id ? change(script) : script)),
    );

  async function runScript(script: Script) {
    if (
      installingToolchain.current ||
      running.current.has(script.id) ||
      script.controlling ||
      closing
    )
      return;
    if (scriptLanguage(script) === "plaintext") {
      update(script.id, (item) => ({
        ...item,
        status: "Not runnable",
        error: "Only Python, C#, TypeScript, Rust and SQL scripts run in this build.",
      }));
      return;
    }
    if (scriptLanguage(script) === "sql") {
      await runSqlScript(script);
      return;
    }
    running.current.add(script.id);
    const version = (generation.current.get(script.id) ?? 0) + 1;
    generation.current.set(script.id, version);
    cancelFrame(script.id);
    const started = performance.now();
    update(script.id, (item) => ({
      ...item,
      output: [],
      running: true,
      status: "Running…",
      missingToolchain: undefined,
      version,
      updates: {},
      tablePages: {},
      compilation: undefined,
      error: undefined,
      elapsed: undefined,
    }));
    const pending: KernelEvent[] = [];
    const flush = () => {
      cancelFrame(script.id);
      const batch = pending.splice(0);
      if (generation.current.get(script.id) === version && batch.length) {
        const updates = collectDumpUpdates(batch);
        update(script.id, (item) => ({
          ...item,
          output: appendOutputBatch(item.output, batch),
          updates: Object.keys(updates).length
            ? { ...item.updates, ...updates }
            : item.updates,
        }));
      }
    };
    const onEvent = new Channel<KernelEvent>();
    onEvent.onmessage = (event) => {
      // A channel can deliver late, even after its invocation resolved. Keep the
      // generation check so an earlier run cannot append to a newer run's output.
      if (generation.current.get(script.id) !== version) return;
      if (event.method === "run_finished") return;
      if (event.method === "diagnostics") {
        update(script.id, (item) => ({
          ...item,
          compilation: { source: script.source, diagnostics: event.params.diagnostics },
        }));
        return;
      }
      pending.push(event);
      if (!frames.current.has(script.id)) {
        frames.current.set(script.id, requestAnimationFrame(flush));
      }
    };
    try {
      const result = await invoke<{
        ok: boolean;
        stopped?: boolean;
        cacheCleared?: boolean;
      }>("run_script", {
        scriptId: script.id,
        source: script.source,
        language: scriptLanguage(script),
        path: script.path ?? null,
        onEvent,
      });
      update(script.id, (item) => ({
        ...item,
        status: result.cacheCleared
          ? "Stopped · cache cleared"
          : result.stopped
            ? "Stopped"
            : result.ok
              ? "Finished"
              : "Script error",
      }));
    } catch (error) {
      const message = String(error);
      update(script.id, (item) => ({
        ...item,
        status: "Could not run",
        error: message,
        missingToolchain: missingToolchainFor(message),
      }));
    } finally {
      flush();
      running.current.delete(script.id);
      const elapsed = performance.now() - started;
      update(script.id, (item) =>
        item.version === version
          ? { ...item, running: false, elapsed }
          : { ...item, running: false },
      );
    }
  }

  function updateBreakpoints(
    scriptId: string,
    change: (breakpoints: EditorBreakpoint[]) => EditorBreakpoint[],
  ) {
    const target = scriptsRef.current.find((item) => item.id === scriptId);
    if (!target || !supportsDebugging(scriptLanguage(target))) return;
    const breakpoints = change(target.breakpoints);
    if (breakpoints === target.breakpoints) return;
    const apply = (item: Script) => ({ ...item, breakpoints });
    scriptsRef.current = scriptsRef.current.map((item) => item.id === scriptId ? apply(item) : item);
    update(scriptId, apply);
    sendToDebugger(target, "breakpoints", () => invoke<void>("debug_set_breakpoints", { scriptId, breakpoints }),
      (item) => item.breakpoints === breakpoints);
  }

  function updateExceptionBreaks(scriptId: string, exceptionBreaks: ExceptionFilter[]) {
    const target = scriptsRef.current.find((item) => item.id === scriptId);
    if (!target) return;
    const language = scriptLanguage(target);
    if (!supportsDebugging(language)) return;
    const apply = (item: Script) => ({ ...item, exceptionBreaks });
    scriptsRef.current = scriptsRef.current.map((item) => item.id === scriptId ? apply(item) : item);
    update(scriptId, apply);
    const filters = exceptionFilters(language, exceptionBreaks);
    sendToDebugger(target, "exceptions", () => invoke<void>("debug_set_exception_breakpoints", { scriptId, filters }),
      (item) => item.exceptionBreaks === exceptionBreaks);
  }

  /** Tell the debugger of a change to a tab, if it is being debugged. */
  function sendToDebugger(
    target: Script,
    what: string,
    request: () => Promise<void>,
    isLatest: (item: Script) => boolean,
  ) {
    if (!target.debug) return;
    const scriptId = target.id;
    // Send tab snapshots in edit order, including while debug_script prepares.
    const send = () => {
      if (generation.current.get(scriptId) !== target.version || !running.current.has(scriptId)) return;
      return request();
    };
    const previous = breakpointUpdates.current.get(scriptId);
    const sent = (previous ? previous.then(send) : send()) ?? Promise.resolve();
    const settled = sent.catch((error) => {
      if (generation.current.get(scriptId) !== target.version) return;
      update(scriptId, (item) =>
        item.debug && isLatest(item)
          ? { ...item, error: `Could not update ${what}: ${String(error)}` }
          : item,
      );
    }).finally(() => {
      if (breakpointUpdates.current.get(scriptId) === settled) {
        breakpointUpdates.current.delete(scriptId);
      }
    });
    breakpointUpdates.current.set(scriptId, settled);
  }

  function closeConditionEditor() {
    setConditionTarget(null);
    editor.current?.focus();
  }

  async function debugScript(script: Script) {
    if (
      installingToolchain.current ||
      running.current.has(script.id) ||
      script.controlling ||
      closing
    )
      return;
    const language = scriptLanguage(script);
    if (!supportsDebugging(language)) return;
    running.current.add(script.id);
    const version = (generation.current.get(script.id) ?? 0) + 1;
    generation.current.set(script.id, version);
    cancelFrame(script.id);
    const started = performance.now();
    update(script.id, (item) => ({
      ...item,
      output: [],
      running: true,
      status: "Debugging…",
      breakpoints: item.breakpoints.map(({ error, ...breakpoint }) => breakpoint),
      missingToolchain: undefined,
      version,
      updates: {},
      tablePages: {},
      compilation: undefined,
      error: undefined,
      elapsed: undefined,
      debug: {
        state: "starting",
        pausedLine: null,
        threadId: null,
        pauseSeq: 0,
        frames: [],
        allFrames: [],
        selectedFrameId: null,
      },
    }));
    const pending: KernelEvent[] = [];
    const flush = () => {
      cancelFrame(script.id);
      const batch = pending.splice(0);
      if (generation.current.get(script.id) === version && batch.length) {
        const updates = collectDumpUpdates(batch);
        update(script.id, (item) => ({
          ...item,
          output: appendOutputBatch(item.output, batch),
          updates: Object.keys(updates).length
            ? { ...item.updates, ...updates }
            : item.updates,
        }));
      }
    };
    let finished = false;
    const onEvent = new Channel<DebugEvent>();
    onEvent.onmessage = (event) => {
      if (generation.current.get(script.id) !== version) return;
      if (event.kind === "kernel") {
        const kernelEvent = event.event;
        if (kernelEvent.method === "run_finished") return;
        if (kernelEvent.method === "diagnostics") {
          update(script.id, (item) => ({
            ...item,
            compilation: {
              source: script.source,
              diagnostics: kernelEvent.params.diagnostics,
            },
          }));
          return;
        }
        pending.push(kernelEvent);
        if (!frames.current.has(script.id)) {
          frames.current.set(script.id, requestAnimationFrame(flush));
        }
        return;
      }
      if (event.kind === "breakpointError") {
        const { line, condition, revision } = event.breakpoint;
        update(script.id, (item) => ({
          ...item,
          breakpoints: item.breakpoints.map((breakpoint) =>
            breakpoint.line === line && breakpoint.condition === condition &&
            breakpoint.revision === revision
              ? { ...breakpoint, error: event.message }
              : breakpoint,
          ),
        }));
        return;
      }
      if (finished) return;
      if (event.kind === "paused") {
        flush();
        const frames: DebugStackFrame[] =
          event.frames ??
          (event.line
            ? [
                {
                  id: 0,
                  name: "<top-level>",
                  line: event.line,
                  column: null,
                  source: event.source,
                  script: true,
                },
              ]
            : []);
        const allFrames = event.allFrames ?? frames;
        const selectedFrameId = frames[0]?.id ?? null;
        update(script.id, (item) => ({
          ...item,
          status: event.reason === "breakpointConditionError"
            ? "Paused · Breakpoint condition error"
            : event.line ? `Paused · Line ${event.line}` : "Paused",
          debug: {
            state: "paused",
            pausedLine: event.line,
            pauseReason: event.reason,
            exception: event.exception,
            threadId: event.threadId,
            continuing: false,
            pauseSeq: (item.debug?.pauseSeq ?? 0) + 1,
            pauseGeneration: event.generation,
            frames,
            allFrames,
            selectedFrameId,
          },
        }));
        return;
      }
      if (event.kind === "continued") {
        update(script.id, (item) => ({
          ...item,
          status: "Debugging…",
          debug: {
            state: "running",
            pausedLine: null,
            threadId: null,
            continuing: false,
            pauseSeq: item.debug?.pauseSeq ?? 0,
            frames: [],
            allFrames: [],
            selectedFrameId: null,
          },
        }));
      }
    };
    try {
      const result = await invoke<{
        ok: boolean;
        stopped?: boolean;
      }>("debug_script", {
        scriptId: script.id,
        source: script.source,
        language,
        path: script.path ?? null,
        breakpoints: script.breakpoints,
        exceptionFilters: exceptionFilters(language, script.exceptionBreaks ?? []),
        onEvent,
      });
      update(script.id, (item) => ({
        ...item,
        status: result.stopped ? "Stopped" : result.ok ? "Finished" : "Script error",
      }));
    } catch (error) {
      const message = String(error);
      update(script.id, (item) => ({
        ...item,
        status: "Could not debug",
        error: message,
        missingToolchain: missingToolchainFor(message),
      }));
    } finally {
      // A channel event can arrive after the debug command has returned.
      finished = true;
      flush();
      running.current.delete(script.id);
      const elapsed = performance.now() - started;
      update(script.id, (item) =>
        item.version === version
          ? { ...item, running: false, debug: undefined, elapsed }
          : { ...item, running: false, debug: undefined },
      );
    }
  }

  async function resumeDebug(
    script: Script,
    command:
      | "debug_continue"
      | "debug_step_over"
      | "debug_step_into"
      | "debug_step_out",
  ) {
    if (
      !script.debug ||
      script.debug.state !== "paused" ||
      script.debug.continuing ||
      script.controlling
    )
      return;
    const threadId = script.debug.threadId;
    const pauseSeq = script.debug.pauseSeq;
    update(script.id, (item) =>
      item.debug
        ? { ...item, debug: { ...item.debug, continuing: true } }
        : item,
    );
    try {
      // A condition saved just before a step or Continue must be applied first.
      let pending = breakpointUpdates.current.get(script.id);
      if (pending) {
        do {
          await pending;
          pending = breakpointUpdates.current.get(script.id);
        } while (pending);
        const latest = scriptsRef.current.find((item) => item.id === script.id);
        if (latest?.debug?.state !== "paused" || latest.debug.pauseSeq !== pauseSeq) return;
      }
      if (generation.current.get(script.id) !== script.version || !running.current.has(script.id)) return;
      await invoke(command, {
        scriptId: script.id,
        threadId,
      });
      // DAP adapters such as netcoredbg may omit a `continued` event after
      // stepping. Only transition to `running` if no newer `paused` event has
      // already arrived while awaiting the command response.
      update(script.id, (item) =>
        item.version === script.version &&
        item.debug &&
        item.debug.pauseSeq === pauseSeq &&
        item.debug.state === "paused"
          ? {
              ...item,
              status: "Debugging…",
              debug: {
                ...item.debug,
                state: "running",
                pausedLine: null,
                threadId: null,
                continuing: false,
                frames: [],
                allFrames: [],
                selectedFrameId: null,
              },
            }
          : item,
      );
    } catch (error) {
      if (generation.current.get(script.id) !== script.version) return;
      update(script.id, (item) => ({
        ...item,
        error: String(error),
        debug:
          item.debug && item.debug.pauseSeq === pauseSeq
            ? { ...item.debug, continuing: false }
            : item.debug,
      }));
    }
  }

  function continueDebug(script: Script) {
    return resumeDebug(script, "debug_continue");
  }

  function stepDebug(script: Script, action: "over" | "into" | "out") {
    const command =
      action === "over"
        ? "debug_step_over"
        : action === "into"
          ? "debug_step_into"
          : "debug_step_out";
    return resumeDebug(script, command);
  }

  function selectDebugFrame(script: Script, frame: DebugStackFrame) {
    const pauseGeneration = script.debug?.pauseGeneration;
    const isCurrentPause = (debug: Script["debug"]): debug is NonNullable<Script["debug"]> =>
      debug?.state === "paused" &&
      debug.pauseGeneration === pauseGeneration &&
      debug.frames.some((candidate) => candidate.id === frame.id);

    const debug = scriptsRef.current.find((item) => item.id === script.id)?.debug;
    if (!frame.script || !isCurrentPause(debug)) return;
    update(script.id, (item) =>
      isCurrentPause(item.debug)
        ? { ...item, debug: { ...item.debug, selectedFrameId: frame.id } }
        : item,
    );
    if (frame.line !== null && frame.line >= 1) {
      editor.current?.revealLineInCenter(frame.line);
    }
  }

  async function runSqlScript(script: Script) {
    running.current.add(script.id);
    const version = (generation.current.get(script.id) ?? 0) + 1;
    generation.current.set(script.id, version);
    const started = performance.now();
    update(script.id, (item) => ({
      ...item,
      output: [],
      running: true,
      status: "Running…",
      missingToolchain: undefined,
      version,
      updates: {},
      tablePages: {},
      compilation: undefined,
      error: undefined,
      elapsed: undefined,
    }));
    try {
      await invoke("begin_sql_run", { scriptId: script.id });
      const result = await invoke<{
        ok: boolean;
        stopped?: boolean;
        tables: DumpNode[];
      }>("run_sql", {
        scriptId: script.id,
        source: script.source,
        path: script.path ?? null,
      });
      if (generation.current.get(script.id) !== version) return;
      update(script.id, (item) => ({
        ...item,
        output: result.tables.map((node, index) => ({
          id: index,
          kind: "dump" as const,
          node,
        })),
        status: result.stopped ? "Stopped" : "Finished",
      }));
    } catch (failure) {
      if (generation.current.get(script.id) !== version) return;
      update(script.id, (item) => ({
        ...item,
        status: "Could not run",
        error: String(failure),
      }));
    } finally {
      running.current.delete(script.id);
      const elapsed = performance.now() - started;
      update(script.id, (item) =>
        item.version === version
          ? { ...item, running: false, elapsed }
          : { ...item, running: false },
      );
    }
  }

  async function installToolchainAndRun(
    script: Script,
    toolchain: Toolchain,
  ) {
    if (installingToolchain.current) return;
    installingToolchain.current = true;
    const install = TOOLCHAIN_INSTALL[toolchain];
    setInstallProgress(install.downloading);
    update(script.id, (item) => ({ ...item, error: undefined }));
    const onProgress = new Channel<string>();
    onProgress.onmessage = (message) => {
      if (installingToolchain.current) setInstallProgress(message);
    };
    let installed = false;
    try {
      await invoke(install.command, { onProgress });
      installed = true;
      setToolchainVersion((version) => version + 1);
    } catch (error) {
      update(script.id, (item) => ({
        ...item,
        error: String(error),
        missingToolchain: toolchain,
      }));
    } finally {
      installingToolchain.current = false;
      setInstallProgress(null);
    }
    const current = scriptsRef.current.find((item) => item.id === script.id);
    if (installed && current) await runScript(current);
  }

  async function controlScript(script: Script, action: "stop" | "reset") {
    if (
      script.controlling ||
      (action === "stop" && !running.current.has(script.id))
    )
      return;
    update(script.id, (item) => ({
      ...item,
      controlling: true,
      error: undefined,
      status: action === "stop" ? "Stopping…" : "Resetting…",
    }));
    try {
      await invoke(`${action}_script`, { scriptId: script.id });
      if (action === "reset") {
        cancelFrame(script.id);
        generation.current.set(
          script.id,
          (generation.current.get(script.id) ?? 0) + 1,
        );
        update(script.id, (item) => ({
          ...item,
          output: [],
          updates: {},
          tablePages: {},
          version: item.version + 1,
          status: "Reset · cache cleared",
        }));
      }
    } catch (error) {
      update(script.id, (item) => ({
        ...item,
        status: "Could not " + action,
        error: String(error),
      }));
    } finally {
      update(script.id, (item) => ({ ...item, controlling: false }));
    }
  }

  async function expandNode(
    handle: string,
    cursor: string | null,
  ): Promise<DumpNode> {
    const result = await invoke<{ node: DumpNode }>(
      language === "sql" ? "expand_sql" : "expand_node",
      {
        scriptId: active.id,
        handle,
        cursor,
        limit: 100,
      },
    );
    return result.node;
  }

  async function exportTable(
    handle: string,
    format: ExportFormat,
    onProgress: (rows: number, total: number | null) => void,
    signal: AbortSignal,
  ): Promise<ExportSummary | null> {
    const scriptId = active.id;
    const sql = language === "sql";
    const stem = active.name.replace(/\.[^.]*$/, "") || "table";
    const selected = await saveDialog({
      title: format === "csv" ? "Export table to CSV" : "Export table to Excel",
      defaultPath: `${stem}.${format}`,
      filters: [
        format === "csv"
          ? { name: "CSV", extensions: ["csv"] }
          : { name: "Excel workbook", extensions: ["xlsx"] },
      ],
    });
    if (typeof selected !== "string" || !selected || signal.aborted) return null;
    const path = selected.toLowerCase().endsWith(`.${format}`)
      ? selected
      : `${selected}.${format}`;
    const exportId = uniqueId("export");
    const channel = new Channel<{ rows: number; total: number | null }>();
    channel.onmessage = (progress) => onProgress(progress.rows, progress.total);
    const cancel = () => void invoke("cancel_export", { exportId });
    signal.addEventListener("abort", cancel);
    try {
      return await invoke<ExportSummary>("export_table_dump", {
        exportId,
        scriptId,
        handle,
        sql,
        format,
        path,
        onProgress: channel,
      });
    } finally {
      signal.removeEventListener("abort", cancel);
    }
  }

  function openLine(line: number) {
    const current = editor.current;
    if (!current) return;
    current.revealLineInCenter(line);
    current.setPosition({ lineNumber: line, column: 1 });
    current.focus();
  }

  function addScript(language: ScriptLanguage, connection?: string) {
    const script = newScript(++counter.current, language, connection);
    setScripts((all) => [...all, script]);
    setActiveId(script.id);
    setNewScriptOpen(false);
    if (connection) {
      setLastConnection(connection);
      writeStored(LAST_CONNECTION_KEY, connection);
    }
  }

  const splitBounds = splitBoundsForAxis(workspaceSize.height);
  const effectiveSplit = clampSplit(split, splitBounds);
  const ariaSplitMin = Math.round(splitBounds.min * 100);
  const ariaSplitMax = Math.max(ariaSplitMin, Math.round(splitBounds.max * 100));
  const ariaSplitNow = Math.min(
    ariaSplitMax,
    Math.max(ariaSplitMin, Math.round(effectiveSplit * 100)),
  );

  function resizeTo(next: number, bounds = splitBounds) {
    const value = clampSplit(next, bounds);
    setSplit(value);
    writeStored(SPLIT_KEY, value.toFixed(3));
  }

  // Clamped for display only, so a wider window brings back the chosen width.
  const debugBounds = debugWidthBounds(workspaceSize.width);
  const effectiveDebugWidth = clampDebugWidth(debugWidth, debugBounds);

  function chooseDebugWidth(value: number) {
    chosenDebugWidth.current = value;
    setDebugWidth(value);
    writeStored(DEBUG_WIDTH_KEY, String(value));
  }

  // A resize that moves nothing must not replace the chosen width with the
  // clamped one on screen.
  function resizeDebugTo(next: number, bounds = debugBounds) {
    const value = clampDebugWidth(next, bounds);
    if (value === clampDebugWidth(chosenDebugWidth.current, bounds)) return;
    chooseDebugWidth(value);
  }

  function recordTablePage(
    scriptId: string,
    version: number,
    handle: string,
    pageOffset: number,
    rows: DumpNode[][],
    total: number,
    totalKnown: boolean,
  ) {
    update(scriptId, (item) => {
      if (item.version !== version) return item;
      const existing = item.tablePages[handle];
      const nextTotalKnown = existing?.totalKnown ? true : totalKnown;
      const nextTotal = existing?.totalKnown
        ? existing.total
        : totalKnown
          ? total
          : Math.max(existing?.total ?? 0, total);
      return {
        ...item,
        tablePages: {
          ...item.tablePages,
          [handle]: {
            pages: { ...(existing?.pages ?? {}), [pageOffset]: rows },
            total: nextTotal,
            totalKnown: nextTotalKnown,
          },
        },
      };
    });
  }

  function showCopyFeedback(scriptId: string, status: "copied" | "failed") {
    setCopyFeedback({ scriptId, status });
    if (copiedTimer.current !== null) window.clearTimeout(copiedTimer.current);
    copiedTimer.current = window.setTimeout(
      () => {
        copiedTimer.current = null;
        setCopyFeedback(null);
      },
      status === "failed" ? 2500 : 1500,
    );
  }

  async function copyResults(script: Script) {
    const text = formatResultsText(
      script.output,
      script.updates,
      script.error,
      script.tablePages,
    );
    if (text.length === 0) return;
    const clipboard = navigator.clipboard;
    if (!clipboard || typeof clipboard.writeText !== "function") {
      showCopyFeedback(script.id, "failed");
      return;
    }
    try {
      await clipboard.writeText(text);
      showCopyFeedback(script.id, "copied");
    } catch {
      // Clipboard access can be denied in restricted environments; never log the content.
      showCopyFeedback(script.id, "failed");
    }
  }

  function clearResults(script: Script) {
    if (script.output.length === 0 && !script.error) return;
    if (copyFeedback?.scriptId === script.id) {
      if (copiedTimer.current !== null) {
        window.clearTimeout(copiedTimer.current);
        copiedTimer.current = null;
      }
      setCopyFeedback(null);
    }
    update(script.id, (item) => ({
      ...item,
      output: [],
      updates: {},
      tablePages: {},
      error: undefined,
      missingToolchain: undefined,
      ...(item.running ? {} : { elapsed: undefined, status: "Ready" }),
    }));
  }

  function trackPointer(
    event: ReactPointerEvent<HTMLDivElement>,
    move: (moved: PointerEvent) => void,
  ) {
    event.preventDefault();
    const handle = event.currentTarget;
    handle.setPointerCapture?.(event.pointerId);
    const stop = () => {
      handle.removeEventListener("pointermove", move);
      handle.removeEventListener("pointerup", stop);
      handle.removeEventListener("pointercancel", stop);
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", stop);
    handle.addEventListener("pointercancel", stop);
  }

  function startResize(event: ReactPointerEvent<HTMLDivElement>) {
    const area = workspace.current;
    if (!area) return;
    trackPointer(event, (moved) => {
      const rect = area.getBoundingClientRect();
      if (rect.height > 0) {
        resizeTo(
          (moved.clientY - rect.top) / rect.height,
          splitBoundsForAxis(rect.height),
        );
      }
    });
  }

  function startDebugResize(event: ReactPointerEvent<HTMLDivElement>) {
    const area = workspace.current;
    if (!area) return;
    const startX = event.clientX;
    const startWidth = effectiveDebugWidth;
    trackPointer(event, (moved) => {
      resizeDebugTo(
        startWidth + startX - moved.clientX,
        debugWidthBounds(area.getBoundingClientRect().width),
      );
    });
  }

  async function closeScript(script: Script) {
    if (script.running || script.controlling || closing || scripts.length === 1)
      return;
    if (
      script.dirty &&
      !(await ask(`Discard unsaved changes to ${script.name}?`, {
        title: "Close unsaved script",
        kind: "warning",
      }))
    )
      return;
    setClosing(true);
    try {
      await invoke("close_script", { scriptId: script.id });
      cancelFrame(script.id);
      generation.current.delete(script.id);
      running.current.delete(script.id);
      setScripts((all) => all.filter((item) => item.id !== script.id));
      setActiveId((current) =>
        current === script.id
          ? scripts.find((item) => item.id !== script.id)!.id
          : current,
      );
    } catch (error) {
      update(script.id, (item) => ({ ...item, error: String(error) }));
    } finally {
      setClosing(false);
    }
  }

  async function openPath(path: string) {
    const existing = scriptsRef.current.find((script) => script.path === path);
    if (existing) {
      setActiveId(existing.id);
      return;
    }
    if (opening.current.has(path)) return;
    opening.current.add(path);
    try {
      const file = await invoke<ScriptFile>("read_script", { path });
      const alreadyOpen = scriptsRef.current.find(
        (script) => script.path === file.path,
      );
      if (alreadyOpen) {
        setActiveId(alreadyOpen.id);
        return;
      }
      const script: Script = {
        id: uniqueId("file"),
        name: file.name,
        path: file.path,
        source: file.source,
        dirty: false,
        output: [],
        running: false,
        status: "Ready",
        version: 0,
        updates: {},
        tablePages: {},
        breakpoints: [],
      };
      scriptsRef.current = [...scriptsRef.current, script];
      setScripts((all) =>
        all.some((item) => item.path === file.path) ? all : [...all, script],
      );
      setActiveId(script.id);
      setLibraryError(undefined);
    } catch (error) {
      setLibraryError(String(error));
    } finally {
      opening.current.delete(path);
    }
  }

  async function openFile() {
    const selected = await openDialog({
      multiple: false,
      title: "Open script",
      filters: SCRIPT_FILTERS,
    });
    if (typeof selected === "string") await openPath(selected);
  }

  function openSample(sample: Sample) {
    const existing = scriptsRef.current.find(
      (script) => script.sample === sample.id,
    );
    if (existing) {
      setActiveId(existing.id);
      return;
    }
    const script: Script = {
      id: uniqueId("sample"),
      name: sample.name,
      sample: sample.id,
      source: sample.source,
      dirty: false,
      output: [],
      running: false,
      status: "Ready",
      version: 0,
      updates: {},
      tablePages: {},
      breakpoints: [],
    };
    scriptsRef.current = [...scriptsRef.current, script];
    setScripts((all) => [...all, script]);
    setActiveId(script.id);
  }

  async function saveScript(script: Script, saveAs = false) {
    // Capture the text that is actually written: the user may keep typing while
    // the dialog is open or the write is in progress.
    const source = script.source;
    let path = script.path;
    if (!path || saveAs) {
      const directory = script.path
        ? parentPath(script.path)
        : settings?.libraryPath;
      const defaultPath = directory
        ? joinPath(directory, script.name)
        : script.name;
      const selected = await saveDialog({
        title: "Save script",
        defaultPath,
        filters: SCRIPT_FILTERS,
      });
      if (typeof selected !== "string" || !selected) return;
      path = selected;
    }
    const collision = scriptsRef.current.find(
      (item) => item.id !== script.id && item.path === path,
    );
    if (collision?.running || collision?.controlling) {
      update(script.id, (item) => ({
        ...item,
        error: `${collision.name} is open in a running tab. Stop it before saving over it.`,
      }));
      return;
    }
    if (
      collision?.dirty &&
      !(await ask(
        `${collision.name} has unsaved changes. Saving here replaces it on disk and closes that tab.`,
        { title: "Replace open tab", kind: "warning" },
      ))
    )
      return;
    try {
      const saved = await invoke<ScriptFile>("write_script", {
        path,
        source,
      });
      const apply = (item: Script): Script =>
        item.id === script.id
          ? {
              ...item,
              path: saved.path,
              name: saved.name,
              sample: undefined,
              dirty: item.source !== source,
              error: undefined,
            }
          : item;
      const next = (all: Script[]) =>
        all.filter((item) => item.id !== collision?.id).map(apply);
      scriptsRef.current = next(scriptsRef.current);
      setScripts(next);
      if (collision) {
        cancelFrame(collision.id);
        generation.current.delete(collision.id);
        running.current.delete(collision.id);
        void invoke("close_script", { scriptId: collision.id });
      }
      setRefresh((value) => value + 1);
      setLibraryError(undefined);
    } catch (error) {
      update(script.id, (item) => ({ ...item, error: String(error) }));
    }
  }

  async function persistSettings(next: LibrarySettings) {
    try {
      await invoke("save_library_settings", { settings: next });
      setSettings(next);
      setRefresh((value) => value + 1);
      setLibraryError(undefined);
    } catch (error) {
      setLibraryError(String(error));
    }
  }

  async function changeLibrary() {
    const selected = await openDialog({
      directory: true,
      multiple: false,
      title: "Choose library folder",
    });
    if (typeof selected !== "string" || !settings) return;
    await persistSettings({
      ...settings,
      libraryPath: selected,
      pinnedFolders: settings.pinnedFolders.filter(
        (folder) => folder !== selected,
      ),
    });
  }

  async function addPinnedFolder() {
    const selected = await openDialog({
      directory: true,
      multiple: false,
      title: "Pin a folder",
    });
    if (typeof selected !== "string" || !settings) return;
    if (selected === settings.libraryPath) return;
    await persistSettings({
      ...settings,
      pinnedFolders: [...new Set([...settings.pinnedFolders, selected])],
    });
  }

  async function removePinnedFolder(path: string) {
    if (!settings) return;
    await persistSettings({
      ...settings,
      pinnedFolders: settings.pinnedFolders.filter((folder) => folder !== path),
    });
  }

  const blockingModalOpen =
    connectionsOpen || secretsOpen || rustBuildCacheOpen || Boolean(pendingCrash);
  const conditionLine = conditionTarget?.scriptId === active.id ? conditionTarget.line : undefined;
  const existingBreakpoint = active.breakpoints.find((item) => item.line === conditionLine);
  // A new conditional breakpoint is only a draft until Save: the script and
  // the debugger never see it, so Cancel leaves nothing behind.
  const editingBreakpoint = existingBreakpoint ??
    (conditionLine === undefined ? undefined : { line: conditionLine });
  const modalOpen = blockingModalOpen || newScriptOpen || Boolean(editingBreakpoint);

  // Editor commands read current state instead of their mount-time closure.
  const runActive = useRef(() => {});
  runActive.current = () => {
    if (!modalOpen) void runScript(active);
  };
  const debugOrContinueActive = useRef(() => {});
  debugOrContinueActive.current = () => {
    if (modalOpen) return;
    if (active.debug?.state === "paused") {
      void continueDebug(active);
    } else if (
      supportsDebugging(scriptLanguage(active)) &&
      !active.running &&
      !active.controlling &&
      installProgress === null
    ) {
      void debugScript(active);
    }
  };
  const stepActive = useRef<(action: "over" | "into" | "out") => void>(() => {});
  stepActive.current = (action) => {
    void stepDebug(active, action);
  };
  const isActivePaused = useRef(false);
  isActivePaused.current = active.debug?.state === "paused" && !active.controlling;
  const saveActive = useRef(() => {});
  saveActive.current = () => {
    void saveScript(active);
  };
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void (async () => {
      try {
        const stop = await getCurrentWindow().onCloseRequested(
          async (event) => {
            if (!scriptsRef.current.some((script) => script.dirty)) return;
            const discard = await ask(
              "Some scripts have unsaved changes. Close CodingPad anyway?",
              { title: "Unsaved changes", kind: "warning" },
            );
            if (!discard) event.preventDefault();
          },
        );
        if (cancelled) stop();
        else unlisten = stop;
      } catch {
        // The browser test environment has no Tauri window to hook.
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);
  useEffect(() => {
    const onStepKeyDown = (event: KeyboardEvent) => {
      if (editingBreakpoint && ["F5", "F10", "F11"].includes(event.key)) {
        event.preventDefault();
        event.stopPropagation();
        return;
      }
      if (modalOpen || !isActivePaused.current) return;
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      if ((event.key === "F10" || event.key === "F11") && typingInDebugger(event)) {
        event.preventDefault();
        return;
      }
      if (event.key === "F10" && !event.shiftKey) {
        event.preventDefault();
        event.stopPropagation();
        if (!event.repeat) stepActive.current("over");
      } else if (event.key === "F11" && !event.shiftKey) {
        event.preventDefault();
        event.stopPropagation();
        if (!event.repeat) stepActive.current("into");
      } else if (event.key === "F11" && event.shiftKey) {
        event.preventDefault();
        event.stopPropagation();
        if (!event.repeat) stepActive.current("out");
      }
    };
    window.addEventListener("keydown", onStepKeyDown, true);
    return () => window.removeEventListener("keydown", onStepKeyDown, true);
  }, [editingBreakpoint, modalOpen]);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (editingBreakpoint) return;
      if (
        event.key === "F5" &&
        !event.metaKey &&
        !event.ctrlKey &&
        !event.altKey &&
        !event.shiftKey
      ) {
        if (!modalOpen) {
          event.preventDefault();
          if (!event.repeat && !typingInDebugger(event)) debugOrContinueActive.current();
        }
        return;
      }
      if (!event.metaKey && !event.ctrlKey) return;
      const key = event.key.toLowerCase();
      if (key === "s") {
        event.preventDefault();
        saveActive.current();
      }
      if (event.shiftKey || event.altKey) return;
      if (key === "n") {
        event.preventDefault();
        newScriptAnchor.current = newScriptButton.current;
        setNewScriptSource("topbar");
        setNewScriptOpen(true);
      } else if (key === "b" && !blockingModalOpen) {
        event.preventDefault();
        if (!event.repeat) toggleSidebar();
      } else if (key === "p") {
        event.preventDefault();
        if (!blockingModalOpen && !event.repeat) openFindScripts();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [blockingModalOpen, editingBreakpoint, modalOpen, openFindScripts, toggleSidebar]);

  const packages = language === "python" ? scriptPackages(active.source) : [];
  const otherHeader = activeHeader
    ? headerSummary({
        ...activeHeader,
        settings: Object.fromEntries(
          Object.entries(activeHeader.settings).filter(([key]) => key !== "connection"),
        ),
      })
    : "";
  const attached = connections.find((item) => item.name === connectionName);
  const dumpCount = active.output.filter((output) => output.kind === "dump").length;
  const runState = active.running
    ? "running"
    : active.error || active.status === "Script error"
      ? "failed"
      : "idle";
  const runSuccess =
    !active.running && active.status === "Finished" && !active.error;
  const hasResults = active.output.length > 0 || Boolean(active.error);
  const canCopyResults = hasCopyableResults(active.output, active.error);
  const copyStatus =
    copyFeedback?.scriptId === active.id ? copyFeedback.status : "idle";
  const copyLabel =
    copyStatus === "copied"
      ? "Copied"
      : copyStatus === "failed"
        ? "Copy failed"
        : "Copy";
  const copyTitle =
    copyStatus === "copied"
      ? "Copied results"
      : copyStatus === "failed"
        ? "Could not copy results to the clipboard"
        : "Copy results";
  const diagnostics = intelligenceLabel(intelligence);
  const debugLanguage = supportsDebugging(language) ? language : undefined;
  const debuggable = debugLanguage !== undefined;
  const debugStepDisabled =
    !active.debug ||
    active.debug.state !== "paused" ||
    Boolean(active.debug.continuing) ||
    Boolean(active.controlling);
  const selectedDebugFrame =
    active.debug?.state === "paused"
      ? active.debug.frames.find(
          (frame) => frame.id === active.debug?.selectedFrameId,
        ) ?? null
      : null;
  const debugPause =
    active.debug && !active.debug.continuing && !active.controlling &&
    active.debug.pauseGeneration !== undefined
      ? { scriptId: active.id, generation: active.debug.pauseGeneration }
      : undefined;
  const inspectedLine =
    selectedDebugFrame?.line &&
    selectedDebugFrame.line !== active.debug?.pausedLine
      ? selectedDebugFrame.line
      : null;
  // A run started while a tab closes could outlive the tab.
  const runDisabled =
    !runnable || active.running || active.controlling || closing || installProgress !== null;
  const debugDisabled =
    !debuggable || active.running || active.controlling || closing || installProgress !== null;
  const sidebarToggleLabel = sidebarCollapsed ? "Show sidebar" : "Hide sidebar";

  return (
    <main className={sidebarCollapsed ? "app sidebar-collapsed" : "app"}>
      {pendingCrash && (
        <CrashScreen details={pendingCrash} onDismiss={dismissPendingCrash} />
      )}
      <header className="topbar">
        <div className="brand">
          <span className="brand-mark" aria-hidden="true">
            c.
          </span>
          <strong>CodingPad</strong>
          <button
            ref={sidebarToggle}
            type="button"
            className="sidebar-toggle"
            aria-label={sidebarToggleLabel}
            aria-expanded={!sidebarCollapsed}
            aria-controls={SIDEBAR_ID}
            title={`${sidebarToggleLabel} (Ctrl+B / ⌘B)`}
            onClick={toggleSidebar}
          >
            <PanelLeft size={16} strokeWidth={1.75} aria-hidden="true" />
          </button>
        </div>
        <nav className="tabs" aria-label="Open scripts">
          {scripts.map((script) => {
            const scriptLang = scriptLanguage(script);
            return (
              <div
                className={`tab ${script.id === activeId ? "active" : ""}`}
                key={script.id}
              >
                <button
                  type="button"
                  className="tab-open"
                  aria-current={script.id === activeId ? "page" : undefined}
                  title={script.path}
                  onClick={() => setActiveId(script.id)}
                >
                  <span
                    className={`language-chip lang-${scriptLang}`}
                    aria-hidden="true"
                  >
                    {scriptLanguageDetails(scriptLang)?.chip ?? "Txt"}
                  </span>
                  <span className="tab-name">{script.name}</span>
                  {script.dirty && (
                    <span className="dirty-dot" aria-hidden="true" />
                  )}
                  {script.running && (
                    <span className="tab-running">
                      {script.debug?.state === "paused"
                        ? " · paused"
                        : script.debug
                          ? " · debugging"
                          : " · running"}
                    </span>
                  )}
                </button>
                {scripts.length > 1 && (
                  <button
                    type="button"
                    className="tab-close"
                    aria-label={`Close ${script.name}`}
                    disabled={script.running || script.controlling || closing}
                    onClick={() => void closeScript(script)}
                  >
                    <X size={13} strokeWidth={1.75} aria-hidden="true" />
                  </button>
                )}
              </div>
            );
          })}
          <button
            ref={newScriptButton}
            type="button"
            className={`new-script-button ${newScriptOpen && newScriptSource === "topbar" ? "open" : ""}`}
            aria-label="New script"
            aria-haspopup="dialog"
            aria-expanded={newScriptOpen && newScriptSource === "topbar"}
            title="New script (Ctrl+N)"
            onClick={() => toggleNewScript("topbar", newScriptButton.current)}
          >
            <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
          </button>
        </nav>
        <div className="run-controls">
          <button
            type="button"
            className="control-button reset-button"
            disabled={active.running || active.controlling}
            title="Reset warm kernel and clear cache()"
            onClick={() => void controlScript(active, "reset")}
          >
            <RotateCcw size={15} strokeWidth={1.75} aria-hidden="true" />
            <span>Reset</span>
          </button>
          {active.debug ? (
            <>
              <button
                type="button"
                className={`control-button debug-continue-button ${active.debug.state === "paused" ? "is-paused" : ""}`}
                disabled={debugStepDisabled}
                title="Continue debugging (F5)"
                onClick={() => void continueDebug(active)}
              >
                <Play size={13} strokeWidth={2} fill="currentColor" aria-hidden="true" />
                <span>Continue</span>
                <kbd aria-hidden="true">F5</kbd>
              </button>
              <div
                className="debug-step-group"
                role="group"
                aria-label="Step controls"
              >
                <button
                  type="button"
                  className="control-button debug-step-button"
                  aria-label="Step over"
                  disabled={debugStepDisabled}
                  title="Step over (F10)"
                  onClick={() => void stepDebug(active, "over")}
                >
                  <RedoDot size={14} strokeWidth={1.85} aria-hidden="true" />
                  <kbd aria-hidden="true">F10</kbd>
                </button>
                <button
                  type="button"
                  className="control-button debug-step-button"
                  aria-label="Step into"
                  disabled={debugStepDisabled}
                  title="Step into (F11)"
                  onClick={() => void stepDebug(active, "into")}
                >
                  <ArrowDownToDot size={14} strokeWidth={1.85} aria-hidden="true" />
                  <kbd aria-hidden="true">F11</kbd>
                </button>
                <button
                  type="button"
                  className="control-button debug-step-button"
                  aria-label="Step out"
                  disabled={debugStepDisabled}
                  title="Step out (Shift+F11)"
                  onClick={() => void stepDebug(active, "out")}
                >
                  <ArrowUpFromDot size={14} strokeWidth={1.85} aria-hidden="true" />
                  <kbd aria-hidden="true">⇧F11</kbd>
                </button>
              </div>
            </>
          ) : (
            <button
              type="button"
              className="control-button debug-button"
              disabled={debugDisabled}
              title={
                debuggable
                  ? "Debug script (F5)"
                  : "Debugging is currently available for Python, C#, Rust and TypeScript scripts"
              }
              onClick={() => void debugScript(active)}
            >
              <Bug size={14} strokeWidth={1.85} aria-hidden="true" />
              <span>Debug</span>
              <kbd aria-hidden="true">F5</kbd>
            </button>
          )}
          {active.running ? (
            <button
              type="button"
              className="run-button is-running"
              disabled={active.controlling}
              title="Stop running script"
              onClick={() => void controlScript(active, "stop")}
            >
              <Square size={13} strokeWidth={2} fill="currentColor" aria-hidden="true" />
              <span>Stop</span>
            </button>
          ) : (
            <button
              type="button"
              className="run-button"
              disabled={runDisabled}
              title={
                runnable
                  ? "Run script (Ctrl+Enter)"
                  : "Only Python, C#, TypeScript, Rust and SQL scripts run in this build"
              }
              onClick={() => void runScript(active)}
            >
              <Play size={14} strokeWidth={2} fill="currentColor" aria-hidden="true" />
              <span>Run</span>
              <kbd aria-hidden="true">Ctrl ↵</kbd>
            </button>
          )}
        </div>
      </header>
      <NewScriptMenu
        open={newScriptOpen}
        anchor={newScriptAnchor}
        lastConnection={lastConnection}
        onCreate={addScript}
        onClose={() => setNewScriptOpen(false)}
      />
      {availableUpdate && <UpdateNotice update={availableUpdate} />}
      <div className="main-area">
        <Sidebar
          id={SIDEBAR_ID}
          hidden={sidebarCollapsed}
          settings={settings}
          samples={samples}
          samplesError={samplesError}
          activePath={active.path}
          activeSample={active.sample}
          refresh={refresh}
          findFocusToken={findFocusToken}
          newScriptOpen={newScriptOpen && newScriptSource === "sidebar"}
          onNewScript={(anchor) => toggleNewScript("sidebar", anchor)}
          onOpen={(path) => void openPath(path)}
          onOpenSample={openSample}
          onOpenFile={() => void openFile()}
          onChangeLibrary={() => void changeLibrary()}
          onAddPinned={() => void addPinnedFolder()}
          onRemovePinned={(path) => void removePinnedFolder(path)}
          onFindFocusOrigin={(origin) => {
            if (
              origin !== document.body &&
              origin !== document.documentElement &&
              !origin.closest(".new-script")
            ) {
              findReturnFocus.current = origin;
            }
          }}
          onReturnFocusFromFind={returnFocusFromFind}
          error={libraryError}
          schema={
            <SchemaPanel
              key={connectionName ?? "none"}
              name={connectionName}
              {...schemaState}
              onRefresh={() => setSchemaRevision((value) => value + 1)}
            />
          }
          schemaCount={
            connectionName && schemaState.schema
              ? schemaState.schema.tables.length
              : undefined
          }
          bottom={
            <ConnectionList
              connections={connections}
              secrets={secrets}
              attached={connectionName}
              onManage={() => setConnectionsOpen(true)}
              onSecrets={() => setSecretsOpen(true)}
            />
          }
        />
        <div
          className="workspace"
          ref={workspace}
        >
          <section
            className="editor-pane"
            aria-label={`${languageLabel(language)} editor`}
            style={{ flexBasis: `${effectiveSplit * 100}%` }}
          >
            <div className="pane-bar editor-bar">
              <span
                className="context-item context-lang"
                title={`Language: ${languageLabel(language)}`}
              >
                <b>{languageLabel(language)}</b>
              </span>
              <span className="vsep" aria-hidden="true" />
              <span
                className={`context-item context-pill context-connection ${connectionName ? "attached" : ""}`}
                title={
                  connectionName
                    ? `Attached connection: ${connectionName}`
                    : "No connection attached"
                }
              >
                <Database size={14} strokeWidth={1.75} aria-hidden="true" />
                {connectionName ? (
                  <>
                    <b>{connectionName}</b>
                    {(attached || connectionName === SAMPLE_CONNECTION) && (
                      <span className="context-detail">
                        {attached ? attached.kind : "sample"}
                      </span>
                    )}
                  </>
                ) : (
                  <>
                    <span>Connection:</span>
                    <span className="context-detail">None</span>
                  </>
                )}
              </span>
              {packages.length > 0 && (
                <>
                  <span className="vsep" aria-hidden="true" />
                  <span
                    className="context-item context-pill context-secondary"
                    title={packages.join(", ")}
                  >
                    <Package size={14} strokeWidth={1.75} aria-hidden="true" />
                    <span>Packages</span>
                    <b>{packages.join(", ")}</b>
                  </span>
                </>
              )}
              {otherHeader && (
                <>
                  <span className="vsep" aria-hidden="true" />
                  <span
                    className="context-item context-pill context-secondary"
                    title={activeHeader?.line}
                  >
                    <FileText size={14} strokeWidth={1.75} aria-hidden="true" />
                    <span>Header</span>
                    <b>{otherHeader}</b>
                  </span>
                </>
              )}
              {active.debug && (
                <>
                  <span className="vsep" aria-hidden="true" />
                  <span
                    className={`context-item context-pill debug-state-pill ${active.debug.state === "paused" ? "is-paused" : ""}`}
                    role="status"
                  >
                    <Bug size={13} strokeWidth={1.85} aria-hidden="true" />
                    <b>
                      {active.debug.state === "paused"
                        ? active.debug.pauseReason === "breakpointConditionError"
                          ? "Paused · Breakpoint condition error"
                          : active.debug.pausedLine
                            ? `Paused on line ${active.debug.pausedLine}`
                            : "Paused"
                        : "Debugging…"}
                    </b>
                  </span>
                </>
              )}
              <div className="context-actions">
                {debugLanguage && breaksOnExceptions(debugLanguage) && !active.debug && (
                  <ExceptionsMenu
                    key={active.id}
                    language={debugLanguage}
                    selected={active.exceptionBreaks ?? []}
                    onChange={(selected) => updateExceptionBreaks(active.id, selected)}
                  />
                )}
                {language === "rust" && (
                  <button
                    type="button"
                    className="pane-action"
                    onClick={() => setRustBuildCacheOpen(true)}
                  >
                    <HardDrive size={14} strokeWidth={1.75} aria-hidden="true" />
                    <span>Build cache…</span>
                  </button>
                )}
                <button
                  type="button"
                  className="pane-action"
                  aria-label="Save"
                  title="Save script (Ctrl+S)"
                  onClick={() => void saveScript(active)}
                >
                  <Save size={14} strokeWidth={1.75} aria-hidden="true" />
                  <span>Save</span>
                </button>
                <button
                  type="button"
                  className="pane-action"
                  aria-label="Save as"
                  onClick={() => void saveScript(active, true)}
                >
                  <span>Save as…</span>
                </button>
              </div>
            </div>
            <div
              className={`editor-body ${active.debug ? "has-debug-panel" : ""}`}
              style={
                { "--debug-panel-width": `${effectiveDebugWidth}px` } as CSSProperties
              }
            >
              <div className="editor">
                <CodeEditor
                  key={`${active.id}:${language}`}
                  id={active.id}
                  language={language}
                  path={active.path}
                  compileDiagnostics={compileDiagnostics}
                  breakpoints={active.breakpoints}
                  pausedLine={active.debug?.pausedLine ?? null}
                  inspectedLine={inspectedLine}
                  inspection={active.debug ? frameInspection(active.debug, debugPause) : undefined}
                  toolchainVersion={toolchainVersion}
                  sqlSchema={schemaState.schema}
                  dataRevision={schemaRevision}
                  source={active.source}
                  onDiagnostics={setIntelligence}
                  onCursor={(line, column) => setCursor({ line, column })}
                  onChange={(source) =>
                    update(active.id, (script) => ({
                      ...script,
                      source,
                      dirty: true,
                    }))
                  }
                  onRun={() => runActive.current()}
                  onDebug={() => debugOrContinueActive.current()}
                  onToggleBreakpoint={(line) => {
                    if (!modalOpen) updateBreakpoints(active.id, (list) => toggleBreakpointLine(list, line));
                  }}
                  onEditBreakpoint={(line) => {
                    if (!modalOpen) setConditionTarget({ scriptId: active.id, line });
                  }}
                  onMount={(instance) => {
                    editor.current = instance;
                  }}
                />
              </div>
              {active.debug && (
                <div
                  className="splitter debug-splitter"
                  role="separator"
                  aria-orientation="vertical"
                  aria-label="Resize editor and debug panel"
                  aria-valuemin={debugBounds.min}
                  aria-valuemax={debugBounds.max}
                  aria-valuenow={effectiveDebugWidth}
                  tabIndex={0}
                  onPointerDown={startDebugResize}
                  onDoubleClick={() => chooseDebugWidth(DEFAULT_DEBUG_WIDTH)}
                  onKeyDown={(event) => {
                    const next = {
                      ArrowLeft: effectiveDebugWidth + DEBUG_WIDTH_STEP,
                      ArrowRight: effectiveDebugWidth - DEBUG_WIDTH_STEP,
                      Home: debugBounds.min,
                      End: debugBounds.max,
                    }[event.key];
                    if (next === undefined) return;
                    event.preventDefault();
                    resizeDebugTo(next);
                  }}
                />
              )}
              {active.debug && (
                <DebugSidePanel
                  // What is typed in the panel belongs to the tab.
                  key={active.id}
                  state={active.debug.state}
                  pausedLine={active.debug.pausedLine}
                  pauseReason={active.debug.pauseReason}
                  exception={active.debug.exception}
                  exceptionBreaks={active.exceptionBreaks}
                  onExceptionBreaks={(selected) => updateExceptionBreaks(active.id, selected)}
                  watches={active.watches}
                  onWatches={(watches) => update(active.id, (item) => ({ ...item, watches }))}
                  frames={active.debug.frames}
                  allFrames={active.debug.allFrames}
                  selectedFrameId={active.debug.selectedFrameId}
                  inspection={debugPause}
                  language={debugLanguage}
                  onSelectFrame={(frame) => selectDebugFrame(active, frame)}
                />
              )}
            </div>
          </section>
          <div
            className="splitter"
            role="separator"
            aria-orientation="horizontal"
            aria-label="Resize editor and results"
            aria-valuemin={ariaSplitMin}
            aria-valuemax={ariaSplitMax}
            aria-valuenow={ariaSplitNow}
            tabIndex={0}
            onPointerDown={startResize}
            onDoubleClick={() => resizeTo(DEFAULT_SPLIT)}
            onKeyDown={(event) => {
              if (event.key === "ArrowUp" || event.key === "ArrowDown") {
                event.preventDefault();
                resizeTo(
                  effectiveSplit + (event.key === "ArrowUp" ? -0.05 : 0.05),
                );
              }
            }}
          />
          <section className="results-pane" aria-label="Results">
            <div className="pane-bar results-heading">
              <h2>Results</h2>
              <div className="results-summary">
                <span
                  className={`run-status ${runState}`}
                  role="status"
                  title={active.status}
                >
                  {active.status}
                </span>
                {!active.running && active.elapsed !== undefined && (
                  <span
                    className={`results-elapsed ${runSuccess ? "success" : ""}`}
                    title={formatElapsed(active.elapsed)}
                  >
                    {runSuccess && (
                      <CircleCheck size={14} strokeWidth={1.85} aria-hidden="true" />
                    )}
                    <span>{formatElapsed(active.elapsed)}</span>
                  </span>
                )}
                {!active.running && dumpCount > 0 && (
                  <span
                    className="results-meta"
                    title={plural(dumpCount, "value")}
                  >
                    {plural(dumpCount, "value")}
                  </span>
                )}
              </div>
              <div className="results-actions">
                <button
                  type="button"
                  className={`results-action ${
                    copyStatus === "copied"
                      ? "is-copied"
                      : copyStatus === "failed"
                        ? "is-error"
                        : ""
                  }`}
                  disabled={!canCopyResults}
                  aria-label={copyLabel}
                  title={copyTitle}
                  onClick={() => void copyResults(active)}
                >
                  {copyStatus === "copied" ? (
                    <Check size={14} strokeWidth={2} aria-hidden="true" />
                  ) : copyStatus === "failed" ? (
                    <CircleAlert size={14} strokeWidth={1.85} aria-hidden="true" />
                  ) : (
                    <Copy size={14} strokeWidth={1.75} aria-hidden="true" />
                  )}
                  <span className="results-action-label">{copyLabel}</span>
                </button>
                <button
                  type="button"
                  className="results-action"
                  disabled={!hasResults}
                  aria-label="Clear"
                  title="Clear results"
                  onClick={() => clearResults(active)}
                >
                  <Eraser size={14} strokeWidth={1.75} aria-hidden="true" />
                  <span className="results-action-label">Clear</span>
                </button>
              </div>
            </div>
            <div className="results" aria-busy={active.running || installProgress !== null}>
              {installProgress && <p role="status">{installProgress}</p>}
              {active.missingToolchain && (
                <div className="tool-install">
                  <p>{TOOLCHAIN_INSTALL[active.missingToolchain].description}</p>
                  <button
                    className="control-button"
                    disabled={installProgress !== null || active.running}
                    onClick={() =>
                      void installToolchainAndRun(
                        active,
                        active.missingToolchain!,
                      )
                    }
                  >
                    {installProgress
                      ? `Installing ${TOOLCHAIN_INSTALL[active.missingToolchain].name}…`
                      : `Install ${TOOLCHAIN_INSTALL[active.missingToolchain].name} and run`}
                  </button>
                </div>
              )}
              {active.error && (
                <div className="error" role="alert">
                  {active.error}
                </div>
              )}
              {active.output.length === 0 && !active.error && (
                <div className="empty">
                  {active.running
                    ? "Waiting for output…"
                    : "Run your script with Ctrl+Enter to see printed output and values here."}
                </div>
              )}
              {active.output.map((output) => (
                <ResultItem
                  key={`${active.id}:${active.version}:${output.id}`}
                  origin={output.origin}
                >
                  {output.kind === "stream" ? (
                    <pre className={`stream ${output.stream}`}>{output.text}</pre>
                  ) : (
                    <div className="dump">
                      <DumpTree
                        node={output.node}
                        updates={active.updates}
                        tablePages={active.tablePages}
                        onTablePageLoaded={(
                          handle,
                          pageOffset,
                          rows,
                          total,
                          totalKnown,
                        ) =>
                          recordTablePage(
                            active.id,
                            active.version,
                            handle,
                            pageOffset,
                            rows,
                            total,
                            totalKnown,
                          )
                        }
                        expand={expandNode}
                        exportTable={exportTable}
                        onOpenLine={openLine}
                      />
                    </div>
                  )}
                </ResultItem>
              ))}
            </div>
          </section>
        </div>
      </div>
      {editingBreakpoint && (
        <BreakpointConditionEditor
          key={`${active.id}:${editingBreakpoint.line}`}
          breakpoint={editingBreakpoint}
          language={debugLanguage}
          onClose={closeConditionEditor}
          onSave={(expression) => {
            const revision = ++breakpointRevision.current;
            updateBreakpoints(active.id, (list) => putBreakpoint(list, {
              line: editingBreakpoint.line,
              condition: expression.trim() || undefined,
              revision,
            }));
            closeConditionEditor();
          }}
          onRemove={existingBreakpoint && (() => {
            updateBreakpoints(active.id, (list) => toggleBreakpointLine(list, existingBreakpoint.line));
            closeConditionEditor();
          })}
        />
      )}
      <ConnectionsDialog
        open={connectionsOpen}
        onClose={() => {
          setConnectionsOpen(false);
          setSchemaRevision((value) => value + 1);
          setConnectionsRevision((value) => value + 1);
        }}
      />
      <SecretsDialog
        open={secretsOpen}
        onClose={() => {
          setSecretsOpen(false);
          setSecretsRevision((value) => value + 1);
        }}
      />
      {rustBuildCacheOpen && <RustBuildCacheDialog onClose={() => setRustBuildCacheOpen(false)} />}
      <footer className="statusbar">
        {(active.path || active.dirty) && (
          <span className="status-group status-save">
            {!active.dirty && (
              <Check size={13} strokeWidth={1.75} aria-hidden="true" />
            )}
            <span>{active.dirty ? "Unsaved changes" : "Saved"}</span>
          </span>
        )}
        <span className="save-state" title={active.path}>
          {active.path
            ? active.path
            : active.sample
              ? `${active.name} · Sample copy · Not saved to the library`
              : `${active.name} · Not saved to the library`}
        </span>
        <span className="statusbar-right">
          <span
            className={`status-group intelligence ${
              intelligence.message
                ? ""
                : intelligence.errors
                  ? "error"
                  : intelligence.warnings
                    ? "warning"
                    : "ok"
            }`}
            role="status"
            aria-live="polite"
            title={diagnostics}
          >
            {!intelligence.message &&
              (intelligence.errors ? (
                <CircleAlert size={13} strokeWidth={1.75} aria-hidden="true" />
              ) : intelligence.warnings ? (
                <TriangleAlert size={13} strokeWidth={1.75} aria-hidden="true" />
              ) : (
                <CircleCheck size={13} strokeWidth={1.75} aria-hidden="true" />
              ))}
            <span>{diagnostics}</span>
          </span>
          <span className="vsep" aria-hidden="true" />
          <span className="status-cursor">
            Ln {cursor.line}, Col {cursor.column}
          </span>
        </span>
      </footer>
    </main>
  );
}
