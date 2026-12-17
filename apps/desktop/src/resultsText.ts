import type { DumpNode, Output } from "./protocol";

/**
 * Loaded page state shared between `DumpTree` (which fetches pages on scroll)
 * and `formatResultsText` (which copies every loaded row in order).
 */
export type LoadedTableState = {
  pages: Record<number, DumpNode[][]>;
  total: number;
  totalKnown: boolean;
};

function resolveNode(
  node: DumpNode,
  updates: Record<string, DumpNode>,
): DumpNode {
  const updated = node.id ? updates[node.id] : undefined;
  return updated && updated !== node ? resolveNode(updated, updates) : node;
}

/**
 * Encode a single TSV field using RFC-4180-style quoting with a tab delimiter:
 * any header or cell containing a tab (`\t`), carriage return (`\r`), newline
 * (`\n`), or double quote (`"`) is wrapped in double quotes with embedded
 * double quotes doubled (`""`). Applied uniformly to every header and cell so
 * copied tables are lossless and unambiguously parseable.
 */
function encodeTsvField(value: string): string {
  if (/[\t\r\n"]/.test(value)) {
    return `"${value.replace(/"/g, '""')}"`;
  }
  return value;
}

function formatCell(node: DumpNode, updates: Record<string, DumpNode>): string {
  const shown = resolveNode(node, updates);
  switch (shown.kind) {
    case "null":
      return "None";
    case "primitive":
      return typeof shown.v === "boolean"
        ? shown.v
          ? "True"
          : "False"
        : String(shown.v);
    case "string":
      return shown.v;
    case "lazy":
      return shown.preview;
    case "live":
      return formatCell(shown.node, updates);
    case "list":
      return `${shown.type} (${shown.total ?? shown.items.length})`;
    case "object":
      return `${shown.type} (${shown.total ?? shown.fields.length})`;
    case "table":
      return `${shown.type} (${shown.total} rows)`;
    case "image":
      return `[image: ${shown.name ?? shown.mime}]`;
    case "html":
      return "[html]";
    case "error":
      return `${shown.type}: ${shown.message}`;
  }
}

function formatDumpNode(
  node: DumpNode,
  updates: Record<string, DumpNode>,
  tablePages: Record<string, LoadedTableState> = {},
  indent = "",
): string {
  const shown = resolveNode(node, updates);
  switch (shown.kind) {
    case "null":
      return "None";
    case "primitive":
      return typeof shown.v === "boolean"
        ? shown.v
          ? "True"
          : "False"
        : String(shown.v);
    case "string":
      return JSON.stringify(shown.v);
    case "lazy":
      return shown.preview || "[lazy]";
    case "live":
      return formatDumpNode(shown.node, updates, tablePages, indent);
    case "image":
      return `[image: ${shown.name ?? shown.mime}]`;
    case "html":
      return "[html output]";
    case "error": {
      const lines = [`${shown.type}: ${shown.message}`];
      for (const cause of shown.causes ?? []) {
        lines.push(`Caused by ${cause.type}: ${cause.message}`);
      }
      for (const frame of shown.traceback) {
        const location = frame.script
          ? `line ${frame.line}`
          : `${frame.file}:${frame.line}`;
        const fn = frame.function ? ` in ${frame.function}` : "";
        lines.push(`  ${location}${fn}`);
        if (frame.text) lines.push(`    ${frame.text}`);
      }
      return lines.join("\n");
    }
    case "list": {
      const count = shown.total ?? shown.items.length;
      if (shown.items.length === 0) return `${shown.type} (${count})`;
      const childIndent = `${indent}  `;
      const lines = [`${shown.type} (${count})`];
      shown.items.forEach((item, index) => {
        lines.push(
          `${childIndent}${index}: ${formatDumpNode(item, updates, tablePages, childIndent)}`,
        );
      });
      if (shown.next || shown.truncated) {
        lines.push(`${childIndent}… (${shown.items.length} of ${count} shown)`);
      }
      return lines.join("\n");
    }
    case "object": {
      const count = shown.total ?? shown.fields.length;
      if (shown.fields.length === 0) return `${shown.type} (${count})`;
      const childIndent = `${indent}  `;
      const lines = [`${shown.type} (${count})`];
      for (const field of shown.fields) {
        lines.push(
          `${childIndent}${field.name}: ${formatDumpNode(field.value, updates, tablePages, childIndent)}`,
        );
      }
      if (shown.next || shown.truncated) {
        lines.push(`${childIndent}… (${shown.fields.length} of ${count} shown)`);
      }
      return lines.join("\n");
    }
    case "table": {
      const shared = shown.handle ? tablePages[shown.handle] : undefined;
      const pages: Record<number, DumpNode[][]> = {
        0: shown.rows,
        ...(shared?.pages ?? {}),
      };
      const total = shared ? shared.total : shown.total;
      const totalKnown = shared ? shared.totalKnown : shown.totalKnown !== false;

      const offsets = Object.keys(pages)
        .map(Number)
        .filter((offset) => Number.isFinite(offset) && offset >= 0)
        .sort((a, b) => a - b);

      const header = shown.columns
        .map((column) => encodeTsvField(column.name))
        .join("\t");
      const lines: string[] = [];
      if (header.length > 0 || shown.columns.length > 0) {
        lines.push(header);
      }

      let expectedOffset = 0;
      let loadedCount = 0;
      for (const offset of offsets) {
        const pageRows = pages[offset];
        if (!pageRows || pageRows.length === 0) continue;
        if (offset > expectedOffset) {
          const gap = offset - expectedOffset;
          lines.push(`… ${gap} ${gap === 1 ? "row" : "rows"} not loaded`);
        }
        for (const row of pageRows) {
          lines.push(
            shown.columns
              .map((_, index) =>
                encodeTsvField(formatCell(row[index] ?? { kind: "null" }, updates)),
              )
              .join("\t"),
          );
        }
        loadedCount += pageRows.length;
        expectedOffset = Math.max(expectedOffset, offset + pageRows.length);
      }

      if (!totalKnown && (loadedCount < total || Boolean(shown.next))) {
        lines.push("… more rows not loaded");
      } else if (totalKnown && expectedOffset < total) {
        const remaining = total - expectedOffset;
        lines.push(
          `… ${remaining} more ${remaining === 1 ? "row" : "rows"} not loaded`,
        );
      } else if (shown.truncated) {
        lines.push("… results truncated");
      }

      return lines.length > 0 ? lines.join("\n") : `${shown.type} (0 rows)`;
    }
  }
}

/** Whether copying the current output/error would produce non-empty text. */
export function hasCopyableResults(output: Output[], error?: string): boolean {
  if (error) return true;
  return output.some((item) => item.kind === "dump" || item.text.length > 0);
}

/** Formats a script's visible stream output, dumps, and top-level error as plain text for copying. */
export function formatResultsText(
  output: Output[],
  updates: Record<string, DumpNode>,
  error?: string,
  tablePages: Record<string, LoadedTableState> = {},
): string {
  const parts: string[] = [];
  if (error) parts.push(error);
  for (const item of output) {
    const label = item.origin === "evaluate" ? "Evaluate: " : "";
    if (item.kind === "stream") {
      if (item.text.length === 0) continue;
      // Strip trailing newlines from normal text blocks so block separators stay
      // clean, while preserving newline-only streams (e.g. a bare `print()`).
      const trimmed = item.text.replace(/\n+$/, "");
      parts.push(label + (trimmed.length > 0 ? trimmed : item.text));
    } else {
      parts.push(label + formatDumpNode(item.node, updates, tablePages));
    }
  }
  return parts.join("\n\n");
}
