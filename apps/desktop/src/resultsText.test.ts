import { expect, test } from "vitest";
import {
  formatResultsText,
  hasCopyableResults,
  type LoadedTableState,
} from "./resultsText";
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
      "month\trevenue\nJan\t3200\nFeb\t3800\n… 4 more rows not loaded",
    ].join("\n\n"),
  );
});

test("copied text says which output came from the Evaluate box", () => {
  const output: Output[] = [
    { id: 0, kind: "stream", stream: "stdout", text: "script\n" },
    { id: 1, kind: "stream", stream: "stdout", text: "box\n", origin: "evaluate" },
    { id: 2, kind: "dump", node: { kind: "primitive", v: 1 }, origin: "evaluate" },
  ];
  expect(formatResultsText(output, {})).toBe("script\n\nEvaluate: box\n\nEvaluate: 1");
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

test("encodes table headers and cells consistently as RFC-4180 TSV", () => {
  const output: Output[] = [
    {
      id: 0,
      kind: "dump",
      node: {
        kind: "table",
        type: "list",
        columns: [{ name: "col\t1" }, { name: 'notes "raw"\nline' }],
        rows: [
          [
            { kind: "string", v: 'a\tb\nc "quoted"' },
            {
              kind: "error",
              type: "ValueError",
              message: "bad\tcell\nrow",
              traceback: [],
            },
          ],
          [
            { kind: "string", v: "plain" },
            { kind: "string", v: "cr\rhere" },
          ],
        ],
        total: 2,
        next: null,
      },
    },
  ];

  expect(formatResultsText(output, {})).toBe(
    [
      '"col\t1"\t"notes ""raw""\nline"',
      '"a\tb\nc ""quoted"""\t"ValueError: bad\tcell\nrow"',
      'plain\t"cr\rhere"',
    ].join("\n"),
  );
});

test("includes scrolled table pages in order and notes unloaded rows", () => {
  const table: DumpNode = {
    kind: "table",
    type: "query",
    handle: "tbl-1",
    columns: [{ name: "id" }],
    rows: [[{ kind: "primitive", v: 0 }], [{ kind: "primitive", v: 1 }]],
    total: 5,
    next: "2",
  };
  const output: Output[] = [{ id: 0, kind: "dump", node: table }];

  // Partially loaded (initial page + page at offset 2, 1 row still unloaded)
  const partialPages: Record<string, LoadedTableState> = {
    "tbl-1": {
      pages: {
        2: [[{ kind: "primitive", v: 2 }], [{ kind: "primitive", v: 3 }]],
      },
      total: 5,
      totalKnown: true,
    },
  };
  expect(formatResultsText(output, {}, undefined, partialPages)).toBe(
    "id\n0\n1\n2\n3\n… 1 more row not loaded",
  );

  // Fully loaded (all 5 rows present -> no truncation footer)
  const fullPages: Record<string, LoadedTableState> = {
    "tbl-1": {
      pages: {
        2: [
          [{ kind: "primitive", v: 2 }],
          [{ kind: "primitive", v: 3 }],
          [{ kind: "primitive", v: 4 }],
        ],
      },
      total: 5,
      totalKnown: true,
    },
  };
  expect(formatResultsText(output, {}, undefined, fullPages)).toBe(
    "id\n0\n1\n2\n3\n4",
  );

  // Non-contiguous loaded pages report the unloaded gap and keep row order
  const gappedPages: Record<string, LoadedTableState> = {
    "tbl-1": {
      pages: {
        4: [[{ kind: "primitive", v: 4 }]],
      },
      total: 5,
      totalKnown: true,
    },
  };
  expect(formatResultsText(output, {}, undefined, gappedPages)).toBe(
    "id\n0\n1\n… 2 rows not loaded\n4",
  );

  // Unknown-total table reports unknown remaining count until final page
  const unknownTable: DumpNode = {
    kind: "table",
    type: "IEnumerable",
    handle: "tbl-u",
    columns: [{ name: "id" }],
    rows: [[{ kind: "primitive", v: 0 }]],
    total: 2,
    totalKnown: false,
    next: "1",
  };
  expect(
    formatResultsText([{ id: 0, kind: "dump", node: unknownTable }], {}),
  ).toBe("id\n0\n… more rows not loaded");
  expect(
    formatResultsText(
      [{ id: 0, kind: "dump", node: unknownTable }],
      {},
      undefined,
      {
        "tbl-u": {
          pages: { 1: [[{ kind: "primitive", v: 1 }]] },
          total: 2,
          totalKnown: true,
        },
      },
    ),
  ).toBe("id\n0\n1");
});

test("preserves newline-only stream output and agrees with Copy enablement", () => {
  const singleNewline: Output[] = [
    { id: 0, kind: "stream", stream: "stdout", text: "\n" },
  ];
  expect(hasCopyableResults(singleNewline)).toBe(true);
  expect(formatResultsText(singleNewline, {})).toBe("\n");

  const multiNewline: Output[] = [
    { id: 0, kind: "stream", stream: "stdout", text: "\n\n" },
  ];
  expect(hasCopyableResults(multiNewline)).toBe(true);
  expect(formatResultsText(multiNewline, {})).toBe("\n\n");

  const emptyStream: Output[] = [
    { id: 0, kind: "stream", stream: "stdout", text: "" },
  ];
  expect(hasCopyableResults(emptyStream)).toBe(false);
  expect(formatResultsText(emptyStream, {})).toBe("");
});
