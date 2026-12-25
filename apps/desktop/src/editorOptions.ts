import type * as monaco from "monaco-editor/editor/editor.api.js";
import type { DebugLanguage } from "./debugExpression";

/** Options for every script editor. */
export const EDITOR_OPTIONS: monaco.editor.IStandaloneEditorConstructionOptions = {
  fontSize: 14,
  fontFamily: "'JetBrains Mono Variable', 'Cascadia Mono', Consolas, 'DejaVu Sans Mono', monospace",
  fontLigatures: false,
  lineHeight: 24,
  renderLineHighlight: "line",
  minimap: { enabled: false },
  automaticLayout: true,
  // Position hover tooltips and suggestions in viewport coordinates so the
  // boundary between the editor and the Results pane below never clips them.
  fixedOverflowWidgets: true,
  scrollBeyondLastLine: false,
  padding: { top: 16 },
  tabSize: 4,
  // Wrap long lines at the editor's width instead of scrolling sideways.
  // Continuation rows sit one indent deeper so they read as part of the line
  // above; line numbers still count source lines, so tracebacks match.
  wordWrap: "on",
  wrappingIndent: "indent",
  quickSuggestions: { other: true, comments: false, strings: false },
  wordBasedSuggestions: "off",
  suggestOnTriggerCharacters: true,
};

/** Languages with breakpoints, stepping and a call stack. */
export function isDebuggable(language: string): language is DebugLanguage {
  return language === "csharp" || language === "rust";
}

/** Per-language editor options (the glyph margin is for breakpoints). */
export function editorOptionsForLanguage(
  language: string,
): monaco.editor.IStandaloneEditorConstructionOptions {
  return {
    ...EDITOR_OPTIONS,
    glyphMargin: isDebuggable(language),
  };
}
