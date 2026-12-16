import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { DebugSidePanel } from "./DebugSidePanel";
import type { DebugStackFrame } from "./protocol";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

beforeEach(() => {
  invoke.mockReset();
});

const SCRIPT_FRAMES: DebugStackFrame[] = [
  {
    id: 10,
    name: "Add()",
    line: 9,
    column: 5,
    source: "/work/demo.cs",
    script: true,
  },
  {
    id: 11,
    name: "<top-level>",
    line: 2,
    column: 1,
    source: "/work/demo.cs",
    script: true,
  },
];

const ALL_FRAMES: DebugStackFrame[] = [
  ...SCRIPT_FRAMES,
  {
    id: 12,
    name: "Program.<Execute>d__16.MoveNext()",
    line: 295,
    column: 13,
    source: "/kernel/Program.cs",
    script: false,
  },
  {
    id: 13,
    name: "System.Threading.Tasks.Task.ExecuteWithThreadLocal()",
    line: null,
    column: null,
    source: null,
    script: false,
  },
];

test("shows starting and running status before pausing", () => {
  const view = render(
    <DebugSidePanel
      state="starting"
      pausedLine={null}
      frames={[]}
      allFrames={[]}
      selectedFrameId={null}
      onSelectFrame={vi.fn()}
    />,
  );
  expect(screen.getByRole("complementary", { name: "Debugger" })).toBeInTheDocument();
  expect(screen.getByText("Starting…")).toBeInTheDocument();
  expect(screen.getByText("Starting debug session…")).toBeInTheDocument();

  view.rerender(
    <DebugSidePanel
      state="running"
      pausedLine={null}
      frames={[]}
      allFrames={[]}
      selectedFrameId={null}
      onSelectFrame={vi.fn()}
    />,
  );
  expect(screen.getByText("Running…")).toBeInTheDocument();
  expect(screen.getByText(/pause at a breakpoint/i)).toBeInTheDocument();
});

test("shows only script frames by default, reveals non-clickable external frames when toggled, and selects script frames on click", () => {
  const onSelectFrame = vi.fn();
  render(
    <DebugSidePanel
      state="paused"
      pausedLine={9}
      frames={SCRIPT_FRAMES}
      allFrames={ALL_FRAMES}
      selectedFrameId={10}
      onSelectFrame={onSelectFrame}
    />,
  );

  const list = screen.getByRole("list", { name: "Call stack frames" });
  const buttons = within(list).getAllByRole("button");
  expect(buttons).toHaveLength(2);
  expect(buttons[0]).toHaveTextContent("Add()");
  expect(buttons[0]).toHaveTextContent("Ln 9");
  expect(buttons[0]).toHaveAttribute("aria-current", "true");
  expect(buttons[1]).toHaveTextContent("<top-level>");
  expect(buttons[1]).toHaveTextContent("Ln 2");

  // Non-script frames are hidden by default.
  expect(screen.queryByText(/Program\.<Execute>/)).not.toBeInTheDocument();

  // Clicking a script frame invokes onSelectFrame.
  fireEvent.click(buttons[1]);
  expect(onSelectFrame).toHaveBeenCalledWith(SCRIPT_FRAMES[1]);

  // Toggling External shows non-script frames greyed out and non-clickable.
  const toggle = screen.getByRole("button", { name: /External/ });
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "true");

  expect(screen.getByText("Program.<Execute>d__16.MoveNext()")).toBeInTheDocument();
  expect(
    screen.getByText("System.Threading.Tasks.Task.ExecuteWithThreadLocal()"),
  ).toBeInTheDocument();
  // Only the 2 script frames are clickable buttons; external frames are disabled divs.
  expect(within(list).getAllByRole("button")).toHaveLength(2);
  const externalFrame = screen
    .getByText("Program.<Execute>d__16.MoveNext()")
    .closest(".call-stack-frame");
  expect(externalFrame).toHaveClass("is-external");
  expect(externalFrame).toHaveAttribute("aria-disabled", "true");
});

const SCRIPT_ID = "script";
const INITIAL_GENERATION = 12;
const localsScope = {
  name: "Locals",
  expensive: false,
  namedVariables: 2,
  variablesReference: 1,
};

function variablesPanel() {
  return within(screen.getByRole("region", { name: "Variables" }));
}

function variableRow(name: string) {
  const element = variablesPanel().getByText(name).closest<HTMLElement>(".tree-field");
  if (!element) throw new Error(`No variable row for ${name}`);
  return within(element);
}

function pausedPanel(generation = INITIAL_GENERATION, selectedFrameId = 10) {
  return (
    <DebugSidePanel
      state="paused"
      pausedLine={9}
      frames={SCRIPT_FRAMES}
      allFrames={ALL_FRAMES}
      selectedFrameId={selectedFrameId}
      inspection={{ scriptId: SCRIPT_ID, generation }}
      onSelectFrame={vi.fn()}
    />
  );
}

test("renders locals in the dump tree and loads only the selected range of a large list", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [localsScope];
    if (args.reference === 1) return [
      { name: "message", value: '"hello"', type: "string", variablesReference: 0 },
      {
        name: "big",
        value: "{System.Collections.Generic.List<int>}",
        type: "System.Collections.Generic.List<int>",
        variablesReference: 2,
        namedVariables: 2,
      },
    ];
    if (args.reference === 2) return [
      { name: "_size", value: "100023", variablesReference: 0 },
      { name: "_items", value: "{int[131072]}", variablesReference: 3, namedVariables: 131072 },
    ];
    if (args.reference === 3) return [
      { name: "[100022]", value: "100022", type: "int", variablesReference: 0 },
    ];
    throw new Error(`Unexpected request ${command}`);
  });
  render(pausedPanel());
  expect(await variablesPanel().findByText('"hello"')).toHaveClass("value-string");
  expect(invoke).toHaveBeenCalledTimes(2);

  fireEvent.click(variableRow("big").getByRole("button", { name: "Expand" }));
  await variablesPanel().findByText("[100000..100022]");
  expect(invoke).toHaveBeenCalledTimes(3);
  fireEvent.click(variableRow("[100000..100022]").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("100022")).toHaveClass("value-primitive");
  expect(invoke).toHaveBeenLastCalledWith("debug_variables", {
    scriptId: SCRIPT_ID,
    generation: INITIAL_GENERATION,
    reference: 3,
    start: 100000,
    count: 23,
  });
});

test("discards a pending expansion when execution resumes and the frame id is reused", async () => {
  let finishExpansion: (rows: unknown) => void = () => {};
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [localsScope];
    if (args.reference === 2) return new Promise((resolve) => { finishExpansion = resolve; });
    if (args.generation === INITIAL_GENERATION) return [
      { name: "nested", value: "{Demo}", variablesReference: 2, namedVariables: 1 },
    ];
    return [{ name: "updated", value: "12", variablesReference: 0 }];
  });
  const view = render(pausedPanel());
  await variablesPanel().findByText("nested");
  fireEvent.click(variableRow("nested").getByRole("button", { name: "Expand" }));
  expect(invoke).toHaveBeenLastCalledWith("debug_variables", expect.objectContaining({ reference: 2 }));

  view.rerender(
    <DebugSidePanel
      state="running"
      pausedLine={null}
      frames={[]}
      allFrames={[]}
      selectedFrameId={null}
      onSelectFrame={vi.fn()}
    />,
  );
  expect(variablesPanel().getByText("Variables not available.")).toBeInTheDocument();
  view.rerender(pausedPanel(INITIAL_GENERATION + 1));
  expect(await variablesPanel().findByText("updated")).toBeInTheDocument();

  await act(async () => {
    finishExpansion([{ name: "stale", value: "7", variablesReference: 0 }]);
  });
  expect(variablesPanel().queryByText("stale")).not.toBeInTheDocument();
  expect(variablesPanel().queryByText("nested")).not.toBeInTheDocument();
});

test("loads the selected outer frame and sends no variables request for superseded scopes", async () => {
  let finishInnerScopes: (rows: unknown) => void = () => {};
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") {
      return args.frameId === 10
        ? new Promise((resolve) => { finishInnerScopes = resolve; })
        : [{ ...localsScope, variablesReference: 5 }];
    }
    return [{ name: "outerValue", value: "41", variablesReference: 0 }];
  });
  const view = render(pausedPanel());
  expect(invoke).toHaveBeenCalledWith("debug_scopes", {
    scriptId: SCRIPT_ID,
    generation: INITIAL_GENERATION,
    frameId: 10,
  });
  view.rerender(pausedPanel(INITIAL_GENERATION, 11));
  expect(await variablesPanel().findByText("outerValue")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("debug_scopes", {
    scriptId: SCRIPT_ID,
    generation: INITIAL_GENERATION,
    frameId: 11,
  });

  await act(async () => { finishInnerScopes([localsScope]); });
  expect(invoke.mock.calls.filter(([command]) => command === "debug_variables")).toEqual([
    ["debug_variables", {
      scriptId: SCRIPT_ID,
      generation: INITIAL_GENERATION,
      reference: 5,
      start: 0,
      count: 2,
    }],
  ]);
  expect(variablesPanel().getByText("outerValue")).toBeInTheDocument();
});
