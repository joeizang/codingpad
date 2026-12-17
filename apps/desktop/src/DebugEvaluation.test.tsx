import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { EvaluateBox } from "./DebugEvaluation";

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
  render(<EvaluateBox inspection={PAUSE} />);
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

test("shows a list from netcoredbg with its items", async () => {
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
  render(<EvaluateBox inspection={PAUSE} />);
  await evaluate("numbers");

  expect(await screen.findByText("41")).toBeInTheDocument();
  expect(screen.getByText("43")).toBeInTheDocument();
});

test.each([
  [{ kind: "error", message: "CS1061: no such member" }, "CS1061: no such member"],
  [
    { kind: "value", type: "System.FormatException", value: "{System.FormatException}",
      variablesReference: 3, exception: "Bad input." },
    "System.FormatException: Bad input.",
  ],
])("shows a failure as a message and stays usable (%#)", async (reply, message) => {
  invoke.mockResolvedValueOnce(reply).mockResolvedValue({ kind: "message", message: "Done." });
  render(<EvaluateBox inspection={PAUSE} />);
  await evaluate("broken");
  expect(screen.getByRole("alert")).toHaveTextContent(message);

  await evaluate("Console.Clear()");
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.getByRole("status")).toHaveTextContent("Done.");
});

test("shows a request the host refused", async () => {
  invoke.mockRejectedValue("The debugger has moved on.");
  render(<EvaluateBox inspection={PAUSE} />);
  await evaluate("x");
  expect(screen.getByRole("alert")).toHaveTextContent("The debugger has moved on.");
});

test.each([
  ["a later pause", { ...PAUSE, generation: 2 }],
  ["another frame", { ...PAUSE, frameId: 11 }],
])("discards a reply that arrives after %s", async (_, next) => {
  let reply!: (value: unknown) => void;
  invoke.mockImplementation(() => new Promise((resolve) => { reply = resolve; }));
  const view = render(<EvaluateBox inspection={PAUSE} />);
  await evaluate("x");
  expect(screen.getByRole("status")).toHaveTextContent("Evaluating…");

  view.rerender(<EvaluateBox inspection={next} />);
  await act(async () => reply({ kind: "dump", node: { kind: "primitive", v: "stale value" } }));

  expect(screen.queryByText("stale value")).not.toBeInTheDocument();
  expect(screen.getByText(/earlier pause or frame/)).toBeInTheDocument();
  // The expression is kept, ready to run against the new frame.
  expect(screen.getByRole("textbox")).toHaveValue("x");
  expect(screen.getByRole("button", { name: "Evaluate" })).toBeEnabled();
});

test("says why nothing can be evaluated while the script is running", () => {
  render(<EvaluateBox />);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "x" } });
  expect(screen.getByRole("button", { name: "Evaluate" })).toBeDisabled();
  expect(screen.getByText("Evaluate is available while paused.")).toBeInTheDocument();
});
