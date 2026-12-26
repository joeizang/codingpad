import { useEffect, useId, useRef, useState } from "react";
import { CircleAlert } from "lucide-react";
import type { DebugLanguage } from "./debugExpression";
import type { ExceptionFilter } from "./protocol";

const CHOICES: Record<DebugLanguage, { filter: ExceptionFilter; label: string; title: string }[]> = {
  csharp: [
    {
      filter: "user-unhandled",
      label: "Uncaught exceptions",
      title: "Pause where an exception is thrown if the script doesn't catch it. In a script that uses await, choose All exceptions.",
    },
    {
      filter: "all",
      label: "All exceptions",
      title: "Pause where any exception is thrown, even if it is caught",
    },
  ],
  rust: [{ filter: "rust_panic", label: "Panics", title: "Pause where the script panics, even if the panic is caught" }],
  python: [],
  typescript: [
    {
      filter: "uncaught",
      label: "Uncaught exceptions",
      title: "Pause where an exception is thrown if the script doesn't catch it. In an async function that can be at the await that lets it go. To pause where it was thrown, choose All exceptions.",
    },
    {
      filter: "all",
      label: "All exceptions",
      title: "Pause where any exception is thrown, even if it is caught",
    },
  ],
};

export function breaksOnExceptions(language: DebugLanguage): boolean {
  return CHOICES[language].length > 0;
}

/** What to tell the debugger. "All" covers uncaught exceptions, which would otherwise pause twice. */
export function exceptionFilters(language: DebugLanguage, selected: ExceptionFilter[]): ExceptionFilter[] {
  const filters = CHOICES[language].map(({ filter }) => filter).filter((filter) => selected.includes(filter));
  return filters.includes("all") ? ["all"] : filters;
}

type Props = {
  language: DebugLanguage;
  selected: ExceptionFilter[];
  onChange: (selected: ExceptionFilter[]) => void;
};

/** The exceptions that pause the debugger. */
export function ExceptionToggles({ language, selected, onChange }: Props) {
  const all = selected.includes("all");
  return (
    <div className="exception-toggles" role="group" aria-label="Break on">
      {CHOICES[language].map(({ filter, label, title }) => {
        const covered = all && filter !== "all";
        return (
          <label key={filter} title={title}>
            <input
              type="checkbox"
              checked={covered || selected.includes(filter)}
              disabled={covered}
              onChange={(event) =>
                onChange(event.target.checked
                  ? [...selected, filter]
                  : selected.filter((other) => other !== filter))
              }
            />
            <span>{label}</span>
          </label>
        );
      })}
    </div>
  );
}

/** The same choices before Debug starts, when there is no side panel to show them in. */
export function ExceptionsMenu(props: Props) {
  // Fixed to the window, as the bar around the button clips what leaves it.
  const [place, setPlace] = useState<{ top: number; right: number } | null>(null);
  const open = place !== null;
  const menu = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const popover = useId();
  const active = exceptionFilters(props.language, props.selected).length > 0;

  useEffect(() => {
    if (!open) return;
    const close = () => setPlace(null);
    const onPointerDown = (event: MouseEvent) => {
      if (!menu.current?.contains(event.target as Node)) close();
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("resize", close);
    };
  }, [open]);

  return (
    <div
      ref={menu}
      className="exceptions-menu"
      onKeyDown={(event) => {
        if (event.key !== "Escape" || !open) return;
        event.stopPropagation();
        setPlace(null);
        button.current?.focus();
      }}
      onBlur={(event) => {
        // Nothing has focus after a click on a label or in another window.
        const next = event.relatedTarget;
        if (next && !event.currentTarget.contains(next)) setPlace(null);
      }}
    >
      <button
        ref={button}
        type="button"
        className={`pane-action ${active ? "is-active" : ""}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={popover}
        title={active ? "Debug pauses on exceptions" : "Choose the exceptions that pause Debug"}
        onClick={(event) => {
          const rect = event.currentTarget.getBoundingClientRect();
          setPlace(open ? null : {
            top: rect.bottom + 4,
            right: document.documentElement.clientWidth - rect.right,
          });
        }}
      >
        <CircleAlert size={14} strokeWidth={1.75} aria-hidden="true" />
        <span>Exceptions</span>
      </button>
      {place && (
        <div id={popover} role="dialog" aria-label="Exceptions" className="exceptions-popover" style={place}>
          <ExceptionToggles {...props} />
        </div>
      )}
    </div>
  );
}
