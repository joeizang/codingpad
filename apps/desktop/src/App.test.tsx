import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, onTestFinished, test, vi } from "vitest";
import App from "./App";
import { resetPendingCrashForTests } from "./crash";
import type { DebugEvent, EditorBreakpoint, KernelEvent } from "./protocol";
import { resetUpdateCheckForTests } from "./updates";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke,
  Channel: class {
    onmessage = (_: KernelEvent) => {};
  },
}));
const dialog = vi.hoisted(() => ({
  open: vi.fn(),
  save: vi.fn(),
  ask: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: dialog.open,
  save: dialog.save,
  ask: dialog.ask,
}));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onCloseRequested: vi.fn().mockResolvedValue(() => {}),
  }),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
vi.mock("./CodeEditor", () => ({
  default: ({
    source,
    onChange,
    onDiagnostics,
    toolchainVersion,
    compileDiagnostics,
    breakpoints,
    pausedLine,
    inspectedLine,
    inspection,
    onToggleBreakpoint,
    onEditBreakpoint,
  }: {
    inspection?: { generation: number; frameId: number };
    toolchainVersion?: number;
    compileDiagnostics?: { message: string }[];
    breakpoints?: EditorBreakpoint[];
    pausedLine?: number | null;
    inspectedLine?: number | null;
    onToggleBreakpoint?: (line: number) => void;
    onEditBreakpoint?: (line: number) => void;
    source: string;
    onChange: (source: string) => void;
    onDiagnostics?: (summary: {
      errors: number;
      warnings: number;
      message?: string;
    }) => void;
  }) => (
    <div>
      <span data-testid="compiler-diagnostics">{compileDiagnostics?.map((d) => d.message).join(";")}</span>
      <span data-testid="editor-breakpoints">{breakpoints?.map(({ line }) => line).join(",")}</span>
      <span data-testid="editor-paused-line">{pausedLine ?? ""}</span>
      <span data-testid="editor-inspected-line">{inspectedLine ?? ""}</span>
      <span data-testid="editor-inspection">{inspection ? `${inspection.generation}:${inspection.frameId}` : ""}</span>
      {onToggleBreakpoint && (
        <>
          <button
            type="button"
            aria-label="Toggle breakpoint line 2"
            onClick={() => onToggleBreakpoint(2)}
          />
          <button
            type="button"
            aria-label="Toggle breakpoint line 4"
            onClick={() => onToggleBreakpoint(4)}
          />
        </>
      )}
      {onEditBreakpoint && (
        <button type="button" onClick={() => onEditBreakpoint(2)}>
          {breakpoints?.some(({ line }) => line === 2)
            ? "Edit breakpoint line 2"
            : "Add conditional breakpoint line 2"}
        </button>
      )}
      <textarea
        aria-label="Code"
        data-toolchain-version={toolchainVersion}
        value={source}
        onChange={(e) => onChange(e.target.value)}
      />
      {onDiagnostics && (
        <button
          aria-label="Diagnostics"
          onClick={() => onDiagnostics({ errors: 1, warnings: 2 })}
        />
      )}
    </div>
  ),
}));
beforeEach(() => {
  invoke.mockReset();
  resetUpdateCheckForTests();
  resetPendingCrashForTests();
  dialog.open.mockReset();
  dialog.save.mockReset();
  dialog.ask.mockReset();
  dialog.ask.mockResolvedValue(true);
  localStorage.clear();
});

test("hiding the sidebar moves focus to the toggle and preserves the expanded library tree", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder")
      return args.path === "/library"
        ? [{ name: "sub", path: "/library/sub", isDir: true }]
        : [{ name: "x.py", path: "/library/sub/x.py", isDir: false }];
    return undefined;
  });
  render(<App />);

  const sidebar = screen.getByRole("complementary", { name: "Library" });
  const toggle = screen.getByRole("button", { name: "Hide sidebar" });
  expect(toggle).toHaveAttribute("aria-controls", sidebar.id);
  expect(sidebar.id).not.toBe("");
  expect(toggle).toHaveAttribute("aria-expanded", "true");

  fireEvent.click(await within(sidebar).findByRole("button", { name: /sub/ }));
  const file = await within(sidebar).findByRole("button", { name: "x.py" });
  const folderCalls = () =>
    invoke.mock.calls.filter(([command]) => command === "list_folder");
  expect(folderCalls()).toHaveLength(2);
  file.focus();
  expect(file).toHaveFocus();
  fireEvent.keyDown(file, { key: "b", ctrlKey: true });
  expect(toggle).toHaveFocus();
  expect(toggle).toHaveAccessibleName("Show sidebar");
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect(sidebar).toBeInTheDocument();
  expect(sidebar).toHaveAttribute("hidden");
  expect(file).not.toBeVisible();

  fireEvent.click(toggle);
  expect(toggle).toHaveAccessibleName("Hide sidebar");
  expect(toggle).toHaveAttribute("aria-expanded", "true");
  expect(sidebar).toBeVisible();
  expect(file).toBeVisible();
  expect(folderCalls()).toHaveLength(2);
});

test("the sidebar shortcut bubbles from the focused editor", () => {
  invoke.mockResolvedValue(undefined);
  render(<App />);
  const pane = screen.getByRole("region", { name: "Python editor" });
  const editor = within(pane).getByLabelText("Code");
  const editorKeyDown = vi.fn();
  editor.addEventListener("keydown", editorKeyDown);
  editor.focus();

  expect(fireEvent.keyDown(editor, { key: "b", ctrlKey: true })).toBe(false);
  expect(screen.getByRole("button", { name: "Show sidebar" })).toBeInTheDocument();
  expect(fireEvent.keyDown(editor, { key: "b", metaKey: true })).toBe(false);
  expect(screen.getByRole("button", { name: "Hide sidebar" })).toBeInTheDocument();
  expect(editorKeyDown).toHaveBeenCalledTimes(2);
  expect(editor).toHaveFocus();
});

test("the sidebar shortcut is ignored while a modal is open", async () => {
  invoke.mockResolvedValue([]);
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Connections" }));
  const modal = screen.getByRole("dialog", { name: "Connections" });
  const close = within(modal).getByRole("button", { name: "Close connections" });
  close.focus();

  expect(fireEvent.keyDown(close, { key: "b", ctrlKey: true })).toBe(true);
  expect(screen.getByRole("button", { name: "Hide sidebar" })).toBeInTheDocument();
  await act(async () => {
    fireEvent.click(close);
  });
  expect(fireEvent.keyDown(window, { key: "b", ctrlKey: true })).toBe(false);
  expect(screen.getByRole("button", { name: "Show sidebar" })).toBeInTheDocument();
});

test("the sidebar preference is restored after remounting", () => {
  invoke.mockResolvedValue(undefined);
  const app = render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Hide sidebar" }));
  expect(localStorage.getItem("codingpad.sidebarCollapsed")).toBe("true");
  app.unmount();

  render(<App />);
  const toggle = screen.getByRole("button", { name: "Show sidebar" });
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect(screen.getByRole("complementary", { hidden: true })).toHaveAttribute("hidden");
});

test("the sidebar toggle works when storage reads and writes throw", () => {
  invoke.mockResolvedValue(undefined);
  const error = new Error("storage unavailable");
  const getItem = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw error;
  });
  const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw error;
  });
  render(<App />);

  const toggle = screen.getByRole("button", { name: "Hide sidebar" });
  fireEvent.click(toggle);
  expect(toggle).toHaveAccessibleName("Show sidebar");
  expect(getItem).toHaveBeenCalledWith("codingpad.sidebarCollapsed");
  expect(setItem).toHaveBeenCalledWith("codingpad.sidebarCollapsed", "true");
});

test("a narrow window starts hidden and keeps sidebar changes for the session", () => {
  invoke.mockResolvedValue(undefined);
  localStorage.setItem("codingpad.sidebarCollapsed", "false");
  const setItem = vi.spyOn(Storage.prototype, "setItem");
  const query = Object.assign(new EventTarget(), { matches: true });
  vi.stubGlobal("matchMedia", () => query);
  const app = render(<App />);

  const toggle = screen.getByRole("button", { name: "Show sidebar" });
  expect(toggle).toHaveAttribute("aria-expanded", "false");

  act(() => {
    query.matches = false;
    query.dispatchEvent(Object.assign(new Event("change"), { matches: false }));
  });
  expect(toggle).toHaveAccessibleName("Hide sidebar");
  const connections = screen.getByRole("button", { name: "Connections" });
  connections.focus();
  act(() => {
    query.matches = true;
    query.dispatchEvent(Object.assign(new Event("change"), { matches: true }));
  });
  expect(toggle).toHaveAccessibleName("Show sidebar");
  expect(toggle).toHaveFocus();

  fireEvent.click(toggle);
  expect(screen.getByRole("complementary", { name: "Library" })).toBeVisible();
  fireEvent.click(toggle);
  expect(toggle).toHaveAccessibleName("Show sidebar");
  fireEvent.click(toggle);
  expect(toggle).toHaveAccessibleName("Hide sidebar");
  expect(setItem).not.toHaveBeenCalled();
  app.unmount();

  render(<App />);
  expect(screen.getByRole("button", { name: "Show sidebar" })).toBeInTheDocument();
});

/** Opens the new-script panel and creates a script in `language`. */
function createScript(language: "Python" | "C#" | "TypeScript" | "Rust" | "SQL" = "Python") {
  const nav = screen.getByRole("navigation", { name: "Open scripts" });
  fireEvent.click(within(nav).getByRole("button", { name: "New script" }));
  fireEvent.click(screen.getByRole("radio", { name: language }));
  fireEvent.click(screen.getByRole("button", { name: /^Create / }));
}

test("a newer release shows a notice linking to its page", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "check_for_update")
      return {
        version: "0.2.0",
        url: "https://github.com/joeizang/codingpad/releases/tag/v0.2.0",
      };
    return undefined;
  });
  render(<App />);
  expect(
    await screen.findByText("CodingPad 0.2.0 is available."),
  ).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "View release" })).toHaveAttribute(
    "href",
    "https://github.com/joeizang/codingpad/releases/tag/v0.2.0",
  );
});

test("a current build shows no notice", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "check_for_update") return null;
    return undefined;
  });
  render(<App />);
  await waitFor(() =>
    expect(
      invoke.mock.calls.filter(([command]) => command === "check_for_update"),
    ).toHaveLength(1),
  );
  expect(screen.queryByText(/is available\./)).not.toBeInTheDocument();
});

test("a failed update check stays silent and leaves the app working", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "check_for_update") throw new Error("offline");
    return undefined;
  });
  render(<App />);
  expect(screen.getByRole("button", { name: "Run" })).toBeInTheDocument();
  await waitFor(() =>
    expect(
      invoke.mock.calls.filter(([command]) => command === "check_for_update"),
    ).toHaveLength(1),
  );
  expect(screen.queryByText(/is available\./)).not.toBeInTheDocument();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

test("type diagnostics are shown without disabling Run", async () => {
  invoke.mockResolvedValue({ ok: true });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Diagnostics" }));
  expect(screen.getByText("1 error · 2 warnings")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Run" })).toBeEnabled();
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  expect(
    invoke.mock.calls.filter(([command]) => command === "run_script"),
  ).toHaveLength(1);
});

test("Run renders streamed text, structured dumps and completion", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return undefined;
    args.onEvent.onmessage({
      method: "stream",
      params: { runId: 1, stream: "stdout", text: "Hello!\n" },
    });
    args.onEvent.onmessage({
      method: "dump",
      params: {
        runId: 1,
        node: {
          kind: "object",
          type: "dict",
          fields: [{ name: "answer", value: { kind: "primitive", v: 42 } }],
          truncated: false,
        },
      },
    });
    return { ok: true };
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Finished");
  expect(screen.getByText("Hello!")).toBeInTheDocument();
  expect(screen.getByText("answer")).toBeInTheDocument();
  expect(screen.getByText("42")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith(
    "run_script",
    expect.objectContaining({
      scriptId: expect.stringMatching(/^scratch-/),
      source: expect.stringContaining("from codingpad import dump"),
    }),
  );
});

test("startup failure is visible and Run becomes available again", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "run_script")
      throw "uv was not found. Install uv and restart CodingPad.";
    return undefined;
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "uv was not found",
  );
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Run" })).toBeEnabled(),
  );
});

test("tabs preserve source and close their kernel", async () => {
  invoke.mockResolvedValue(undefined);
  render(<App />);
  fireEvent.change(screen.getByLabelText("Code"), {
    target: { value: "a = 1" },
  });
  createScript();
  expect(screen.getByLabelText("Code")).not.toHaveValue("a = 1");
  fireEvent.click(screen.getByRole("button", { name: "Scratch 1.py" }));
  expect(screen.getByLabelText("Code")).toHaveValue("a = 1");
  fireEvent.click(screen.getByRole("button", { name: "Close Scratch 1.py" }));
  await waitFor(() =>
    expect(
      screen.queryByRole("button", { name: "Scratch 1.py" }),
    ).not.toBeInTheDocument(),
  );
  expect(invoke).toHaveBeenCalledWith(
    "close_script",
    expect.objectContaining({
      scriptId: expect.stringMatching(/^scratch-/),
    }),
  );
});

test("Run and Debug wait while a tab is closing", async () => {
  let finishClose!: () => void;
  invoke.mockImplementation(async (command: string) => {
    if (command === "close_script") {
      return await new Promise<void>((resolve) => {
        finishClose = resolve;
      });
    }
    return undefined;
  });
  render(<App />);
  createScript("C#");
  fireEvent.click(screen.getByRole("button", { name: "Close Scratch 1.py" }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("close_script", expect.anything()),
  );
  expect(screen.getByRole("button", { name: /^Run/ })).toBeDisabled();
  expect(screen.getByRole("button", { name: /^Debug/ })).toBeDisabled();
  await act(async () => finishClose());
  await waitFor(() =>
    expect(screen.getByRole("button", { name: /^Run/ })).toBeEnabled(),
  );
  expect(invoke).not.toHaveBeenCalledWith("run_script", expect.anything());
});

test("running script cannot be submitted twice", async () => {
  let finish!: (value: { ok: boolean }) => void;
  invoke.mockReturnValue(
    new Promise((resolve) => {
      finish = resolve;
    }),
  );
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  expect(screen.queryByRole("button", { name: "Run" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
  finish({ ok: true });
  await screen.findByText("Finished");
  expect(screen.getByRole("button", { name: "Run" })).toBeEnabled();
  expect(
    invoke.mock.calls.filter(([command]) => command === "run_script"),
  ).toHaveLength(1);
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

test("many stream fragments flush once per animation frame and at completion", async () => {
  let callback!: FrameRequestCallback;
  const schedule = vi.fn((next: FrameRequestCallback) => {
    callback = next;
    return 1;
  });
  vi.stubGlobal("requestAnimationFrame", schedule);
  vi.stubGlobal("cancelAnimationFrame", vi.fn());
  let channel!: { onmessage: (event: KernelEvent) => void };
  let finish!: (value: { ok: boolean }) => void;
  invoke.mockImplementation((command, args) => {
    if (
      command === "load_library_settings" ||
      command === "list_samples" ||
      command === "check_for_update" ||
      command === "list_connections" ||
      command === "list_secrets" ||
      command === "take_pending_crash"
    )
      return Promise.resolve(undefined);
    channel = args.onEvent;
    return new Promise((resolve) => {
      finish = resolve;
    });
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  act(() => {
    for (let index = 0; index < 1000; index++) {
      channel.onmessage({
        method: "stream",
        params: { runId: 1, stream: "stdout", text: `${index}\n` },
      });
    }
  });
  expect(schedule).toHaveBeenCalledTimes(1);
  expect(screen.queryByText(/999/)).not.toBeInTheDocument();
  act(() => callback(0));
  expect(screen.getByText(/999/)).toBeInTheDocument();
  await act(async () => {
    channel.onmessage({
      method: "stream",
      params: { runId: 1, stream: "stdout", text: "final fragment" },
    });
    finish({ ok: true });
  });
  expect(screen.getByText(/final fragment/)).toBeInTheDocument();
  expect(screen.getByText("Finished")).toBeInTheDocument();
});

test("collapsed dump stays attached to its output when old blocks are dropped", async () => {
  let channel!: { onmessage: (event: KernelEvent) => void };
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return undefined;
    channel = args.onEvent;
    for (let index = 0; index < 500; index++) {
      channel.onmessage({
        method: "dump",
        params: {
          runId: 1,
          node:
            index === 10
              ? {
                  kind: "list",
                  type: "keep collapsed",
                  items: [],
                  truncated: false,
                }
              : { kind: "primitive", v: index },
        },
      });
    }
    return { ok: true };
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Finished");
  const details = screen.getByText(/keep collapsed/).closest("details")!;
  fireEvent.click(details.querySelector("summary")!);
  expect(details.open).toBe(false);
  act(() =>
    channel.onmessage({
      method: "dump",
      params: { runId: 1, node: { kind: "primitive", v: 500 } },
    }),
  );
  await screen.findByText("500");
  expect(screen.getByText(/keep collapsed/).closest("details")).toBe(details);
  expect(details.open).toBe(false);
});

test("late events from an earlier run cannot contaminate a rerun", async () => {
  const channels: { onmessage: (event: KernelEvent) => void }[] = [];
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return undefined;
    channels.push(args.onEvent);
    return { ok: true };
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Finished");
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await waitFor(() =>
    expect(
      invoke.mock.calls.filter(([command]) => command === "run_script"),
    ).toHaveLength(2),
  );
  await act(async () => {
    channels[0].onmessage({
      method: "stream",
      params: { runId: 1, stream: "stdout", text: "stale output" },
    });
    channels[1].onmessage({
      method: "stream",
      params: { runId: 2, stream: "stdout", text: "current output" },
    });
  });
  await screen.findByText("current output");
  expect(screen.queryByText("stale output")).not.toBeInTheDocument();
});

test("live dump updates replace their inner block and keep the badge", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return undefined;
    args.onEvent.onmessage({
      method: "dump",
      params: {
        runId: 1,
        node: {
          id: "wrapper",
          kind: "live",
          node: { id: "inner", kind: "primitive", v: 1 },
        },
      },
    });
    args.onEvent.onmessage({
      method: "dump_update",
      params: {
        runId: 1,
        nodeId: "inner",
        node: { id: "inner-2", kind: "primitive", v: 2 },
      },
    });
    return { ok: true };
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Finished");
  expect(screen.getByText("2")).toBeInTheDocument();
  expect(screen.queryByText("1")).not.toBeInTheDocument();
  expect(screen.getByText("live")).toBeInTheDocument();
});

test("live updates share the animation-frame batch instead of re-rendering each", async () => {
  let callback!: FrameRequestCallback;
  const schedule = vi.fn((next: FrameRequestCallback) => {
    callback = next;
    return 1;
  });
  vi.stubGlobal("requestAnimationFrame", schedule);
  vi.stubGlobal("cancelAnimationFrame", vi.fn());
  let channel!: { onmessage: (event: KernelEvent) => void };
  let finish!: (value: { ok: boolean }) => void;
  invoke.mockImplementation((command, args) => {
    if (
      command === "load_library_settings" ||
      command === "list_samples" ||
      command === "check_for_update" ||
      command === "list_connections" ||
      command === "list_secrets" ||
      command === "take_pending_crash"
    )
      return Promise.resolve(undefined);
    channel = args.onEvent;
    return new Promise((resolve) => {
      finish = resolve;
    });
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  act(() => {
    channel.onmessage({
      method: "dump",
      params: {
        runId: 1,
        node: {
          id: "wrapper",
          kind: "live",
          node: { id: "inner", kind: "primitive", v: 0 },
        },
      },
    });
    for (let index = 1; index <= 100; index++) {
      channel.onmessage({
        method: "dump_update",
        params: {
          runId: 1,
          nodeId: "inner",
          node: { id: `inner-${index}`, kind: "primitive", v: index },
        },
      });
    }
  });
  expect(schedule).toHaveBeenCalledTimes(1);
  expect(screen.queryByText("100")).not.toBeInTheDocument();
  act(() => callback(0));
  expect(screen.getByText("100")).toBeInTheDocument();
  await act(async () => finish({ ok: true }));
  expect(screen.getByText("Finished")).toBeInTheDocument();
});

test("Stop keeps results and reports a forced restart clearing the cache", async () => {
  let finish: (value: unknown) => void = () => {};
  invoke.mockImplementation((command, args) => {
    if (command === "run_script") {
      args.onEvent.onmessage({
        method: "stream",
        params: { runId: 1, stream: "stdout", text: "before stop" },
      });
      return new Promise((resolve) => {
        finish = resolve;
      });
    }
    if (command === "stop_script") {
      finish({ ok: false, stopped: true, cacheCleared: true });
    }
    return Promise.resolve();
  });
  render(<App />);
  expect(screen.queryByRole("button", { name: "Stop" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  expect(screen.getByRole("button", { name: "Reset" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Stop" }));
  await screen.findByText("Stopped · cache cleared");
  expect(screen.getByText("before stop")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith(
    "stop_script",
    expect.objectContaining({
      scriptId: expect.stringMatching(/^scratch-/),
    }),
  );
  expect(screen.getByRole("button", { name: "Run" })).toBeEnabled();
});

test("Reset clears old output and targets only the active script", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "run_script") {
      args.onEvent.onmessage({
        method: "stream",
        params: { runId: 1, stream: "stdout", text: "old output" },
      });
      return { ok: true };
    }
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Finished");
  fireEvent.click(screen.getByRole("button", { name: "Reset" }));
  await screen.findByText("Reset · cache cleared");
  expect(screen.queryByText("old output")).not.toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith(
    "reset_script",
    expect.objectContaining({
      scriptId: expect.stringMatching(/^scratch-/),
    }),
  );
});

test("a run finishing successfully during Stop still shows Finished", async () => {
  let finish: (value: unknown) => void = () => {};
  invoke.mockImplementation((command) => {
    if (command === "run_script")
      return new Promise((resolve) => {
        finish = resolve;
      });
    if (command === "stop_script")
      finish({ ok: true, stopped: false, cacheCleared: false });
    return Promise.resolve();
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  fireEvent.click(screen.getByRole("button", { name: "Stop" }));
  await screen.findByText("Finished");
  expect(screen.queryByText("Stopped")).not.toBeInTheDocument();
});

test("package preparation diagnostics remain visible when installation fails", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return undefined;
    args.onEvent.onmessage({
      method: "stream",
      params: { runId: 0, stream: "stderr", text: "Preparing Python packages…\nerror: No solution found" },
    });
    throw "Python package preparation failed. See uv output in Results.";
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("package preparation failed");
  expect(screen.getByText(/No solution found/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Run" })).toBeEnabled();
});

test("opens a library script and preserves its header when saving", async () => {
  const source = "# codingpad: connection=northwind\nprint(1)\n";
  invoke.mockImplementation(async (command, args) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder")
      return args.path === "/library"
        ? [{ name: "hello.py", path: "/library/hello.py", isDir: false }]
        : [];
    if (command === "read_script")
      return {
        path: "/library/hello.py",
        name: "hello.py",
        source,
      };
    if (command === "write_script")
      return {
        path: args.path,
        name: "hello.py",
        source: args.source,
      };
    if (command === "run_script") return { ok: true };
    return undefined;
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "hello.py" }));
  await waitFor(() =>
    expect(screen.getByLabelText("Code")).toHaveValue(source),
  );
  expect(screen.getByText("northwind", { selector: ".context-item b" })).toBeInTheDocument();

  fireEvent.change(screen.getByLabelText("Code"), {
    target: { value: "# codingpad: connection=other\nprint(1)\n" },
  });
  expect(screen.getByText("other", { selector: ".context-item b" })).toBeInTheDocument();

  const edited = "# codingpad: connection=other\nprint(2)\n";
  fireEvent.change(screen.getByLabelText("Code"), { target: { value: edited } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("write_script", {
      path: "/library/hello.py",
      source: edited,
    }),
  );
  expect(screen.getByText("/library/hello.py")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith(
    "run_script", expect.objectContaining({ path: "/library/hello.py", source: edited }),
  ));
  await screen.findByText("Finished");
});

test("a scratch script saves through the dialog, then saves in place", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") return [];
    if (command === "write_script")
      return {
        path: args.path,
        name: "Saved.py",
        source: args.source,
      };
    return undefined;
  });
  dialog.save.mockResolvedValue("/library/Saved.py");
  render(<App />);
  await screen.findByText("Library");
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(dialog.save).toHaveBeenCalledWith(
      expect.objectContaining({ defaultPath: "/library/Scratch 1.py" }),
    ),
  );
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("write_script", {
      path: "/library/Saved.py",
      source: expect.stringContaining("from codingpad import dump"),
    }),
  );
  expect(screen.getByRole("button", { name: "Saved.py" })).toBeInTheDocument();

  fireEvent.change(screen.getByLabelText("Code"), {
    target: { value: "print(2)" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("write_script", {
      path: "/library/Saved.py",
      source: "print(2)",
    }),
  );
  expect(dialog.save).toHaveBeenCalledTimes(1);
});

test("pinned folders can be added and removed", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") return [];
    return undefined;
  });
  dialog.open.mockResolvedValue("/pinned");
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Pin folder" }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("save_library_settings", {
      settings: { libraryPath: "/library", pinnedFolders: ["/pinned"] },
    }),
  );
  fireEvent.click(await screen.findByRole("button", { name: "Unpin pinned" }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("save_library_settings", {
      settings: { libraryPath: "/library", pinnedFolders: [] },
    }),
  );
});

test("saving keeps the tab dirty when the editor changes during the write", async () => {
  let finishWrite!: () => void;
  invoke.mockImplementation((command, args) => {
    if (command === "load_library_settings")
      return Promise.resolve({ libraryPath: "/library", pinnedFolders: [] });
    if (command === "list_folder") return Promise.resolve([]);
    if (command === "write_script")
      return new Promise((resolve) => {
        finishWrite = () =>
          resolve({
            path: "/library/x.py",
            name: "x.py",
            source: args.source,
          });
      });
    return Promise.resolve(undefined);
  });
  dialog.save.mockResolvedValue("/library/x.py");
  render(<App />);
  await screen.findByText("Library");
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(
      invoke.mock.calls.some(([command]) => command === "write_script"),
    ).toBe(true),
  );
  fireEvent.change(screen.getByLabelText("Code"), {
    target: { value: "print('new')" },
  });
  await act(async () => finishWrite());
  await waitFor(() =>
    expect(document.querySelector(".dirty-dot")).toBeInTheDocument(),
  );
});

test("closing a dirty tab asks first and keeps it when cancelled", async () => {
  invoke.mockResolvedValue(undefined);
  dialog.ask.mockResolvedValueOnce(false).mockResolvedValue(true);
  render(<App />);
  fireEvent.change(screen.getByLabelText("Code"), {
    target: { value: "a = 1" },
  });
  createScript();
  fireEvent.click(screen.getByRole("button", { name: "Close Scratch 1.py" }));
  await waitFor(() =>
    expect(dialog.ask).toHaveBeenCalledWith(
      expect.stringContaining("Discard unsaved changes"),
      expect.objectContaining({ kind: "warning" }),
    ),
  );
  expect(
    screen.getByRole("button", { name: "Scratch 1.py" }),
  ).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Close Scratch 1.py" }));
  await waitFor(() =>
    expect(
      screen.queryByRole("button", { name: "Scratch 1.py" }),
    ).not.toBeInTheDocument(),
  );
});

test.each([
  { file: "notes.txt", runnable: false },
  { file: "script.rs", runnable: true },
])("$file opens with the expected Run availability", async ({ file, runnable }) => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder")
      return [{ name: file, path: `/library/${file}`, isDir: false }];
    if (command === "read_script")
      return {
        path: `/library/${file}`,
        name: file,
        source: "fn main() {}",
      };
    if (command === "run_script") return { ok: true };
    return undefined;
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: file }));
  await waitFor(() =>
    expect(screen.getByLabelText("Code")).toHaveValue("fn main() {}"),
  );
  const run = screen.getByRole("button", { name: "Run" });
  if (!runnable) {
    expect(run).toBeDisabled();
    return;
  }
  fireEvent.click(run);
  await screen.findByText("Finished");
  expect(invoke).toHaveBeenCalledWith("run_script", expect.objectContaining({
    language: "rust", path: "/library/script.rs", source: "fn main() {}",
  }));
});

test("a rapid double-open only reads the file once", async () => {
  let finishRead!: () => void;
  let reads = 0;
  invoke.mockImplementation((command) => {
    if (command === "load_library_settings")
      return Promise.resolve({ libraryPath: "/library", pinnedFolders: [] });
    if (command === "list_folder")
      return Promise.resolve([
        { name: "x.py", path: "/library/x.py", isDir: false },
      ]);
    if (command === "read_script") {
      reads += 1;
      return new Promise((resolve) => {
        finishRead = () =>
          resolve({
            path: "/library/x.py",
            name: "x.py",
            source: "print(1)",
          });
      });
    }
    return Promise.resolve(undefined);
  });
  render(<App />);
  const file = await screen.findByRole("button", { name: "x.py" });
  fireEvent.click(file);
  fireEvent.click(file);
  await act(async () => finishRead());
  expect(reads).toBe(1);
  await waitFor(() => expect(document.querySelectorAll(".tab")).toHaveLength(2));
});

test("changing the library removes that path from pinned folders", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: ["/pinned"] };
    if (command === "list_folder") return [];
    return undefined;
  });
  dialog.open.mockResolvedValue("/pinned");
  render(<App />);
  fireEvent.click(
    await screen.findByRole("button", { name: "Change library folder" }),
  );
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("save_library_settings", {
      settings: { libraryPath: "/pinned", pinnedFolders: [] },
    }),
  );
});

test("saving refreshes the tree without collapsing an expanded folder", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder")
      return args.path === "/library"
        ? [{ name: "sub", path: "/library/sub", isDir: true }]
        : [{ name: "x.py", path: "/library/sub/x.py", isDir: false }];
    if (command === "read_script")
      return {
        path: "/library/sub/x.py",
        name: "x.py",
        source: "print(1)",
      };
    if (command === "write_script")
      return {
        path: args.path,
        name: "x.py",
        source: args.source,
      };
    return undefined;
  });
  render(<App />);
  const sub = await screen.findByRole("button", { name: /sub/ });
  fireEvent.click(sub);
  expect(sub).toHaveAttribute("aria-expanded", "true");
  fireEvent.click(await screen.findByRole("button", { name: "x.py" }));
  await waitFor(() =>
    expect(screen.getByLabelText("Code")).toHaveValue("print(1)"),
  );
  fireEvent.change(screen.getByLabelText("Code"), {
    target: { value: "print(2)" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(
      invoke.mock.calls.some(([command]) => command === "write_script"),
    ).toBe(true),
  );
  expect(screen.getByRole("button", { name: /sub/ })).toHaveAttribute(
    "aria-expanded",
    "true",
  );
});

test("samples open as unsaved copies and keep their original source", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") return [];
    if (command === "list_samples")
      return [
        {
          id: "python/hello",
          name: "hello.py",
          title: "Hello, world!",
          language: "python",
          source: "print('from the sample')",
        },
        {
          id: "typescript/hello",
          name: "hello.ts",
          title: "Hello, TypeScript!",
          language: "typescript",
          source: "console.log('from the TypeScript sample')",
        },
      ];
    if (command === "run_script") return { ok: true };
    return undefined;
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Samples" }));
  fireEvent.click(
    await screen.findByRole("button", { name: /^Hello, world!/ }),
  );
  expect(screen.getByLabelText("Code")).toHaveValue("print('from the sample')");
  expect(screen.getByText(/Sample copy/)).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Code"), {
    target: { value: "print('my copy')" },
  });
  // Reopening the sample focuses the existing copy instead of discarding edits.
  fireEvent.click(screen.getByRole("button", { name: /^Hello, world!/ }));
  expect(screen.getByLabelText("Code")).toHaveValue("print('my copy')");

  fireEvent.click(screen.getByRole("button", { name: /TypeScript.*1/ }));
  fireEvent.click(screen.getByRole("button", { name: /^Hello, TypeScript!/ }));
  expect(screen.getByLabelText("Code")).toHaveValue(
    "console.log('from the TypeScript sample')",
  );
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "run_script",
      expect.objectContaining({
        language: "typescript",
        source: "console.log('from the TypeScript sample')",
      }),
    ),
  );
});

test("a failed sample list is reported in the Samples section", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") return [];
    if (command === "list_samples") throw "Could not list samples";
    return undefined;
  });
  render(<App />);
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Could not list samples",
  );
  expect(screen.getByRole("heading", { name: "Samples" })).toBeInTheDocument();
});

test("a failed refresh shows an error but keeps the last tree", async () => {
  let listings = 0;
  invoke.mockImplementation(async (command, args) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") {
      listings += 1;
      if (listings > 1) throw new Error("folder is gone");
      return [{ name: "x.py", path: "/library/x.py", isDir: false }];
    }
    if (command === "read_script")
      return {
        path: "/library/x.py",
        name: "x.py",
        source: "print(1)",
      };
    if (command === "write_script")
      return {
        path: args.path,
        name: "x.py",
        source: args.source,
      };
    return undefined;
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "x.py" }));
  await waitFor(() =>
    expect(screen.getByLabelText("Code")).toHaveValue("print(1)"),
  );
  fireEvent.change(screen.getByLabelText("Code"), {
    target: { value: "print(2)" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(await screen.findByText(/folder is gone/)).toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "x.py" })).toHaveLength(2);
});

test("missing uv offers one-click installation and reruns the latest source", async () => {
  let installed = false;
  let finish!: () => void;
  invoke.mockImplementation(async (command, args) => {
    if (command === "run_script") {
      if (!installed) throw "uv was not found. Install a private copy.";
      return { ok: true };
    }
    if (command === "install_uv") {
      args.onProgress.onmessage("Downloading and verifying uv…");
      await new Promise<void>((resolve) => { finish = resolve; });
      installed = true;
    }
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  fireEvent.click(await screen.findByRole("button", { name: "Install uv and run" }));
  expect(screen.getByRole("button", { name: "Installing uv…" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Run" })).toBeDisabled();
  fireEvent.change(screen.getByLabelText("Code"), { target: { value: "42" } });
  await act(async () => finish());
  await screen.findByText("Finished");
  expect(screen.getByLabelText("Code")).toHaveAttribute("data-toolchain-version", "1");
  expect(invoke).toHaveBeenLastCalledWith("run_script", expect.objectContaining({ source: "42" }));
  expect(screen.queryByRole("button", { name: "Install uv and run" })).not.toBeInTheDocument();
});

test("missing .NET offers one-click SDK installation and reruns the latest source", async () => {
  let installed = false;
  let finish!: () => void;
  invoke.mockImplementation(async (command, args) => {
    if (command === "run_script") {
      if (!installed) throw ".NET was not found. Install the .NET SDK and run again.";
      return { ok: true };
    }
    if (command === "install_dotnet") {
      args.onProgress.onmessage("Downloading and verifying the .NET install script…");
      await new Promise<void>((resolve) => { finish = resolve; });
      installed = true;
    }
  });
  render(<App />);
  createScript("C#");
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  fireEvent.click(await screen.findByRole("button", { name: "Install .NET and run" }));
  expect(screen.getByRole("button", { name: "Installing .NET…" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Run" })).toBeDisabled();
  fireEvent.change(screen.getByLabelText("Code"), { target: { value: "42.Dump();" } });
  await act(async () => finish());
  await screen.findByText("Finished");
  expect(screen.getByLabelText("Code")).toHaveAttribute("data-toolchain-version", "1");
  expect(invoke).toHaveBeenLastCalledWith("run_script", expect.objectContaining({ source: "42.Dump();" }));
  expect(screen.queryByRole("button", { name: "Install .NET and run" })).not.toBeInTheDocument();
});

test("missing Bun offers one-click installation and reruns the latest source", async () => {
  let installed = false;
  let finish!: () => void;
  invoke.mockImplementation(async (command, args) => {
    if (command === "run_script") {
      if (!installed) throw "Bun was not found. Choose Install Bun and run.";
      return { ok: true };
    }
    if (command === "install_bun") {
      args.onProgress.onmessage("Downloading and verifying Bun…");
      await new Promise<void>((resolve) => { finish = resolve; });
      installed = true;
    }
  });
  render(<App />);
  createScript("TypeScript");
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  fireEvent.click(await screen.findByRole("button", { name: "Install Bun and run" }));
  expect(screen.getByRole("button", { name: "Installing Bun…" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Run" })).toBeDisabled();
  fireEvent.change(screen.getByLabelText("Code"), { target: { value: 'console.log("hi");' } });
  await act(async () => finish());
  await screen.findByText("Finished");
  expect(screen.getByLabelText("Code")).toHaveAttribute("data-toolchain-version", "1");
  expect(invoke).toHaveBeenLastCalledWith("run_script", expect.objectContaining({ source: 'console.log("hi");' }));
  expect(screen.queryByRole("button", { name: "Install Bun and run" })).not.toBeInTheDocument();
});

test("missing Rust offers one-click installation and reruns the latest source", async () => {
  let installed = false;
  let finish!: () => void;
  invoke.mockImplementation(async (command, args) => {
    if (command === "run_script") {
      if (!installed) throw "Rust was not found. Choose Install Rust and run.";
      return { ok: true };
    }
    if (command === "install_rust") {
      args.onProgress.onmessage("Downloading and verifying Rust…");
      await new Promise<void>((resolve) => { finish = resolve; });
      installed = true;
    }
  });
  render(<App />);
  createScript("Rust");
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  fireEvent.click(await screen.findByRole("button", { name: "Install Rust and run" }));
  expect(screen.getByRole("button", { name: "Installing Rust…" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Run" })).toBeDisabled();
  fireEvent.change(screen.getByLabelText("Code"), { target: { value: 'println!("hi");' } });
  await act(async () => finish());
  await screen.findByText("Finished");
  expect(screen.getByLabelText("Code")).toHaveAttribute("data-toolchain-version", "1");
  expect(invoke).toHaveBeenLastCalledWith("run_script", expect.objectContaining({ source: 'println!("hi");' }));
  expect(screen.queryByRole("button", { name: "Install Rust and run" })).not.toBeInTheDocument();
});

test("failed Bun installation can be retried without rerunning prematurely", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "run_script") throw "Bun was not found. Choose Install Bun and run.";
    if (command === "install_bun") throw "Tool download failed SHA-256 verification.";
  });
  render(<App />);
  createScript("TypeScript");
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  fireEvent.click(await screen.findByRole("button", { name: "Install Bun and run" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("SHA-256 verification");
  expect(screen.getByLabelText("Code")).toHaveAttribute("data-toolchain-version", "0");
  expect(screen.getByRole("button", { name: "Install Bun and run" })).toBeEnabled();
  expect(invoke.mock.calls.filter(([command]) => command === "run_script")).toHaveLength(1);
});

test("failed uv installation can be retried without rerunning prematurely", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "run_script") throw "uv was not found. Install a private copy.";
    if (command === "install_uv") throw "Tool download failed SHA-256 verification.";
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  fireEvent.click(await screen.findByRole("button", { name: "Install uv and run" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("SHA-256 verification");
  expect(screen.getByLabelText("Code")).toHaveAttribute("data-toolchain-version", "0");
  expect(screen.getByRole("button", { name: "Install uv and run" })).toBeEnabled();
  expect(invoke.mock.calls.filter(([command]) => command === "run_script")).toHaveLength(1);
});

test("ordinary script errors never offer a uv installation", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "run_script") throw "Could not start Python: permission denied";
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByRole("alert");
  expect(screen.queryByRole("button", { name: "Install uv and run" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Install .NET and run" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Install Bun and run" })).not.toBeInTheDocument();
});


test("C# scratch runs with compiler diagnostics and clears stale diagnostics on edits", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return;
    args.onEvent.onmessage({ method: "diagnostics", params: { runId: 1, diagnostics: [{ message: "CS0103: missing name", line: 1, column: 1, endLine: 1, endColumn: 8 }] } });
    return { ok: false };
  });
  render(<App />);
  createScript("C#");
  expect(screen.getByRole("region", { name: "C# editor" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Script error");
  expect(invoke).toHaveBeenCalledWith("run_script", expect.objectContaining({ language: "csharp", source: expect.stringContaining("Console.WriteLine") }));
  expect(screen.getByTestId("compiler-diagnostics")).toHaveTextContent("CS0103");
  fireEvent.change(screen.getByLabelText("Code"), { target: { value: "42.Dump();" } });
  expect(screen.getByTestId("compiler-diagnostics")).toBeEmptyDOMElement();
});

test("a TypeScript scratch runs through the kernel and shows a missing Bun error on retry", async () => {
  let hasBun = true;
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return;
    if (!hasBun) throw "Bun was not found. Install Bun and try again.";
    args.onEvent.onmessage({ method: "stream", params: { runId: 1, stream: "stdout", text: "Hello from TypeScript!" } });
    args.onEvent.onmessage({ method: "dump", params: { runId: 1, node: { id: "1:n1", kind: "primitive", v: 42 } } });
    return { ok: true };
  });
  render(<App />);
  createScript("TypeScript");
  expect(screen.getByRole("region", { name: "TypeScript editor" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /^Scratch \d+\.ts$/ })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Hello from TypeScript!");
  expect(screen.getByText("42")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("run_script", expect.objectContaining({
    language: "typescript", source: expect.stringContaining('from "codingpad"'),
  }));
  hasBun = false;
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText(/Bun was not found/);
  expect(
    screen.getByRole("button", { name: "Install Bun and run" }),
  ).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Run" })).toBeEnabled();
});

test("SQL tabs run through the direct connection and render table results", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "connection_schema") return { kind: "sqlite", tables: [{ schema: "main", name: "sample_table", columns: [] }] };
    if (command === "run_sql") {
      return {
        ok: true,
        stopped: false,
        tables: [
          {
            id: "sql-1:0",
            kind: "table",
            type: "query",
            columns: [{ name: "answer" }],
            rows: [[{ id: "sql:r0c0", kind: "primitive", v: 42 }]],
            total: 1,
            next: null,
            handle: "sql-1",
          },
        ],
      };
    }
    return undefined;
  });
  render(<App />);
  createScript("SQL");
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Run" })).toBeEnabled(),
  );
  expect(
    invoke.mock.calls.filter(([command]) => command === "run_sql"),
  ).toHaveLength(1);
  expect(invoke).toHaveBeenCalledWith("connection_schema", { name: "codingpad-sample" });
  // Schema lives behind the Schema tab and never switches automatically.
  expect(screen.queryByRole("button", { name: /main.sample_table/ })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("tab", { name: "Schema" }));
  expect(await screen.findByRole("button", { name: /main.sample_table/ })).toBeInTheDocument();
  expect(screen.getByText("42")).toBeInTheDocument();
  expect(screen.getByText("Finished")).toBeInTheDocument();
});

test("exporting a SQL result asks for a file and exports through the host", async () => {
  invoke.mockImplementation(async (command: string, args: { onProgress?: { onmessage: (p: unknown) => void } }) => {
    if (command === "connection_schema") return { kind: "sqlite", tables: [] };
    if (command === "run_sql") {
      return {
        ok: true,
        stopped: false,
        tables: [
          {
            id: "sql-1:0",
            kind: "table",
            type: "query",
            columns: [{ name: "answer" }],
            rows: [[{ id: "sql:r0c0", kind: "primitive", v: 42 }]],
            total: 1,
            next: null,
            handle: "sql-1",
          },
        ],
      };
    }
    if (command === "export_table_dump") {
      args.onProgress?.onmessage({ rows: 1, total: 1 });
      return { rows: 1, shortenedCells: 0 };
    }
    return undefined;
  });
  dialog.save.mockResolvedValueOnce("/tmp/answers");
  render(<App />);
  createScript("SQL");
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  fireEvent.click(await screen.findByRole("button", { name: "Export CSV" }));
  expect(await screen.findByText("Exported 1 row")).toBeInTheDocument();
  expect(dialog.save).toHaveBeenCalledWith(
    expect.objectContaining({ filters: [{ name: "CSV", extensions: ["csv"] }] }),
  );
  expect(invoke).toHaveBeenCalledWith(
    "export_table_dump",
    expect.objectContaining({ handle: "sql-1", sql: true, format: "csv", path: "/tmp/answers.csv" }),
  );
});

test("a new script attached to a connection starts with its header line", async () => {
  invoke.mockImplementation(async (command: string) =>
    command === "list_connections" ? [{ id: "1", name: "shop", kind: "postgres" }] : undefined,
  );
  render(<App />);
  const nav = screen.getByRole("navigation", { name: "Open scripts" });
  fireEvent.click(within(nav).getByRole("button", { name: "New script" }));
  fireEvent.keyDown(screen.getByRole("dialog", { name: "New script" }), { key: "c" });
  fireEvent.click(await screen.findByRole("button", { name: /^shop/ }));
  fireEvent.click(screen.getByRole("button", { name: "Create C# script on shop" }));
  expect(screen.queryByRole("dialog", { name: "New script" })).not.toBeInTheDocument();
  expect((screen.getByLabelText("Code") as HTMLTextAreaElement).value).toMatch(
    /^\/\/ codingpad: connection=shop\n\nConsole.WriteLine/,
  );
  expect(screen.getByText("shop", { selector: ".context-item b" })).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("connection_schema", { name: "shop" });
});

test("Ctrl+N opens the new-script panel", () => {
  invoke.mockResolvedValue(undefined);
  render(<App />);
  const nav = screen.getByRole("navigation", { name: "Open scripts" });
  fireEvent.keyDown(window, { key: "n", ctrlKey: true });
  expect(screen.getByRole("dialog", { name: "New script" })).toBeInTheDocument();
  expect(within(nav).getByRole("button", { name: "New script" })).toHaveAttribute("aria-expanded", "true");
});

test("splitter sits between editor above and results below, and persists its ratio", () => {
  invoke.mockResolvedValue(undefined);
  localStorage.setItem("codingpad.editorSplit", "0.62");
  render(<App />);

  const splitter = screen.getByRole("separator", { name: "Resize editor and results" });
  expect(splitter).toHaveAttribute("aria-orientation", "horizontal");
  expect(splitter).toHaveAttribute("aria-valuenow", "62");
  // Editor, then splitter, then Results, stacked in one column.
  const workspace = splitter.parentElement!;
  expect(workspace).toHaveClass("workspace");
  expect(splitter.previousElementSibling).toHaveAttribute("aria-label", "Python editor");
  expect(splitter.nextElementSibling).toHaveAttribute("aria-label", "Results");

  fireEvent.keyDown(splitter, { key: "ArrowDown" });
  expect(splitter).toHaveAttribute("aria-valuenow", "67");
  expect(localStorage.getItem("codingpad.editorSplit")).toBe("0.670");

  fireEvent.keyDown(splitter, { key: "ArrowUp" });
  expect(splitter).toHaveAttribute("aria-valuenow", "62");

  // Left/Right do nothing on a horizontal splitter.
  fireEvent.keyDown(splitter, { key: "ArrowRight" });
  expect(splitter).toHaveAttribute("aria-valuenow", "62");

  fireEvent.doubleClick(splitter);
  expect(splitter).toHaveAttribute("aria-valuenow", "58");
});

test("Results Copy and Clear stay disabled when empty and act on the active script", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return undefined;
    args.onEvent.onmessage({
      method: "stream",
      params: { runId: 1, stream: "stdout", text: "Hello results\n" },
    });
    args.onEvent.onmessage({
      method: "dump",
      params: { runId: 1, node: { kind: "primitive", v: 42 } },
    });
    return { ok: true };
  });
  render(<App />);

  const copy = screen.getByRole("button", { name: "Copy" });
  const clear = screen.getByRole("button", { name: "Clear" });
  expect(copy).toBeDisabled();
  expect(clear).toBeDisabled();

  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Finished");
  expect(screen.getByText("1 value")).toBeInTheDocument();
  expect(copy).toBeEnabled();
  expect(clear).toBeEnabled();

  fireEvent.click(copy);
  await waitFor(() =>
    expect(writeText).toHaveBeenCalledWith("Hello results\n\n42"),
  );

  fireEvent.click(clear);
  expect(screen.queryByText("Hello results")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Copy" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Clear" })).toBeDisabled();
});

test("tabs show concept-03 language badges across all five languages", () => {
  invoke.mockResolvedValue(undefined);
  render(<App />);
  createScript("SQL");
  createScript("C#");
  createScript("TypeScript");
  createScript("Rust");
  const nav = screen.getByRole("navigation", { name: "Open scripts" });
  const chips = Array.from(nav.querySelectorAll(".language-chip")).map((el) => el.textContent);
  expect(chips).toEqual(["Py", "SQL", "C#", "TS", "Rs"]);
});

test("splitter clamps restored, keyboard, and ARIA bounds to the rendered workspace height", () => {
  invoke.mockResolvedValue(undefined);
  localStorage.setItem("codingpad.editorSplit", "0.85");
  // A short window: workspace is 396px tall.
  const workspaceRect = { width: 649, height: 396 };
  const rectSpy = vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      if (this.classList.contains("workspace")) {
        return {
          x: 252,
          y: 52,
          top: 52,
          left: 252,
          right: 252 + workspaceRect.width,
          bottom: 52 + workspaceRect.height,
          width: workspaceRect.width,
          height: workspaceRect.height,
          toJSON: () => ({}),
        } as DOMRect;
      }
      return {
        x: 0,
        y: 0,
        top: 0,
        left: 0,
        right: 0,
        bottom: 0,
        width: 0,
        height: 0,
        toJSON: () => ({}),
      } as DOMRect;
    });
  try {
    render(<App />);
    const splitter = screen.getByRole("separator", {
      name: "Resize editor and results",
    });
    const editorPane = screen.getByRole("region", { name: "Python editor" });
    // 120px pane minimums at 396px tall clamp the split to [30%, 69%].
    expect(splitter).toHaveAttribute("aria-valuemin", "30");
    expect(splitter).toHaveAttribute("aria-valuemax", "69");
    expect(splitter).toHaveAttribute("aria-valuenow", "69");
    const basis = parseFloat(editorPane.style.flexBasis);
    expect((basis / 100) * 396 + 120 + 1).toBeLessThanOrEqual(396.1);

    // ArrowDown stays clamped at the rendered maximum; ArrowUp steps up immediately.
    fireEvent.keyDown(splitter, { key: "ArrowDown" });
    expect(splitter).toHaveAttribute("aria-valuenow", "69");
    fireEvent.keyDown(splitter, { key: "ArrowUp" });
    expect(splitter).toHaveAttribute("aria-valuenow", "64");
  } finally {
    rectSpy.mockRestore();
  }
});

test("Copy shows Copy failed when navigator.clipboard is missing or rejects", async () => {
  const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
  const logSpy = vi.spyOn(console, "log").mockImplementation(() => {});
  try {
    invoke.mockImplementation(async (command, args) => {
      if (command !== "run_script") return undefined;
      args.onEvent.onmessage({
        method: "stream",
        params: { runId: 1, stream: "stdout", text: "secret-token-123\n" },
      });
      return { ok: true };
    });

    // Missing Clipboard API
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: undefined,
    });
    render(<App />);
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await screen.findByText("Finished");

    fireEvent.click(screen.getByRole("button", { name: "Copy" }));
    expect(
      await screen.findByRole("button", { name: "Copy failed" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Copied" }),
    ).not.toBeInTheDocument();

    // Rejecting writeText
    const writeText = vi.fn().mockRejectedValue(new Error("Permission denied"));
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    fireEvent.click(screen.getByRole("button", { name: "Copy failed" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
    expect(
      screen.getByRole("button", { name: "Copy failed" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Copied" }),
    ).not.toBeInTheDocument();
    expect(errorSpy).not.toHaveBeenCalled();
    expect(logSpy).not.toHaveBeenCalled();

    // Successful writeText transitions to Copied
    writeText.mockResolvedValueOnce(undefined);
    fireEvent.click(screen.getByRole("button", { name: "Copy failed" }));
    expect(
      await screen.findByRole("button", { name: "Copied" }),
    ).toBeInTheDocument();
  } finally {
    errorSpy.mockRestore();
    logSpy.mockRestore();
  }
});

test("Copy copies newline-only stream output instead of silently returning", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });
  invoke.mockImplementation(async (command, args) => {
    if (command !== "run_script") return undefined;
    args.onEvent.onmessage({
      method: "stream",
      params: { runId: 1, stream: "stdout", text: "\n" },
    });
    return { ok: true };
  });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Finished");

  const copy = screen.getByRole("button", { name: "Copy" });
  expect(copy).toBeEnabled();
  fireEvent.click(copy);
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("\n"));
  expect(
    await screen.findByRole("button", { name: "Copied" }),
  ).toBeInTheDocument();
});

test("Copy includes scrolled pages of a paged table and notes unloaded rows before scrolling", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });
  const makeRows = (from: number, count: number) =>
    Array.from({ length: count }, (_, offset) => [
      { kind: "string" as const, v: `row-${from + offset}` },
    ]);
  invoke.mockImplementation(async (command, args) => {
    if (command === "run_script") {
      args.onEvent.onmessage({
        method: "dump",
        params: {
          runId: 1,
          node: {
            id: "tbl-node",
            kind: "table",
            type: "list",
            handle: "tbl-h1",
            columns: [{ name: "label" }],
            rows: makeRows(0, 100),
            total: 130,
            next: "100",
          },
        },
      });
      return { ok: true };
    }
    if (command === "expand_node" && args.handle === "tbl-h1" && args.cursor === "100") {
      return {
        node: {
          kind: "table",
          type: "list",
          handle: "tbl-h1",
          columns: [{ name: "label" }],
          rows: makeRows(100, 30),
          total: 130,
          next: null,
        },
      };
    }
    return undefined;
  });

  const { container } = render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await screen.findByText("Finished");

  // Before scrolling: 100 rows copied + unloaded count note
  fireEvent.click(screen.getByRole("button", { name: "Copy" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
  const beforeScroll = writeText.mock.calls[0][0] as string;
  expect(beforeScroll).toContain("row-99");
  expect(beforeScroll).not.toContain("row-100");
  expect(beforeScroll.endsWith("… 30 more rows not loaded")).toBe(true);

  // Scroll to load page 100 (rows 100..129)
  const viewport = container.querySelector(".table-viewport")!;
  Object.defineProperty(viewport, "scrollTop", {
    value: 104 * 27,
    configurable: true,
  });
  fireEvent.scroll(viewport);
  expect(await screen.findByText(/row-104/)).toBeInTheDocument();

  // After scrolling: all 130 rows are copied with no truncation note
  fireEvent.click(screen.getByRole("button", { name: /Copy|Copied/ }));
  await waitFor(() => expect(writeText).toHaveBeenCalledTimes(2));
  const afterScroll = writeText.mock.calls[1][0] as string;
  expect(afterScroll).toContain("row-0");
  expect(afterScroll).toContain("row-104");
  expect(afterScroll).toContain("row-129");
  expect(afterScroll).not.toContain("not loaded");
});

test("Explorer and Schema tabs support keyboard arrows, empty state, and never switch automatically", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") return [];
    if (command === "connection_schema")
      return {
        kind: "sqlite",
        tables: [{ schema: "main", name: "orders", columns: [] }],
      };
    return undefined;
  });
  render(<App />);

  const tablist = screen.getByRole("tablist", { name: "Sidebar view" });
  const explorerTab = within(tablist).getByRole("tab", { name: "Explorer" });
  const schemaTab = within(tablist).getByRole("tab", { name: "Schema" });
  expect(explorerTab).toHaveAttribute("aria-selected", "true");
  expect(schemaTab).toHaveAttribute("aria-selected", "false");

  // ArrowRight switches to Schema and moves focus.
  explorerTab.focus();
  fireEvent.keyDown(tablist, { key: "ArrowRight" });
  expect(schemaTab).toHaveAttribute("aria-selected", "true");
  expect(schemaTab).toHaveFocus();
  expect(screen.getByText("No connection attached")).toBeInTheDocument();
  expect(screen.getByText(/codingpad:/)).toBeInTheDocument();

  // ArrowLeft returns to Explorer.
  fireEvent.keyDown(tablist, { key: "ArrowLeft" });
  expect(explorerTab).toHaveAttribute("aria-selected", "true");
  expect(explorerTab).toHaveFocus();

  // Creating a SQL script attaches codingpad-sample but does NOT auto-switch to Schema.
  createScript("SQL");
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("connection_schema", { name: "codingpad-sample" }),
  );
  expect(explorerTab).toHaveAttribute("aria-selected", "true");
  expect(schemaTab).toHaveAttribute("aria-selected", "false");

  // Switching to Schema shows the attached schema and survives hiding/showing the sidebar.
  fireEvent.click(schemaTab);
  expect(await screen.findByRole("button", { name: /main\.orders/ })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Hide sidebar" }));
  fireEvent.click(screen.getByRole("button", { name: "Show sidebar" }));
  expect(schemaTab).toHaveAttribute("aria-selected", "true");
});

test("Ctrl+P focuses Find scripts from the editor, navigates results, and Escape restores focus", async () => {
  invoke.mockImplementation(async (command: string, args?: { path?: string; query?: string }) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: ["/pinned"] };
    if (command === "list_folder") return [];
    if (command === "find_scripts") {
      if (args?.query === "none") return { matches: [], truncated: false };
      if (args?.query === "boom") throw "Disk offline";
      return {
        matches: [
          { name: "revenue.py", path: "/library/revenue.py", folder: "library" },
          { name: "retention.rs", path: "/pinned/sub/retention.rs", folder: "pinned/sub" },
        ],
        truncated: true,
      };
    }
    if (command === "read_script") {
      return { path: args?.path, name: "retention.rs", source: "fn main() {}" };
    }
    return undefined;
  });
  render(<App />);
  await screen.findByText("Library");

  // Switch to Schema and hide sidebar first to verify Ctrl+P unhides and switches to Explorer.
  fireEvent.click(screen.getByRole("tab", { name: "Schema" }));
  fireEvent.click(screen.getByRole("button", { name: "Hide sidebar" }));

  const editor = screen.getByLabelText("Code");
  editor.focus();
  expect(fireEvent.keyDown(editor, { key: "p", ctrlKey: true })).toBe(false);

  const search = screen.getByLabelText("Find scripts");
  expect(search).toHaveFocus();
  expect(screen.getByRole("tab", { name: "Explorer" })).toHaveAttribute("aria-selected", "true");

  fireEvent.change(search, { target: { value: "re" } });
  expect(await screen.findByText("retention.rs")).toBeInTheDocument();
  expect(screen.getByText("pinned/sub")).toBeInTheDocument();
  expect(screen.getByText("Showing first 2 matches.")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("find_scripts", {
    query: "re",
    requestSeq: expect.any(Number),
  });

  // ArrowDown moves selection to second match and Enter opens it.
  fireEvent.keyDown(search, { key: "ArrowDown" });
  fireEvent.keyDown(search, { key: "Enter" });
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("read_script", {
      path: "/pinned/sub/retention.rs",
    }),
  );

  // Empty results and errors are reported honestly.
  fireEvent.change(search, { target: { value: "none" } });
  expect(await screen.findByText("No scripts match")).toBeInTheDocument();

  fireEvent.change(search, { target: { value: "boom" } });
  expect(await screen.findByRole("alert")).toHaveTextContent("Disk offline");
  expect(screen.queryByText("No scripts match")).not.toBeInTheDocument();

  // Escape clears the query and returns focus to the active editor.
  fireEvent.keyDown(search, { key: "Escape" });
  expect(search).toHaveValue("");
  expect(screen.getByLabelText("Code")).toHaveFocus();
});

test("Ctrl+K inside the editor is not intercepted by the app", () => {
  invoke.mockResolvedValue(undefined);
  render(<App />);
  const editor = screen.getByLabelText("Code");
  editor.focus();

  const notCancelled = fireEvent.keyDown(editor, { key: "k", ctrlKey: true });
  expect(notCancelled).toBe(true);
  expect(editor).toHaveFocus();
  expect(screen.getByLabelText("Find scripts")).not.toHaveFocus();
});

test("sidebar shows New script, language badges, collapsed Samples with session memory, and pinned Secrets names only", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder")
      return [
        { name: "revenue.py", path: "/library/revenue.py", isDir: false },
        { name: "orders.sql", path: "/library/orders.sql", isDir: false },
      ];
    if (command === "list_samples")
      return [
        {
          id: "python/hello",
          name: "hello.py",
          title: "Hello, world!",
          language: "python",
          source: "print(1)",
        },
      ];
    if (command === "list_connections")
      return [{ id: "c1", name: "analytics-pg", kind: "postgres" }];
    if (command === "list_secrets")
      return [
        { name: "PG_READONLY", origin: "vault" },
        { name: "SESSION_KEY", origin: "session" },
      ];
    return undefined;
  });

  render(<App />);
  const sidebar = screen.getByRole("complementary", { name: "Library" });

  // Sidebar New script button opens NewScriptMenu.
  fireEvent.click(within(sidebar).getByRole("button", { name: "New script" }));
  expect(screen.getByRole("dialog", { name: "New script" })).toBeInTheDocument();
  fireEvent.keyDown(screen.getByRole("dialog", { name: "New script" }), { key: "Escape" });

  // Library files show language chips matching tabs.
  await within(sidebar).findByRole("button", { name: "revenue.py" });
  const chips = Array.from(sidebar.querySelectorAll(".tree .language-chip")).map(
    (el) => el.textContent,
  );
  expect(chips).toEqual(["Py", "SQL"]);

  // Samples starts collapsed and remembers expanded state within the session.
  const samplesBtn = within(sidebar).getByRole("button", { name: "Samples" });
  expect(samplesBtn).toHaveAttribute("aria-expanded", "false");
  expect(within(sidebar).queryByText("Opening one makes an unsaved copy.")).not.toBeInTheDocument();

  fireEvent.click(samplesBtn);
  expect(samplesBtn).toHaveAttribute("aria-expanded", "true");
  expect(within(sidebar).getByText("Opening one makes an unsaved copy.")).toBeInTheDocument();

  fireEvent.click(within(sidebar).getByRole("tab", { name: "Schema" }));
  fireEvent.click(within(sidebar).getByRole("tab", { name: "Explorer" }));
  expect(samplesBtn).toHaveAttribute("aria-expanded", "true");

  // Connections and Secrets are separate pinned sections; Secrets shows names only.
  expect(await within(sidebar).findByText("PG_READONLY")).toBeInTheDocument();
  expect(within(sidebar).getByText("SESSION_KEY")).toBeInTheDocument();
  expect(within(sidebar).getByRole("button", { name: "Connections" })).toHaveTextContent("Manage…");
  expect(within(sidebar).getByRole("button", { name: "Secrets" })).toHaveTextContent("Manage…");
});

test("Find scripts ignores Enter while a newer query is pending, uses combobox/listbox semantics, scrolls active result into view, and handles warnings/stopped-early notes", async () => {
  let resolveCohort: ((value: unknown) => void) | undefined;
  invoke.mockImplementation(async (command: string, args?: { path?: string; query?: string }) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: ["/pinned"] };
    if (command === "list_folder") return [];
    if (command === "find_scripts") {
      if (args?.query === "re") {
        return {
          matches: [
            { name: "revenue.py", path: "/library/revenue.py", folder: "library" },
            { name: "retention.rs", path: "/pinned/retention.rs", folder: "pinned" },
            { name: "report.sql", path: "/library/report.sql", folder: "library" },
          ],
          truncated: true,
          stoppedEarly: true,
          warnings: ["Couldn't search missing-pin"],
        };
      }
      if (args?.query === "cohort") {
        return new Promise((resolve) => {
          resolveCohort = resolve;
        });
      }
      return { matches: [], truncated: false, stoppedEarly: false, warnings: [] };
    }
    if (command === "read_script") {
      return { path: args?.path, name: "cohort.py", source: "print(1)\n" };
    }
    return undefined;
  });

  const scrollIntoView = vi.fn();
  const originalScrollIntoView = HTMLElement.prototype.scrollIntoView;
  HTMLElement.prototype.scrollIntoView = scrollIntoView;
  try {
    render(<App />);
    await screen.findByText("Library");

    const search = screen.getByRole("combobox", { name: "Find scripts" });
    expect(search).toHaveAttribute("aria-expanded", "false");
    expect(search).toHaveAttribute("aria-controls", "find-scripts-listbox");

    fireEvent.change(search, { target: { value: "re" } });
    expect(await screen.findByText("revenue.py")).toBeInTheDocument();
    expect(search).toHaveAttribute("aria-expanded", "true");
    expect(search).toHaveAttribute("aria-activedescendant", "find-match-0");

    // Partial-search warning and stopped-early note are shown.
    expect(screen.getByText("Couldn't search missing-pin")).toBeInTheDocument();
    expect(screen.getByText(/Search stopped early/)).toBeInTheDocument();

    // Options have role="option", are not separately tabbable, and scrollIntoView on ArrowUp.
    const listbox = screen.getByRole("listbox", { name: "Matching scripts" });
    expect(listbox).toHaveAttribute("id", "find-scripts-listbox");
    const options = within(listbox).getAllByRole("option");
    expect(options).toHaveLength(3);
    for (const option of options) {
      expect(option).toHaveAttribute("tabindex", "-1");
    }
    scrollIntoView.mockClear();
    fireEvent.keyDown(search, { key: "ArrowUp" });
    expect(search).toHaveAttribute("aria-activedescendant", "find-match-2");
    expect(scrollIntoView).toHaveBeenCalledWith({ block: "nearest" });

    // Typing a new query invalidates old results so Enter while pending does NOT open stale revenue.py.
    fireEvent.change(search, { target: { value: "cohort" } });
    fireEvent.keyDown(search, { key: "Enter" });
    expect(invoke).not.toHaveBeenCalledWith("read_script", expect.anything());

    // Once the pending query resolves, Enter opens the matching script for the current query.
    await waitFor(() => expect(resolveCohort).toBeDefined());
    resolveCohort?.({
      matches: [{ name: "cohort.py", path: "/pinned/cohort.py", folder: "pinned" }],
      truncated: false,
      stoppedEarly: false,
      warnings: [],
    });
    expect(await screen.findByText("cohort.py")).toBeInTheDocument();
    fireEvent.keyDown(search, { key: "Enter" });
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("read_script", { path: "/pinned/cohort.py" }),
    );

    // Pressing Escape when a result button itself holds focus still clears Find and returns focus.
    const resultOption = screen.getByRole("option", { name: /cohort\.py/ });
    resultOption.focus();
    fireEvent.keyDown(resultOption, { key: "Escape" });
    expect(search).toHaveValue("");
    expect(screen.getByLabelText("Code")).toHaveFocus();
  } finally {
    HTMLElement.prototype.scrollIntoView = originalScrollIntoView;
  }
});

test("at <=640px startup, Ctrl+P opens Find and Escape returns focus to the editor and re-hides the sidebar", async () => {
  const originalMatchMedia = window.matchMedia;
  window.matchMedia = vi.fn((query: string) => ({
    matches: query === "(max-width: 640px)",
    media: query,
    onchange: null,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    addListener: vi.fn(),
    removeListener: vi.fn(),
    dispatchEvent: vi.fn(),
  })) as unknown as typeof window.matchMedia;
  invoke.mockImplementation(async (command: string) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") return [];
    return undefined;
  });
  try {
    render(<App />);
    const sidebar = document.getElementById("library-sidebar")!;
    expect(sidebar).toHaveAttribute("hidden");
    expect(document.activeElement).toBe(document.body);

    fireEvent.keyDown(window, { key: "p", ctrlKey: true });
    expect(sidebar).not.toHaveAttribute("hidden");
    const search = screen.getByRole("combobox", { name: "Find scripts" });
    expect(search).toHaveFocus();

    fireEvent.keyDown(search, { key: "Escape" });
    expect(sidebar).toHaveAttribute("hidden");
    expect(screen.getByLabelText("Code")).toHaveFocus();
  } finally {
    window.matchMedia = originalMatchMedia;
  }
});

test("Ctrl+P and Ctrl+B close the New script popover before moving focus or hiding the sidebar", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") return [];
    return undefined;
  });
  render(<App />);
  const sidebar = screen.getByRole("complementary", { name: "Library" });

  // Open sidebar New script popover, then press Ctrl+P -> popover closes, Find gets focus.
  fireEvent.click(within(sidebar).getByRole("button", { name: "New script" }));
  expect(screen.getByRole("dialog", { name: "New script" })).toBeInTheDocument();
  fireEvent.keyDown(window, { key: "p", ctrlKey: true });
  expect(screen.queryByRole("dialog", { name: "New script" })).not.toBeInTheDocument();
  expect(screen.getByRole("combobox", { name: "Find scripts" })).toHaveFocus();

  // Open sidebar New script popover, then press Ctrl+B -> popover closes, sidebar hides.
  fireEvent.click(within(sidebar).getByRole("button", { name: "New script" }));
  expect(screen.getByRole("dialog", { name: "New script" })).toBeInTheDocument();
  fireEvent.keyDown(window, { key: "b", ctrlKey: true });
  expect(screen.queryByRole("dialog", { name: "New script" })).not.toBeInTheDocument();
  expect(document.getElementById("library-sidebar")).toHaveAttribute("hidden");
});

test("Find scripts sends monotonic requestSeq, ignores stale aborts, and leaves Searching… if the active request aborts", async () => {
  const seenSeqs: number[] = [];
  let resolveFirst: ((value: unknown) => void) | undefined;
  let resolveSecond: ((value: unknown) => void) | undefined;
  invoke.mockImplementation(
    async (command: string, args?: { query?: string; requestSeq?: number }) => {
      if (command === "load_library_settings")
        return { libraryPath: "/library", pinnedFolders: [] };
      if (command === "list_folder") return [];
      if (command === "find_scripts") {
        if (typeof args?.requestSeq === "number") seenSeqs.push(args.requestSeq);
        if (args?.query === "first") {
          return new Promise((resolve) => {
            resolveFirst = resolve;
          });
        }
        if (args?.query === "second") {
          return new Promise((resolve) => {
            resolveSecond = resolve;
          });
        }
        if (args?.query === "aborted") {
          return {
            matches: [],
            truncated: false,
            stoppedEarly: false,
            warnings: [],
            aborted: true,
          };
        }
      }
      return undefined;
    },
  );

  render(<App />);
  await screen.findByText("Library");
  const search = screen.getByRole("combobox", { name: "Find scripts" });

  // Start request 1, wait for it to invoke, then type request 2.
  fireEvent.change(search, { target: { value: "first" } });
  await waitFor(() => expect(resolveFirst).toBeDefined());
  fireEvent.change(search, { target: { value: "second" } });
  await waitFor(() => expect(resolveSecond).toBeDefined());
  expect(seenSeqs.length).toBeGreaterThanOrEqual(2);
  expect(seenSeqs[1]).toBeGreaterThan(seenSeqs[0]);

  // A stale aborted reply from request 1 must NOT clear Searching… for request 2.
  resolveFirst?.({
    matches: [],
    truncated: false,
    stoppedEarly: false,
    warnings: [],
    aborted: true,
  });
  await act(async () => {
    await Promise.resolve();
  });
  expect(screen.getByText("Searching…")).toBeInTheDocument();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  // Resolving request 2 settles normally.
  resolveSecond?.({
    matches: [{ name: "second.py", path: "/library/second.py", folder: "library" }],
    truncated: false,
    stoppedEarly: false,
    warnings: [],
    aborted: false,
  });
  expect(await screen.findByText("second.py")).toBeInTheDocument();

  // If the active request itself settles with aborted: true, Find must leave Searching….
  fireEvent.change(search, { target: { value: "aborted" } });
  expect(await screen.findByRole("alert")).toHaveTextContent(/interrupted/i);
  expect(screen.queryByText("Searching…")).not.toBeInTheDocument();
});

test("opening Find at <=640px, resizing to wide, and pressing Escape keeps wide sidebar open without persisting collapsed", async () => {
  const narrowQuery = Object.assign(new EventTarget(), {
    matches: true,
    media: "(max-width: 640px)",
  });
  vi.stubGlobal("matchMedia", () => narrowQuery);
  const setItem = vi.spyOn(Storage.prototype, "setItem");
  invoke.mockImplementation(async (command: string) => {
    if (command === "load_library_settings")
      return { libraryPath: "/library", pinnedFolders: [] };
    if (command === "list_folder") return [];
    return undefined;
  });

  render(<App />);
  const sidebar = document.getElementById("library-sidebar")!;
  expect(sidebar).toHaveAttribute("hidden");

  // Open Find at 640px -> temporarily reveals narrow sidebar.
  fireEvent.keyDown(window, { key: "p", ctrlKey: true });
  expect(sidebar).not.toHaveAttribute("hidden");
  const search = screen.getByRole("combobox", { name: "Find scripts" });
  expect(search).toHaveFocus();

  // Resize to 1500px while Find is still focused.
  act(() => {
    narrowQuery.matches = false;
    narrowQuery.dispatchEvent(Object.assign(new Event("change"), { matches: false }));
  });
  expect(sidebar).not.toHaveAttribute("hidden");

  // Pressing Escape must keep the wide sidebar visible and never persist collapsed.
  fireEvent.keyDown(search, { key: "Escape" });
  expect(sidebar).not.toHaveAttribute("hidden");
  expect(localStorage.getItem("codingpad.sidebarCollapsed")).toBeNull();
  expect(setItem).not.toHaveBeenCalledWith("codingpad.sidebarCollapsed", expect.anything());
  expect(screen.getByLabelText("Code")).toHaveFocus();

  // Resizing back to 640px confirms the temporary narrow reveal was undone.
  act(() => {
    narrowQuery.matches = true;
    narrowQuery.dispatchEvent(Object.assign(new Event("change"), { matches: true }));
  });
  expect(sidebar).toHaveAttribute("hidden");
});

test.each([
  ["Python", "python"],
  ["C#", "csharp"],
  ["Rust", "rust"],
  ["TypeScript", "typescript"],
] as const)("%s scripts pause at breakpoints, continue with F5/button, and Run ignores breakpoints", async (name, language) => {
  let debugChannel: { onmessage: (event: DebugEvent) => void } | undefined;
  let resolveDebug: ((value: { ok: boolean }) => void) | undefined;

  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_scopes") return [];
    if (command === "debug_script") {
      debugChannel = args?.onEvent as { onmessage: (event: DebugEvent) => void };
      return await new Promise<{ ok: boolean }>((resolve) => {
        resolveDebug = resolve;
      });
    }
    if (command === "debug_continue") {
      return undefined;
    }
    if (command === "run_script") {
      return { ok: true };
    }
    return undefined;
  });

  render(<App />);

  // Debug is disabled with a tooltip for a language that has no debugger yet.
  createScript("SQL");
  const unsupportedDebug = screen.getByRole("button", { name: /^Debug/ });
  expect(unsupportedDebug).toBeDisabled();
  expect(unsupportedDebug).toHaveAttribute(
    "title",
    "Debugging is currently available for Python, C#, Rust and TypeScript scripts",
  );

  createScript(name);
  const debugButton = screen.getByRole("button", { name: /^Debug/ });
  expect(debugButton).toBeEnabled();
  expect(debugButton).toHaveAttribute("title", "Debug script (F5)");

  // Toggle breakpoints on lines 2 and 4; breakpoints are kept in memory only (not persisted).
  const stored = JSON.stringify(localStorage);
  fireEvent.click(screen.getByRole("button", { name: "Toggle breakpoint line 4" }));
  fireEvent.click(screen.getByRole("button", { name: "Toggle breakpoint line 2" }));
  expect(screen.getByTestId("editor-breakpoints")).toHaveTextContent("2,4");
  expect(JSON.stringify(localStorage)).toBe(stored);

  // Run still ignores breakpoints and invokes run_script (never debug_script).
  fireEvent.click(screen.getByRole("button", { name: /^Run/ }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "run_script",
      expect.objectContaining({ language }),
    ),
  );
  expect(invoke).not.toHaveBeenCalledWith("debug_script", expect.anything());

  // Press F5 to start debugging with both breakpoints.
  fireEvent.keyDown(window, { key: "F5" });
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "debug_script",
      expect.objectContaining({
        language,
        breakpoints: [{ line: 2 }, { line: 4 }],
      }),
    ),
  );

  // While running before hitting a breakpoint, Continue is shown but disabled.
  const continueButton = screen.getByRole("button", { name: /^Continue/ });
  expect(continueButton).toBeDisabled();

  // Pause at line 2: editor highlights line 2, editor bar shows state (not Results), Continue enables.
  act(() => {
    debugChannel?.onmessage({
      kind: "paused",
      generation: 1,
      threadId: 7,
      line: 2,
      source: "script.cs",
      reason: "breakpoint",
    });
  });
  expect(screen.getByTestId("editor-paused-line")).toHaveTextContent("2");
  expect(continueButton).toBeEnabled();
  const editorPane = screen.getByRole("region", { name: `${name} editor` });
  expect(within(editorPane).getByText("Paused on line 2")).toBeInTheDocument();

  // Click Continue -> invokes debug_continue with the paused threadId.
  fireEvent.click(continueButton);
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "debug_continue",
      expect.objectContaining({ threadId: 7 }),
    ),
  );

  // Debugger resumes, streams output, pauses on line 4, then finishes.
  act(() => {
    debugChannel?.onmessage({ kind: "continued", threadId: 7 });
    debugChannel?.onmessage({
      kind: "kernel",
      event: {
        method: "stream",
        params: { runId: 1, stream: "stdout", text: "mid-output\n" },
      },
    });
    debugChannel?.onmessage({
      kind: "paused",
      generation: 2,
      threadId: 7,
      line: 4,
      source: "script.cs",
      reason: "breakpoint",
    });
  });
  expect(screen.getByTestId("editor-paused-line")).toHaveTextContent("4");
  expect(within(screen.getByRole("region", { name: "Results" })).getByText("mid-output")).toBeInTheDocument();

  // Press F5 while paused to continue.
  fireEvent.keyDown(window, { key: "F5" });
  await waitFor(() =>
    expect(
      invoke.mock.calls.filter(([command]) => command === "debug_continue"),
    ).toHaveLength(2),
  );

  await act(async () => {
    resolveDebug?.({ ok: true });
    await Promise.resolve();
  });
  expect(screen.getByTestId("editor-paused-line")).toHaveTextContent("");
  expect(screen.getByRole("button", { name: /^Debug/ })).toBeEnabled();
  expect(within(screen.getByRole("region", { name: "Results" })).getByRole("status")).toHaveTextContent("Finished");
});

test("a paused TypeScript script steps and can be inspected in each frame", async () => {
  let debugChannel: { onmessage: (event: DebugEvent) => void } | undefined;
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_scopes") {
      return [{ name: "Local", expensive: false, namedVariables: 1, variablesReference: args?.frameId }];
    }
    if (command === "debug_variables") {
      return [{ name: "total", type: "number", value: args?.reference === 2 ? "5" : "8", variablesReference: 0 }];
    }
    if (command === "debug_evaluate") return { kind: "value", type: "number", value: "42", variablesReference: 0 };
    if (command === "debug_script") {
      debugChannel = args?.onEvent as typeof debugChannel;
      return await new Promise(() => {});
    }
    return undefined;
  });

  render(<App />);
  createScript("TypeScript");
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  await waitFor(() => expect(debugChannel).toBeDefined());
  const frame = { column: 1, source: "/work/a+b/script.ts", script: true };
  const pause = (generation: number, line: number) => act(() => debugChannel?.onmessage({
    kind: "paused",
    generation,
    threadId: 1,
    line,
    source: frame.source,
    reason: "step",
    frames: [{ id: 1, name: "inner", line, ...frame }, { id: 2, name: "<top-level>", line: 9, ...frame }],
  }));
  pause(1, 3);

  const panel = within(screen.getByRole("complementary", { name: "Debugger" }));
  const variables = within(panel.getByRole("region", { name: "Variables" }));
  expect(await variables.findByText("8")).toBeInTheDocument();
  expect(screen.getByTestId("editor-inspection")).toHaveTextContent("1:1");
  fireEvent.click(panel.getByRole("button", { name: /<top-level>/ }));
  expect(await variables.findByText("5")).toBeInTheDocument();
  expect(screen.getByTestId("editor-inspection")).toHaveTextContent("1:2");

  const watch = panel.getByRole("textbox", { name: "Expression to watch" });
  fireEvent.change(watch, { target: { value: "total ?? 1" } });
  fireEvent.submit(watch.closest("form")!);
  expect(await within(panel.getByRole("region", { name: "Watch" })).findByText("42")).toBeInTheDocument();
  const input = panel.getByPlaceholderText("TypeScript expression");
  fireEvent.change(input, { target: { value: "total as number" } });
  fireEvent.submit(input.closest("form")!);
  expect(await within(panel.getByRole("region", { name: "Evaluate" })).findByText("42")).toBeInTheDocument();
  for (const expression of ["total ?? 1", "total as number"]) {
    expect(invoke).toHaveBeenCalledWith("debug_evaluate", expect.objectContaining({
      frameId: 2, expression, hover: false,
    }));
  }

  let generation = 1;
  for (const [key, shiftKey, command] of [
    ["F10", false, "debug_step_over"],
    ["F11", false, "debug_step_into"],
    ["F11", true, "debug_step_out"],
  ] as const) {
    fireEvent.keyDown(window, { key, shiftKey });
    await waitFor(() => expect(invoke).toHaveBeenCalledWith(command, expect.objectContaining({ threadId: 1 })));
    pause(++generation, 3 + generation);
  }
});

test("a paused Python script can be inspected like a C# one", async () => {
  let debugChannel: { onmessage: (event: DebugEvent) => void } | undefined;
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_scopes") {
      return [{ name: "Locals", expensive: false, namedVariables: 1, variablesReference: args?.frameId }];
    }
    if (command === "debug_variables") {
      return [{ name: "total", type: "int", value: args?.reference === 2 ? "5" : "8", variablesReference: 0 }];
    }
    if (command === "debug_evaluate") return { kind: "dump", node: { kind: "primitive", v: 42 } };
    if (command === "debug_script") {
      debugChannel = args?.onEvent as typeof debugChannel;
      return await new Promise(() => {});
    }
    return undefined;
  });

  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  await waitFor(() => expect(debugChannel).toBeDefined());
  const frame = { column: 1, source: "/work/script.py", script: true };
  const frames = [
    { ...frame, id: 2, name: "add", line: 3 },
    { ...frame, id: 3, name: "<module>", line: 7 },
  ];
  act(() =>
    debugChannel!.onmessage({
      kind: "paused",
      generation: 1,
      threadId: 1,
      line: 3,
      source: "/work/script.py",
      reason: "breakpoint",
      frames,
      allFrames: frames,
    }),
  );

  const panel = screen.getByRole("complementary", { name: "Debugger" });
  expect(within(panel).getByRole("region", { name: "Call stack" })).toBeInTheDocument();
  const variables = within(panel).getByRole("region", { name: "Variables" });
  expect(await within(variables).findByText("5")).toBeInTheDocument();
  expect(screen.getByTestId("editor-inspection")).toHaveTextContent("1:2");

  fireEvent.click(within(panel).getByRole("button", { name: /<module>/ }));
  expect(screen.getByTestId("editor-inspected-line")).toHaveTextContent("7");
  expect(await within(variables).findByText("8")).toBeInTheDocument();
  expect(screen.getByTestId("editor-inspection")).toHaveTextContent("1:3");

  const input = within(panel).getByPlaceholderText("Python expression");
  fireEvent.change(input, { target: { value: "total * 2" } });
  fireEvent.submit(input.closest("form")!);
  const evaluated = within(panel).getByRole("region", { name: "Evaluate" });
  expect(await within(evaluated).findByText("42")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("debug_evaluate", expect.objectContaining({
    frameId: 3, expression: "total * 2", hover: false,
  }));

  fireEvent.keyDown(window, { key: "F10" });
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("debug_step_over", expect.objectContaining({ threadId: 1 })),
  );
});

const DEBUG_WIDTH_KEY = "codingpad.debugPanelWidth";
const debugSplitterName = { name: "Resize editor and debug panel" };

// Renders the app in a workspace of the given width; jsdom itself measures 0.
async function startDebuggingAt(width: number) {
  const size = { width };
  const rectSpy = vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      return this.classList.contains("workspace")
        ? new DOMRect(252, 52, size.width, 700)
        : new DOMRect(0, 0, 0, 0);
    });
  onTestFinished(() => rectSpy.mockRestore());
  let finish: (() => void) | undefined;
  invoke.mockImplementation(async (command: string) => {
    if (command !== "debug_script") return undefined;
    return await new Promise((resolve) => {
      finish = () => resolve({ ok: true });
    });
  });
  render(<App />);
  expect(screen.queryByRole("separator", debugSplitterName)).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  const splitter = await screen.findByRole("separator", debugSplitterName);
  await waitFor(() => expect(finish).toBeDefined());
  return {
    splitter,
    finish: () => act(async () => finish!()),
    resizeWindow: (next: number) => {
      size.width = next;
      fireEvent(window, new Event("resize"));
    },
  };
}

function expectDebugWidth(splitter: HTMLElement, width: number) {
  expect(splitter).toHaveAttribute("aria-valuenow", String(width));
  expect(
    splitter.parentElement!.style.getPropertyValue("--debug-panel-width"),
  ).toBe(`${width}px`);
}

test("the debug panel splitter sits between editor and panel only while debugging", async () => {
  const { splitter, finish } = await startDebuggingAt(1000);
  expect(splitter).toHaveAttribute("aria-orientation", "vertical");
  expect(splitter).toHaveAttribute("tabindex", "0");
  expect(splitter.previousElementSibling).toHaveClass("editor");
  expect(splitter.nextElementSibling).toBe(
    screen.getByRole("complementary", { name: "Debugger" }),
  );
  expectDebugWidth(splitter, 300);

  await finish();
  expect(screen.queryByRole("separator", debugSplitterName)).not.toBeInTheDocument();
  expect(screen.getByRole("separator", { name: "Resize editor and results" })).toBeInTheDocument();
});

test("dragging the debug panel splitter resizes the panel and persists its width", async () => {
  const { splitter } = await startDebuggingAt(1000);
  const capture = vi.fn();
  splitter.setPointerCapture = capture;

  fireEvent.pointerDown(splitter, { pointerId: 7, clientX: 950 });
  expect(capture).toHaveBeenCalledWith(7);
  expectDebugWidth(splitter, 300);
  // Left widens, right narrows.
  fireEvent.pointerMove(splitter, { pointerId: 7, clientX: 830 });
  expectDebugWidth(splitter, 420);
  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("420");
  fireEvent.pointerMove(splitter, { pointerId: 7, clientX: 1000 });
  expectDebugWidth(splitter, 250);
  // Neither side can be dragged away.
  fireEvent.pointerMove(splitter, { pointerId: 7, clientX: 5000 });
  expectDebugWidth(splitter, 200);
  fireEvent.pointerMove(splitter, { pointerId: 7, clientX: -5000 });
  expectDebugWidth(splitter, 640);

  fireEvent.pointerUp(splitter, { pointerId: 7 });
  fireEvent.pointerMove(splitter, { pointerId: 7, clientX: 900 });
  expectDebugWidth(splitter, 640);
  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("640");
  // The editor/results split is separate.
  expect(localStorage.getItem("codingpad.editorSplit")).toBeNull();
});

test("arrow keys, Home, End, and double-click resize the debug panel", async () => {
  localStorage.setItem(DEBUG_WIDTH_KEY, "360");
  const { splitter } = await startDebuggingAt(1000);
  expectDebugWidth(splitter, 360);

  fireEvent.keyDown(splitter, { key: "ArrowLeft" });
  expectDebugWidth(splitter, 380);
  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("380");
  fireEvent.keyDown(splitter, { key: "ArrowRight" });
  fireEvent.keyDown(splitter, { key: "ArrowRight" });
  expectDebugWidth(splitter, 340);
  // Up/Down do nothing on a vertical splitter.
  fireEvent.keyDown(splitter, { key: "ArrowUp" });
  expectDebugWidth(splitter, 340);

  fireEvent.keyDown(splitter, { key: "Home" });
  expectDebugWidth(splitter, 200);
  fireEvent.keyDown(splitter, { key: "ArrowRight" });
  expectDebugWidth(splitter, 200);
  fireEvent.keyDown(splitter, { key: "End" });
  expectDebugWidth(splitter, 640);
  fireEvent.keyDown(splitter, { key: "ArrowLeft" });
  expectDebugWidth(splitter, 640);

  fireEvent.doubleClick(splitter);
  expectDebugWidth(splitter, 300);
  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("300");
});

test.each([
  ["wide", 300],
  ["", 300],
  ["-50", 300],
  ["Infinity", 300],
  ["1", 200],
  ["99999", 640],
])("a stored debug panel width of %j is restored as %i", async (stored, width) => {
  localStorage.setItem(DEBUG_WIDTH_KEY, stored);
  const { splitter } = await startDebuggingAt(1000);
  expectDebugWidth(splitter, width);
});

test("the debug panel narrows with the window and gets its chosen width back", async () => {
  localStorage.setItem(DEBUG_WIDTH_KEY, "500");
  const { splitter, resizeWindow } = await startDebuggingAt(1000);
  expect(splitter).toHaveAttribute("aria-valuemin", "200");
  expect(splitter).toHaveAttribute("aria-valuemax", "640");
  expectDebugWidth(splitter, 500);

  // 510px: the editor keeps 280px and the splitter 1px.
  resizeWindow(510);
  expect(splitter).toHaveAttribute("aria-valuemax", "229");
  expectDebugWidth(splitter, 229);
  // Too narrow for both minimums, so both sides shrink.
  resizeWindow(241);
  expect(splitter).toHaveAttribute("aria-valuemin", "100");
  expect(splitter).toHaveAttribute("aria-valuemax", "100");
  expectDebugWidth(splitter, 100);

  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("500");
  resizeWindow(1000);
  expectDebugWidth(splitter, 500);

  // Resetting in a narrow window still means the default, not the clamped width.
  resizeWindow(510);
  fireEvent.doubleClick(splitter);
  expectDebugWidth(splitter, 229);
  resizeWindow(1000);
  expectDebugWidth(splitter, 300);
});

test.each([
  ["at its limit", 510, 229, ["ArrowLeft", "End"]],
  ["with no room to resize", 241, 100, ["ArrowLeft", "ArrowRight", "Home", "End"]],
])("keys that cannot move the debug panel %s keep its chosen width", async (_, narrow, shown, keys) => {
  localStorage.setItem(DEBUG_WIDTH_KEY, "500");
  const { splitter, resizeWindow } = await startDebuggingAt(narrow);
  expectDebugWidth(splitter, shown);

  for (const key of keys) {
    fireEvent.keyDown(splitter, { key });
    expectDebugWidth(splitter, shown);
    expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("500");
  }
  resizeWindow(1000);
  expectDebugWidth(splitter, 500);
});

test("dragging a narrowed debug panel past its limit keeps its chosen width", async () => {
  localStorage.setItem(DEBUG_WIDTH_KEY, "500");
  const { splitter, resizeWindow } = await startDebuggingAt(510);
  expectDebugWidth(splitter, 229);

  fireEvent.pointerDown(splitter, { pointerId: 7, clientX: 500 });
  fireEvent.pointerMove(splitter, { pointerId: 7, clientX: 400 });
  fireEvent.pointerUp(splitter, { pointerId: 7 });
  expectDebugWidth(splitter, 229);
  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("500");
  resizeWindow(1000);
  expectDebugWidth(splitter, 500);
});

test("resizing a narrowed debug panel within its limits chooses the new width", async () => {
  localStorage.setItem(DEBUG_WIDTH_KEY, "500");
  const { splitter } = await startDebuggingAt(510);

  // Out and back in one drag: the panel follows the pointer both ways.
  fireEvent.pointerDown(splitter, { pointerId: 7, clientX: 500 });
  fireEvent.pointerMove(splitter, { pointerId: 7, clientX: 519 });
  expectDebugWidth(splitter, 210);
  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("210");
  fireEvent.pointerMove(splitter, { pointerId: 7, clientX: 500 });
  expectDebugWidth(splitter, 229);
  fireEvent.pointerUp(splitter, { pointerId: 7 });
  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("229");

  fireEvent.keyDown(splitter, { key: "ArrowRight" });
  expectDebugWidth(splitter, 209);
  expect(localStorage.getItem(DEBUG_WIDTH_KEY)).toBe("209");
});

test.each(["paused", "running"])("Stop clears %s debug state and ignores a late pause", async (state) => {
  let debugChannel: { onmessage: (event: DebugEvent) => void } | undefined;
  let finishDebug: (() => void) | undefined;

  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_scopes") return [];
    if (command === "debug_script") {
      debugChannel = args?.onEvent as typeof debugChannel;
      return await new Promise((resolve) => {
        finishDebug = () => resolve({ ok: false, stopped: true, cacheCleared: false });
      });
    }
    if (command === "stop_script") finishDebug?.();
    return undefined;
  });

  render(<App />);
  createScript("C#");
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  const pause: DebugEvent = {
    kind: "paused",
    generation: 1,
    threadId: 7,
    line: 2,
    source: "script.cs",
    reason: "breakpoint",
  };
  if (state === "paused") {
    act(() => debugChannel!.onmessage(pause));
    expect(screen.getByTestId("editor-paused-line")).toHaveTextContent("2");
  } else {
    act(() => debugChannel!.onmessage({ kind: "continued", threadId: 7 }));
  }

  fireEvent.click(screen.getByRole("button", { name: /^Stop/ }));
  await screen.findByText("Stopped");

  act(() => debugChannel!.onmessage({ ...pause, generation: 2 }));
  act(() => debugChannel!.onmessage({ kind: "continued", threadId: 7 }));
  expect(within(screen.getByRole("region", { name: "Results" })).getByRole("status")).toHaveTextContent(/^Stopped$/);
  expect(screen.getByRole("button", { name: /^Run/ })).toBeEnabled();
  expect(screen.queryByRole("complementary", { name: "Debugger" })).not.toBeInTheDocument();
  expect(screen.getByTestId("editor-paused-line")).toBeEmptyDOMElement();
});

test("Results labels what the Evaluate box wrote", async () => {
  let debugChannel: { onmessage: (event: DebugEvent) => void } | undefined;
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_script") {
      debugChannel = args?.onEvent as { onmessage: (event: DebugEvent) => void };
      return await new Promise(() => {});
    }
    return undefined;
  });
  render(<App />);
  createScript("C#");
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  await waitFor(() => expect(debugChannel).toBeDefined());

  const stream = (text: string, origin?: "evaluate"): DebugEvent => ({
    kind: "kernel",
    event: { method: "stream", params: { runId: 1, stream: "stdout", text, origin } },
  });
  act(() => {
    debugChannel?.onmessage(stream("from-script\n"));
    debugChannel?.onmessage(stream("from-box\n", "evaluate"));
    debugChannel?.onmessage({
      kind: "kernel",
      event: {
        method: "dump",
        params: { runId: 1, origin: "evaluate", node: { kind: "string", v: "dumped-by-box" } },
      },
    });
    debugChannel?.onmessage(stream("script-again\n"));
  });

  const results = screen.getByRole("region", { name: "Results" });
  await within(results).findByText("script-again");
  const labelled = within(results).getAllByRole("group", { name: "Evaluate output" });
  expect(labelled.map((item) => item.textContent)).toEqual([
    "Evaluate:from-box\n",
    expect.stringMatching(/^Evaluate:.*dumped-by-box/),
  ]);
});

test("a Rust script debugs with its breakpoints, conditions and Evaluate", async () => {
  let debugChannel: { onmessage: (event: DebugEvent) => void } | undefined;
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_scopes") return [];
    if (command === "debug_script") {
      debugChannel = args?.onEvent as typeof debugChannel;
      return new Promise(() => {});
    }
    return undefined;
  });
  render(<App />);
  createScript("Rust");
  expect(screen.getByRole("button", { name: /^Debug/ })).toBeEnabled();
  fireEvent.click(screen.getByRole("button", { name: "Add conditional breakpoint line 2" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Rust condition" }), { target: { value: "i == 50" } });
  fireEvent.submit(screen.getByRole("dialog", { name: "Breakpoint on line 2" }));
  expect(screen.getByTestId("editor-breakpoints")).toHaveTextContent("2");
  fireEvent.keyDown(window, { key: "F5" });
  await waitFor(() => expect(invoke).toHaveBeenCalledWith(
    "debug_script",
    expect.objectContaining({ language: "rust", breakpoints: [{ line: 2, condition: "i == 50", revision: 1 }] }),
  ));

  // An edit while running goes to the debugger.
  fireEvent.click(screen.getByRole("button", { name: "Toggle breakpoint line 4" }));
  await waitFor(() => expect(invoke).toHaveBeenCalledWith(
    "debug_set_breakpoints",
    expect.objectContaining({ breakpoints: [{ line: 2, condition: "i == 50", revision: 1 }, { line: 4 }] }),
  ));

  const frame = {
    id: 1001, name: "<top-level>", line: 2, column: null, source: "/tmp/shadow/src/main.rs", script: true,
  };
  act(() => debugChannel!.onmessage({
    kind: "paused", generation: 1, threadId: 7, line: 2, source: frame.source,
    reason: "breakpoint", frames: [frame], allFrames: [frame],
  }));
  expect(screen.getByTestId("editor-paused-line")).toHaveTextContent("2");
  expect(screen.getByRole("button", { name: /^Continue/ })).toBeEnabled();
  const panel = within(screen.getByRole("complementary", { name: "Debugger" }));
  expect(panel.getByRole("button", { name: /<top-level>/ })).toBeInTheDocument();
  expect(panel.getByRole("region", { name: "Variables" })).toBeInTheDocument();
  const evaluate = within(panel.getByRole("region", { name: "Evaluate" }));
  expect(evaluate.getByPlaceholderText("Rust expression")).toBeInTheDocument();
});

test("missing C# debugger shows a clear message without crashing", async () => {
  invoke.mockImplementation(async (command: string) => {
    if (command === "debug_script") {
      throw "C# debugger not found. Run `just fetch-dncdbg` to install it for development.";
    }
    return undefined;
  });

  render(<App />);
  createScript("C#");
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));

  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(/C# debugger not found/);
  expect(screen.getByRole("button", { name: /^Debug/ })).toBeEnabled();
});

test("debug stepping buttons, F10/F11/Shift+F11 shortcuts, side panel lifecycle, and call stack frame click", async () => {
  let debugChannel: { onmessage: (event: DebugEvent) => void } | undefined;
  let resolveDebug: ((value: { ok: boolean }) => void) | undefined;

  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_scopes") {
      return [{ name: "Locals", namedVariables: 1, variablesReference: args?.frameId }];
    }
    if (command === "debug_variables") {
      return [{
        name: args?.reference === 1 ? "calleeLocal" : "callerLocal",
        value: "42",
        variablesReference: 0,
      }];
    }
    if (command === "debug_script") {
      debugChannel = args?.onEvent as { onmessage: (event: DebugEvent) => void };
      return await new Promise<{ ok: boolean }>((resolve) => {
        resolveDebug = resolve;
      });
    }
    return undefined;
  });

  render(<App />);
  createScript("C#");

  // Before debugging: side panel and step buttons are hidden; F10/F11/Shift+F11 do nothing.
  expect(screen.queryByRole("complementary", { name: "Debugger" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Step over" })).not.toBeInTheDocument();
  fireEvent.keyDown(window, { key: "F10" });
  fireEvent.keyDown(window, { key: "F11" });
  fireEvent.keyDown(window, { key: "F11", shiftKey: true });
  expect(invoke).not.toHaveBeenCalledWith("debug_step_over", expect.anything());
  expect(invoke).not.toHaveBeenCalledWith("debug_step_into", expect.anything());
  expect(invoke).not.toHaveBeenCalledWith("debug_step_out", expect.anything());

  // Start debugging: side panel appears right away (starting) and Results stays visible.
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("debug_script", expect.anything()),
  );
  const debugPanel = screen.getByRole("complementary", { name: "Debugger" });
  expect(debugPanel).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "Results" })).toBeInTheDocument();

  // While starting/running (not paused), step buttons are rendered but disabled and shortcuts do nothing.
  const stepOver = screen.getByRole("button", { name: "Step over" });
  const stepInto = screen.getByRole("button", { name: "Step into" });
  const stepOut = screen.getByRole("button", { name: "Step out" });
  expect(stepOver).toBeDisabled();
  expect(stepInto).toBeDisabled();
  expect(stepOut).toBeDisabled();
  fireEvent.keyDown(window, { key: "F10" });
  expect(invoke).not.toHaveBeenCalledWith("debug_step_over", expect.anything());

  // Pause inside a local function called from top-level with external frames present.
  const pauseEvent: DebugEvent = {
    kind: "paused",
    generation: 1,
    threadId: 11,
    line: 9,
    source: "script.cs",
    reason: "step",
    frames: [
      { id: 1, name: "Add()", line: 9, column: 5, source: "script.cs", script: true },
      { id: 2, name: "<top-level>", line: 2, column: 1, source: "script.cs", script: true },
    ],
    allFrames: [
      { id: 1, name: "Add()", line: 9, column: 5, source: "script.cs", script: true },
      { id: 2, name: "<top-level>", line: 2, column: 1, source: "script.cs", script: true },
      { id: 3, name: "Program.Execute()", line: 295, column: 1, source: "Program.cs", script: false },
    ],
  };
  act(() => {
    debugChannel?.onmessage(pauseEvent);
  });

  // Step buttons enable when paused; call stack shows only script frames by default.
  expect(stepOver).toBeEnabled();
  expect(stepInto).toBeEnabled();
  expect(stepOut).toBeEnabled();
  expect(within(debugPanel).getByRole("button", { name: /Add\(\)/ })).toBeInTheDocument();
  expect(within(debugPanel).getByRole("button", { name: /<top-level>/ })).toBeInTheDocument();
  expect(within(debugPanel).queryByText("Program.Execute()")).not.toBeInTheDocument();

  const variables = within(within(debugPanel).getByRole("region", { name: "Variables" }));
  expect(await variables.findByText("calleeLocal")).toBeInTheDocument();

  // Clicking a caller script frame highlights its line WITHOUT changing the paused line.
  expect(screen.getByTestId("editor-paused-line")).toHaveTextContent("9");
  expect(screen.getByTestId("editor-inspected-line")).toHaveTextContent("");
  fireEvent.click(within(debugPanel).getByRole("button", { name: /External/ }));
  expect(within(debugPanel).getByText("Program.Execute()")).toBeInTheDocument();
  fireEvent.click(within(debugPanel).getByRole("button", { name: /<top-level>/ }));
  expect(screen.getByTestId("editor-paused-line")).toHaveTextContent("9");
  expect(screen.getByTestId("editor-inspected-line")).toHaveTextContent("2");
  expect(screen.getByText("Paused on line 9")).toBeInTheDocument();

  expect(await variables.findByText("callerLocal")).toBeInTheDocument();
  expect(variables.queryByText("calleeLocal")).not.toBeInTheDocument();
  // The editor's value hover reads the same frame.
  expect(screen.getByTestId("editor-inspection")).toHaveTextContent("1:2");

  // Typing in the Evaluate box: Enter and the debug keys neither step nor continue.
  const expression = within(debugPanel).getByRole("textbox", { name: "Expression to evaluate" });
  for (const key of ["F5", "F10", "F11"]) {
    // False: the webview's own reload or full screen is still prevented.
    expect(fireEvent.keyDown(expression, { key })).toBe(false);
  }
  fireEvent.keyDown(expression, { key: "F11", shiftKey: true });
  fireEvent.keyDown(expression, { key: "Enter" });
  for (const command of ["debug_continue", "debug_step_over", "debug_step_into", "debug_step_out"]) {
    expect(invoke).not.toHaveBeenCalledWith(command, expect.anything());
  }

  // Clicking the top frame clears the separate inspected highlight.
  fireEvent.click(within(debugPanel).getByRole("button", { name: /Add\(\)/ }));
  expect(screen.getByTestId("editor-inspected-line")).toHaveTextContent("");

  // Switching to another tab that is not paused hides the side panel and prevents F10 from stepping the background tab.
  fireEvent.click(screen.getByRole("button", { name: /^Scratch 1\.py$/ }));
  expect(screen.queryByRole("complementary", { name: "Debugger" })).not.toBeInTheDocument();
  fireEvent.keyDown(window, { key: "F10" });
  expect(invoke).not.toHaveBeenCalledWith("debug_step_over", expect.anything());

  // Switch back to the paused C# tab.
  fireEvent.click(screen.getByRole("button", { name: /^Scratch 2\.cs/ }));
  expect(screen.getByRole("complementary", { name: "Debugger" })).toBeInTheDocument();

  // F10 on the focused paused tab invokes debug_step_over, prevents browser default, and stops propagation before Monaco.
  const childSpy = vi.fn();
  const editorText = screen.getByLabelText("Code");
  editorText.addEventListener("keydown", childSpy);
  const f10Event = new KeyboardEvent("keydown", {
    key: "F10",
    bubbles: true,
    cancelable: true,
  });
  editorText.dispatchEvent(f10Event);
  expect(f10Event.defaultPrevented).toBe(true);
  expect(childSpy).not.toHaveBeenCalled();
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "debug_step_over",
      expect.objectContaining({ threadId: 11 }),
    ),
  );
  editorText.removeEventListener("keydown", childSpy);

  // Pause again -> F11 invokes debug_step_into.
  act(() => {
    debugChannel?.onmessage({ ...pauseEvent, line: 10 });
  });
  fireEvent.keyDown(window, { key: "F11" });
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "debug_step_into",
      expect.objectContaining({ threadId: 11 }),
    ),
  );

  // Pause again -> Shift+F11 invokes debug_step_out.
  act(() => {
    debugChannel?.onmessage({ ...pauseEvent, line: 2 });
  });
  fireEvent.keyDown(window, { key: "F11", shiftKey: true });
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "debug_step_out",
      expect.objectContaining({ threadId: 11 }),
    ),
  );

  // Pause again -> clicking the buttons works too.
  act(() => {
    debugChannel?.onmessage({ ...pauseEvent, line: 3 });
  });
  fireEvent.click(screen.getByRole("button", { name: "Step over" }));
  await waitFor(() =>
    expect(
      invoke.mock.calls.filter(([cmd]) => cmd === "debug_step_over"),
    ).toHaveLength(2),
  );

  // Ending the debug session hides the side panel and step buttons.
  await act(async () => {
    resolveDebug?.({ ok: true });
    await Promise.resolve();
  });
  expect(screen.queryByRole("complementary", { name: "Debugger" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Step over" })).not.toBeInTheDocument();
});

test("F10 does nothing while the New Script menu is open", async () => {
  let debugChannel: { onmessage: (event: DebugEvent) => void } | undefined;
  let resolveDebug: ((value: { ok: boolean }) => void) | undefined;

  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_scopes") return [];
    if (command === "debug_script") {
      debugChannel = args?.onEvent as { onmessage: (event: DebugEvent) => void };
      return await new Promise<{ ok: boolean }>((resolve) => {
        resolveDebug = resolve;
      });
    }
    return undefined;
  });

  render(<App />);
  createScript("C#");

  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("debug_script", expect.anything()),
  );

  act(() => {
    debugChannel?.onmessage({
      kind: "paused",
      generation: 1,
      threadId: 11,
      line: 4,
      source: "script.cs",
      reason: "breakpoint",
      frames: [{ id: 1, name: "<top-level>", line: 4, column: 1, source: "script.cs", script: true }],
      allFrames: [{ id: 1, name: "<top-level>", line: 4, column: 1, source: "script.cs", script: true }],
    });
  });

  // Open the New Script menu dialog while paused.
  const nav = screen.getByRole("navigation", { name: "Open scripts" });
  fireEvent.click(within(nav).getByRole("button", { name: "New script" }));
  const dialog = screen.getByRole("dialog", { name: "New script" });
  expect(dialog).toBeInTheDocument();

  // F10 must not step while the New Script dialog is open.
  fireEvent.keyDown(window, { key: "F10" });
  expect(invoke).not.toHaveBeenCalledWith("debug_step_over", expect.anything());

  // Closing the dialog restores F10 stepping.
  fireEvent.keyDown(dialog, { key: "Escape" });
  expect(screen.queryByRole("dialog", { name: "New script" })).not.toBeInTheDocument();
  fireEvent.keyDown(window, { key: "F10" });
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith(
      "debug_step_over",
      expect.objectContaining({ threadId: 11 }),
    ),
  );

  await act(async () => {
    resolveDebug?.({ ok: true });
    await Promise.resolve();
  });
});


test("adds, edits, clears and removes conditions and guards debugger shortcuts and stale errors", async () => {
  let channel: { onmessage: (event: DebugEvent) => void } | undefined;
  let finish: (value: { ok: boolean }) => void = () => {};
  let finishBreakpointUpdate: () => void = () => {};
  let delayBreakpointUpdate = false;
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_script") {
      channel = args?.onEvent as typeof channel;
      return new Promise<{ ok: boolean }>((resolve) => { finish = resolve; });
    }
    if (command === "debug_set_breakpoints" && delayBreakpointUpdate) {
      return new Promise<void>((resolve) => { finishBreakpointUpdate = resolve; });
    }
    return undefined;
  });
  render(<App />);
  createScript("C#");
  fireEvent.click(screen.getByRole("button", { name: "Add conditional breakpoint line 2" }));
  const input = () => screen.getByRole("textbox", { name: "C# condition" });
  const dialog = () => screen.getByRole("dialog", { name: "Breakpoint on line 2" });
  expect(input()).toHaveFocus();
  fireEvent.change(input(), { target: { value: "i == 50" } });
  fireEvent.keyDown(input(), { key: "F5" });
  expect(invoke).not.toHaveBeenCalledWith("debug_script", expect.anything());
  fireEvent.submit(dialog());
  const edit = screen.getByRole("button", { name: "Edit breakpoint line 2" });
  fireEvent.keyDown(window, { key: "F5" });
  expect(invoke).toHaveBeenCalledWith("debug_script", expect.objectContaining({
    breakpoints: [{ line: 2, condition: "i == 50", revision: 1 }],
  }));

  // Edit again while the adapter is starting.
  fireEvent.click(edit);
  expect(input()).toHaveValue("i == 50");
  fireEvent.change(input(), { target: { value: "missingName" } });
  fireEvent.submit(dialog());
  expect(invoke).toHaveBeenCalledWith("debug_set_breakpoints", expect.objectContaining({
    breakpoints: [{ line: 2, condition: "missingName", revision: 2 }],
  }));
  act(() => channel?.onmessage({
    kind: "paused", generation: 1, line: 4, threadId: 1, source: "script.cs", reason: "breakpoint",
  }));
  fireEvent.click(edit);
  act(() => channel?.onmessage({
    kind: "breakpointError",
    breakpoint: { line: 2, condition: "missingName", revision: 2 },
    message: "Unknown name",
  }));
  expect(within(dialog()).getByRole("alert")).toHaveTextContent("Unknown name");
  fireEvent.keyDown(input(), { key: "F5" });
  fireEvent.keyDown(input(), { key: "F10" });
  fireEvent.keyDown(input(), { key: "F11" });
  expect(invoke).not.toHaveBeenCalledWith("debug_continue", expect.anything());
  expect(invoke).not.toHaveBeenCalledWith("debug_step_over", expect.anything());
  expect(invoke).not.toHaveBeenCalledWith("debug_step_into", expect.anything());
  fireEvent.change(input(), { target: { value: "discarded" } });
  fireEvent.keyDown(input(), { key: "Escape" });
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.click(edit);
  expect(input()).toHaveValue("missingName");
  fireEvent.change(input(), { target: { value: "  " } });
  delayBreakpointUpdate = true;
  fireEvent.submit(dialog());
  await waitFor(() => expect(invoke).toHaveBeenLastCalledWith("debug_set_breakpoints", expect.objectContaining({
    breakpoints: [{ line: 2, revision: 3 }],
  })));
  fireEvent.keyDown(window, { key: "F5" });
  expect(invoke).not.toHaveBeenCalledWith("debug_continue", expect.anything());
  delayBreakpointUpdate = false;
  await act(async () => finishBreakpointUpdate());
  expect(invoke).toHaveBeenLastCalledWith("debug_continue", expect.objectContaining({ threadId: 1 }));
  act(() => channel?.onmessage({
    kind: "breakpointError", breakpoint: { line: 2, condition: "missingName", revision: 2 },
    message: "Stale condition error",
  }));
  fireEvent.click(edit);
  expect(within(dialog()).queryByRole("alert")).toBeNull();
  fireEvent.click(within(dialog()).getByRole("button", { name: "Remove breakpoint" }));
  await waitFor(() => expect(invoke).toHaveBeenLastCalledWith("debug_set_breakpoints", expect.objectContaining({
    breakpoints: [],
  })));
  await act(async () => finish({ ok: true }));
});

test.each(["Escape", "Cancel", "backdrop"])(
  "%s on a new conditional breakpoint leaves no breakpoint and sends nothing to the debugger",
  async (dismissal) => {
    let finish: (value: { ok: boolean }) => void = () => {};
    invoke.mockImplementation(async (command: string) => {
      if (command === "debug_script") {
        return new Promise<{ ok: boolean }>((resolve) => { finish = resolve; });
      }
      return undefined;
    });
    render(<App />);
    createScript("C#");
    fireEvent.keyDown(window, { key: "F5" });

    fireEvent.click(screen.getByRole("button", { name: "Add conditional breakpoint line 2" }));
    const dialog = screen.getByRole("dialog", { name: "Breakpoint on line 2" });
    const input = within(dialog).getByRole("textbox", { name: "C# condition" });
    expect(screen.getByTestId("editor-breakpoints")).toHaveTextContent("");
    expect(within(dialog).queryByRole("button", { name: "Remove breakpoint" })).toBeNull();
    fireEvent.change(input, { target: { value: "i == 50" } });
    if (dismissal === "Escape") fireEvent.keyDown(input, { key: "Escape" });
    else if (dismissal === "Cancel") fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    else fireEvent.mouseDown(dialog.parentElement!);

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByTestId("editor-breakpoints")).toHaveTextContent("");
    expect(screen.getByRole("button", { name: "Add conditional breakpoint line 2" })).toBeInTheDocument();
    expect(invoke).not.toHaveBeenCalledWith("debug_set_breakpoints", expect.anything());
    await act(async () => finish({ ok: true }));
  },
);

test.each(["C#", "Python", "TypeScript"] as const)("saving a new conditional %s breakpoint creates it, and cancelling an edit keeps the old condition", async (language) => {
  let finish: (value: { ok: boolean }) => void = () => {};
  invoke.mockImplementation(async (command: string) => {
    if (command === "debug_script") {
      return new Promise<{ ok: boolean }>((resolve) => { finish = resolve; });
    }
    return undefined;
  });
  render(<App />);
  createScript(language);
  fireEvent.click(screen.getByRole("button", { name: "Toggle breakpoint line 4" }));
  fireEvent.keyDown(window, { key: "F5" });
  const input = () => screen.getByRole("textbox", { name: `${language} condition` });

  fireEvent.click(screen.getByRole("button", { name: "Add conditional breakpoint line 2" }));
  fireEvent.change(input(), { target: { value: "i == 50" } });
  expect(invoke).not.toHaveBeenCalledWith("debug_set_breakpoints", expect.anything());
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Save" }));
  const saved = { line: 2, condition: "i == 50", revision: 1 };
  expect(screen.getByTestId("editor-breakpoints")).toHaveTextContent("2,4");
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("debug_set_breakpoints", expect.objectContaining({
    breakpoints: [saved, { line: 4 }],
  })));

  invoke.mockClear();
  fireEvent.click(screen.getByRole("button", { name: "Edit breakpoint line 2" }));
  fireEvent.change(input(), { target: { value: "discarded" } });
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(screen.getByTestId("editor-breakpoints")).toHaveTextContent("2,4");
  expect(invoke).not.toHaveBeenCalledWith("debug_set_breakpoints", expect.anything());
  fireEvent.click(screen.getByRole("button", { name: "Edit breakpoint line 2" }));
  expect(input()).toHaveValue("i == 50");
  await act(async () => finish({ ok: true }));
});

test.each([
  ["C#", "user-unhandled"],
  ["TypeScript", "uncaught"],
] as const)("%s exceptions chosen before Debug go with it, and changes while debugging go to the debugger", async (language, uncaughtFilter) => {
  let channel: { onmessage: (event: DebugEvent) => void } | undefined;
  let finishDebug: (value: { ok: boolean }) => void = () => {};
  let finishUpdate: (() => void) | undefined;
  let updateError: string | undefined;
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_script") {
      channel = args?.onEvent as typeof channel;
      return new Promise<{ ok: boolean }>((resolve) => { finishDebug = resolve; });
    }
    if (command === "debug_set_exception_breakpoints") {
      if (updateError) throw updateError;
      return new Promise<void>((resolve) => { finishUpdate = resolve; });
    }
    return undefined;
  });
  render(<App />);
  createScript(language);
  const menu = () => screen.queryByRole("button", { name: "Exceptions" });
  const uncaught = () => screen.getByRole("checkbox", { name: "Uncaught exceptions" });
  const all = () => screen.getByRole("checkbox", { name: "All exceptions" });

  fireEvent.click(menu()!);
  fireEvent.click(uncaught());
  expect(uncaught()).toBeChecked();
  fireEvent.keyDown(uncaught(), { key: "Escape" });
  expect(screen.queryByRole("checkbox")).toBeNull();
  expect(menu()).toHaveFocus();
  expect(invoke).not.toHaveBeenCalledWith("debug_set_exception_breakpoints", expect.anything());

  fireEvent.keyDown(window, { key: "F5" });
  await waitFor(() => expect(invoke).toHaveBeenCalledWith("debug_script", expect.objectContaining({
    exceptionFilters: [uncaughtFilter],
  })));
  // The panel has them now.
  expect(menu()).toBeNull();
  expect(uncaught()).toBeChecked();

  act(() => channel!.onmessage({
    kind: "paused", generation: 1, line: 4, threadId: 1, source: "script.cs", reason: "exception",
    exception: { id: "System.InvalidOperationException", description: "No order" },
  }));
  expect(screen.getByRole("alert")).toHaveTextContent("System.InvalidOperationExceptionNo order");

  // All covers the uncaught ones, and Continue waits until the debugger has it.
  fireEvent.click(all());
  expect(invoke).toHaveBeenLastCalledWith("debug_set_exception_breakpoints", {
    scriptId: expect.any(String), filters: ["all"],
  });
  fireEvent.keyDown(window, { key: "F5" });
  expect(invoke).not.toHaveBeenCalledWith("debug_continue", expect.anything());
  await act(async () => finishUpdate!());
  expect(invoke).toHaveBeenLastCalledWith("debug_continue", expect.objectContaining({ threadId: 1 }));
  expect(screen.queryByText("No order")).toBeNull();

  updateError = "adapter gone";
  fireEvent.click(all());
  expect(invoke).toHaveBeenLastCalledWith("debug_set_exception_breakpoints", {
    scriptId: expect.any(String), filters: [uncaughtFilter],
  });
  expect(await screen.findByText(/Could not update exceptions: adapter gone/)).toBeInTheDocument();

  // The tab keeps its choice for the next Debug.
  await act(async () => finishDebug({ ok: true }));
  fireEvent.click(menu()!);
  expect(uncaught()).toBeChecked();
  expect(all()).not.toBeChecked();
});

test("the exceptions popover closes when focus moves past it", () => {
  invoke.mockResolvedValue(undefined);
  render(<App />);
  createScript("C#");
  const button = screen.getByRole("button", { name: "Exceptions" });
  expect(button).toHaveAttribute("aria-haspopup", "dialog");
  expect(button).toHaveAttribute("aria-expanded", "false");

  button.focus();
  fireEvent.click(button);
  const popover = screen.getByRole("dialog", { name: "Exceptions" });
  expect(button).toHaveAttribute("aria-expanded", "true");
  expect(button).toHaveAttribute("aria-controls", popover.id);

  // Moving between the button and the choices keeps it, as does a click on a
  // label, which leaves nothing focused for a moment.
  const [first, last] = within(popover).getAllByRole("checkbox");
  act(() => first.focus());
  act(() => last.focus());
  act(() => last.blur());
  expect(popover).toBeInTheDocument();
  act(() => last.focus());

  const next = screen.getByRole("button", { name: "Debug" });
  act(() => next.focus());
  expect(popover).not.toBeInTheDocument();
  expect(button).toHaveAttribute("aria-expanded", "false");
  expect(next).toHaveFocus();
});

test("exceptions belong to one tab, and Python offers none", () => {
  invoke.mockResolvedValue(undefined);
  render(<App />);
  createScript("Rust");
  fireEvent.click(screen.getByRole("button", { name: "Exceptions" }));
  fireEvent.click(screen.getByRole("checkbox", { name: "Panics" }));
  createScript("Rust");
  fireEvent.click(screen.getByRole("button", { name: "Exceptions" }));
  expect(screen.getByRole("checkbox", { name: "Panics" })).not.toBeChecked();
  createScript("Python");
  expect(screen.queryByRole("button", { name: "Exceptions" })).toBeNull();
});

test("watches belong to one tab, follow its pauses, and outlast the debug session", async () => {
  const sessions: { channel: { onmessage: (event: DebugEvent) => void }; finish: () => void }[] = [];
  let answer: ((value: unknown) => void) | undefined;
  invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "debug_script") {
      return new Promise((resolve) => {
        sessions.push({
          channel: args?.onEvent as { onmessage: (event: DebugEvent) => void },
          finish: () => resolve({ ok: true }),
        });
      });
    }
    if (command === "debug_scopes") return [];
    if (command === "debug_evaluate") return new Promise((resolve) => { answer = resolve; });
    return undefined;
  });
  const reply = (v: string) => act(async () => answer!({ kind: "dump", node: { kind: "primitive", v } }));
  const pause = (session: number, generation: number) => act(async () => sessions[session].channel.onmessage({
    kind: "paused", generation, threadId: 1, line: 2, source: "script.cs", reason: "step",
    frames: [{ id: 5, name: "<top-level>", line: 2, column: 1, source: "script.cs", script: true }],
  }));
  const watch = () => within(screen.getByRole("region", { name: "Watch" }));
  const input = () => watch().getByRole("textbox", { name: "Expression to watch" });
  const watched = () => invoke.mock.calls.filter(([command]) => command === "debug_evaluate")
    .map(([, args]) => [args.expression, args.generation]);

  render(<App />);
  createScript("C#");
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  await waitFor(() => expect(sessions).toHaveLength(1));
  for (const expression of ["total", "name"]) {
    fireEvent.change(input(), { target: { value: expression } });
    fireEvent.submit(input().closest("form")!);
  }
  expect(watched()).toEqual([]);

  await pause(0, 1);
  await reply("total 1");
  await reply("name 1");
  expect(watch().getByText("total 1")).toBeInTheDocument();
  expect(watch().getByText("name 1")).toBeInTheDocument();

  // Keys pressed in the input don't step or continue.
  for (const key of ["F5", "F10", "F11"]) fireEvent.keyDown(input(), { key });
  expect(invoke).not.toHaveBeenCalledWith("debug_continue", expect.anything());
  expect(invoke).not.toHaveBeenCalledWith("debug_step_over", expect.anything());

  // A step while the first watch is still being evaluated drops the rest.
  await pause(0, 2);
  await act(async () => { fireEvent.keyDown(window, { key: "F10" }); });
  expect(watch().getAllByText("Available while paused.")).toHaveLength(2);
  await reply("late");
  expect(watch().queryByText("late")).toBeNull();
  await pause(0, 3);
  await reply("total 3");
  expect(watch().getByText("total 3")).toBeInTheDocument();
  expect(watched()).toEqual([["total", 1], ["name", 1], ["total", 2], ["total", 3], ["name", 3]]);
  await reply("name 3");

  // Another tab has its own list.
  createScript("C#");
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  await waitFor(() => expect(sessions).toHaveLength(2));
  expect(watch().queryByRole("listitem")).toBeNull();
  await pause(1, 1);
  expect(watched()).toHaveLength(5);
  fireEvent.change(input(), { target: { value: "draft" } });

  // The first tab is still paused, so its panel takes over from this one's.
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: /^Scratch 2\.cs/ })); });
  expect(input()).toHaveValue("");
  expect(watched().slice(5)).toEqual([["total", 3]]);
  await act(async () => sessions[0].finish());
  expect(screen.queryByRole("region", { name: "Watch" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: /^Debug/ }));
  await waitFor(() => expect(sessions).toHaveLength(3));
  expect(watch().getByText("total")).toBeInTheDocument();
  expect(watch().getByText("name")).toBeInTheDocument();
});
