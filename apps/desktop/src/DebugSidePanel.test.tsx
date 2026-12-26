import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { DebugSidePanel } from "./DebugSidePanel";
import type { DebugLanguage } from "./debugExpression";
import type { DebugStackFrame, ExceptionFilter } from "./protocol";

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
      language="csharp"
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
      language="csharp"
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
      language="csharp"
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

function pausedPanel(generation = INITIAL_GENERATION, selectedFrameId = 10, language?: DebugLanguage) {
  return (
    <DebugSidePanel
      state="paused"
      pausedLine={9}
      frames={SCRIPT_FRAMES}
      allFrames={ALL_FRAMES}
      selectedFrameId={selectedFrameId}
      inspection={{ scriptId: SCRIPT_ID, generation }}
      language={language}
      onSelectFrame={vi.fn()}
    />
  );
}

test("shows the list total and reaches the last item in two range expansions", async () => {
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
      { name: "_size", value: "100000", variablesReference: 0 },
      { name: "_items", value: "{int[131072]}", variablesReference: 3, namedVariables: 131072 },
    ];
    if (args.reference === 3) return Array.from({ length: args.count }, (_, offset) => {
      const index = args.start + offset;
      return { name: `[${index}]`, value: String(index), type: "int", variablesReference: 0 };
    });
    throw new Error(`Unexpected request ${command}`);
  });
  render(pausedPanel());
  expect(await variablesPanel().findByText('"hello"')).toHaveClass("value-string");
  expect(invoke).toHaveBeenCalledTimes(2);

  fireEvent.click(variableRow("big").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("(100 of 100000)")).toBeInTheDocument();
  fireEvent.click(variableRow("[99000..99999]").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("(10 of 1000)")).toBeInTheDocument();
  await variablesPanel().findByText("[99900..99999]");
  expect(invoke).toHaveBeenCalledTimes(3);
  fireEvent.click(variableRow("[99900..99999]").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("99999")).toHaveClass("value-primitive");
  expect(invoke).toHaveBeenLastCalledWith("debug_variables", {
    scriptId: SCRIPT_ID,
    generation: INITIAL_GENERATION,
    reference: 3,
    start: 99900,
    count: 100,
  });
});

test("shows an empty List without its CLR members", async () => {
  const list = "System.Collections.Generic.List<int>";
  // netcoredbg 3.2.0 gives the empty backing array of `new List<int>()` no reference.
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [{ ...localsScope, namedVariables: 1 }];
    if (args.reference === 1) return [
      { name: "empty", value: `{${list}}`, type: list, variablesReference: 2 },
    ];
    if (args.reference === 2) return [
      { name: "_items", value: "{int[0]}", type: "int[]", variablesReference: 0 },
      { name: "_size", value: "0", type: "int", variablesReference: 0 },
      { name: "Count", value: "0", type: "int", variablesReference: 0 },
    ];
    throw new Error(`Unexpected variables request ${JSON.stringify(args)}`);
  });
  render(pausedPanel());
  await variablesPanel().findByText("empty");
  fireEvent.click(variableRow("empty").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("(0)")).toBeInTheDocument();
  for (const name of ["_items", "_size", "Count"]) {
    expect(variablesPanel().queryByText(name)).not.toBeInTheDocument();
  }
  expect(invoke).toHaveBeenCalledTimes(3);
});

test("caps long strings at the dump limit and displays the original length", async () => {
  const text = "x".repeat(1_000_000);
  invoke.mockImplementation(async (command) => command === "debug_scopes" ? [localsScope] : [
    { name: "message", value: JSON.stringify(text), type: "string", variablesReference: 0 },
    { name: "escaped", value: '"\\0"', type: "string", variablesReference: 0 },
  ]);
  render(pausedPanel());
  const marker = await variablesPanel().findByText("(truncated, 1000000 chars)");
  expect(marker.parentElement?.firstChild?.textContent).toBe(JSON.stringify(text.slice(0, 10_000)));
  expect(variableRow("escaped").getByText(JSON.stringify("\0"))).toHaveClass("value-string");
});

test("shows Python strings, None and objects, and pages a long list", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [localsScope];
    if (args.reference === 1) return [
      { name: "text", value: JSON.stringify("x".repeat(10_000)), type: "str", variablesReference: 0, length: 25_000 },
      { name: "nothing", value: "None", type: "NoneType", variablesReference: 0 },
      { name: "ratio", value: "0.5", type: "float", variablesReference: 0 },
      { name: "person", value: "Person (1 fields)", type: "Person", variablesReference: 2, namedVariables: 1 },
      { name: "big", value: "list (2000 items)", type: "list", variablesReference: 3, indexedVariables: 2000 },
    ];
    if (args.reference === 2) return [{ name: "name", value: '"Ada"', type: "str", variablesReference: 0 }];
    return Array.from({ length: args.count }, (_, offset) => {
      const index = args.start + offset;
      return { name: `[${index}]`, value: String(index), type: "int", variablesReference: 0 };
    });
  });
  render(pausedPanel(INITIAL_GENERATION, 10, "python"));

  expect(await variablesPanel().findByText("(truncated, 25000 chars)")).toBeInTheDocument();
  expect(variableRow("nothing").getByText("None")).toHaveClass("value-null");
  expect(variableRow("ratio").getByText("0.5")).toHaveClass("value-primitive");
  fireEvent.click(variableRow("person").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText('"Ada"')).toHaveClass("value-string");

  fireEvent.click(variableRow("big").getByRole("button", { name: "Expand" }));
  await variablesPanel().findByText("[1900..1999]");
  fireEvent.click(variableRow("[1900..1999]").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("[1999]")).toBeInTheDocument();
  expect(invoke).toHaveBeenLastCalledWith("debug_variables", {
    scriptId: SCRIPT_ID, generation: INITIAL_GENERATION, reference: 3, start: 1900, count: 100,
  });
});

test("renders null List and class instances as leaves despite their static members reference", async () => {
  invoke.mockImplementation(async (command) => command === "debug_scopes" ? [localsScope] : [
    { name: "list", value: "null", type: "System.Collections.Generic.List<int>", variablesReference: 2, namedVariables: 1 },
    { name: "instance", value: "null", type: "DemoWithStaticField", variablesReference: 3, namedVariables: 1 },
  ]);
  render(pausedPanel());
  await variablesPanel().findByText("list");
  for (const name of ["list", "instance"]) {
    expect(variableRow(name).getByText("None")).toHaveClass("value-null");
    expect(variableRow(name).queryByRole("button")).not.toBeInTheDocument();
  }
  expect(invoke).toHaveBeenCalledTimes(2);
});

test("pages the backing array of a 2,000-entry Dictionary in bounded requests", async () => {
  const dictionary = "System.Collections.Generic.Dictionary<string, int>";
  // netcoredbg 3.2.0 reports the backing capacity as namedVariables.
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [{ ...localsScope, namedVariables: 1 }];
    if (args.reference === 1) return [
      { name: "dict", value: `{${dictionary}}`, type: dictionary, variablesReference: 2, namedVariables: 28 },
    ];
    if (args.reference === 2) return [
      { name: "_count", value: "2000", type: "int", variablesReference: 0 },
      { name: "_entries", value: `{${dictionary}.Entry[2333]}`, type: `${dictionary}.Entry[]`, variablesReference: 3, namedVariables: 2333 },
    ];
    if (args.reference === 3 && args.start === 2300 && args.count === 33) {
      return Array.from({ length: 33 }, (_, offset) => ({
        name: `[${2300 + offset}]`, value: `{${dictionary}.Entry}`, variablesReference: 4 + offset,
      }));
    }
    throw new Error(`Unexpected variables request ${JSON.stringify(args)}`);
  });
  render(pausedPanel());
  await variablesPanel().findByText("dict");
  fireEvent.click(variableRow("dict").getByRole("button", { name: "Expand" }));
  await variablesPanel().findByText("_entries");
  fireEvent.click(variableRow("_entries").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("(24 of 2333)")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledTimes(3);

  fireEvent.click(variableRow("[2300..2332]").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("[2332]")).toBeInTheDocument();
  expect(invoke.mock.calls.filter(([command]) => command === "debug_variables").map(([, args]) => [
    args.reference, args.start, args.count,
  ])).toEqual([[1, 0, 1], [2, 0, 28], [3, 2300, 33]]);
});

test("shows a collection proxy's total while loading its next page", async () => {
  const list = "System.Collections.Generic.List<int>";
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [localsScope];
    if (args.reference === 1) return [{
      name: "big", value: "Count = 100000", type: list, variablesReference: 2,
      indexedVariables: 100_000, continuationPaging: true,
    }];
    if (args.reference === 2 && args.count === 100 && [0, 100].includes(args.start)) {
      return Array.from({ length: 100 }, (_, offset) => ({
        name: `[${args.start + offset}]`, value: String(args.start + offset), variablesReference: 0,
      }));
    }
    throw new Error(`Unexpected variables request ${JSON.stringify(args)}`);
  });
  render(pausedPanel());
  await variablesPanel().findByText("big");
  fireEvent.click(variableRow("big").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("(100 of 100000)")).toBeInTheDocument();
  fireEvent.click(variablesPanel().getByRole("button", { name: "Show more" }));
  expect(await variablesPanel().findByText("(200 of 100000)")).toBeInTheDocument();
  expect(variablesPanel().getByText("[199]")).toBeInTheDocument();
});

test.each(["_size", "_items"])("uses the generic bounded path when a List lacks %s", async (missing) => {
  const list = "System.Collections.Generic.List<int>";
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [{ ...localsScope, namedVariables: 1 }];
    if (args.reference === 1) return [
      { name: "list", value: `{${list}}`, type: list, variablesReference: 2 },
    ];
    if (args.reference === 2 && args.start === 0 && args.count === 100) return [
      { name: "Count", value: "2000", type: "int", variablesReference: 0 },
      ...[
        { name: "_size", value: "2000", variablesReference: 0 },
        { name: "_items", value: "{int[2048]}", variablesReference: 3, namedVariables: 2048 },
      ].filter(({ name }) => name !== missing),
    ];
    throw new Error(`Unexpected variables request ${JSON.stringify(args)}`);
  });
  render(pausedPanel());
  await variablesPanel().findByText("list");
  fireEvent.click(variableRow("list").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("Count")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledTimes(3);
});

test("filters debugger artifacts and keeps captured fields and the collapsed static group", async () => {
  const exception = "{System.Reflection.TargetParameterCountException}";
  const rows = [
    { name: "<temporary>", value: "1", variablesReference: 0 },
    { name: "<>8__locals1", value: "{}", variablesReference: 2 },
    { name: "<>4__this", value: "{}", variablesReference: 3 },
    { name: "CS$<>8__locals1", value: "{}", variablesReference: 7 },
    { name: "My__DisplayClass", value: "5", variablesReference: 0 },
    { name: "__DisplayClass", value: "7", variablesReference: 0 },
    { name: "Item1", value: "1", variablesReference: 0 },
    { name: "Item2", value: "2", variablesReference: 0 },
    { name: "captured", value: "42", variablesReference: 0 },
    { name: "Item", value: exception, variablesReference: 4 },
    { name: "System.Collections.IList.Item", value: exception, variablesReference: 5 },
    { name: "Item", value: "12", variablesReference: 0 },
    { name: "Static members", type: "", value: "", variablesReference: 6, namedVariables: 2 },
  ];
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [{ ...localsScope, namedVariables: rows.length }];
    if (args.reference === 1) return rows;
    if (args.reference === 6) return [
      { name: "Shared", value: "7", variablesReference: 0 },
      { name: "<Shared>k__BackingField", value: "7", variablesReference: 0 },
    ];
    throw new Error(`Unexpected variables request ${JSON.stringify(args)}`);
  });
  render(pausedPanel());
  await variablesPanel().findByText("captured");
  expect(variableRow("captured").getByText("42")).toBeInTheDocument();
  expect(variableRow("Item").getByText("12")).toBeInTheDocument();
  for (const [name, value] of [["My__DisplayClass", "5"], ["__DisplayClass", "7"], ["Item1", "1"], ["Item2", "2"]]) {
    expect(variableRow(name).getByText(value)).toBeInTheDocument();
  }
  for (const name of ["<temporary>", "<>8__locals1", "<>4__this", "CS$<>8__locals1", "System.Collections.IList.Item", "Shared"]) {
    expect(variablesPanel().queryByText(name)).not.toBeInTheDocument();
  }
  expect(invoke).toHaveBeenCalledTimes(2);
  fireEvent.click(variableRow("Static members").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("Shared")).toBeInTheDocument();
  expect(variablesPanel().queryByText("<Shared>k__BackingField")).not.toBeInTheDocument();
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
      language="csharp"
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

test("shows Rust values, and nothing CodingPad added", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [
      { ...localsScope, name: "Local", namedVariables: 9 },
      { name: "Static", expensive: true, namedVariables: 1, variablesReference: 9 },
    ];
    if (args.reference === 1) return [
      { name: "__codingpad_panic_guard", value: "{...}", type: "Guard", variablesReference: 8 },
      { name: "name", value: '"Ada \\"L\\""', type: "String", variablesReference: 0 },
      { name: "slice", value: '"Ada"', type: "&str", variablesReference: 0 },
      { name: "letter", value: "'a'", type: "char", variablesReference: 0 },
      { name: "missing", value: "None", type: "Option<i32>", variablesReference: 0 },
      { name: "found", value: "Some(5)", type: "Option<i32>", variablesReference: 2, namedVariables: 1 },
      { name: "numbers", value: "size=2500", type: "Vec<u32>", variablesReference: 3, indexedVariables: 2500 },
      { name: "ages", value: "size=1", type: "HashMap<&str, i32>", variablesReference: 4, indexedVariables: 1 },
      { name: "point", value: "{x:7}", type: "Point", variablesReference: 5, namedVariables: 1 },
    ];
    if (args.reference === 3) return Array.from({ length: args.count }, (_, offset) => ({
      name: `[${args.start + offset}]`, value: String(args.start + offset), type: "u32", variablesReference: 0,
    }));
    if (args.reference === 5) return [{ name: "x", value: "7", type: "i32", variablesReference: 0 }];
    throw new Error(`Unexpected variables request ${JSON.stringify(args)}`);
  });
  render(pausedPanel(INITIAL_GENERATION, 10, "rust"));
  await variablesPanel().findByText("numbers");
  expect(variablesPanel().queryByText("__codingpad_panic_guard")).not.toBeInTheDocument();
  expect(variableRow("name").getByText('"Ada \\"L\\""')).toHaveClass("value-string");
  expect(variableRow("slice").getByText('"Ada"')).toHaveClass("value-string");
  expect(variableRow("letter").getByText("'a'")).toHaveClass("value-primitive");
  expect(variableRow("missing").getByText("None")).toBeInTheDocument();
  expect(variableRow("found").getByText("Some(5)")).toBeInTheDocument();
  expect(variableRow("ages").getByText("size=1")).toBeInTheDocument();
  // Nothing under a value or in Static is read before it is opened.
  expect(invoke).toHaveBeenCalledTimes(2);

  fireEvent.click(variableRow("point").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("x")).toBeInTheDocument();
  fireEvent.click(variableRow("numbers").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("(25 of 2500)")).toBeInTheDocument();
  fireEvent.click(variableRow("[2400..2499]").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("[2499]")).toBeInTheDocument();
  expect(invoke).toHaveBeenLastCalledWith("debug_variables", {
    scriptId: SCRIPT_ID, generation: INITIAL_GENERATION, reference: 3, start: 2400, count: 100,
  });
});

test("evaluates Rust without reading Variables again, since nothing can have changed", async () => {
  invoke.mockImplementation(async (command) => {
    if (command === "debug_scopes") return [localsScope];
    if (command === "debug_evaluate") return { kind: "value", type: "i32", value: "42", variablesReference: 0 };
    return [{ name: "count", value: "1", type: "i32", variablesReference: 0 }];
  });
  render(pausedPanel(INITIAL_GENERATION, 10, "rust"));
  await variablesPanel().findByText("count");
  const evaluate = within(screen.getByRole("region", { name: "Evaluate" }));
  fireEvent.change(evaluate.getByPlaceholderText("Rust expression"), { target: { value: "count + 41" } });
  fireEvent.click(evaluate.getByRole("button", { name: "Evaluate" }));
  expect(await evaluate.findByText("42")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("debug_evaluate", {
    scriptId: SCRIPT_ID, generation: INITIAL_GENERATION, frameId: 10, expression: "count + 41", hover: false,
  });
  expect(invoke.mock.calls.filter(([command]) => command === "debug_scopes")).toHaveLength(1);
});

test("reloads Variables after an evaluation, which may have changed them", async () => {
  let value = "1";
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [localsScope];
    if (command === "debug_evaluate") {
      value = "2";
      return { kind: "message", message: "Done." };
    }
    if (args.reference === 1) return [
      { name: "count", value, type: "int", variablesReference: 0 },
      { name: "box", value: "{Box}", type: "Box", variablesReference: 2, namedVariables: 1 },
    ];
    if (args.reference === 2) return [{ name: "Items", value: "{List<int>}", type: "List<int>", variablesReference: 0 }];
    throw new Error(`Unexpected request ${command}`);
  });
  render(pausedPanel());
  await variablesPanel().findByText("count");
  expect(variableRow("count").getByText("1")).toBeInTheDocument();
  fireEvent.click(variableRow("box").getByRole("button", { name: "Expand" }));
  expect(await variablesPanel().findByText("Items")).toBeInTheDocument();

  fireEvent.change(screen.getByRole("textbox", { name: "Expression to evaluate" }), {
    target: { value: "count = 2" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Evaluate" }));
  expect(await screen.findByText("Done.")).toBeInTheDocument();

  // The tree is read again, so an expanded node can't outlive what it showed.
  expect(await variablesPanel().findByText("2")).toBeInTheDocument();
  expect(variableRow("count").getByText("2")).toBeInTheDocument();
  expect(variablesPanel().queryByText("Items")).not.toBeInTheDocument();
});

function exceptionPanel(props: Partial<Parameters<typeof DebugSidePanel>[0]> = {}) {
  return (
    <DebugSidePanel
      state="running"
      pausedLine={null}
      frames={[]}
      allFrames={[]}
      selectedFrameId={null}
      onSelectFrame={() => {}}
      {...props}
    />
  );
}

test.each<[DebugLanguage, string[]]>([
  ["csharp", ["Uncaught exceptions", "All exceptions"]],
  ["typescript", ["Uncaught exceptions", "All exceptions"]],
  ["rust", ["Panics"]],
])("offers the exceptions %s can pause on, off at first", (language, labels) => {
  render(exceptionPanel({ language }));
  const section = within(screen.getByRole("region", { name: "Exceptions" }));
  const boxes = section.getAllByRole("checkbox");
  expect(boxes.map((box) => box.closest("label")?.textContent)).toEqual(labels);
  for (const box of boxes) expect(box).not.toBeChecked();
});

test.each<[DebugLanguage, ExceptionFilter]>([
  ["csharp", "user-unhandled"],
  ["typescript", "uncaught"],
])("reports the %s exceptions chosen, and shows that All covers the uncaught ones", (language, filter) => {
  const onExceptionBreaks = vi.fn();
  const panel = (exceptionBreaks: ExceptionFilter[]) =>
    exceptionPanel({ language, exceptionBreaks, onExceptionBreaks });
  const view = render(panel([filter]));
  const uncaught = () => screen.getByRole("checkbox", { name: "Uncaught exceptions" });
  const all = () => screen.getByRole("checkbox", { name: "All exceptions" });

  fireEvent.click(all());
  expect(onExceptionBreaks).toHaveBeenLastCalledWith([filter, "all"]);
  view.rerender(panel(["all"]));
  expect(uncaught()).toBeChecked();
  expect(uncaught()).toBeDisabled();
  fireEvent.click(all());
  expect(onExceptionBreaks).toHaveBeenLastCalledWith([]);
});

test("a pause on an exception says what was thrown, until the script resumes", () => {
  const paused = {
    state: "paused" as const,
    pausedLine: 9,
    frames: [],
    pauseReason: "exception",
    exception: {
      id: "System.InvalidOperationException",
      description: "No order",
      details: "System.IO.IOException: disk full",
    },
  };
  const view = render(exceptionPanel(paused));
  const banner = screen.getByRole("alert");
  expect(banner).toHaveTextContent("System.InvalidOperationException");
  expect(banner).toHaveTextContent("No order");
  expect(banner).toHaveTextContent("System.IO.IOException: disk full");

  view.rerender(exceptionPanel({ ...paused, exception: undefined }));
  expect(screen.getByRole("alert")).toHaveTextContent("The debugger has no details of this exception.");
  view.rerender(exceptionPanel({ ...paused, pauseReason: "breakpoint", exception: undefined }));
  expect(screen.queryByRole("alert")).toBeNull();
  view.rerender(exceptionPanel({ ...paused, state: "running" }));
  expect(screen.queryByRole("alert")).toBeNull();
});

test.each<[DebugLanguage, number]>([
  ["csharp", 2],
  ["python", 2],
  ["typescript", 2],
  // Evaluating Rust can't have changed anything.
  ["rust", 1],
])("evaluates watches in the selected %s frame, and again if Evaluate may have changed them", async (language, times) => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [];
    return { kind: "dump", node: { kind: "primitive", v: `${args.expression}@${args.frameId}` } };
  });
  const panel = (frameId: number) => (
    <DebugSidePanel
      state="paused"
      pausedLine={9}
      frames={SCRIPT_FRAMES}
      allFrames={ALL_FRAMES}
      selectedFrameId={frameId}
      inspection={{ scriptId: SCRIPT_ID, generation: INITIAL_GENERATION }}
      language={language}
      watches={[{ id: 1, expression: "total" }]}
      onSelectFrame={vi.fn()}
    />
  );
  const view = render(panel(10));
  const watch = within(screen.getByRole("region", { name: "Watch" }));
  expect(await watch.findByText("total@10")).toBeInTheDocument();
  view.rerender(panel(11));
  expect(await watch.findByText("total@11")).toBeInTheDocument();

  const input = screen.getByRole("textbox", { name: "Expression to evaluate" });
  fireEvent.change(input, { target: { value: "change()" } });
  await act(async () => { fireEvent.submit(input.closest("form")!); });
  const evaluate = within(screen.getByRole("region", { name: "Evaluate" }));
  expect(await evaluate.findByText("change()@11")).toBeInTheDocument();
  await act(async () => {});
  expect(invoke.mock.calls.filter(([command, args]) =>
    command === "debug_evaluate" && args.expression === "total" && args.frameId === 11)).toHaveLength(times);
  expect(watch.getByText("total@11")).toBeInTheDocument();
});

test.each([
  ["another frame", { frameId: 11, generation: INITIAL_GENERATION }],
  ["a new pause", { frameId: 10, generation: INITIAL_GENERATION + 1 }],
])("an Evaluate that finishes after a switch to %s reloads Variables but runs no watch again", async (_, next) => {
  let finishSlow!: (value: unknown) => void;
  let count = "1";
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") return [localsScope];
    if (command === "debug_variables") return [{ name: "count", value: count, type: "int", variablesReference: 0 }];
    if (args.expression === "slow()") return new Promise((resolve) => { finishSlow = resolve; });
    return { kind: "dump", node: { kind: "primitive", v: `${args.expression}@${args.frameId}/${args.generation}` } };
  });
  const panel = ({ frameId, generation }: { frameId: number; generation: number }) => (
    <DebugSidePanel
      state="paused"
      pausedLine={9}
      frames={SCRIPT_FRAMES}
      allFrames={ALL_FRAMES}
      selectedFrameId={frameId}
      inspection={{ scriptId: SCRIPT_ID, generation }}
      watches={[{ id: 1, expression: "total" }]}
      onSelectFrame={vi.fn()}
    />
  );
  const view = render(panel({ frameId: 10, generation: INITIAL_GENERATION }));
  const watch = within(screen.getByRole("region", { name: "Watch" }));
  expect(await watch.findByText(`total@10/${INITIAL_GENERATION}`)).toBeInTheDocument();
  const input = screen.getByRole("textbox", { name: "Expression to evaluate" });
  fireEvent.change(input, { target: { value: "slow()" } });
  await act(async () => { fireEvent.submit(input.closest("form")!); });

  view.rerender(panel(next));
  expect(await watch.findByText(`total@${next.frameId}/${next.generation}`)).toBeInTheDocument();
  expect(await variablesPanel().findByText("1")).toBeInTheDocument();
  const watched = () => invoke.mock.calls.filter(([, args]) => args.expression === "total");
  expect(watched()).toHaveLength(2);

  // Variables may have been read before the evaluation changed them.
  count = "2";
  await act(async () => finishSlow({ kind: "message", message: "Done." }));
  expect(await variablesPanel().findByText("2")).toBeInTheDocument();
  expect(watched()).toHaveLength(2);
});

test("keeps the watch list on screen while the script runs, and reports changes to it", () => {
  const onWatches = vi.fn();
  render(exceptionPanel({ watches: [{ id: 1, expression: "total" }], onWatches }));
  const watch = within(screen.getByRole("region", { name: "Watch" }));
  expect(watch.getByText("total")).toBeInTheDocument();
  expect(watch.getByText("Available while paused.")).toBeInTheDocument();
  expect(invoke).not.toHaveBeenCalled();
  fireEvent.click(watch.getByRole("button", { name: "Remove watch total" }));
  expect(onWatches).toHaveBeenCalledWith([]);
});

test("shows a TypeScript script's values, with its top level folded in a function", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_scopes") {
      return [
        { name: "Local", expensive: false, namedVariables: 4, variablesReference: 1 },
        { name: "Top level", expensive: true, namedVariables: 1, variablesReference: 2 },
      ];
    }
    return ({
      1: [
        { name: "name", type: "string", value: '"a\\"b"', variablesReference: 0 },
        { name: "nothing", type: "null", value: "null", variablesReference: 0 },
        { name: "size", type: "accessor", value: "[Accessor]", variablesReference: 0 },
        { name: "scores", type: "Map", value: "Map(1)", variablesReference: 3, indexedVariables: 1 },
      ],
      2: [{ name: "rate", type: "number", value: "0.5", variablesReference: 0 }],
      3: [{ name: '["Ada"]', type: "number", value: "7", variablesReference: 0 }],
    } as Record<number, unknown>)[args.reference];
  });
  render(pausedPanel(INITIAL_GENERATION, 10, "typescript"));
  const variables = within(screen.getByRole("region", { name: "Variables" }));
  expect(await variables.findByText('"a\\"b"')).toHaveClass("value-string");
  expect(variables.getByText("None")).toHaveClass("value-null");
  expect(variables.getByText("[Accessor]")).toBeInTheDocument();
  expect(variables.queryByText("0.5")).toBeNull();

  const row = (text: string) => within(variables.getByText(text).closest("div,span,li,tr")!.parentElement!);
  for (const [folded, value] of [["Map(1)", "7"], ["Top level", "0.5"]]) {
    await act(async () => { fireEvent.click(row(folded).getByRole("button", { name: "Expand" })); });
    expect(await variables.findByText(value)).toBeInTheDocument();
  }
});
