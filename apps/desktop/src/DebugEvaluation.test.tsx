import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { EvaluateBox } from "./DebugEvaluation";
import type { DebugLanguage } from "./debugExpression";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

beforeEach(() => {
  invoke.mockReset();
});

const PAUSE = { scriptId: "s", generation: 1, frameId: 10 };

async function evaluate(expression: string) {
  const input = screen.getByRole("textbox", { name: "Expression to evaluate" });
  fireEvent.change(input, { target: { value: expression } });
  await act(async () => {
    fireEvent.submit(input.closest("form") as HTMLFormElement);
  });
}

test("shows a Roslyn result as a dump and pages it through the same pause", async () => {
  const row = (v: number) => [{ kind: "primitive", v }];
  invoke.mockImplementation(async (command) =>
    command === "debug_evaluate"
      ? {
          kind: "dump",
          node: { kind: "object", type: "Holder", fields: [
            { name: "lazyMember", value: { kind: "lazy", preview: "evaluate on expand", handle: "1:h1" } },
            { name: "first", value: row(7)[0] },
          ] },
        }
      : { kind: "dump", node: { kind: "primitive", v: 99 } },
  );
  render(<EvaluateBox language="csharp" inspection={PAUSE} />);
  await evaluate("  people.Count(p => p.Age > 30)  ");

  expect(invoke).toHaveBeenCalledWith("debug_evaluate", {
    ...PAUSE, expression: "people.Count(p => p.Age > 30)", hover: false,
  });
  expect(screen.getByText("7")).toBeInTheDocument();
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Expand" }));
  });
  expect(invoke).toHaveBeenLastCalledWith("debug_evaluate_expand", {
    ...PAUSE, handle: "1:h1", cursor: null, limit: 100,
  });
  expect(screen.getByText("99")).toBeInTheDocument();
});

test("shows a list value with its items", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_evaluate") {
      return {
        kind: "value", type: "System.Collections.Generic.List<int>",
        value: "{System.Collections.Generic.List<int>}", variablesReference: 1,
      };
    }
    return args.reference === 1
      ? [
          { name: "_items", value: "{int[4]}", type: "int[]", variablesReference: 2 },
          { name: "_size", value: "2", type: "int", variablesReference: 0 },
        ]
      : [
          { name: "[0]", value: "41", type: "int", variablesReference: 0 },
          { name: "[1]", value: "43", type: "int", variablesReference: 0 },
        ];
  });
  render(<EvaluateBox language="csharp" inspection={PAUSE} />);
  await evaluate("numbers");

  expect(await screen.findByText("41")).toBeInTheDocument();
  expect(screen.getByText("43")).toBeInTheDocument();
});

test.each<[DebugLanguage, string]>([
  ["csharp", "C# expression"],
  ["python", "Python expression"],
  ["typescript", "TypeScript expression"],
])("asks for an expression in the script's language: %s", (language, placeholder) => {
  render(<EvaluateBox language={language} inspection={PAUSE} />);
  expect(screen.getByPlaceholderText(placeholder)).toBeInTheDocument();
});

test.each(["list", "dict"])("shows a Python %s with its items", async (type) => {
  invoke.mockImplementation(async (command) =>
    command === "debug_evaluate"
      ? { kind: "value", type, value: `${type} (2 items)`, variablesReference: 7, indexedVariables: 2 }
      : [
          { name: "a", value: '"one"', type: "str", variablesReference: 0 },
          { name: "b", value: "None", type: "NoneType", variablesReference: 0 },
        ],
  );
  render(<EvaluateBox language="python" inspection={PAUSE} />);
  await evaluate("names");

  expect(await screen.findByText('"one"')).toHaveClass("value-string");
  expect(screen.getByText("None")).toHaveClass("value-null");
  expect(invoke).toHaveBeenLastCalledWith("debug_variables", {
    scriptId: "s", generation: 1, reference: 7, start: 0, count: 2,
  });
});

test("leaves a Python object folded until it is asked for", async () => {
  invoke.mockResolvedValue({
    kind: "value", type: "Person", value: "Person (2 fields)", variablesReference: 7, namedVariables: 2,
  });
  render(<EvaluateBox language="python" inspection={PAUSE} />);
  await evaluate("person");

  expect(await screen.findByText("Person (2 fields)")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledTimes(1);
});

test.each(["Array", "Uint8Array", "Map", "Set"])("shows a TypeScript %s with its items", async (type) => {
  invoke.mockImplementation(async (command) =>
    command === "debug_evaluate"
      ? { kind: "value", type, value: `${type}(1)`, variablesReference: 7, indexedVariables: 1 }
      : [{ name: "[0]", value: "41", type: "number", variablesReference: 0 }],
  );
  render(<EvaluateBox language="typescript" inspection={PAUSE} />);
  await evaluate("items");
  expect(await screen.findByText("41")).toBeInTheDocument();
});

// Reading the members of a C# object runs its getters. These are names that other
// languages have for collections, and ones that end or start like them.
test.each(["MyArray", "Array", "Map", "Set", "Buffer", "Uint8Array", "Vec<int>", "list"])(
  "leaves an object of a C# script's own type %s folded",
  async (type) => {
    invoke.mockResolvedValue({ kind: "value", type, value: `{${type}}`, variablesReference: 7 });
    render(<EvaluateBox language="csharp" inspection={PAUSE} />);
    await evaluate("items");
    expect(await screen.findByRole("button", { name: "Expand" })).toBeInTheDocument();
    expect(invoke).toHaveBeenCalledTimes(1);
  },
);

test.each(["MyArray", "MapOfThings", "Point"])("leaves a TypeScript %s folded", async (type) => {
  invoke.mockResolvedValue({ kind: "value", type, value: type, variablesReference: 7 });
  render(<EvaluateBox language="typescript" inspection={PAUSE} />);
  await evaluate("items");
  expect(await screen.findByRole("button", { name: "Expand" })).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledTimes(1);
});

test("evaluates Rust, showing a collection's items at once and a struct on request", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command !== "debug_evaluate") {
      return args.reference === 1
        ? [
            { name: "[0]", value: "41", type: "u32", variablesReference: 0 },
            { name: "[1]", value: "43", type: "u32", variablesReference: 0 },
          ]
        : [{ name: "x", value: "7", type: "i32", variablesReference: 0 }];
    }
    switch (args.expression) {
      case "numbers":
        return { kind: "value", type: "Vec<u32>", value: "size=2", variablesReference: 1, indexedVariables: 2 };
      case "point":
        return { kind: "value", type: "Point", value: "{x:7}", variablesReference: 2, namedVariables: 1 };
      case "name":
        return { kind: "value", type: "String", value: '"Ada\\n"', variablesReference: 0 };
      default:
        return { kind: "error", message: "no local named `nope` in this frame" };
    }
  });
  render(<EvaluateBox inspection={PAUSE} language="rust" />);
  expect(screen.getByPlaceholderText("Rust expression")).toBeInTheDocument();

  await evaluate("numbers");
  expect(await screen.findByText("41")).toBeInTheDocument();
  expect(invoke).toHaveBeenLastCalledWith("debug_variables", {
    scriptId: "s", generation: 1, reference: 1, start: 0, count: 2,
  });

  await evaluate("point");
  expect(screen.queryByText("7")).not.toBeInTheDocument();
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Expand" })); });
  expect(screen.getByText("7")).toBeInTheDocument();

  await evaluate("name");
  expect(screen.getByText('"Ada\\n"')).toHaveClass("value-string");

  await evaluate("nope");
  expect(screen.getByRole("alert")).toHaveTextContent("no local named `nope`");
});

test.each(["CS1061: no such member", "NotImplementedException: Not yet."])(
  "shows a failure as a message and stays usable (%s)",
  async (message) => {
    invoke
      .mockResolvedValueOnce({ kind: "error", message })
      .mockResolvedValue({ kind: "message", message: "(no value)" });
    render(<EvaluateBox language="csharp" inspection={PAUSE} />);
    await evaluate("broken");
    expect(screen.getByRole("alert")).toHaveTextContent(message);

    await evaluate("Console.Clear()");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("(no value)");
  },
);

test("shows a request the host refused", async () => {
  invoke.mockRejectedValue("The debugger has moved on.");
  render(<EvaluateBox language="csharp" inspection={PAUSE} />);
  await evaluate("x");
  expect(screen.getByRole("alert")).toHaveTextContent("The debugger has moved on.");
});

test.each([
  ["a later pause", { ...PAUSE, generation: 2 }],
  ["another frame", { ...PAUSE, frameId: 11 }],
])("discards a reply that arrives after %s", async (_, next) => {
  let reply!: (value: unknown) => void;
  invoke.mockImplementation(() => new Promise((resolve) => { reply = resolve; }));
  const view = render(<EvaluateBox language="csharp" inspection={PAUSE} />);
  await evaluate("x");
  expect(screen.getByRole("status")).toHaveTextContent("Evaluating…");

  view.rerender(<EvaluateBox language="csharp" inspection={next} />);
  await act(async () => reply({ kind: "dump", node: { kind: "primitive", v: "stale value" } }));

  expect(screen.queryByText("stale value")).not.toBeInTheDocument();
  expect(screen.getByText(/earlier pause or frame/)).toBeInTheDocument();
  // The expression is kept, ready to run against the new frame.
  expect(screen.getByRole("textbox")).toHaveValue("x");
  expect(screen.getByRole("button", { name: "Evaluate" })).toBeEnabled();
});

test("says why nothing can be evaluated while the script is running", () => {
  render(<EvaluateBox language="csharp" />);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "x" } });
  expect(screen.getByRole("button", { name: "Evaluate" })).toBeDisabled();
  expect(screen.getByText("Evaluate is available while paused.")).toBeInTheDocument();
});

test("reports an evaluation only to the pause and frame it was asked in", async () => {
  const finish: ((value: unknown) => void)[] = [];
  invoke.mockImplementation(() => new Promise((resolve) => { finish.push(resolve); }));
  const onEvaluated = vi.fn();
  const box = (inspection: typeof PAUSE) => <EvaluateBox inspection={inspection} onEvaluated={onEvaluated} />;
  const done = (index: number) => act(async () => finish[index]({ kind: "message", message: "Done." }));

  const view = render(box(PAUSE));
  await evaluate("first()");
  view.rerender(box({ ...PAUSE, frameId: 11 }));
  await done(0);
  expect(onEvaluated).not.toHaveBeenCalled();

  await evaluate("second()");
  view.rerender(box({ ...PAUSE, frameId: 11, generation: 2 }));
  await done(1);
  expect(onEvaluated).not.toHaveBeenCalled();

  await evaluate("third()");
  await done(2);
  expect(onEvaluated).toHaveBeenCalledTimes(1);
});
