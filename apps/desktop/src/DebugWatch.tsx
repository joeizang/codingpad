import { invoke } from "@tauri-apps/api/core";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { Glasses, X } from "lucide-react";
import { EvaluationResult, type DebugEvaluation } from "./DebugEvaluation";
import type { DebugLanguage } from "./debugExpression";
import type { VariableInspection } from "./DebugVariables";

export type WatchExpression = { id: number; expression: string };

/** A value, with the expression, frame and pass over the list that it came from. */
type Evaluated = { expression: string; frame: string; pass: string; result: DebugEvaluation };

let lastId = 0;

function useWatchResults(
  watches: WatchExpression[],
  inspection: VariableInspection | undefined,
  evaluations: number,
): (watch: WatchExpression) => Evaluated | undefined {
  const [results, setResults] = useState<Record<number, Evaluated>>({});
  const [started, setStarted] = useState<WatchExpression & { pass: string }>();
  const inFlight = useRef<Promise<unknown>>(Promise.resolve());

  const { scriptId, generation, frameId } = inspection ?? {};
  const frame = JSON.stringify([scriptId, generation, frameId]);
  const pass = JSON.stringify([frame, evaluations]);
  const due = !inspection ? [] : watches.filter(({ id, expression }) =>
    results[id]?.pass !== pass || results[id].expression !== expression);
  // The watch in flight keeps its turn when an earlier one is edited.
  const inTurn = due.find((watch) =>
    started?.pass === pass && started.id === watch.id && started.expression === watch.expression);
  const { id, expression } = inTurn ?? due[0] ?? {};

  // Evaluate one watch at a time, in order: each result makes the next one due.
  // Another pause, frame or Evaluate aborts the one in flight, as does editing
  // or removing that watch.
  useEffect(() => {
    if (id === undefined || expression === undefined) return;
    const controller = new AbortController();
    const { signal } = controller;
    void (async () => {
      // An aborted evaluation still runs to its end in the script.
      await inFlight.current;
      if (signal.aborted) return;
      setStarted({ id, expression, pass });
      const reply = invoke<DebugEvaluation>("debug_evaluate", {
        scriptId,
        generation,
        frameId,
        expression,
        hover: false,
      }).catch((reason): DebugEvaluation => ({ kind: "error", message: String(reason) }));
      inFlight.current = reply;
      const result = await reply;
      if (signal.aborted) return;
      setResults((all) => ({ ...all, [id]: { expression, frame, pass, result } }));
    })();
    return () => controller.abort();
  }, [scriptId, generation, frameId, frame, pass, id, expression]);

  // Until its turn comes in a later pass, a watch keeps the value it had in this frame.
  return (watch) => {
    const latest = results[watch.id];
    return latest?.frame === frame && latest.expression === watch.expression ? latest : undefined;
  };
}

const INPUT_PROPS = {
  spellCheck: false,
  autoComplete: "off",
  autoCapitalize: "off",
  autoCorrect: "off",
} as const;

function WatchEditor({
  expression,
  onSave,
  onCancel,
}: {
  expression: string;
  onSave: (expression: string) => void;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState(expression);

  function save(event: FormEvent) {
    event.preventDefault();
    const edited = draft.trim();
    if (edited) onSave(edited);
  }

  return (
    <form className="debug-evaluate-form watch-editor" data-debug-input onSubmit={save}>
      <input
        {...INPUT_PROPS}
        aria-label={`Edit watch ${expression}`}
        title="Enter to save, Escape to cancel"
        autoFocus
        value={draft}
        onFocus={(event) => event.target.select()}
        onChange={(event) => setDraft(event.target.value)}
        onKeyDown={(event) => {
          if (event.key !== "Escape") return;
          event.preventDefault();
          event.stopPropagation();
          onCancel();
        }}
      />
    </form>
  );
}

function WatchItem({
  expression,
  inspection,
  language,
  evaluated,
  editing,
  onEditing,
  onEdit,
  onRemove,
}: {
  expression: string;
  inspection?: VariableInspection;
  language: DebugLanguage;
  evaluated?: Evaluated;
  editing: boolean;
  onEditing: (editing: boolean) => void;
  onEdit: (expression: string) => void;
  onRemove: () => void;
}) {
  const item = useRef<HTMLLIElement>(null);
  const editButton = useRef<HTMLButtonElement>(null);

  function closeEditor() {
    flushSync(() => onEditing(false));
    editButton.current?.focus();
  }

  function save(edited: string) {
    if (edited !== expression) onEdit(edited);
    closeEditor();
  }

  function remove() {
    // Keep the keyboard's place in the list.
    const neighbor = item.current?.nextElementSibling ?? item.current?.previousElementSibling;
    neighbor?.querySelector<HTMLElement>(".watch-remove")?.focus();
    onRemove();
  }

  return (
    <li ref={item} className="watch-item">
      <div className="watch-row">
        {editing ? (
          <WatchEditor expression={expression} onSave={save} onCancel={closeEditor} />
        ) : (
          <button
            ref={editButton}
            type="button"
            className="watch-expression"
            aria-label={`Edit watch ${expression}`}
            title={`${expression}\nClick to edit`}
            onClick={() => onEditing(true)}
          >
            {expression}
          </button>
        )}
        <button
          type="button"
          className="watch-remove"
          aria-label={`Remove watch ${expression}`}
          title="Remove"
          onClick={remove}
        >
          <X size={13} strokeWidth={1.8} aria-hidden="true" />
        </button>
      </div>
      {!inspection ? (
        <p className="debug-empty">Available while paused.</p>
      ) : evaluated ? (
        <EvaluationResult
          key={evaluated.pass}
          inspection={inspection}
          language={language}
          result={evaluated.result}
        />
      ) : (
        <p className="debug-empty">Evaluating…</p>
      )}
    </li>
  );
}

/** The side panel's Watch section: expressions evaluated again at every pause. */
export function DebugWatch({
  watches,
  onChange,
  inspection,
  language = "csharp",
  evaluations,
}: {
  watches: WatchExpression[];
  onChange: (watches: WatchExpression[]) => void;
  inspection?: VariableInspection;
  language?: DebugLanguage;
  /** Counts what Evaluate has run, as any of it may have changed a watched value. */
  evaluations: number;
}) {
  const [text, setText] = useState("");
  const [editingId, setEditingId] = useState<number>();
  const input = useRef<HTMLInputElement>(null);
  const evaluated = useWatchResults(watches, inspection, evaluations);

  function change(next: WatchExpression[]) {
    if (next.length === 0) input.current?.focus();
    onChange(next);
  }

  function add(event: FormEvent) {
    event.preventDefault();
    const expression = text.trim();
    if (!expression) return;
    change([...watches, { id: ++lastId, expression }]);
    setText("");
    input.current?.focus();
  }

  return (
    <section className="debug-section debug-watch" aria-label="Watch">
      <div className="debug-section-header">
        <h3 className="debug-section-title">
          <Glasses size={13} strokeWidth={1.8} aria-hidden="true" />
          <span>Watch</span>
        </h3>
        {watches.length > 0 && (
          <button
            type="button"
            className="debug-external-toggle"
            aria-label="Clear all watches"
            title="Remove every watch"
            onClick={() => change([])}
          >
            Clear
          </button>
        )}
      </div>
      <form className="debug-evaluate-form" data-debug-input onSubmit={add}>
        <input
          {...INPUT_PROPS}
          ref={input}
          aria-label="Expression to watch"
          placeholder="Add an expression"
          value={text}
          onChange={(event) => setText(event.target.value)}
        />
        <button type="submit" aria-label="Add watch" disabled={!text.trim()}>
          Add
        </button>
      </form>
      {watches.length > 0 && (
        <div className="debug-section-body">
          <ul className="watch-list" aria-label="Watch expressions">
            {watches.map((watch) => (
              <WatchItem
                key={watch.id}
                expression={watch.expression}
                inspection={inspection}
                language={language}
                evaluated={evaluated(watch)}
                editing={watch.id === editingId}
                onEditing={(editing) => setEditingId(editing ? watch.id : undefined)}
                onEdit={(expression) =>
                  change(watches.map((other) => (other.id === watch.id ? { ...other, expression } : other)))
                }
                onRemove={() => change(watches.filter((other) => other.id !== watch.id))}
              />
            ))}
          </ul>
        </div>
      )}
    </section>
  );
}
