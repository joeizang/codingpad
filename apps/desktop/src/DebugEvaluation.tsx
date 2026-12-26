import { invoke } from "@tauri-apps/api/core";
import { type FormEvent, useLayoutEffect, useRef, useState } from "react";
import type { DebugLanguage } from "./debugExpression";
import { variableTree, type DapVariable, type VariableInspection } from "./DebugVariables";
import { DumpTree, type Expand } from "./DumpTree";
import type { DumpNode } from "./protocol";
import { languageLabel } from "./scriptLanguages";

/** The host's answer to `debug_evaluate` and `debug_evaluate_expand`. */
export type DebugEvaluation =
  /** A hovered local or a Rust or TypeScript Evaluate result, read by the debug adapter; expands through DAP variables. */
  | (Omit<DapVariable, "name" | "variablesReference"> & {
      kind: "value";
      variablesReference?: number;
    })
  /** An Evaluate result from the helper in the kernel; expands through it. */
  | { kind: "dump"; node: DumpNode }
  | { kind: "message"; message: string }
  | { kind: "error"; message: string };

type ValueEvaluation = Extract<DebugEvaluation, { kind: "value" }>;

/** The types whose items show at once. Another language's names can be those of a script's own types. */
const COLLECTIONS: Record<DebugLanguage, RegExp> = {
  csharp: /^System\.Collections\.Generic\.List<|\]$/,
  rust: /^(Vec|VecDeque|BinaryHeap|HashMap|HashSet|BTreeMap|BTreeSet)<|\]$/,
  python: /^(list|tuple|set|frozenset|deque|dict)$/,
  typescript: /^(Array|(Int8|Uint8|Uint8Clamped|Int16|Uint16|Int32|Uint32|BigInt64|BigUint64|Float16|Float32|Float64)Array|Buffer|Map|Set)$/,
};

function Value({
  inspection,
  language,
  result,
}: {
  inspection: VariableInspection;
  language: DebugLanguage;
  result: ValueEvaluation;
}) {
  const { scriptId, generation, frameId } = inspection;
  const [tree, setTree] = useState<{ node: DumpNode; expand: Expand }>();
  const [error, setError] = useState<string>();

  useLayoutEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const source = variableTree({ scriptId, generation, frameId }, signal);
    const type = result.type ?? "value";
    const node = source.node({
      ...result,
      name: type,
      variablesReference: result.variablesReference ?? 0,
    });
    // Show a list's items at once. Objects wait for a click: reading the
    // members of a C# object runs property getters.
    const shown = node.kind === "lazy" && COLLECTIONS[language].test(type)
      ? source.expand(node.handle, null)
      : Promise.resolve(node);
    void shown.then(
      (value) => {
        if (!signal.aborted) setTree({ node: value, expand: source.expand });
      },
      (reason) => {
        if (!signal.aborted) setError(String(reason));
      },
    );
    return () => controller.abort();
  }, [scriptId, generation, frameId, language, result]);

  return (
    <>
      {error && <p className="debug-evaluation-message value-error" role="alert">{error}</p>}
      {tree && (
        <div className="dump debug-variables-tree">
          <DumpTree node={tree.node} expand={tree.expand} />
        </div>
      )}
    </>
  );
}

export function EvaluationResult({
  inspection,
  language,
  result,
}: {
  inspection: VariableInspection;
  language: DebugLanguage;
  result: DebugEvaluation;
}) {
  const expand: Expand = async (handle, cursor) => {
    const reply = await invoke<DebugEvaluation>("debug_evaluate_expand", {
      ...inspection,
      handle,
      cursor,
      limit: 100,
    });
    if (reply.kind === "dump") return reply.node;
    throw new Error("message" in reply ? reply.message : "That result cannot be expanded.");
  };

  switch (result.kind) {
    case "value":
      return <Value inspection={inspection} language={language} result={result} />;
    case "dump":
      return (
        <div className="dump debug-variables-tree">
          <DumpTree node={result.node} expand={expand} />
        </div>
      );
    case "message":
      return <p className="debug-empty" role="status">{result.message}</p>;
    case "error":
      return <p className="debug-evaluation-message value-error" role="alert">{result.message}</p>;
  }
}

/** The side panel's Evaluate box. A result belongs to the pause and frame it was asked in. */
export function EvaluateBox({
  inspection,
  language = "csharp",
  onFinished,
  onEvaluated,
}: {
  inspection?: VariableInspection;
  language?: DebugLanguage;
  /** Called once any evaluation has run, which may have changed the script's state. */
  onFinished?: () => void;
  /** Called as well if the pause and frame it was asked in are still shown. */
  onEvaluated?: () => void;
}) {
  const [text, setText] = useState("");
  const [entry, setEntry] = useState<{ key: string; serial: number; result?: DebugEvaluation }>();
  const serial = useRef(0);
  const key = inspection
    ? JSON.stringify([inspection.scriptId, inspection.generation, inspection.frameId])
    : undefined;
  const current = entry && entry.key === key ? entry : undefined;
  const pending = current !== undefined && current.result === undefined;
  const latestKey = useRef(key);
  useLayoutEffect(() => {
    latestKey.current = key;
  }, [key]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    const expression = text.trim();
    if (!expression || !inspection || !key || pending) return;
    const id = ++serial.current;
    setEntry({ key, serial: id });
    const result = await invoke<DebugEvaluation>("debug_evaluate", {
      ...inspection,
      expression,
      hover: false,
    }).catch((reason): DebugEvaluation => ({ kind: "error", message: String(reason) }));
    setEntry((latest) => (latest?.serial === id ? { ...latest, result } : latest));
    onFinished?.();
    if (latestKey.current === key && serial.current === id) onEvaluated?.();
  }

  return (
    <>
      <form className="debug-evaluate-form" data-debug-input onSubmit={(event) => void submit(event)}>
        <input
          aria-label="Expression to evaluate"
          placeholder={`${languageLabel(language)} expression`}
          spellCheck={false}
          autoComplete="off"
          autoCapitalize="off"
          autoCorrect="off"
          value={text}
          onChange={(event) => setText(event.target.value)}
        />
        <button type="submit" disabled={!inspection || !text.trim() || pending}>
          Evaluate
        </button>
      </form>
      <div className="debug-section-body">
        {!inspection ? (
          <p className="debug-empty">Evaluate is available while paused.</p>
        ) : pending ? (
          <p className="debug-empty" role="status">Evaluating…</p>
        ) : current?.result ? (
          <EvaluationResult
            key={current.serial}
            inspection={inspection}
            language={language}
            result={current.result}
          />
        ) : entry ? (
          <p className="debug-empty">
            The last result was for an earlier pause or frame. Press Enter to evaluate again.
          </p>
        ) : null}
      </div>
    </>
  );
}
