import { expect, test } from "vitest";
import { formatResultsText } from "./resultsText";
import type { DumpNode, Output } from "./protocol";

test("formats stream output, structured dumps, live updates, tables, and errors", () => {
  const output: Output[] = [
    { id: 0, kind: "stream", stream: "stdout", text: "Hello!\n" },
    {
      id: 1,
      kind: "dump",
      node: {
        kind: "object",
        type: "dict",
        fields: [
          { name: "name", value: { kind: "string", v: "Ada" } },
          {
            name: "scores",
            value: {
              kind: "list",
              type: "list",
              items: [
                { kind: "primitive", v: 10 },
                { kind: "primitive", v: true },
                { kind: "null" },
              ],
              truncated: false,
            },
          },
        ],
        truncated: false,
      },
    },
    {
      id: 2,
      kind: "dump",
      node: {
        id: "live-wrap",
        kind: "live",
        node: { id: "live-inner", kind: "primitive", v: 1 },
      },
    },
    {
      id: 3,
      kind: "dump",
      node: {
        kind: "table",
        type: "query",
        columns: [{ name: "month" }, { name: "revenue" }],
        rows: [
          [{ kind: "string", v: "Jan" }, { kind: "primitive", v: 3200 }],
          [{ kind: "string", v: "Feb" }, { kind: "primitive", v: 3800 }],
        ],
        total: 6,
        next: "2",
      },
    },
  ];
  const updates: Record<string, DumpNode> = {
    "live-inner": { id: "live-inner-2", kind: "primitive", v: 99 },
  };

  expect(formatResultsText(output, updates, "Top-level error")).toBe(
    [
      "Top-level error",
      "Hello!",
      'dict (2)\n  name: "Ada"\n  scores: list (3)\n    0: 10\n    1: True\n    2: None',
      "99",
      "month\trevenue\nJan\t3200\nFeb\t3800\n(2 of 6 rows shown)",
    ].join("\n\n"),
  );
});

test("formats error dumps with causes and traceback frames", () => {
  const output: Output[] = [
    {
      id: 0,
      kind: "dump",
      node: {
        kind: "error",
        type: "ZeroDivisionError",
        message: "division by zero",
        causes: [{ type: "ValueError", message: "bad denominator" }],
        traceback: [
          {
            file: "scratch.py",
            line: 4,
            column: 1,
            function: "<module>",
            text: "1 / 0",
            script: true,
          },
        ],
      },
    },
  ];
  expect(formatResultsText(output, {})).toBe(
    [
      "ZeroDivisionError: division by zero",
      "Caused by ValueError: bad denominator",
      "  line 4 in <module>",
      "    1 / 0",
    ].join("\n"),
  );
});
