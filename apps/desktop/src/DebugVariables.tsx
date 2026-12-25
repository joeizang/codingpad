import { invoke } from "@tauri-apps/api/core";
import { useLayoutEffect, useState } from "react";
import { dumpString } from "../../../kernels/typescript/dumpString";
import { DumpTree, type Expand } from "./DumpTree";
import type { DumpNode } from "./protocol";

export type VariableInspection = {
  scriptId: string;
  generation: number;
  frameId: number;
};

type DapContainer = {
  variablesReference: number;
  namedVariables?: number;
  indexedVariables?: number;
  continuationPaging?: boolean;
};

type DapScope = DapContainer & { name: string; expensive: boolean };
export type DapVariable = DapContainer & {
  name: string;
  type?: string;
  value: string;
  /** The whole string's length, when `value` holds only its start. */
  length?: number;
};
type Fields = Extract<DumpNode, { kind: "object" }>["fields"];

const PAGE_SIZE = 100;

function object(type: string, fields: Fields, total?: number): Extract<DumpNode, { kind: "object" }> {
  return { kind: "object", type, fields, total, truncated: total !== undefined && fields.length < total };
}

function isVisibleVariable({ name, value }: DapVariable): boolean {
  // These prefixes cannot start a user's identifier. netcoredbg also returns
  // captured locals under their source names.
  if (name.startsWith("<") || name.startsWith("CS$<")) {
    return false;
  }
  // The local that CodingPad adds to a Rust script to report panics.
  if (name === "__codingpad_panic_guard") return false;
  const indexer = name === "Item" || name.endsWith(".Item");
  return !indexer || value !== "{System.Reflection.TargetParameterCountException}";
}

const CSHARP_ESCAPES: Record<string, string> = {
  "\\0": "\\u0000",
  "\\a": "\\u0007",
  "\\e": "\\u001b",
  "\\v": "\\u000b",
  "\\'": "'",
};

function stringNode(value: string): ReturnType<typeof dumpString> {
  if (value.startsWith('"') && value.endsWith('"')) {
    try {
      return dumpString(JSON.parse(value) as string);
    } catch {
      try {
        // netcoredbg can use C# escapes that JSON does not recognize.
        const escaped = value.replace(/\\./gs, (token) => CSHARP_ESCAPES[token] ?? token);
        return dumpString(JSON.parse(escaped) as string);
      } catch {
        return dumpString(value.slice(1, -1));
      }
    }
  }
  return dumpString(value);
}

/** DAP values and containers as DumpTree nodes, for one paused frame. */
export function variableTree(inspection: VariableInspection, signal: AbortSignal) {
  const loaders = new Map<string, () => Promise<DumpNode>>();
  const { scriptId, generation, frameId } = inspection;

  async function request<T>(command: string, args: Record<string, number>): Promise<T> {
    signal.throwIfAborted();
    const result = await invoke<T>(command, { scriptId, generation, ...args });
    signal.throwIfAborted();
    return result;
  }

  function register(load: () => Promise<DumpNode>): string {
    const handle = String(loaders.size);
    loaders.set(handle, load);
    return handle;
  }

  function lazy(preview: string, load: () => Promise<DumpNode>): DumpNode {
    return { kind: "lazy", preview, handle: register(load) };
  }

  function variableNode(variable: DapVariable): DumpNode {
    const { name, value, variablesReference } = variable;
    const type = variable.type || name;
    if (value === "null" || type === "NoneType") return { kind: "null" };
    // Rust has many string types, and each comes as a quoted value without children.
    const quoted = variablesReference <= 0 && /^".*"$/s.test(value);
    if (type === "string" || type === "str" || variable.length || quoted) {
      const node = stringNode(value);
      return variable.length ? { ...node, truncated: true, total: variable.length } : node;
    }
    if (variablesReference > 0) {
      return lazy(value, () => loadChildren(
        variable, type, 0, childCount(variable), type.startsWith("System.Collections.Generic.List<"),
      ));
    }
    return { kind: "primitive", v: value };
  }

  function childCount(container: DapContainer): number | undefined {
    const { namedVariables, indexedVariables } = container;
    if (namedVariables === undefined && indexedVariables === undefined) return undefined;
    return (namedVariables ?? 0) + (indexedVariables ?? 0);
  }

  function ranges(container: DapContainer, start: number, count: number): Fields {
    // Keep both the number of sibling ranges and the size of a fetched page bounded.
    let span = PAGE_SIZE;
    while (span * PAGE_SIZE < count) span *= 10;
    const fields: Fields = [];
    const end = start + count;
    for (let offset = start; offset < end; offset += span) {
      const size = Math.min(span, end - offset);
      const name = `[${offset}..${offset + size - 1}]`;
      fields.push({
        name,
        value: lazy(`${size} items`, () => loadChildren(container, name, offset, size)),
      });
    }
    return fields;
  }

  async function loadChildren(
    container: DapContainer,
    type: string,
    start: number,
    count: number | undefined,
    inspectList = false,
  ): Promise<DumpNode> {
    if (count === 0 || container.variablesReference <= 0) return object(type, []);
    if (!container.continuationPaging && count !== undefined && count > PAGE_SIZE) {
      return object(type, ranges(container, start, count), count);
    }
    const pageSize = container.continuationPaging && count !== undefined
      ? Math.min(count - start, PAGE_SIZE)
      : count ?? PAGE_SIZE;
    const variables = await request<DapVariable[]>("debug_variables", {
      reference: container.variablesReference,
      start,
      count: pageSize,
    });
    // netcoredbg exposes List<T> as CLR members. Its backing array can have
    // spare capacity, so inspect only the logical items identified by _size.
    if (inspectList) {
      const items = variables.find((variable) => variable.name === "_items");
      const sizeText = variables.find((variable) => variable.name === "_size")?.value ?? "";
      const size = Number(sizeText);
      if (items && /^\d+$/.test(sizeText) && Number.isSafeInteger(size)) {
        // An empty list's backing array has no reference, so check the size first.
        if (size === 0) return object(type, [], 0);
        if (items.variablesReference > 0 && items.variablesReference !== container.variablesReference &&
            size <= (childCount(items) ?? size)) {
          return loadChildren(items, type, 0, size);
        }
      }
    }
    const node = object(type, variables.filter(isVisibleVariable).map((variable) => ({
      name: variable.name,
      value: variableNode(variable),
    })), container.continuationPaging ? count : undefined);
    const next = start + variables.length;
    if (variables.length === PAGE_SIZE && (count === undefined || next < count)) {
      return {
        ...node,
        handle: register(() => loadChildren(container, type, next, count)),
        next: String(next),
      };
    }
    return node;
  }

  const expand: Expand = async (handle) => {
    signal.throwIfAborted();
    const load = loaders.get(handle);
    if (!load) throw new Error("Variables are not available for this pause.");
    return load();
  };

  async function scopes() {
    const scopes = await request<DapScope[]>("debug_scopes", { frameId });
    return Promise.all(scopes.map(async (scope) =>
      scope.expensive
        ? lazy(scope.name, () => loadChildren(scope, scope.name, 0, childCount(scope)))
        : loadChildren(scope, scope.name, 0, childCount(scope)),
    ));
  }

  return { expand, scopes, node: variableNode };
}

export function DebugVariables({ scriptId, generation, frameId }: VariableInspection) {
  const [tree, setTree] = useState<{ nodes: DumpNode[]; expand: Expand }>();
  const [error, setError] = useState<string>();

  useLayoutEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const source = variableTree({ scriptId, generation, frameId }, signal);
    void source.scopes().then(
      (nodes) => {
        if (!signal.aborted) setTree({ nodes, expand: source.expand });
      },
      (reason) => {
        if (!signal.aborted) setError(String(reason));
      },
    );
    return () => controller.abort();
  }, [scriptId, generation, frameId]);

  if (error) return <p className="debug-empty value-error" role="alert">{error}</p>;
  if (!tree) return <p className="debug-empty" role="status">Loading variables…</p>;
  if (tree.nodes.length === 0) return <p className="debug-empty">No variables.</p>;

  return (
    <div className="dump debug-variables-tree">
      {tree.nodes.map((node, index) => (
        <DumpTree key={index} node={node} expand={tree.expand} />
      ))}
    </div>
  );
}
