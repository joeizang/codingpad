import { invoke } from "@tauri-apps/api/core";
import { type RefObject, useEffect, useRef, useState } from "react";
import * as monaco from "monaco-editor/editor/editor.api.js";
import { EvaluationResult, type DebugEvaluation } from "./DebugEvaluation";
import { debugExpressionAt, type DebugLanguage } from "./debugExpression";
import type { VariableInspection } from "./DebugVariables";

const OPEN_DELAY = 300;
/** Long enough to move the pointer from the name into the popover. */
const CLOSE_DELAY = 300;
const HEIGHT = 320;

/** Shown with the language server's hover: a member's value would take running code. */
export const MEMBER_HINT =
  "Hovering doesn't run code, so member values aren't shown. Use the Evaluate box.";

/** The value of a local in the paused frame, or null when there is nothing to show. */
export type DebugLookup = (expression: string) => Promise<DebugEvaluation | null>;

export function createDebugLookup(inspection: VariableInspection): DebugLookup {
  // The value hover and the language server's hover ask about the same word.
  const recent = new Map<string, Promise<DebugEvaluation | null>>();
  return (expression) => {
    let reply = recent.get(expression);
    if (!reply) {
      reply = invoke<DebugEvaluation | null>("debug_evaluate", {
        ...inspection,
        expression,
        hover: true,
      }).catch((reason): DebugEvaluation => ({ kind: "error", message: String(reason) }));
      recent.set(expression, reply);
      window.setTimeout(() => recent.delete(expression), 2000);
    }
    return reply;
  };
}

type Shown = { expression: string; x: number; y: number; result: DebugEvaluation };

export function DebugHover({
  editor,
  language = "csharp",
  inspection,
  lookup,
}: {
  editor: RefObject<monaco.editor.IStandaloneCodeEditor | null>;
  language?: DebugLanguage;
  inspection: VariableInspection;
  lookup: DebugLookup;
}) {
  const [shown, setShown] = useState<Shown>();
  const pointer = useRef({ enter: () => {}, leave: () => {} });
  const lookupRef = useRef(lookup);
  lookupRef.current = lookup;

  useEffect(() => {
    const instance = editor.current;
    if (!instance) return;
    let openTimer: number | undefined;
    let closeTimer: number | undefined;
    // The word under the pointer, or the one whose value is on screen.
    let target: string | null = null;
    let visible: string | null = null;

    const stay = () => {
      window.clearTimeout(closeTimer);
      closeTimer = undefined;
    };
    const hide = () => {
      stay();
      visible = null;
      setShown(undefined);
    };
    const close = () => {
      hide();
      window.clearTimeout(openTimer);
      target = null;
    };
    // The delayed close is for the popover on screen. A name the pointer has
    // moved on to is still being looked up, and must not be dropped with it.
    const closeLater = () => {
      closeTimer ??= window.setTimeout(() => (target === visible ? close() : hide()), CLOSE_DELAY);
    };
    const leave = () => {
      window.clearTimeout(openTimer);
      target = visible;
      closeLater();
    };
    pointer.current = { enter: stay, leave };

    const move = instance.onMouseMove?.((event) => {
      const position = event.target.position;
      const model = instance.getModel();
      const found =
        position && model && event.target.type === monaco.editor.MouseTargetType.CONTENT_TEXT
          ? debugExpressionAt(model.getValue(), model.getOffsetAt(position), language)
          : null;
      // A member has no value here: the language server's hover says why.
      if (!position || !found || found.member) {
        leave();
        return;
      }
      const word = `${found.start}:${found.text}`;
      if (word === visible) stay();
      if (word === target) return;
      target = word;
      window.clearTimeout(openTimer);
      if (word === visible) return;
      if (visible) closeLater();
      const { posx: x, posy: y } = event.event;
      openTimer = window.setTimeout(() => {
        void lookupRef.current(found.text).then((result) => {
          if (target !== word || !result) return;
          stay();
          visible = word;
          setShown({ expression: found.text, x, y, result });
        });
      }, OPEN_DELAY);
    });
    const listeners = [
      move,
      instance.onMouseLeave?.(leave),
      instance.onMouseDown?.(close),
      instance.onDidScrollChange?.(close),
      instance.onDidChangeModelContent?.(close),
    ];
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    window.addEventListener("keydown", escape);
    return () => {
      window.removeEventListener("keydown", escape);
      for (const listener of listeners) listener?.dispose();
      close();
    };
  }, [language]);

  if (!shown) return null;
  // Below the pointer, or above it when the window's bottom is too close.
  const above = shown.y + HEIGHT + 16 > window.innerHeight && shown.y > HEIGHT;
  return (
    <div
      className="debug-hover"
      role="tooltip"
      style={{
        left: Math.max(8, Math.min(shown.x, window.innerWidth - 540)),
        ...(above ? { bottom: window.innerHeight - shown.y + 12 } : { top: shown.y + 14 }),
      }}
      onMouseEnter={() => pointer.current.enter()}
      onMouseLeave={() => pointer.current.leave()}
    >
      <div className="debug-hover-title">{shown.expression}</div>
      <EvaluationResult
        key={`${shown.expression}:${shown.x}:${shown.y}`}
        inspection={inspection}
        language={language}
        result={shown.result}
      />
    </div>
  );
}
