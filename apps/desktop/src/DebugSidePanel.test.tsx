import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { DebugSidePanel } from "./DebugSidePanel";
import type { DebugStackFrame } from "./protocol";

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
