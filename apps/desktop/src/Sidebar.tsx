import {
  useEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import {
  ChevronDown,
  ChevronRight,
  Ellipsis,
  Folder,
  FolderOpen,
  Lock,
  Plus,
  Search,
  Table2,
  X,
} from "lucide-react";
import { invoke } from "@tauri-apps/api/core";
import type { Connection } from "./ConnectionsDialog";
import { SAMPLE_CONNECTION } from "./NewScriptMenu";
import type { SecretEntry } from "./SecretsDialog";
import {
  baseName,
  type FindScriptsResult,
  type FolderEntry,
  type LibrarySettings,
  type ScriptMatch,
} from "./library";
import { groupSamples, type Sample } from "./samples";
import { scriptLanguage, scriptLanguageDetails } from "./scriptLanguages";

export type SidebarTab = "explorer" | "schema";

type SidebarProps = {
  id: string;
  hidden: boolean;
  settings: LibrarySettings | null;
  samples: Sample[];
  samplesError?: string;
  activePath?: string;
  activeSample?: string;
  refresh: number;
  findFocusToken?: number;
  newScriptOpen?: boolean;
  onNewScript?: (anchor: HTMLElement | null) => void;
  onOpen: (path: string) => void;
  onOpenSample: (sample: Sample) => void;
  onOpenFile: () => void;
  onChangeLibrary: () => void;
  onAddPinned: () => void;
  onRemovePinned: (path: string) => void;
  onFindFocusOrigin?: (element: HTMLElement) => void;
  onReturnFocusFromFind?: () => void;
  error?: string;
  /** Schema panel rendered behind the Schema tab. */
  schema?: ReactNode;
  /** Table count badge for the Schema tab when a connection is attached. */
  schemaCount?: number;
  /** Pinned to the bottom of the sidebar. */
  bottom?: ReactNode;
};

type Loaded = { entries?: FolderEntry[]; error?: string };

type FindState = {
  query: string;
  matches: ScriptMatch[];
  truncated: boolean;
  stoppedEarly: boolean;
  warnings: string[];
  error?: string;
};

const EMPTY_FIND_STATE: FindState = {
  query: "",
  matches: [],
  truncated: false,
  stoppedEarly: false,
  warnings: [],
};

const FIND_DEBOUNCE_MS = 60;
const FIND_LISTBOX_ID = "find-scripts-listbox";
let nextFindRequestSeq = 0;

function isMacPlatform(): boolean {
  if (typeof navigator === "undefined") return false;
  return /mac|iphone|ipad/i.test(navigator.platform || navigator.userAgent || "");
}

function LanguageChip({ path, name }: { path?: string; name: string }) {
  const lang = scriptLanguage({ path, name });
  const chip = scriptLanguageDetails(lang)?.chip ?? "Txt";
  return (
    <span className={`language-chip lang-${lang}`} aria-hidden="true">
      {chip}
    </span>
  );
}

function FolderTree({
  path,
  activePath,
  refresh,
  onOpen,
}: {
  path: string;
  activePath?: string;
  refresh: number;
  onOpen: (path: string) => void;
}) {
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const previousPath = useRef(path);
  useEffect(() => {
    let cancelled = false;
    // Keep the tree (and its expanded folders) on screen while refreshing, so
    // opening or saving a file does not collapse the branch that holds it.
    if (previousPath.current !== path) {
      previousPath.current = path;
      setLoaded(null);
    }
    invoke<FolderEntry[]>("list_folder", { path })
      .then((entries) => {
        if (!cancelled) setLoaded({ entries });
      })
      .catch((error) => {
        // Keep the previous entries visible, but say why they may be stale.
        if (!cancelled)
          setLoaded((current) => ({
            ...current,
            error: String(error),
          }));
      });
    return () => {
      cancelled = true;
    };
  }, [path, refresh]);

  if (!loaded) return <div className="tree-status">Loading…</div>;
  return (
    <>
      {loaded.error && <div className="tree-error">{loaded.error}</div>}
      {!loaded.entries ? null : loaded.entries.length === 0 ? (
        <div className="tree-status">No files yet</div>
      ) : (
        <ul className="tree">
          {loaded.entries.map((entry) =>
            entry.isDir ? (
              <FolderBranch
                key={entry.path}
                entry={entry}
                activePath={activePath}
                refresh={refresh}
                onOpen={onOpen}
              />
            ) : (
              <li key={entry.path}>
                <button
                  type="button"
                  className={`tree-file ${entry.path === activePath ? "active" : ""}`}
                  aria-current={entry.path === activePath ? "page" : undefined}
                  title={entry.path}
                  onClick={() => onOpen(entry.path)}
                >
                  <LanguageChip path={entry.path} name={entry.name} />
                  <span className="tree-file-name">{entry.name}</span>
                </button>
              </li>
            ),
          )}
        </ul>
      )}
    </>
  );
}

function FolderBranch({
  entry,
  activePath,
  refresh,
  onOpen,
}: {
  entry: FolderEntry;
  activePath?: string;
  refresh: number;
  onOpen: (path: string) => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <li>
      <button
        type="button"
        className="tree-folder"
        aria-expanded={open}
        title={entry.path}
        onClick={() => setOpen((current) => !current)}
      >
        <span className="tree-caret" aria-hidden="true">
          {open ? (
            <ChevronDown size={13} strokeWidth={1.75} />
          ) : (
            <ChevronRight size={13} strokeWidth={1.75} />
          )}
        </span>
        <Folder size={14} strokeWidth={1.75} className="tree-folder-icon" aria-hidden="true" />
        <span className="tree-file-name">{entry.name}</span>
      </button>
      {open && (
        <div className="tree-children">
          <FolderTree
            path={entry.path}
            activePath={activePath}
            refresh={refresh}
            onOpen={onOpen}
          />
        </div>
      )}
    </li>
  );
}

function SampleGroup({
  language,
  label,
  samples,
  activeSample,
  defaultOpen,
  onOpen,
}: {
  language: string;
  label: string;
  samples: Sample[];
  activeSample?: string;
  defaultOpen: boolean;
  onOpen: (sample: Sample) => void;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const chip = scriptLanguageDetails(language)?.chip ?? "Txt";
  return (
    <div className="sample-group">
      <button
        type="button"
        className="sample-heading"
        aria-expanded={open}
        onClick={() => setOpen((current) => !current)}
      >
        <span className="tree-caret" aria-hidden="true">
          {open ? (
            <ChevronDown size={13} strokeWidth={1.75} />
          ) : (
            <ChevronRight size={13} strokeWidth={1.75} />
          )}
        </span>
        <span className={`language-chip lang-${language}`} aria-hidden="true">
          {chip}
        </span>
        <span className="tree-file-name">{label}</span>
        <span className="sample-count">{samples.length}</span>
      </button>
      {open && (
        <ul className="tree">
          {samples.map((sample) => (
            <li key={sample.id}>
              <button
                type="button"
                className={`tree-file sample-item ${sample.id === activeSample ? "active" : ""}`}
                aria-current={sample.id === activeSample ? "page" : undefined}
                title={`${sample.title} · ${sample.name}`}
                onClick={() => onOpen(sample)}
              >
                <span className="tree-file-name">{sample.title}</span>
                <span className="sample-file">{sample.name}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function Sidebar({
  id,
  hidden,
  settings,
  samples,
  samplesError,
  activePath,
  activeSample,
  refresh,
  findFocusToken = 0,
  newScriptOpen = false,
  onNewScript,
  onOpen,
  onOpenSample,
  onOpenFile,
  onChangeLibrary,
  onAddPinned,
  onRemovePinned,
  onFindFocusOrigin,
  onReturnFocusFromFind,
  error,
  schema,
  schemaCount,
  bottom,
}: SidebarProps) {
  const [tab, setTab] = useState<SidebarTab>("explorer");
  const [samplesOpen, setSamplesOpen] = useState(false);
  const [findQuery, setFindQuery] = useState("");
  const [findState, setFindState] = useState<FindState>(EMPTY_FIND_STATE);
  const [findSearching, setFindSearching] = useState(false);
  const [activeMatch, setActiveMatch] = useState(0);

  const explorerTabRef = useRef<HTMLButtonElement>(null);
  const schemaTabRef = useRef<HTMLButtonElement>(null);
  const newScriptBtnRef = useRef<HTMLButtonElement>(null);
  const findBoxRef = useRef<HTMLDivElement>(null);
  const findInputRef = useRef<HTMLInputElement>(null);
  const optionRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const searchSeq = useRef(0);
  const lastFindToken = useRef(findFocusToken);
  const pendingFindFocus = useRef(false);
  const shortcutLabel = isMacPlatform() ? "⌘P" : "Ctrl P";

  const trimmedQuery = findQuery.trim();
  const hasCurrentResults =
    Boolean(trimmedQuery) && !findSearching && findState.query === trimmedQuery;
  const visibleMatches = hasCurrentResults ? findState.matches : [];
  const visibleWarnings = hasCurrentResults ? findState.warnings : [];
  const visibleError = hasCurrentResults ? findState.error : undefined;
  const visibleTruncated = hasCurrentResults && findState.truncated;
  const visibleStoppedEarly = hasCurrentResults && findState.stoppedEarly;
  const clampedActiveMatch =
    visibleMatches.length > 0
      ? Math.min(activeMatch, visibleMatches.length - 1)
      : 0;
  const listboxOpen = visibleMatches.length > 0;
  const activeDescendant = listboxOpen
    ? `find-match-${clampedActiveMatch}`
    : undefined;

  // Focus Find scripts when triggered via Ctrl+P / Cmd+P from anywhere in the app.
  useEffect(() => {
    if (findFocusToken === lastFindToken.current) return;
    lastFindToken.current = findFocusToken;
    pendingFindFocus.current = true;
    setTab("explorer");
  }, [findFocusToken]);

  useEffect(() => {
    if (!pendingFindFocus.current || hidden || tab !== "explorer") return;
    pendingFindFocus.current = false;
    const input = findInputRef.current;
    if (input) {
      input.focus();
      input.select();
    }
  }, [findFocusToken, hidden, tab]);

  useEffect(() => {
    const requestId = ++nextFindRequestSeq;
    searchSeq.current = requestId;
    if (!trimmedQuery) {
      setFindState(EMPTY_FIND_STATE);
      setFindSearching(false);
      setActiveMatch(0);
      return;
    }
    if (!settings) {
      setFindState({
        ...EMPTY_FIND_STATE,
        query: trimmedQuery,
        error,
      });
      setFindSearching(!error);
      setActiveMatch(0);
      return;
    }
    // Invalidate previous query's results immediately so Enter or clicks cannot
    // open a stale script while a newer query is still pending.
    setFindState(EMPTY_FIND_STATE);
    setActiveMatch(0);
    setFindSearching(true);
    const timer = window.setTimeout(() => {
      invoke<FindScriptsResult>("find_scripts", {
        query: trimmedQuery,
        requestSeq: requestId,
      })
        .then((result) => {
          if (searchSeq.current !== requestId) return;
          if (result?.aborted) {
            setFindState({
              ...EMPTY_FIND_STATE,
              query: trimmedQuery,
              error: "Search was interrupted. Try again.",
            });
            setActiveMatch(0);
            setFindSearching(false);
            return;
          }
          const matches = Array.isArray(result?.matches) ? result.matches : [];
          const warnings = Array.isArray(result?.warnings) ? result.warnings : [];
          setFindState({
            query: trimmedQuery,
            matches,
            truncated: Boolean(result?.truncated),
            stoppedEarly: Boolean(result?.stoppedEarly),
            warnings,
          });
          setActiveMatch(0);
          setFindSearching(false);
        })
        .catch((failure) => {
          if (searchSeq.current !== requestId) return;
          setFindState({
            ...EMPTY_FIND_STATE,
            query: trimmedQuery,
            error: String(failure),
          });
          setActiveMatch(0);
          setFindSearching(false);
        });
    }, FIND_DEBOUNCE_MS);
    return () => {
      window.clearTimeout(timer);
    };
  }, [trimmedQuery, settings, refresh, error]);

  useEffect(() => {
    optionRefs.current.length = visibleMatches.length;
    if (!listboxOpen) return;
    optionRefs.current[clampedActiveMatch]?.scrollIntoView?.({ block: "nearest" });
  }, [listboxOpen, clampedActiveMatch, visibleMatches]);

  function clearFind(returnFocus: boolean) {
    searchSeq.current = ++nextFindRequestSeq;
    setFindQuery("");
    setFindState(EMPTY_FIND_STATE);
    setFindSearching(false);
    setActiveMatch(0);
    if (returnFocus) {
      if (onReturnFocusFromFind) {
        onReturnFocusFromFind();
      } else {
        findInputRef.current?.blur();
      }
    }
  }

  function onTabKeyDown(event: ReactKeyboardEvent<HTMLDivElement>) {
    let next: SidebarTab | null = null;
    if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
      next = tab === "explorer" ? "schema" : "explorer";
    } else if (event.key === "Home") {
      next = "explorer";
    } else if (event.key === "End") {
      next = "schema";
    }
    if (!next) return;
    event.preventDefault();
    setTab(next);
    (next === "explorer" ? explorerTabRef : schemaTabRef).current?.focus();
  }

  function onFindKeyDown(event: ReactKeyboardEvent<HTMLElement>) {
    if (event.key === "Escape") {
      event.preventDefault();
      clearFind(true);
      return;
    }
    if (!hasCurrentResults || visibleMatches.length === 0) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setActiveMatch((current) => (current + 1) % visibleMatches.length);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setActiveMatch(
        (current) => (current - 1 + visibleMatches.length) % visibleMatches.length,
      );
    } else if (event.key === "Enter") {
      event.preventDefault();
      const match = visibleMatches[clampedActiveMatch] ?? visibleMatches[0];
      if (match) onOpen(match.path);
    }
  }

  const samplesExpanded = samplesOpen || Boolean(samplesError);

  return (
    <aside id={id} className="sidebar" aria-label="Library" hidden={hidden}>
      <div className="sidebar-mode">
        <div
          className="segmented"
          role="tablist"
          aria-label="Sidebar view"
          onKeyDown={onTabKeyDown}
        >
          <button
            ref={explorerTabRef}
            type="button"
            id="sidebar-tab-explorer"
            role="tab"
            className={`seg-btn ${tab === "explorer" ? "active" : ""}`}
            aria-selected={tab === "explorer"}
            aria-controls="sidebar-panel-explorer"
            tabIndex={tab === "explorer" ? 0 : -1}
            onClick={() => setTab("explorer")}
          >
            <Folder size={13.5} strokeWidth={1.75} aria-hidden="true" />
            <span>Explorer</span>
          </button>
          <button
            ref={schemaTabRef}
            type="button"
            id="sidebar-tab-schema"
            role="tab"
            className={`seg-btn ${tab === "schema" ? "active" : ""}`}
            aria-selected={tab === "schema"}
            aria-controls="sidebar-panel-schema"
            tabIndex={tab === "schema" ? 0 : -1}
            onClick={() => setTab("schema")}
          >
            <Table2 size={13.5} strokeWidth={1.75} aria-hidden="true" />
            <span>Schema</span>
            {schemaCount !== undefined && (
              <span className="seg-badge" aria-hidden="true">
                {schemaCount}
              </span>
            )}
          </button>
        </div>
      </div>

      <div className="sidebar-scroll">
        <div
          id="sidebar-panel-explorer"
          role="tabpanel"
          aria-labelledby="sidebar-tab-explorer"
          className="explorer-view"
          hidden={tab !== "explorer"}
        >
          <div className="sidebar-actions">
            {onNewScript && (
              <button
                ref={newScriptBtnRef}
                type="button"
                className="btn-new"
                aria-haspopup="dialog"
                aria-expanded={newScriptOpen}
                title="New script (Ctrl+N)"
                onClick={() => onNewScript(newScriptBtnRef.current)}
              >
                <Plus size={15} strokeWidth={1.9} aria-hidden="true" />
                <span>New script</span>
              </button>
            )}
            <div className="sidebar-search" ref={findBoxRef}>
              <Search size={14} strokeWidth={1.75} aria-hidden="true" />
              <input
                ref={findInputRef}
                type="search"
                role="combobox"
                aria-label="Find scripts"
                aria-autocomplete="list"
                aria-expanded={listboxOpen}
                aria-controls={FIND_LISTBOX_ID}
                aria-activedescendant={activeDescendant}
                placeholder="Find scripts"
                value={findQuery}
                onFocus={(event) => {
                  const origin = event.relatedTarget;
                  if (
                    origin instanceof HTMLElement &&
                    origin !== document.body &&
                    origin !== document.documentElement &&
                    !findBoxRef.current?.contains(origin) &&
                    !origin.closest(".find-section") &&
                    !origin.closest(".new-script")
                  ) {
                    onFindFocusOrigin?.(origin);
                  }
                }}
                onChange={(event) => setFindQuery(event.target.value)}
                onKeyDown={onFindKeyDown}
              />
              {findQuery ? (
                <button
                  type="button"
                  className="search-clear"
                  aria-label="Clear search"
                  title="Clear search (Esc)"
                  onClick={() => {
                    clearFind(false);
                    findInputRef.current?.focus();
                  }}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") {
                      event.preventDefault();
                      clearFind(true);
                    }
                  }}
                >
                  <X size={13} strokeWidth={1.85} aria-hidden="true" />
                </button>
              ) : (
                <kbd className="search-kbd" aria-hidden="true">
                  {shortcutLabel}
                </kbd>
              )}
            </div>
          </div>

          {error && <div className="sidebar-error">{error}</div>}

          {trimmedQuery ? (
            <section
              className="sidebar-section find-section"
              aria-label="Search results"
              onKeyDown={(event) => {
                if (event.key === "Escape") {
                  event.preventDefault();
                  clearFind(true);
                }
              }}
            >
              {visibleWarnings.map((warning) => (
                <div key={warning} className="tree-warning" role="status">
                  {warning}
                </div>
              ))}
              {visibleError ? (
                <div className="tree-error" role="alert">
                  {visibleError}
                </div>
              ) : findSearching || !hasCurrentResults ? (
                <div className="tree-status" role="status">
                  Searching…
                </div>
              ) : visibleMatches.length === 0 ? (
                <div className="tree-status" role="status">
                  {visibleStoppedEarly
                    ? "Search stopped early. No scripts match."
                    : "No scripts match"}
                </div>
              ) : (
                <>
                  <ul
                    id={FIND_LISTBOX_ID}
                    className="find-results"
                    role="listbox"
                    aria-label="Matching scripts"
                  >
                    {visibleMatches.map((match, index) => (
                      <li key={match.path} role="presentation">
                        <button
                          ref={(element) => {
                            optionRefs.current[index] = element;
                          }}
                          id={`find-match-${index}`}
                          type="button"
                          role="option"
                          aria-selected={index === clampedActiveMatch}
                          tabIndex={-1}
                          className={`find-result ${index === clampedActiveMatch ? "active" : ""}`}
                          title={match.path}
                          onMouseEnter={() => setActiveMatch(index)}
                          onClick={() => onOpen(match.path)}
                          onKeyDown={onFindKeyDown}
                        >
                          <LanguageChip path={match.path} name={match.name} />
                          <span className="find-result-text">
                            <span className="find-result-name">{match.name}</span>
                            <span className="find-result-folder">{match.folder}</span>
                          </span>
                        </button>
                      </li>
                    ))}
                  </ul>
                  {visibleStoppedEarly ? (
                    <div className="tree-status" role="status">
                      Search stopped early. Showing first {visibleMatches.length} matches.
                    </div>
                  ) : visibleTruncated ? (
                    <div className="tree-status" role="status">
                      Showing first {visibleMatches.length} matches.
                    </div>
                  ) : null}
                </>
              )}
            </section>
          ) : (
            <>
              {!settings ? (
                <div className="tree-status">Loading library…</div>
              ) : (
                <>
                  <section className="sidebar-section">
                    <h2>
                      <span>Library</span>
                      <span className="section-actions">
                        <button
                          type="button"
                          className="sec-icon"
                          aria-label="Open file…"
                          title="Open file…"
                          onClick={onOpenFile}
                        >
                          <FolderOpen size={14} strokeWidth={1.75} aria-hidden="true" />
                        </button>
                        <button
                          type="button"
                          className="sec-icon"
                          aria-label="Change library folder"
                          title="Change library folder…"
                          onClick={onChangeLibrary}
                        >
                          <Ellipsis size={14} strokeWidth={1.75} aria-hidden="true" />
                        </button>
                      </span>
                    </h2>
                    <div className="folder-label" title={settings.libraryPath}>
                      {baseName(settings.libraryPath) || settings.libraryPath}
                    </div>
                    <FolderTree
                      path={settings.libraryPath}
                      activePath={activePath}
                      refresh={refresh}
                      onOpen={onOpen}
                    />
                  </section>
                  <section className="sidebar-section">
                    <h2>
                      <span>Pinned folders</span>
                      <button
                        type="button"
                        className="sec-icon"
                        aria-label="Pin folder"
                        title="Pin folder"
                        onClick={onAddPinned}
                      >
                        <Plus size={14} strokeWidth={1.75} aria-hidden="true" />
                      </button>
                    </h2>
                    {settings.pinnedFolders.length === 0 && (
                      <div className="tree-status">No pinned folders</div>
                    )}
                    {settings.pinnedFolders.map((path) => {
                      const label = baseName(path) || path;
                      return (
                        <div className="pinned-folder" key={path}>
                          <div className="folder-label pinned-folder-head" title={path}>
                            <Folder size={13.5} strokeWidth={1.75} className="tree-folder-icon" aria-hidden="true" />
                            <span>{label}</span>
                            <button
                              type="button"
                              className="sec-icon"
                              aria-label={`Unpin ${label}`}
                              title={`Unpin ${label}`}
                              onClick={() => onRemovePinned(path)}
                            >
                              <X size={13} strokeWidth={1.75} aria-hidden="true" />
                            </button>
                          </div>
                          <FolderTree
                            path={path}
                            activePath={activePath}
                            refresh={refresh}
                            onOpen={onOpen}
                          />
                        </div>
                      );
                    })}
                  </section>
                </>
              )}
              {(samples.length > 0 || samplesError) && (
                <section className="sidebar-section samples-section">
                  <h2 className="samples-heading">
                    <button
                      type="button"
                      className="samples-toggle"
                      aria-expanded={samplesExpanded}
                      onClick={() => setSamplesOpen((open) => !open)}
                    >
                      <span className="tree-caret" aria-hidden="true">
                        {samplesExpanded ? (
                          <ChevronDown size={14} strokeWidth={1.75} />
                        ) : (
                          <ChevronRight size={14} strokeWidth={1.75} />
                        )}
                      </span>
                      <span>Samples</span>
                      {samples.length > 0 && (
                        <span className="samples-count" aria-hidden="true">
                          {samples.length}
                        </span>
                      )}
                    </button>
                  </h2>
                  {samplesError && (
                    <div className="tree-error" role="alert">
                      {samplesError}
                    </div>
                  )}
                  {samplesOpen && !samplesError && (
                    <div className="samples-body">
                      <div className="tree-status">
                        Opening one makes an unsaved copy.
                      </div>
                      {groupSamples(samples).map((group) => (
                        <SampleGroup
                          key={group.language}
                          language={group.language}
                          label={group.label}
                          samples={group.samples}
                          activeSample={activeSample}
                          defaultOpen={group.language === "python"}
                          onOpen={onOpenSample}
                        />
                      ))}
                    </div>
                  )}
                </section>
              )}
            </>
          )}
        </div>

        <div
          id="sidebar-panel-schema"
          role="tabpanel"
          aria-labelledby="sidebar-tab-schema"
          className="schema-view"
          hidden={tab !== "schema"}
        >
          {schema}
        </div>
      </div>
      {bottom}
    </aside>
  );
}

export function ConnectionList({
  connections,
  secrets = [],
  attached,
  onManage,
  onSecrets,
}: {
  connections: Connection[];
  secrets?: SecretEntry[];
  attached?: string;
  onManage: () => void;
  onSecrets: () => void;
}) {
  const rows = [
    ...connections.map((item) => ({ name: item.name, detail: item.kind })),
    { name: SAMPLE_CONNECTION, detail: "sample" },
  ];
  return (
    <div className="sidebar-bottom">
      <section className="sidebar-bottom-section" aria-label="Connections">
        <h2>
          <span>Connections</span>
          <button
            type="button"
            className="sec-action"
            aria-label="Connections"
            onClick={onManage}
          >
            Manage…
          </button>
        </h2>
        <ul className="connection-list">
          {rows.map((row) => (
            <li
              key={row.name}
              className={row.name === attached ? "attached" : undefined}
              title={row.name === attached ? "Attached to this script" : undefined}
            >
              <span className="conn-dot" aria-hidden="true" />
              <span className="connection-name">{row.name}</span>
              <span className="connection-kind">{row.detail}</span>
            </li>
          ))}
        </ul>
      </section>
      <section className="sidebar-bottom-section sidebar-secrets-section" aria-label="Secrets">
        <h2>
          <span>Secrets</span>
          <button
            type="button"
            className="sec-action"
            aria-label="Secrets"
            onClick={onSecrets}
          >
            Manage…
          </button>
        </h2>
        {secrets.length === 0 ? (
          <div className="tree-status sidebar-bottom-empty">No secrets yet</div>
        ) : (
          <ul className="sidebar-secret-list">
            {secrets.map((entry) => (
              <li
                key={entry.name}
                title={
                  entry.origin === "session"
                    ? `${entry.name} (stored for this session)`
                    : `${entry.name} (stored in OS password vault)`
                }
              >
                <Lock size={12.5} strokeWidth={1.75} aria-hidden="true" />
                <span className="sidebar-secret-name">{entry.name}</span>
                <span className="vault-chip">
                  {entry.origin === "session" ? "session" : "vault"}
                </span>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}
