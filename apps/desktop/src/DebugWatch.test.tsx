import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import type { DebugLanguage } from "./debugExpression";
import { DebugWatch, type WatchExpression } from "./DebugWatch";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

type Request = { expression: string; generation: number; frameId: number; resolve: (v: unknown) => Promise<void> };
/** Every debug_evaluate sent, each answered by hand. */
let requests: Request[];

beforeEach(() => {
  requests = [];
  invoke.mockReset();
  invoke.mockImplementation((_command, args) =>
    new Promise((resolve) => {
      requests.push({ ...args, resolve: (value) => act(async () => resolve(value)) });
    }));
});

const PAUSE = { scriptId: "s", generation: 1, frameId: 10 };
const primitive = (v: number | string) => ({ kind: "dump", node: { kind: "primitive", v } });
const sent = () => requests.map(({ expression }) => expression);

function Watches({
  initial = [],
  inspection = PAUSE,
  evaluations = 0,
  language,
}: {
  initial?: string[];
  inspection?: typeof PAUSE | null;
  evaluations?: number;
  language?: DebugLanguage;
}) {
  const [watches, setWatches] = useState<WatchExpression[]>(() =>
    initial.map((expression, index) => ({ id: -1 - index, expression })));
  return (
    <DebugWatch
      watches={watches}
      onChange={setWatches}
      inspection={inspection ?? undefined}
      evaluations={evaluations}
      language={language}
    />
  );
}

/** Render, and let the first evaluation start. */
async function show(element: React.ReactElement) {
  const view = render(element);
  await act(async () => {});
  return {
    ...view,
    update: (next: React.ReactElement) => act(async () => view.rerender(next)),
  };
}

const addInput = () => screen.getByRole("textbox", { name: "Expression to watch" });
const rows = () => screen.queryAllByRole("listitem").filter((item) => item.matches(".watch-item"));
const expressions = () => rows().map((row) => row.querySelector(".watch-expression")?.textContent);

async function submit(input: HTMLElement, value: string) {
  fireEvent.change(input, { target: { value } });
  await act(async () => { fireEvent.submit(input.closest("form")!); });
}

async function edit(expression: string) {
  fireEvent.click(screen.getByRole("button", { name: `Edit watch ${expression}` }));
  return screen.getByRole("textbox", { name: `Edit watch ${expression}` });
}

test("shows a value that the debugger reads, such as one of TypeScript", async () => {
  await show(<Watches initial={["scores", "missing"]} language="typescript" />);
  await requests[0].resolve({
    kind: "value", type: "Map", value: "Map(1)", variablesReference: 4, indexedVariables: 1,
  });
  expect(invoke).toHaveBeenCalledWith("debug_variables", {
    scriptId: "s", generation: 1, reference: 4, start: 0, count: 1,
  });
  const failed = requests.find(({ expression }) => expression === "missing")!;
  await failed.resolve({ kind: "error", message: "ReferenceError: missing is not defined" });
  expect(within(rows()[1]).getByText("ReferenceError: missing is not defined")).toBeInTheDocument();
});

test("adds expressions, and ignores blank ones", async () => {
  await show(<Watches inspection={null} />);
  expect(screen.getByRole("button", { name: "Add watch" })).toBeDisabled();
  await submit(addInput(), "   ");
  expect(rows()).toHaveLength(0);

  await submit(addInput(), "  total + 1 ");
  expect(expressions()).toEqual(["total + 1"]);
  expect(addInput()).toHaveValue("");
  expect(addInput()).toHaveFocus();
  await submit(addInput(), "name");
  expect(expressions()).toEqual(["total + 1", "name"]);
});

test("edits in place: Enter saves, Escape cancels, and a blank edit changes nothing", async () => {
  await show(<Watches initial={["a", "b"]} inspection={null} />);
  let input = await edit("a");
  expect(input).toHaveFocus();
  expect(input).toHaveValue("a");

  const outside = vi.fn();
  window.addEventListener("keydown", outside);
  fireEvent.change(input, { target: { value: "dropped" } });
  fireEvent.keyDown(input, { key: "Escape" });
  window.removeEventListener("keydown", outside);
  expect(outside).not.toHaveBeenCalled();
  expect(expressions()).toEqual(["a", "b"]);
  expect(screen.getByRole("button", { name: "Edit watch a" })).toHaveFocus();

  input = await edit("a");
  await submit(input, "  ");
  expect(input).toBeInTheDocument();
  await submit(input, " a * 2 ");
  expect(expressions()).toEqual(["a * 2", "b"]);
  expect(screen.getByRole("button", { name: "Edit watch a * 2" })).toHaveFocus();
});

test("edits one watch at a time, naming it in the input's label", async () => {
  await show(<Watches initial={["a", "b"]} inspection={null} />);
  fireEvent.change(await edit("a"), { target: { value: "dropped" } });
  const input = await edit("b");
  expect(input).toHaveFocus();
  expect(screen.getAllByRole("textbox", { name: /^Edit watch/ })).toEqual([input]);
  // Opening another editor cancels the first.
  expect(rows()[0]).toHaveTextContent("a");
  expect(await edit("a")).toHaveValue("a");
});

test("removes one or all, keeping keyboard focus in the section", async () => {
  await show(<Watches initial={["a", "b", "c"]} inspection={null} />);
  fireEvent.click(screen.getByRole("button", { name: "Remove watch b" }));
  expect(expressions()).toEqual(["a", "c"]);
  expect(screen.getByRole("button", { name: "Remove watch c" })).toHaveFocus();
  fireEvent.click(screen.getByRole("button", { name: "Remove watch c" }));
  expect(screen.getByRole("button", { name: "Remove watch a" })).toHaveFocus();

  fireEvent.click(screen.getByRole("button", { name: "Clear all watches" }));
  expect(rows()).toHaveLength(0);
  expect(addInput()).toHaveFocus();
  expect(screen.queryByRole("button", { name: "Clear all watches" })).toBeNull();
});

test("evaluates one watch at a time, in order", async () => {
  await show(<Watches initial={["a", "b", "c"]} />);
  expect(sent()).toEqual(["a"]);
  expect(invoke).toHaveBeenLastCalledWith("debug_evaluate", { ...PAUSE, expression: "a", hover: false });
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
  expect(sent()).toEqual(["a"]);

  await requests[0].resolve(primitive(1));
  expect(within(rows()[0]).getByText("1")).toBeInTheDocument();
  expect(within(rows()[1]).getByText("Evaluating…")).toBeInTheDocument();
  expect(sent()).toEqual(["a", "b"]);
  await requests[1].resolve(primitive(2));
  expect(sent()).toEqual(["a", "b", "c"]);
  await requests[2].resolve(primitive(3));
  expect(rows().map((row) => row.querySelector(".value-primitive")?.textContent)).toEqual(["1", "2", "3"]);
  expect(sent()).toHaveLength(3);
});

test("shows a failure under its own watch and goes on to the next", async () => {
  invoke
    .mockResolvedValueOnce({ kind: "error", message: "CS0103: The name 'nope' does not exist" })
    .mockRejectedValueOnce("Adapter gone.")
    .mockResolvedValueOnce({ kind: "message", message: "(no value)" })
    .mockResolvedValueOnce(primitive(7));
  await show(<Watches initial={["nope", "gone", "Run()", "ok"]} />);
  expect(await within(rows()[3]).findByText("7")).toBeInTheDocument();
  expect(within(rows()[0]).getByRole("alert")).toHaveTextContent("CS0103");
  expect(within(rows()[1]).getByRole("alert")).toHaveTextContent("Adapter gone.");
  expect(within(rows()[2]).getByText("(no value)")).toBeInTheDocument();
});

test.each([
  ["a new pause", { ...PAUSE, generation: 2 }],
  ["another frame", { ...PAUSE, frameId: 11 }],
])("evaluates everything again at %s, without showing the old values", async (_, inspection) => {
  const view = await show(<Watches initial={["a", "b"]} />);
  await requests[0].resolve(primitive("old a"));
  await requests[1].resolve(primitive("old b"));

  await view.update(<Watches inspection={inspection} />);
  expect(screen.queryByText(/old/)).toBeNull();
  expect(requests[2]).toMatchObject({ ...inspection, expression: "a" });
  await requests[2].resolve(primitive("new a"));
  await requests[3].resolve(primitive("new b"));
  expect(requests[3]).toMatchObject({ ...inspection, expression: "b" });
  expect(screen.getByText("new a")).toBeInTheDocument();
  expect(screen.getByText("new b")).toBeInTheDocument();
  expect(requests).toHaveLength(4);
});

test("evaluates again after Evaluate, keeping each value until its new one arrives", async () => {
  const view = await show(<Watches initial={["a", "b"]} />);
  await requests[0].resolve(primitive("old a"));
  await requests[1].resolve(primitive("old b"));

  await view.update(<Watches evaluations={1} />);
  expect(sent()).toEqual(["a", "b", "a"]);
  expect(screen.getByText("old a")).toBeInTheDocument();
  await requests[2].resolve(primitive("new a"));
  expect(screen.queryByText("old a")).toBeNull();
  expect(screen.getByText("new a")).toBeInTheDocument();
  expect(screen.getByText("old b")).toBeInTheDocument();
  await requests[3].resolve(primitive("new b"));
  expect(screen.getByText("new b")).toBeInTheDocument();
  expect(screen.queryByText("Evaluating…")).toBeNull();
});

test("a reply from before Evaluate finished is not shown", async () => {
  const view = await show(<Watches initial={["a"]} />);
  await view.update(<Watches evaluations={1} />);
  await requests[0].resolve(primitive("stale"));
  expect(screen.queryByText("stale")).toBeNull();
  expect(sent()).toEqual(["a", "a"]);
  await requests[1].resolve(primitive("fresh"));
  expect(screen.getByText("fresh")).toBeInTheDocument();
});

test("adding or editing a watch while paused evaluates only that one", async () => {
  await show(<Watches initial={["a", "b"]} />);
  await requests[0].resolve(primitive(1));
  await requests[1].resolve(primitive(2));

  await submit(addInput(), "c");
  expect(sent()).toEqual(["a", "b", "c"]);
  expect(screen.getByText("1")).toBeInTheDocument();
  expect(screen.getByText("2")).toBeInTheDocument();
  await requests[2].resolve(primitive(3));

  await submit(await edit("a"), "a2");
  expect(sent()).toEqual(["a", "b", "c", "a2"]);
  expect(within(rows()[0]).getByText("Evaluating…")).toBeInTheDocument();
  await requests[3].resolve(primitive(4));
  expect(rows().map((row) => row.querySelector(".value-primitive")?.textContent)).toEqual(["4", "2", "3"]);

  // Saving it unchanged runs nothing.
  await submit(await edit("a2"), "a2");
  fireEvent.click(screen.getByRole("button", { name: "Remove watch b" }));
  await act(async () => {});
  expect(sent()).toHaveLength(4);
});

test("a watch added during a pass waits its turn and doesn't restart it", async () => {
  await show(<Watches initial={["a", "b"]} />);
  await submit(addInput(), "c");
  expect(sent()).toEqual(["a"]);
  await requests[0].resolve(primitive(1));
  await requests[1].resolve(primitive(2));
  await requests[2].resolve(primitive(3));
  expect(sent()).toEqual(["a", "b", "c"]);
  expect(screen.getByText("1")).toBeInTheDocument();
});

test("resuming cancels what is left and discards a late reply", async () => {
  const view = await show(<Watches initial={["a", "b"]} />);
  await view.update(<Watches inspection={null} />);
  expect(expressions()).toEqual(["a", "b"]);
  expect(screen.getAllByText("Available while paused.")).toHaveLength(2);

  await requests[0].resolve(primitive("stale"));
  expect(screen.queryByText("stale")).toBeNull();
  expect(sent()).toEqual(["a"]);

  await view.update(<Watches inspection={{ ...PAUSE, generation: 2 }} />);
  expect(screen.queryByText("stale")).toBeNull();
  expect(requests[1]).toMatchObject({ expression: "a", generation: 2 });
});

test("switching frames discards the reply in flight, and never has two evaluations at once", async () => {
  const view = await show(<Watches initial={["a", "b"]} />);
  await view.update(<Watches inspection={{ ...PAUSE, frameId: 11 }} />);
  await view.update(<Watches inspection={{ ...PAUSE, frameId: 12 }} />);
  expect(requests).toHaveLength(1);

  await requests[0].resolve(primitive("stale"));
  expect(screen.queryByText("stale")).toBeNull();
  // Frame 11 was left before its turn came.
  expect(requests.slice(1)).toMatchObject([{ expression: "a", frameId: 12 }]);
});

test("removing or editing the watch in flight moves on", async () => {
  await show(<Watches initial={["a", "b", "c"]} />);
  fireEvent.click(screen.getByRole("button", { name: "Remove watch a" }));
  await requests[0].resolve(primitive("removed"));
  expect(sent()).toEqual(["a", "b"]);
  await submit(await edit("b"), "b2");
  await requests[1].resolve(primitive("edited"));
  expect(sent()).toEqual(["a", "b", "b2"]);
  expect(screen.queryByText(/removed|edited/)).toBeNull();
});

test("editing an earlier watch lets the one in flight finish, and keeps its value", async () => {
  await show(<Watches initial={["a", "b", "c"]} />);
  await requests[0].resolve(primitive(1));
  await submit(await edit("a"), "a2");
  expect(sent()).toEqual(["a", "b"]);

  await requests[1].resolve(primitive(2));
  expect(within(rows()[1]).getByText("2")).toBeInTheDocument();
  expect(sent()).toEqual(["a", "b", "a2"]);
  await requests[2].resolve(primitive(3));
  await requests[3].resolve(primitive(4));
  expect(sent()).toEqual(["a", "b", "a2", "c"]);
  expect(rows().map((row) => row.querySelector(".value-primitive")?.textContent)).toEqual(["3", "2", "4"]);
});

test("closing the panel cancels the rest", async () => {
  const view = await show(<Watches initial={["a", "b"]} />);
  view.unmount();
  await requests[0].resolve(primitive(1));
  expect(sent()).toEqual(["a"]);
});

test("expands dumps through the evaluation, and values through the debugger's variables", async () => {
  invoke.mockImplementation(async (command, args) => {
    if (command === "debug_evaluate_expand") return primitive(99);
    if (command === "debug_variables") {
      return [{ name: "[0]", value: "41", type: "u32", variablesReference: 0 }];
    }
    return args.expression === "person"
      ? { kind: "dump", node: { kind: "object", type: "Person", fields: [
          { name: "address", value: { kind: "lazy", preview: "Address", handle: "1:h1" } },
        ] } }
      : { kind: "value", type: "Vec<u32>", value: "size=1", variablesReference: 5, indexedVariables: 1 };
  });
  await show(<Watches initial={["person", "numbers"]} language="rust" />);
  expect(await within(rows()[1]).findByText("41")).toBeInTheDocument();

  fireEvent.click(within(rows()[0]).getByRole("button", { name: "Expand" }));
  await waitFor(() => expect(within(rows()[0]).getByText("99")).toBeInTheDocument());
  expect(invoke).toHaveBeenLastCalledWith("debug_evaluate_expand", {
    ...PAUSE, handle: "1:h1", cursor: null, limit: 100,
  });
});
