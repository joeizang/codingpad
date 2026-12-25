import { useState } from "react";
import { Bug, Braces, Eye, EyeOff, Layers, SquareTerminal } from "lucide-react";
import { EvaluateBox } from "./DebugEvaluation";
import type { DebugLanguage } from "./debugExpression";
import { DebugVariables, type VariableInspection } from "./DebugVariables";
import type { DebugStackFrame } from "./protocol";

export type DebugSidePanelProps = {
  state: "starting" | "running" | "paused";
  pausedLine: number | null;
  frames: DebugStackFrame[];
  allFrames: DebugStackFrame[];
  selectedFrameId: number | null;
  /** Whether Variables and Evaluate work for the script's language. */
  inspectable?: boolean;
  inspection?: Omit<VariableInspection, "frameId">;
  language?: DebugLanguage;
  onSelectFrame: (frame: DebugStackFrame) => void;
};

/** The script frame that Variables, hover and Evaluate read, if it can be inspected. */
export function frameInspection(
  { state, frames, selectedFrameId }: Pick<DebugSidePanelProps, "state" | "frames" | "selectedFrameId">,
  pause: DebugSidePanelProps["inspection"],
): VariableInspection | undefined {
  const frameId = selectedFrameId ?? frames[0]?.id;
  return state === "paused" && pause && frameId !== undefined &&
    frames.some((frame) => frame.script && frame.id === frameId)
    ? { ...pause, frameId }
    : undefined;
}

function frameLocation(frame: DebugStackFrame): string | null {
  if (frame.line !== null && frame.line > 0) {
    return `Ln ${frame.line}`;
  }
  return null;
}

function externalSourceLabel(source: string | null): string {
  if (!source) return "external";
  const parts = source.split(/[/\\]/);
  return parts[parts.length - 1] || "external";
}

export function DebugSidePanel({
  state,
  pausedLine,
  frames,
  allFrames,
  selectedFrameId,
  inspectable = true,
  inspection,
  language = "csharp",
  onSelectFrame,
}: DebugSidePanelProps) {
  const [showExternal, setShowExternal] = useState(false);
  // A C# evaluation can change what Variables shows, and dncdbg pages a large
  // list by its path, so reload instead of paging a replaced object.
  const [evaluations, setEvaluations] = useState(0);

  const externalCount = Math.max(0, allFrames.length - frames.length);
  const visibleFrames = showExternal && allFrames.length > 0 ? allFrames : frames;
  const topScriptFrameId = frames[0]?.id ?? null;
  const inspected = frameInspection({ state, frames, selectedFrameId }, inspection);

  const statusLabel =
    state === "paused"
      ? pausedLine
        ? `Paused · Ln ${pausedLine}`
        : "Paused"
      : state === "starting"
        ? "Starting…"
        : "Running…";

  return (
    <aside className="debug-side-panel" aria-label="Debugger">
      <div className="debug-panel-header">
        <span className="debug-panel-title">
          <Bug size={14} strokeWidth={1.85} aria-hidden="true" />
          <span>Debug</span>
        </span>
        <span
          className={`debug-panel-status ${state === "paused" ? "is-paused" : ""}`}
        >
          {statusLabel}
        </span>
      </div>
      <div className="debug-panel-sections">
        {inspectable && (
          <>
            <section className="debug-section debug-variables" aria-label="Variables">
              <div className="debug-section-header">
                <h3 className="debug-section-title">
                  <Braces size={13} strokeWidth={1.8} aria-hidden="true" />
                  <span>Variables</span>
                </h3>
              </div>
              <div className="debug-section-body">
                {inspected ? (
                  <DebugVariables
                    key={JSON.stringify([inspected.scriptId, inspected.generation, inspected.frameId, evaluations])}
                    {...inspected}
                  />
                ) : (
                  <p className="debug-empty">Variables not available.</p>
                )}
              </div>
            </section>
            <section className="debug-section debug-evaluate" aria-label="Evaluate">
              <div className="debug-section-header">
                <h3 className="debug-section-title">
                  <SquareTerminal size={13} strokeWidth={1.8} aria-hidden="true" />
                  <span>Evaluate</span>
                </h3>
              </div>
              <EvaluateBox
                inspection={inspected}
                language={language}
                // Evaluating Rust only reads memory, so what Variables shows still holds.
                onEvaluated={language === "csharp" ? () => setEvaluations((count) => count + 1) : undefined}
              />
            </section>
          </>
        )}
        <section className="debug-section debug-call-stack" aria-label="Call stack">
          <div className="debug-section-header">
            <h3 className="debug-section-title">
              <Layers size={13} strokeWidth={1.8} aria-hidden="true" />
              <span>Call stack</span>
              {state === "paused" && frames.length > 0 && (
                <span className="debug-section-count">{frames.length}</span>
              )}
            </h3>
            {state === "paused" && externalCount > 0 && (
              <button
                type="button"
                className={`debug-external-toggle ${showExternal ? "is-active" : ""}`}
                aria-pressed={showExternal}
                title={
                  showExternal
                    ? "Hide external (runtime, library, and kernel) frames"
                    : `Show ${externalCount} external frame${externalCount === 1 ? "" : "s"}`
                }
                onClick={() => setShowExternal((current) => !current)}
              >
                {showExternal ? (
                  <EyeOff size={12} strokeWidth={1.8} aria-hidden="true" />
                ) : (
                  <Eye size={12} strokeWidth={1.8} aria-hidden="true" />
                )}
                <span>External</span>
              </button>
            )}
          </div>
          <div className="debug-section-body">
            {state === "starting" ? (
              <p className="debug-empty">Starting debug session…</p>
            ) : state === "running" ? (
              <p className="debug-empty">Running — pause at a breakpoint to inspect the call stack.</p>
            ) : visibleFrames.length === 0 ? (
              <p className="debug-empty">No script frames available.</p>
            ) : (
              <ol className="call-stack-list" aria-label="Call stack frames">
                {visibleFrames.map((frame, index) => {
                  const loc = frameLocation(frame);
                  const isTop = frame.script && frame.id === topScriptFrameId;
                  const isSelected =
                    frame.script &&
                    (selectedFrameId !== null
                      ? frame.id === selectedFrameId
                      : isTop);
                  if (!frame.script) {
                    const extHint = loc
                      ? `${externalSourceLabel(frame.source)}:${frame.line}`
                      : externalSourceLabel(frame.source);
                    return (
                      <li key={`ext-${frame.id}-${index}`} className="call-stack-item">
                        <div
                          className="call-stack-frame is-external"
                          aria-disabled="true"
                          title={`${frame.name} (external code)`}
                        >
                          <span className="call-stack-name">{frame.name}</span>
                          <span className="call-stack-meta">{extHint}</span>
                        </div>
                      </li>
                    );
                  }
                  return (
                    <li key={`scr-${frame.id}-${index}`} className="call-stack-item">
                      <button
                        type="button"
                        className={`call-stack-frame is-script ${isSelected ? "is-selected" : ""} ${isTop ? "is-top" : ""}`}
                        aria-current={isSelected ? "true" : undefined}
                        title={
                          frame.line
                            ? `${frame.name} — line ${frame.line}`
                            : frame.name
                        }
                        onClick={() => onSelectFrame(frame)}
                      >
                        <span className="call-stack-name">{frame.name}</span>
                        {loc && <span className="call-stack-line">{loc}</span>}
                      </button>
                    </li>
                  );
                })}
              </ol>
            )}
          </div>
        </section>
      </div>
    </aside>
  );
}
