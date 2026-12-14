import type { DumpNode, Output } from "./protocol";

function resolveNode(
  node: DumpNode,
  updates: Record<string, DumpNode>,
): DumpNode {
  const updated = node.id ? updates[node.id] : undefined;
  return updated && updated !== node ? resolveNode(updated, updates) : node;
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
      return shown.v.replace(/[\t\r\n]+/g, " ");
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
      return shown.preview;
    case "live":
      return formatDumpNode(shown.node, updates, indent);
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
        lines.push(`${childIndent}${index}: ${formatDumpNode(item, updates, childIndent)}`);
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
          `${childIndent}${field.name}: ${formatDumpNode(field.value, updates, childIndent)}`,
        );
      }
      if (shown.next || shown.truncated) {
        lines.push(`${childIndent}… (${shown.fields.length} of ${count} shown)`);
      }
      return lines.join("\n");
    }
    case "table": {
      const header = shown.columns.map((column) => column.name).join("\t");
      const rows = shown.rows.map((row) =>
        shown.columns
          .map((_, index) => formatCell(row[index] ?? { kind: "null" }, updates))
          .join("\t"),
      );
      const lines = [header, ...rows];
      if (shown.rows.length < shown.total || shown.truncated) {
        const totalLabel =
          shown.totalKnown === false
            ? `${Math.max(0, shown.total - 1)}+`
            : String(shown.total);
        lines.push(`(${shown.rows.length} of ${totalLabel} rows shown)`);
      }
      return lines.join("\n");
    }
  }
}

/** Formats a script's visible stream output, dumps, and top-level error as plain text for copying. */
export function formatResultsText(
  output: Output[],
  updates: Record<string, DumpNode>,
  error?: string,
): string {
  const parts: string[] = [];
  if (error) parts.push(error);
  for (const item of output) {
    if (item.kind === "stream") {
      parts.push(item.text.replace(/\n+$/, ""));
    } else {
      parts.push(formatDumpNode(item.node, updates));
    }
  }
  return parts.filter((part) => part.length > 0).join("\n\n");
}
