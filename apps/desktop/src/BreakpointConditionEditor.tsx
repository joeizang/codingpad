import { useRef, useState } from "react";
import type { DebugLanguage } from "./debugExpression";
import type { EditorBreakpoint } from "./protocol";
import { languageLabel } from "./scriptLanguages";

export function BreakpointConditionEditor({
  breakpoint,
  language = "csharp",
  onClose,
  onSave,
  onRemove,
}: {
  breakpoint: EditorBreakpoint;
  language?: DebugLanguage;
  onClose: () => void;
  onSave: (condition: string) => void;
  /** Absent while the breakpoint has not been created yet. */
  onRemove?: () => void;
}) {
  const [condition, setCondition] = useState(breakpoint.condition ?? "");
  const input = useRef<HTMLInputElement>(null);
  const save = useRef<HTMLButtonElement>(null);

  return (
    <div className="modal-backdrop" onMouseDown={(event) => {
      if (event.target === event.currentTarget) onClose();
    }}>
      <form
        className="modal breakpoint-condition-editor"
        role="dialog"
        aria-modal="true"
        aria-labelledby="breakpoint-condition-heading"
        onSubmit={(event) => {
          event.preventDefault();
          onSave(condition);
        }}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onClose();
          } else if (event.key === "Tab") {
            if (event.shiftKey && event.target === input.current) {
              event.preventDefault();
              save.current?.focus();
            } else if (!event.shiftKey && event.target === save.current) {
              event.preventDefault();
              input.current?.focus();
            }
          }
        }}
      >
        <header className="modal-heading">
          <h2 id="breakpoint-condition-heading">Breakpoint on line {breakpoint.line}</h2>
        </header>
        <label htmlFor="breakpoint-condition">{languageLabel(language)} condition</label>
        <input
          ref={input}
          id="breakpoint-condition"
          autoFocus
          spellCheck={false}
          placeholder={language === "typescript" ? "i === 50" : "i == 50"}
          value={condition}
          aria-invalid={Boolean(breakpoint.error)}
          aria-describedby={breakpoint.error ? "breakpoint-condition-error" : undefined}
          onChange={(event) => setCondition(event.target.value)}
        />
        {breakpoint.error && (
          <p id="breakpoint-condition-error" className="breakpoint-condition-error" role="alert">
            {breakpoint.error}
          </p>
        )}
        <p className="modal-note">Leave empty for an unconditional breakpoint.</p>
        <div className="modal-actions">
          {onRemove && (
            <button type="button" className="section-action" onClick={onRemove}>Remove breakpoint</button>
          )}
          <button type="button" className="section-action" onClick={onClose}>Cancel</button>
          <button type="submit" className="section-action" ref={save}>Save</button>
        </div>
      </form>
    </div>
  );
}
