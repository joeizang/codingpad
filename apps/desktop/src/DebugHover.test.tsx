import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type * as monaco from "monaco-editor/editor/editor.api.js";
import type { DebugLanguage } from "./debugExpression";
import { createDebugLookup, DebugHover } from "./DebugHover";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("monaco-editor/editor/editor.api.js", () => ({
  editor: { MouseTargetType: { CONTENT_TEXT: 6 } },
}));

const PAUSE = { scriptId: "s", generation: 1, frameId: 10 };
const SOURCE = "var total = people.Count + extra;";

beforeEach(() => {
  invoke.mockReset();
  vi.useFakeTimers();
});
afterEach(() => vi.useRealTimers());

function mount(source = SOURCE, language?: DebugLanguage) {
  const handlers: Record<string, (event?: unknown) => void> = {};
  const on = (name: string) => (handler: (event?: unknown) => void) => {
    handlers[name] = handler;
    return { dispose: () => delete handlers[name] };
  };
  const editor = {
    getModel: () => ({
      getValue: () => source,
      getOffsetAt: (position: { column: number }) => position.column - 1,
    }),
    onMouseMove: on("move"),
    onMouseLeave: on("leave"),
    onMouseDown: on("down"),
    onDidScrollChange: on("scroll"),
    onDidChangeModelContent: on("edit"),
  } as unknown as monaco.editor.IStandaloneCodeEditor;
  const view = render(
    <DebugHover editor={{ current: editor }} language={language} inspection={PAUSE} lookup={createDebugLookup(PAUSE)} />,
  );
  return {
    ...view,
    handlers,
    point: (word: string) =>
      act(() => handlers.move({
        target: { type: 6, position: { lineNumber: 1, column: source.indexOf(word) + 1 } },
        event: { posx: 40, posy: 40 },
      })),
  };
}

const wait = (milliseconds = 300) => act(() => vi.advanceTimersByTimeAsync(milliseconds));
const value = (text: string) => ({ kind: "value", type: "int", value: text, variablesReference: 0 });

test("resting on a name shows its value until Escape", async () => {
  invoke.mockResolvedValue(value("3"));
  const { point } = mount();

  // A member is never looked up, not even as a local of the same name.
  point("Count");
  await wait();
  expect(invoke).not.toHaveBeenCalled();
  point("people");
  await wait();

  expect(invoke).toHaveBeenCalledWith("debug_evaluate", {
    ...PAUSE, expression: "people", hover: true,
  });
  expect(screen.getByRole("tooltip")).toHaveTextContent("people3");
  fireEvent.keyDown(window, { key: "Escape" });
  expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
});

test("a Python script's names are read by Python's rules", async () => {
  invoke.mockResolvedValue({ kind: "value", type: "str", value: '"Ada"', variablesReference: 0 });
  const { point } = mount('print(f"hello {name}")  # greeting', "python");

  for (const word of ["print", "hello", "greeting"]) {
    point(word);
    await wait();
  }
  expect(invoke).not.toHaveBeenCalled();
  point("name");
  await wait();
  expect(screen.getByRole("tooltip")).toHaveTextContent('name"Ada"');
});

test("reads Rust source by the rules of Rust", async () => {
  invoke.mockResolvedValue({ kind: "value", type: "&str", value: '"Ada"', variablesReference: 0 });
  // In C#, the lifetime would start a character that runs to the end of the line.
  const { point } = mount("let name: &'static str = person.title; name", "rust");
  for (const word of ["static", "title", "let"]) {
    point(word);
    await wait();
  }
  expect(invoke).not.toHaveBeenCalled();
  point("person");
  await wait();
  expect(invoke).toHaveBeenCalledWith("debug_evaluate", {
    ...PAUSE, expression: "person", hover: true,
  });
  expect(screen.getByRole("tooltip")).toHaveTextContent('person"Ada"');
});

test("a TypeScript script's names are read by its own rules", async () => {
  invoke.mockResolvedValue({ kind: "value", type: "string", value: '"Ada"', variablesReference: 0 });
  const { point } = mount("const text = `hello ${$name}` + /quoted/.source; // greeting", "typescript");
  for (const word of ["const", "hello", "quoted", "source", "greeting"]) {
    point(word);
    await wait();
  }
  expect(invoke).not.toHaveBeenCalled();
  // The other `$` is the template's.
  point("${");
  await wait();
  expect(invoke).not.toHaveBeenCalled();
  point("name");
  await wait();
  expect(invoke).toHaveBeenCalledWith("debug_evaluate", { ...PAUSE, expression: "$name", hover: true });
  expect(screen.getByRole("tooltip")).toHaveTextContent('$name"Ada"');
});

test("the pointer can move into the popover, and leaving closes it", async () => {
  invoke.mockResolvedValue(value("3"));
  const { point, handlers } = mount();
  point("people");
  await wait();

  act(() => handlers.leave());
  fireEvent.mouseEnter(screen.getByRole("tooltip"));
  await wait(1000);
  expect(screen.getByRole("tooltip")).toBeInTheDocument();
  fireEvent.mouseLeave(screen.getByRole("tooltip"));
  await wait();
  expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
});

test.each([
  ["straight", false],
  ["across blank space", true],
])("moving %s from one name to another shows the second value", async (_, leaves) => {
  invoke.mockImplementation(async (_command, args) => value(args.expression === "people" ? "3" : "5"));
  const { point, handlers } = mount();
  point("people");
  await wait();
  expect(screen.getByRole("tooltip")).toHaveTextContent("people3");

  if (leaves) {
    act(() => handlers.leave());
    await wait(100);
  }
  point("extra");
  await wait(1000);
  expect(screen.getByRole("tooltip")).toHaveTextContent("extra5");
});

test("a reply for a name the pointer has left is discarded", async () => {
  let reply!: (result: unknown) => void;
  invoke.mockImplementationOnce(() => new Promise((resolve) => { reply = resolve; }));
  invoke.mockResolvedValue(value("5"));
  const { point } = mount();

  point("people");
  await wait();
  point("extra");
  await act(async () => reply(value("stale")));
  expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  await wait();
  expect(screen.getByRole("tooltip")).toHaveTextContent("extra5");
});

test("a name that is not a local shows nothing", async () => {
  invoke.mockResolvedValue(null);
  const { point } = mount();
  point("total");
  await wait();
  expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
});

test("a failed lookup says why", async () => {
  invoke.mockRejectedValue("The debugger has moved on.");
  const { point } = mount();
  point("total");
  await wait();
  expect(screen.getByRole("alert")).toHaveTextContent("The debugger has moved on.");
});

test("a new pause removes the popover and its listeners", async () => {
  invoke.mockResolvedValue(value("3"));
  const view = mount();
  view.point("people");
  await wait();

  view.unmount();
  expect(Object.keys(view.handlers)).toEqual([]);
});
