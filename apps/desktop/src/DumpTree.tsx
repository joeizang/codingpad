import { useEffect, useMemo, useRef, useState } from "react";
import { BarChartHorizontal, Download, FileSpreadsheet } from "lucide-react";
import type { DumpNode } from "./protocol";
import type { LoadedTableState } from "./resultsText";

export type Expand = (handle: string, cursor: string | null) => Promise<DumpNode>;

export type ExportFormat = "csv" | "xlsx";
export type ExportSummary = { rows: number; shortenedCells: number };
/** Export every row of a table dump. Resolves to null if no file was chosen. */
export type ExportTable = (
  handle: string,
  format: ExportFormat,
  onProgress: (rows: number, total: number | null) => void,
  signal: AbortSignal,
) => Promise<ExportSummary | null>;

type ExportState =
  | { status: "idle" }
  | { status: "running"; rows: number; total: number | null; abort: AbortController }
  | { status: "done"; summary: ExportSummary; format: ExportFormat }
  | { status: "failed"; message: string };

type Props = {
  node: DumpNode;
  updates?: Record<string, DumpNode>;
  tablePages?: Record<string, LoadedTableState>;
  onTablePageLoaded?: (
    handle: string,
    pageOffset: number,
    rows: DumpNode[][],
    total: number,
    totalKnown: boolean,
  ) => void;
  expand?: Expand;
  exportTable?: ExportTable;
  onOpenLine?: (line: number) => void;
  onExpandValue?: (node: DumpNode, handle: string) => void;
};

const TABLE_ROW_HEIGHT = 27;
const TABLE_PAGE = 100;
const MAX_RESOLVE_HOPS = 16;
const BAR_TRACK_SHARE = 0.42;
const BAR_GAP_PX = 10;
const CELL_PADDING_X = 20;

const EXCLUDED_COLUMN_TOKENS = new Set([
  "id",
  "ids",
  "key",
  "keys",
  "year",
  "years",
  "uuid",
  "guid",
  "pk",
  "fk",
  "oid",
]);

const COMPOUND_ID_TOKEN =
  /^(?:row|user|cust(?:omer)?|order|account|product|item|session|tenant|org|client|member|event|record|entity|object|doc|file|group|project|team|parent|owner|author|node|job|run|task|tx|ref|invoice|employee|company|category|store|payment|device|batch)ids?$/;

function tokenizeColumnName(name: string): string[] {
  return name
    .trim()
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2")
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean)
    .map((token) => token.toLowerCase());
}

export function isBarExcludedColumnName(name: string): boolean {
  return tokenizeColumnName(name).some(
    (token) =>
      EXCLUDED_COLUMN_TOKENS.has(token) || COMPOUND_ID_TOKEN.test(token),
  );
}

export type ColumnNumericStats = {
  numeric: boolean;
  barEligible: boolean;
  max: number;
  maxTextLength: number;
};

function resolveCellNode(
  node: DumpNode,
  updates?: Record<string, DumpNode>,
): DumpNode {
  let current = node;
  for (let hop = 0; hop < MAX_RESOLVE_HOPS; hop += 1) {
    const updated = current.id ? updates?.[current.id] : undefined;
    if (updated && updated !== current) {
      current = updated;
      continue;
    }
    if (current.kind === "live") {
      current = current.node;
      continue;
    }
    break;
  }
  return current;
}

function resolvedNumericValue(
  node: DumpNode,
  updates?: Record<string, DumpNode>,
): number | null {
  const shown = resolveCellNode(node, updates);
  if (
    shown.kind === "primitive" &&
    typeof shown.v === "number" &&
    Number.isFinite(shown.v)
  ) {
    return shown.v;
  }
  return null;
}

/**
 * Decide numeric alignment, inline-bar eligibility, and maximum bar scale once
 * from the first page (page 0) and keep them stable for the table's life so
 * columns never rescale or jump while scrolling through paged results. On later
 * pages, values above `max` clamp to a full 100% bar, and any negative cell
 * renders without a bar.
 */
export function analyzeTableColumns(
  columns: { name: string }[],
  firstPageRows: DumpNode[][],
  updates?: Record<string, DumpNode>,
): ColumnNumericStats[] {
  return columns.map((column, colIndex) => {
    let count = 0;
    let allNumeric = true;
    let hasNegative = false;
    let max = 0;
    let maxTextLength = 0;
    for (const row of firstPageRows) {
      const raw = row[colIndex] ?? { kind: "null" as const };
      const shown = resolveCellNode(raw, updates);
      if (shown.kind === "null") continue;
      if (
        shown.kind === "primitive" &&
        typeof shown.v === "number" &&
        Number.isFinite(shown.v)
      ) {
        count += 1;
        if (shown.v < 0) hasNegative = true;
        if (shown.v > max) max = shown.v;
        const textLength = String(shown.v).length;
        if (textLength > maxTextLength) maxTextLength = textLength;
      } else {
        allNumeric = false;
        break;
      }
    }
    const numeric = allNumeric && count > 0;
    const barEligible =
      numeric && !hasNegative && !isBarExcludedColumnName(column.name);
    return { numeric, barEligible, max, maxTextLength };
  });
}

export function DumpTree(props: Props) {
  const {
    node,
    updates,
    tablePages,
    onTablePageLoaded,
    expand,
    exportTable,
    onOpenLine,
    onExpandValue,
  } = props;
  const shown = node.id ? updates?.[node.id] : undefined;
  if (shown && shown !== node) {
    return (
      <DumpTree
        node={shown}
        updates={updates}
        tablePages={tablePages}
        onTablePageLoaded={onTablePageLoaded}
        expand={expand}
        exportTable={exportTable}
        onOpenLine={onOpenLine}
      />
    );
  }
  switch (node.kind) {
    case "null":
      return <span className="value-null">None</span>;
    case "primitive":
      return (
        <span className="value-primitive">
          {typeof node.v === "boolean"
            ? node.v
              ? "True"
              : "False"
            : String(node.v)}
        </span>
      );
    case "string":
      return (
        <span className="value-string">
          {JSON.stringify(node.v)}
          {node.truncated && (
            <span className="muted">
              {" "}
              (truncated{node.total !== undefined ? `, ${node.total} chars` : ""})
            </span>
          )}
        </span>
      );
    case "lazy":
      return <LazyNode key={node.handle} {...props} node={node} />;
    case "table":
      return <TableNode key={node.id ?? node.handle} {...props} node={node} />;
    case "image":
      return (
        <figure className="dump-image">
          <img src={node.src} alt={node.name ?? node.mime} />
          <figcaption>{node.name ?? node.mime}</figcaption>
        </figure>
      );
    case "html":
      return (
        <iframe
          className="dump-html"
          sandbox=""
          srcDoc={node.html}
          title="CodingPad HTML output"
        />
      );
    case "live":
      return (
        <div className="dump-live">
          <span className="live-badge">live</span>
          <DumpTree
            key={node.node.id}
            node={node.node}
            updates={updates}
            tablePages={tablePages}
            onTablePageLoaded={onTablePageLoaded}
            expand={expand}
            exportTable={exportTable}
            onOpenLine={onOpenLine}
            onExpandValue={onExpandValue}
          />
        </div>
      );
    case "error":
      return <ErrorNode node={node} onOpenLine={onOpenLine} />;
    case "list":
    case "object":
      return (
        <CollectionNode key={node.id ?? "collection"} {...props} node={node} />
      );
  }
}

function CollectionNode({
  node,
  updates,
  tablePages,
  onTablePageLoaded,
  expand,
  exportTable,
  onOpenLine,
  onExpandValue,
}: Props & { node: Extract<DumpNode, { kind: "list" | "object" }> }) {
  const [items, setItems] = useState<DumpNode[]>(
    node.kind === "list" ? node.items : [],
  );
  const [fields, setFields] = useState(
    node.kind === "object" ? node.fields : [],
  );
  const [next, setNext] = useState<string | null>(node.next ?? null);
  const [handle, setHandle] = useState(node.handle);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string>();
  const expandRef = useRef(expand);
  expandRef.current = expand;

  async function loadMore() {
    if (!handle || !next || loading) return;
    setLoading(true);
    setError(undefined);
    try {
      const page = await expandRef.current?.(handle, next);
      if (!page) return;
      if (page.kind === "list" && node.kind === "list") {
        setItems((current) => [...current, ...page.items]);
      } else if (page.kind === "object" && node.kind === "object") {
        setFields((current) => [...current, ...page.fields]);
      } else {
        throw new Error("Unexpected page from the kernel");
      }
      setNext(page.next ?? null);
      setHandle(page.handle ?? handle);
    } catch (problem) {
      setError(String(problem));
    } finally {
      setLoading(false);
    }
  }

  const rows =
    node.kind === "list"
      ? items.map((value, index) => ({ name: String(index), value }))
      : fields;
  const total = node.total ?? rows.length;
  return (
    <details open>
      <summary>
        {node.type}{" "}
        <span className="muted">
          ({rows.length}
          {(next || node.truncated) && ` of ${total}`})
        </span>
      </summary>
      <div className="tree-fields">
        {rows.map(({ name, value }, index) => (
          <div className="tree-field" key={`${name}-${index}`}>
            <span className="field-name">{name}</span>
            <DumpTree
              node={value}
              updates={updates}
              tablePages={tablePages}
              onTablePageLoaded={onTablePageLoaded}
              expand={expand}
              exportTable={exportTable}
              onOpenLine={onOpenLine}
              onExpandValue={onExpandValue}
            />
          </div>
        ))}
        {(next || error) && (
          <div className="tree-more">
            <button disabled={loading} onClick={() => void loadMore()}>
              {loading ? "Loading…" : "Show more"}
            </button>
            {error && <span className="value-error">{error}</span>}
          </div>
        )}
      </div>
    </details>
  );
}

function LazyNode({
  node,
  updates,
  tablePages,
  onTablePageLoaded,
  expand,
  exportTable,
  onOpenLine,
  onExpandValue,
}: Props & { node: Extract<DumpNode, { kind: "lazy" }> }) {
  const [child, setChild] = useState<DumpNode>();
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string>();
  async function reveal() {
    if (loading) return;
    setLoading(true);
    setError(undefined);
    try {
      const value = await expand?.(node.handle, null);
      if (!value) return;
      if (onExpandValue) onExpandValue(value, node.handle);
      else setChild(value);
    } catch (problem) {
      setError(String(problem));
    } finally {
      setLoading(false);
    }
  }
  if (child) {
    return (
      <DumpTree
        node={child}
        updates={updates}
        tablePages={tablePages}
        onTablePageLoaded={onTablePageLoaded}
        expand={expand}
        exportTable={exportTable}
        onOpenLine={onOpenLine}
      />
    );
  }
  return (
    <span className="lazy">
      <span className="muted">{node.preview}</span>{" "}
      <button disabled={loading || !expand} onClick={() => void reveal()}>
        {loading ? "Expanding…" : "Expand"}
      </button>
      {error && <span className="value-error">{error}</span>}
    </span>
  );
}

function TableNode({
  node,
  updates,
  tablePages,
  onTablePageLoaded,
  expand,
  exportTable,
  onOpenLine,
  onExpandValue,
}: Props & { node: Extract<DumpNode, { kind: "table" }> }) {
  const shared = node.handle ? tablePages?.[node.handle] : undefined;
  const [localPages, setLocalPages] = useState<Record<number, DumpNode[][]>>({
    0: node.rows,
  });
  const [start, setStart] = useState(0);
  const [localTotal, setLocalTotal] = useState(node.total);
  const [localTotalKnown, setLocalTotalKnown] = useState(
    node.totalKnown !== false,
  );
  const total = shared ? shared.total : localTotal;
  const totalKnown = shared ? shared.totalKnown : localTotalKnown;
  const [error, setError] = useState<string>();
  const [expanded, setExpanded] = useState<
    { handle: string; node: DumpNode }[]
  >([]);
  const [exporting, setExporting] = useState<ExportState>({ status: "idle" });
  const [barsOn, setBarsOn] = useState(false);
  const headClipRef = useRef<HTMLDivElement>(null);
  const requested = useRef(
    new Set<number>([
      0,
      ...Object.keys(shared?.pages ?? {})
        .map(Number)
        .filter(Number.isFinite),
    ]),
  );
  const expandRef = useRef(expand);
  expandRef.current = expand;
  const onPageLoadedRef = useRef(onTablePageLoaded);
  onPageLoadedRef.current = onTablePageLoaded;

  const viewportRows = 10;
  const first = Math.max(0, Math.floor(start) - 2);
  const last = Math.min(total, first + viewportRows + 4);

  useEffect(() => {
    if (!node.handle) return;
    const handle = node.handle;
    for (
      let page = Math.floor(first / TABLE_PAGE) * TABLE_PAGE;
      page < last && page < total;
      page += TABLE_PAGE
    ) {
      if (requested.current.has(page)) continue;
      requested.current.add(page);
      expandRef.current?.(handle, String(page))
        .then((result) => {
          if (result.kind !== "table") {
            throw new Error("Unexpected table page from the kernel");
          }
          const nextTotal =
            node.totalKnown === false ? result.total : node.total;
          const nextTotalKnown =
            node.totalKnown === false ? result.totalKnown !== false : true;
          if (onPageLoadedRef.current) {
            onPageLoadedRef.current(
              handle,
              page,
              result.rows,
              nextTotal,
              nextTotalKnown,
            );
          } else {
            setLocalPages((current) => ({ ...current, [page]: result.rows }));
            if (node.totalKnown === false) {
              setLocalTotal(result.total);
              setLocalTotalKnown(result.totalKnown !== false);
            }
          }
        })
        .catch((problem) => {
          requested.current.delete(page);
          setError(String(problem));
        });
    }
  }, [first, last, node.handle, node.total, node.totalKnown, total]);

  // Cancel a running export when the table goes away (rerun, closed tab).
  const exportAbort = useRef<AbortController | null>(null);
  useEffect(() => () => exportAbort.current?.abort(), []);

  async function startExport(format: ExportFormat) {
    if (!node.handle || !exportTable || exporting.status === "running") return;
    const abort = new AbortController();
    exportAbort.current = abort;
    setExporting({ status: "running", rows: 0, total: node.totalKnown === false ? null : node.total, abort });
    try {
      const summary = await exportTable(
        node.handle,
        format,
        (rows, total) =>
          setExporting((current) =>
            current.status === "running" && current.abort === abort
              ? { ...current, rows, total }
              : current,
          ),
        abort.signal,
      );
      setExporting(summary ? { status: "done", summary, format } : { status: "idle" });
    } catch (problem) {
      setExporting({
        status: "failed",
        message: abort.signal.aborted ? "Export cancelled." : String(problem),
      });
    }
  }

  // Bar eligibility and scale are frozen from the first page (`node.rows`) so
  // scroll ticks and later pages never re-scan or rescale bars.
  const columnStats = useMemo(
    () => analyzeTableColumns(node.columns, node.rows, updates),
    [node.columns, node.rows, updates],
  );

  // Column text widths grow monotonically as later pages load so wide numeric
  // values arriving on page 2+ never clip while keeping bar scale frozen.
  const loadedPages = shared?.pages ?? localPages;
  const columnMaxTextLengths = useMemo(() => {
    const lengths = columnStats.map((stat) => stat.maxTextLength);
    const seenPages = new Set<DumpNode[][]>([node.rows]);
    for (const pageRows of Object.values(loadedPages)) {
      if (!pageRows || seenPages.has(pageRows)) continue;
      seenPages.add(pageRows);
      for (const row of pageRows) {
        for (let colIndex = 0; colIndex < node.columns.length; colIndex += 1) {
          if (!columnStats[colIndex]?.numeric) continue;
          const cell = row[colIndex];
          if (!cell) continue;
          const numeric = resolvedNumericValue(cell, updates);
          if (numeric !== null) {
            const textLength = String(numeric).length;
            if (textLength > lengths[colIndex]) {
              lengths[colIndex] = textLength;
            }
          }
        }
      }
    }
    return lengths;
  }, [columnStats, loadedPages, node.columns.length, node.rows, updates]);

  const rowCount = Math.max(1, Math.min(total, viewportRows));
  const rowAt = (index: number) => {
    const page = Math.floor(index / TABLE_PAGE) * TABLE_PAGE;
    if (shared) {
      return page === 0
        ? (shared.pages[0] ?? node.rows)[index]
        : shared.pages[page]?.[index - page];
    }
    return localPages[page]?.[index - page];
  };
  const rows = [];
  for (let index = first; index < last; index++) {
    rows.push({ index, cells: rowAt(index) });
  }

  const colTracks = node.columns.map((_, index) => {
    const stat = columnStats[index];
    const maxTextLength = columnMaxTextLengths[index] ?? 0;
    // Reserve enough width for the longest formatted value across loaded pages
    // so wide decimals scroll horizontally instead of clipping digits.
    const numPx = stat?.numeric ? Math.ceil(maxTextLength * 8.5) + 12 : 0;
    if (barsOn && stat?.barEligible) {
      const minForBar =
        Math.ceil((numPx + BAR_GAP_PX) / (1 - BAR_TRACK_SHARE)) + CELL_PADDING_X;
      const min = Math.max(136, minForBar);
      return { min, track: `minmax(${min}px, 1.35fr)` };
    }
    if (stat?.numeric) {
      const min = Math.max(84, numPx + CELL_PADDING_X);
      return { min, track: `minmax(${min}px, 0.85fr)` };
    }
    return { min: 110, track: "minmax(110px, 1fr)" };
  });
  const gridTemplateColumns =
    colTracks.length > 0
      ? colTracks.map((col) => col.track).join(" ")
      : "minmax(110px, 1fr)";
  const width = Math.max(
    110,
    colTracks.reduce((sum, col) => sum + col.min, 0),
  );

  const shownTotal = totalKnown ? total : Math.max(0, total - 1);
  const rowCountText = `${shownTotal}${totalKnown ? "" : "+"} ${
    totalKnown && shownTotal === 1 ? "row" : "rows"
  }`;
  const scrollsVertically = total > viewportRows;

  return (
    <div
      className={`table ${barsOn ? "bars-on" : "bars-off"}`}
      role="table"
      aria-label="Table"
    >
      <div className="table-card-head">
        <span className="table-card-count">
          {rowCountText}
          {node.truncated && " (results truncated)"}
        </span>
        {node.type && <span className="table-type-chip">{node.type}</span>}
        <button
          type="button"
          className={`bars-toggle ${barsOn ? "on" : ""}`}
          aria-pressed={barsOn}
          title="Toggle inline bars on numeric columns"
          onClick={() => setBarsOn((on) => !on)}
        >
          <BarChartHorizontal size={12.5} strokeWidth={1.75} aria-hidden="true" />
          <span>Bars</span>
        </button>
      </div>
      <div className="table-head-clip" ref={headClipRef}>
        <div
          className="table-head"
          role="row"
          style={{ gridTemplateColumns, minWidth: width }}
        >
          {node.columns.map((column, index) => (
            <span
              role="columnheader"
              key={column.name}
              className={columnStats[index]?.numeric ? "numeric" : undefined}
              title={column.name}
            >
              {column.name}
            </span>
          ))}
        </div>
      </div>
      <div
        className={`table-viewport ${scrollsVertically ? "scrolls-y" : ""}`}
        style={scrollsVertically ? { height: rowCount * TABLE_ROW_HEIGHT } : undefined}
        onScroll={(event) => {
          setStart(event.currentTarget.scrollTop / TABLE_ROW_HEIGHT);
          if (headClipRef.current) {
            headClipRef.current.scrollLeft = event.currentTarget.scrollLeft;
          }
        }}
      >
        <div
          className="table-inner"
          style={{
            height: Math.max(1, total) * TABLE_ROW_HEIGHT,
            minWidth: width,
          }}
        >
          {rows.map(({ index, cells }) => (
            <div
              className="table-row"
              role="row"
              key={index}
              style={{
                top: index * TABLE_ROW_HEIGHT,
                gridTemplateColumns,
              }}
            >
              {node.columns.map((column, columnIndex) => {
                const stat = columnStats[columnIndex];
                const cellNode = cells
                  ? (cells[columnIndex] ?? { kind: "null" as const })
                  : undefined;
                const numericValue =
                  cellNode && stat?.numeric
                    ? resolvedNumericValue(cellNode, updates)
                    : null;
                const isBarCol = Boolean(barsOn && stat?.barEligible);
                const showBar =
                  isBarCol && numericValue !== null && numericValue >= 0;
                const barPct = !showBar
                  ? 0
                  : stat.max > 0
                    ? Math.max(0, Math.min(100, (numericValue / stat.max) * 100))
                    : numericValue > 0
                      ? 100
                      : 0;
                return (
                  <span
                    className={`table-cell ${stat?.numeric ? "numeric" : ""} ${isBarCol ? "bar-col" : ""}`}
                    role="cell"
                    key={column.name}
                  >
                    {!cells ? (
                      <span className="muted">…</span>
                    ) : numericValue !== null ? (
                      <>
                        {showBar && (
                          <span className="table-bar-track" aria-hidden="true">
                            <span
                              className="table-bar-fill"
                              style={{ width: `${barPct}%` }}
                            />
                          </span>
                        )}
                        <span
                          className={`table-num-val ${showBar ? "has-bar" : ""}`}
                          title={String(numericValue)}
                        >
                          {String(numericValue)}
                        </span>
                      </>
                    ) : (
                      <DumpTree
                        node={cellNode!}
                        updates={updates}
                        tablePages={tablePages}
                        onTablePageLoaded={onTablePageLoaded}
                        expand={expand}
                        exportTable={exportTable}
                        onOpenLine={onOpenLine}
                        onExpandValue={(value, handle) =>
                          setExpanded((current) =>
                            current.some((item) => item.handle === handle)
                              ? current
                              : [...current, { handle, node: value }],
                          )
                        }
                      />
                    )}
                  </span>
                );
              })}
            </div>
          ))}
        </div>
      </div>
      {(error || (node.handle && exportTable)) && (
        <div className="table-footer">
          <span className="table-footer-status" aria-live="polite">
            {error && <span className="value-error">{error}</span>}
            {exporting.status === "running" && (
              <span className="muted">
                Exporting {exporting.rows.toLocaleString()}
                {exporting.total !== null
                  ? ` of ${exporting.total.toLocaleString()}`
                  : ""}{" "}
                rows…
              </span>
            )}
            {exporting.status === "done" && (
              <span className="table-export-done">
                Exported {exporting.summary.rows.toLocaleString()}{" "}
                {exporting.summary.rows === 1 ? "row" : "rows"}
                {exporting.summary.shortenedCells > 0 &&
                  `; ${exporting.summary.shortenedCells.toLocaleString()} long cells cut to Excel's 32,767-character limit`}
              </span>
            )}
            {exporting.status === "failed" && (
              <span
                className={
                  exporting.message === "Export cancelled."
                    ? "muted"
                    : "value-error"
                }
              >
                {exporting.message}
              </span>
            )}
          </span>
          {node.handle && exportTable && (
            <span className="table-export">
              {exporting.status === "running" ? (
                <button
                  type="button"
                  className="table-foot-btn"
                  onClick={() => exporting.abort.abort()}
                >
                  Cancel
                </button>
              ) : (
                <>
                  <button
                    type="button"
                    className="table-foot-btn"
                    onClick={() => void startExport("csv")}
                    title="Export every row to a CSV file"
                  >
                    <Download size={12.5} strokeWidth={1.75} aria-hidden="true" />
                    <span>Export CSV</span>
                  </button>
                  <button
                    type="button"
                    className="table-foot-btn"
                    onClick={() => void startExport("xlsx")}
                    title="Export every row to an Excel workbook"
                  >
                    <FileSpreadsheet
                      size={12.5}
                      strokeWidth={1.75}
                      aria-hidden="true"
                    />
                    <span>Export Excel</span>
                  </button>
                </>
              )}
            </span>
          )}
        </div>
      )}
      {expanded.length > 0 && (
        <div className="table-expanded">
          {expanded.map(({ handle, node: value }) => (
            <div key={handle}>
              <span className="muted">Expanded cell</span>
              <DumpTree
                node={value}
                updates={updates}
                tablePages={tablePages}
                onTablePageLoaded={onTablePageLoaded}
                expand={expand}
                exportTable={exportTable}
                onOpenLine={onOpenLine}
                onExpandValue={onExpandValue}
              />
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function ErrorNode({
  node,
  onOpenLine,
}: {
  node: Extract<DumpNode, { kind: "error" }>;
  onOpenLine?: (line: number) => void;
}) {
  return (
    <div className="dump-error" role="alert">
      <div className="error-title">
        <strong>{node.type}</strong>: {node.message}
      </div>
      {node.causes && node.causes.length > 0 && (
        <div className="error-causes">
          {node.causes.map((cause, index) => (
            <div key={index} className="muted">
              Caused by {cause.type}: {cause.message}
            </div>
          ))}
        </div>
      )}
      {node.traceback.length > 0 && (
        <ol className="traceback">
          {node.traceback.map((frame, index) => (
            <li key={index}>
              {frame.script ? (
                <button
                  className="frame-link"
                  onClick={() => onOpenLine?.(frame.line)}
                  title="Show this line in the editor"
                >
                  line {frame.line}
                </button>
              ) : (
                <span className="muted">
                  {frame.file}:{frame.line}
                </span>
              )}{" "}
              <span className="frame-function">{frame.function}</span>
              {frame.text && <code>{frame.text}</code>}
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}
