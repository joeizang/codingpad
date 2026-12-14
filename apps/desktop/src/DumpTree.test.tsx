import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { DumpTree, isBarExcludedColumnName } from "./DumpTree";
import type { DumpNode } from "./protocol";

function tableRows(from: number, count: number): DumpNode[][] {
  return Array.from({ length: count }, (_, offset) => [
    { kind: "string", v: `row ${from + offset}` },
    { kind: "primitive", v: from + offset },
  ]);
}

test("lazy nodes expand through the kernel", async () => {
  const expand = vi.fn(async () => ({ kind: "primitive", v: 7 }) as DumpNode);
  render(
    <DumpTree
      node={{
        kind: "lazy",
        type: "list",
        preview: "list (3 items)",
        handle: "h1",
      }}
      expand={expand}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Expand" }));
  expect(await screen.findByText("7")).toBeInTheDocument();
  expect(expand).toHaveBeenCalledWith("h1", null);
});

test("a 100k-row table mounts only visible rows and fetches pages on scroll", async () => {
  const expand = vi.fn(async (_handle: string, cursor: string | null) => ({
    kind: "table" as const,
    type: "list",
    columns: [{ name: "name" }, { name: "score" }],
    rows: tableRows(Number(cursor), 100),
    total: 100000,
    next: String(Number(cursor) + 100),
    handle: "h1",
  }));
  const { container } = render(
    <DumpTree
      node={{
        kind: "table",
        type: "list",
        columns: [{ name: "name" }, { name: "score" }],
        rows: tableRows(0, 100),
        total: 100000,
        next: "100",
        handle: "h1",
      }}
      expand={expand}
    />,
  );
  expect(container.querySelectorAll(".table-row")).toHaveLength(14);
  const viewport = container.querySelector(".table-viewport")!;
  Object.defineProperty(viewport, "scrollTop", {
    value: 27000,
    configurable: true,
  });
  fireEvent.scroll(viewport);
  expect(await screen.findByText(/row 1000/)).toBeInTheDocument();
  expect(expand).toHaveBeenCalledWith("h1", "1000");
  expect(container.querySelectorAll(".table-row").length).toBeLessThanOrEqual(14);
  expect(screen.queryByText(/row 99999/)).not.toBeInTheDocument();
});

test("collections load the next page without losing expanded state", async () => {
  const expand = vi.fn(async () => ({
    kind: "list" as const,
    type: "list",
    items: [{ kind: "primitive" as const, v: 2 }],
    total: 2,
    next: null,
    truncated: false,
  }));
  render(
    <DumpTree
      node={{
        kind: "list",
        type: "list",
        items: [{ kind: "primitive", v: 1 }],
        total: 2,
        next: "1",
        handle: "h2",
        truncated: true,
      }}
      expand={expand}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Show more" }));
  expect(await screen.findByText("2")).toBeInTheDocument();
  expect(expand).toHaveBeenCalledWith("h2", "1");
  expect(screen.queryByRole("button", { name: "Show more" })).toBeNull();
});

test("live updates replace the inner value and keep the badge", () => {
  const node: DumpNode = {
    id: "wrapper",
    kind: "live",
    node: { id: "inner", kind: "primitive", v: 1 },
  };
  const updates: Record<string, DumpNode> = {
    inner: { id: "inner-2", kind: "primitive", v: 2 },
  };
  render(<DumpTree node={node} updates={updates} />);
  expect(screen.getByText("2")).toBeInTheDocument();
  expect(screen.queryByText("1")).not.toBeInTheDocument();
  expect(screen.getByText("live")).toBeInTheDocument();
});

test("images, HTML and errors render with safe and clickable output", () => {
  const onOpenLine = vi.fn();
  const { container } = render(
    <>
      <DumpTree
        node={{
          kind: "image",
          mime: "image/png",
          src: "data:image/png;base64,AAAA",
          name: "plot.png",
        }}
      />
      <DumpTree node={{ kind: "html", html: "<b>trusted</b>" }} />
      <DumpTree
        node={{
          kind: "error",
          type: "ValueError",
          message: "boom",
          causes: [
            {
              type: "ZeroDivisionError",
              message: "division by zero",
            },
          ],
          traceback: [
            {
              file: "<codingpad>",
              line: 2,
              column: 0,
              function: "<module>",
              text: "raise ValueError('boom')",
              script: true,
            },
            {
              file: "/site-packages/lib.py",
              line: 9,
              column: 0,
              function: "helper",
              text: "",
              script: false,
            },
          ],
        }}
        onOpenLine={onOpenLine}
      />
    </>,
  );
  const image = container.querySelector("img")!;
  expect(image.getAttribute("src")).toBe("data:image/png;base64,AAAA");
  const frame = container.querySelector("iframe")!;
  expect(frame.getAttribute("sandbox")).toBe("");
  expect(frame.getAttribute("srcdoc")).toBe("<b>trusted</b>");
  fireEvent.click(screen.getByRole("button", { name: "line 2" }));
  expect(onOpenLine).toHaveBeenCalledWith(2);
  expect(container.querySelector(".dump-error")).toHaveTextContent("ValueError");
  expect(container.querySelector(".error-title")).toHaveTextContent("boom");
  expect(screen.getByText(/Caused by ZeroDivisionError/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "line 9" })).toBeNull();
});

test("a nested table cell expands below the table instead of clipping the row", async () => {
  const expand = vi.fn(async () => ({
    kind: "list" as const,
    type: "list",
    items: [{ kind: "primitive" as const, v: 9 }],
    total: 1,
    next: null,
    truncated: false,
  }));
  render(
    <DumpTree
      node={{
        kind: "table",
        type: "list",
        columns: [{ name: "value" }],
        rows: [
          [
            {
              kind: "lazy",
              type: "list",
              preview: "list (1 item)",
              handle: "cell",
            },
          ],
        ],
        total: 1,
        next: null,
      }}
      expand={expand}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Expand" }));
  expect(await screen.findByText("Expanded cell")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Expand" }));
  await waitFor(() => expect(expand).toHaveBeenCalledTimes(2));
  expect(screen.getAllByText("Expanded cell")).toHaveLength(1);
  expect(screen.getByText("9")).toBeInTheDocument();
  expect(expand).toHaveBeenCalledWith("cell", null);
});

test("bounded collections show the full count when no next page is available", () => {
  render(<DumpTree node={{
    kind: "list", type: "Array", items: [{ kind: "primitive", v: 1 }],
    total: 500, next: null, truncated: true,
  }} />);
  expect(screen.getByText("(1 of 500)")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Show more" })).not.toBeInTheDocument();
});

test("strings cut by a limit say they were truncated", () => {
  const { container } = render(
    <DumpTree node={{ kind: "string", v: "abc", truncated: true, total: 20000 }} />,
  );
  expect(container.textContent).toContain('"abc"');
  expect(container.textContent).toContain("truncated, 20000 chars");
});

test("unknown-length tables grow on scroll and stop at the last page", async () => {
  const expand = vi.fn(async () => ({
    kind: "table" as const,
    type: "IEnumerable",
    columns: [{ name: "name" }, { name: "score" }],
    rows: tableRows(100, 2),
    total: 102,
    totalKnown: true,
    next: null,
    handle: "seq",
  }));
  const { container } = render(
    <DumpTree
      node={{
        kind: "table",
        type: "IEnumerable",
        columns: [{ name: "name" }, { name: "score" }],
        rows: tableRows(0, 100),
        total: 101,
        totalKnown: false,
        next: "100",
        handle: "seq",
      }}
      expand={expand}
    />,
  );
  expect(screen.getByText("100+ rows")).toBeInTheDocument();
  const viewport = container.querySelector(".table-viewport")!;
  Object.defineProperty(viewport, "scrollTop", { value: 95 * 27, configurable: true });
  fireEvent.scroll(viewport);
  expect(await screen.findByText(/row 101/)).toBeInTheDocument();
  expect(screen.getByText("102 rows")).toBeInTheDocument();
  expect(expand).toHaveBeenCalledExactlyOnceWith("seq", "100");
  expect(container.querySelectorAll(".table-row").length).toBeLessThanOrEqual(14);
});

test("an endless table keeps growing one page at a time", async () => {
  const expand = vi.fn(async (_handle: string, cursor: string | null) => {
    const offset = Number(cursor);
    return {
      kind: "table" as const,
      type: "IEnumerable",
      columns: [{ name: "name" }, { name: "score" }],
      rows: tableRows(offset, 100),
      total: offset + 101,
      totalKnown: false,
      next: String(offset + 100),
      handle: "seq",
    };
  });
  const { container } = render(
    <DumpTree
      node={{
        kind: "table",
        type: "IEnumerable",
        columns: [{ name: "name" }, { name: "score" }],
        rows: tableRows(0, 100),
        total: 101,
        totalKnown: false,
        next: "100",
        handle: "seq",
      }}
      expand={expand}
    />,
  );
  const viewport = container.querySelector(".table-viewport")!;
  for (const offset of [100, 200]) {
    Object.defineProperty(viewport, "scrollTop", { value: (offset - 5) * 27, configurable: true });
    fireEvent.scroll(viewport);
    expect(await screen.findByText(`${offset + 100}+ rows`)).toBeInTheDocument();
    expect(expand).toHaveBeenLastCalledWith("seq", String(offset));
  }
  expect(expand).toHaveBeenCalledTimes(2);
});

test("truncated database results show a warning", () => {
  render(<DumpTree node={{ kind: "table", type: "DatabaseRows", columns: [{ name: "id" }], rows: [], total: 10000, truncated: true, next: null }} />);
  expect(screen.getByText(/results truncated/)).toBeInTheDocument();
});

const exportable: DumpNode = {
  kind: "table",
  type: "list",
  columns: [{ name: "name" }, { name: "score" }],
  rows: tableRows(0, 100),
  total: 100_000,
  next: "100",
  handle: "rows",
};

test("tables export every row with progress, and report the result", async () => {
  let report: (rows: number, total: number | null) => void = () => {};
  let finish: (summary: { rows: number; shortenedCells: number }) => void = () => {};
  const exportTable = vi.fn(
    (_handle: string, _format: string, onProgress: typeof report) =>
      new Promise<{ rows: number; shortenedCells: number }>((resolve) => {
        report = onProgress;
        finish = resolve;
      }),
  );
  render(<DumpTree node={exportable} exportTable={exportTable} />);
  fireEvent.click(screen.getByRole("button", { name: "Export Excel" }));
  expect(exportTable).toHaveBeenCalledWith("rows", "xlsx", expect.any(Function), expect.any(AbortSignal));
  expect(await screen.findByText("Exporting 0 of 100,000 rows…")).toBeInTheDocument();
  report(42_000, 100_000);
  expect(await screen.findByText("Exporting 42,000 of 100,000 rows…")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Export CSV" })).not.toBeInTheDocument();
  finish({ rows: 100_000, shortenedCells: 2 });
  expect(await screen.findByText(/Exported 100,000 rows; 2 long cells cut/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Export CSV" })).toBeInTheDocument();
});

test("cancelling an export aborts it and says so", async () => {
  const exportTable = vi.fn(
    (_handle: string, _format: string, _progress: unknown, signal: AbortSignal) =>
      new Promise<null>((_, reject) => signal.addEventListener("abort", () => reject(new Error("Export cancelled.")))),
  );
  render(<DumpTree node={exportable} exportTable={exportTable} />);
  fireEvent.click(screen.getByRole("button", { name: "Export CSV" }));
  fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
  expect(await screen.findByText("Export cancelled.")).toBeInTheDocument();
  expect(exportTable.mock.calls[0][3].aborted).toBe(true);
});

test("a failed export shows the error and dismissing the file dialog changes nothing", async () => {
  const exportTable = vi
    .fn()
    .mockResolvedValueOnce(null)
    .mockRejectedValueOnce("Excel supports at most 1048575 rows. Export this table as CSV instead.");
  render(<DumpTree node={exportable} exportTable={exportTable} />);
  fireEvent.click(screen.getByRole("button", { name: "Export Excel" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Export Excel" })).toBeInTheDocument());
  expect(screen.queryByText(/Exported/)).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Export Excel" }));
  expect(await screen.findByText(/at most 1048575 rows/)).toBeInTheDocument();
});

test("unknown totals show a running count and unmounting cancels the export", async () => {
  let signal: AbortSignal | undefined;
  const exportTable = vi.fn((_h: string, _f: string, _p: unknown, abort: AbortSignal) => {
    signal = abort;
    return new Promise<null>(() => {});
  });
  const { unmount } = render(
    <DumpTree node={{ ...exportable, totalKnown: false, total: 101 }} exportTable={exportTable} />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Export CSV" }));
  expect(await screen.findByText("Exporting 0 rows…")).toBeInTheDocument();
  unmount();
  expect(signal?.aborted).toBe(true);
});

test("tables without an export callback show no export buttons", () => {
  render(<DumpTree node={exportable} />);
  expect(screen.queryByRole("button", { name: "Export CSV" })).not.toBeInTheDocument();
});

test("table card header shows row count and Bars toggle, rendering proportional bars only on eligible numeric columns", () => {
  const node: DumpNode = {
    kind: "table",
    type: "list",
    columns: [
      { name: "id" },
      { name: "user_id" },
      { name: "orderKey" },
      { name: "year" },
      { name: "month" },
      { name: "delta" },
      { name: "revenue" },
      { name: "paid" },
    ],
    rows: [
      [
        { kind: "primitive", v: 1 },
        { kind: "primitive", v: 10 },
        { kind: "primitive", v: 100 },
        { kind: "primitive", v: 2026 },
        { kind: "string", v: "Jan" },
        { kind: "primitive", v: -50 },
        { kind: "primitive", v: 2500 },
        { kind: "primitive", v: 100 },
      ],
      [
        { kind: "primitive", v: 2 },
        { kind: "primitive", v: 20 },
        { kind: "primitive", v: 200 },
        { kind: "primitive", v: 2026 },
        { kind: "string", v: "Feb" },
        { kind: "primitive", v: 120 },
        { kind: "primitive", v: 5000 },
        { kind: "primitive", v: 200 },
      ],
    ],
    total: 2,
    next: null,
  };
  const { container } = render(<DumpTree node={node} />);

  // Header shows row count and Bars toggle starts OFF.
  expect(screen.getByText("2 rows")).toBeInTheDocument();
  const toggle = screen.getByRole("button", { name: "Bars" });
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(container.querySelectorAll(".table-bar-track")).toHaveLength(0);

  // Turning Bars on renders bars for revenue and paid only (never id, user_id, orderKey, year, month, or negative delta).
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "true");

  const rows = Array.from(container.querySelectorAll(".table-row"));
  expect(rows).toHaveLength(2);
  for (const row of rows) {
    const cells = Array.from(row.querySelectorAll('[role="cell"]'));
    expect(cells[0].querySelector(".table-bar-track")).toBeNull(); // id
    expect(cells[1].querySelector(".table-bar-track")).toBeNull(); // user_id
    expect(cells[2].querySelector(".table-bar-track")).toBeNull(); // orderKey
    expect(cells[3].querySelector(".table-bar-track")).toBeNull(); // year
    expect(cells[4].querySelector(".table-bar-track")).toBeNull(); // month (string)
    expect(cells[5].querySelector(".table-bar-track")).toBeNull(); // delta (has negative)
    expect(cells[6].querySelector(".table-bar-track")).not.toBeNull(); // revenue
    expect(cells[7].querySelector(".table-bar-track")).not.toBeNull(); // paid
  }

  // First row revenue is 2500/5000 = 50%, second row is 100%.
  const revenueFills = rows.map(
    (row) => row.querySelectorAll('[role="cell"]')[6].querySelector<HTMLElement>(".table-bar-fill")?.style.width,
  );
  expect(revenueFills).toEqual(["50%", "100%"]);

  // Turning Bars off removes all bar tracks.
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(container.querySelectorAll(".table-bar-track")).toHaveLength(0);
});

test("all-zero numeric columns render 0% bars without NaN", () => {
  const node: DumpNode = {
    kind: "table",
    type: "list",
    columns: [{ name: "amount" }],
    rows: [[{ kind: "primitive", v: 0 }], [{ kind: "primitive", v: 0 }]],
    total: 2,
    next: null,
  };
  const { container } = render(<DumpTree node={node} />);
  fireEvent.click(screen.getByRole("button", { name: "Bars" }));
  const widths = Array.from(container.querySelectorAll<HTMLElement>(".table-bar-fill")).map(
    (el) => el.style.width,
  );
  expect(widths).toEqual(["0%", "0%"]);
});

test.each([
  // Must exclude identifier and year columns across camelCase, snake_case, and compounds
  ["customerID", true],
  ["CustomerId", true],
  ["customer_id", true],
  ["userid", true],
  ["rowid", true],
  ["uuid", true],
  ["pk", true],
  ["order_key", true],
  ["year", true],
  ["FiscalYearStart", true],
  // Must keep bars on metric columns (including words ending in "id")
  ["amount", false],
  ["paid", false],
  ["revenue", false],
  ["total", false],
  ["valid_count", false],
] as const)("bar column name exclusion: %s -> excluded=%s", (columnName, excluded) => {
  expect(isBarExcludedColumnName(columnName)).toBe(excluded);

  const node: DumpNode = {
    kind: "table",
    type: "list",
    columns: [{ name: columnName }],
    rows: [[{ kind: "primitive", v: 42 }], [{ kind: "primitive", v: 100 }]],
    total: 2,
    next: null,
  };
  const { container } = render(<DumpTree node={node} />);
  fireEvent.click(screen.getByRole("button", { name: "Bars" }));
  const tracks = container.querySelectorAll(".table-bar-track");
  expect(tracks).toHaveLength(excluded ? 0 : 2);
});

test("paged tables keep bar eligibility and max from page 0, clamp later values above max, and omit bars on later negatives", async () => {
  const firstPage: DumpNode[][] = Array.from({ length: 100 }, (_, i) => [
    { kind: "string", v: `row ${i}` },
    { kind: "primitive", v: i + 1 }, // page 0 max = 100, all positive
  ]);
  const secondPage: DumpNode[][] = [
    [{ kind: "string", v: "row 100" }, { kind: "primitive", v: 50 }],
    [{ kind: "string", v: "row 101" }, { kind: "primitive", v: 250 }],
    [{ kind: "string", v: "row 102" }, { kind: "primitive", v: -25 }],
    [{ kind: "string", v: "row 103" }, { kind: "primitive", v: 0 }],
  ];
  const expand = vi.fn(async () => ({
    kind: "table" as const,
    type: "list",
    columns: [{ name: "label" }, { name: "amount" }],
    rows: secondPage,
    total: 104,
    totalKnown: true,
    next: null,
    handle: "paged-bars",
  }));

  const { container } = render(
    <DumpTree
      node={{
        kind: "table",
        type: "list",
        columns: [{ name: "label" }, { name: "amount" }],
        rows: firstPage,
        total: 104,
        totalKnown: true,
        next: "100",
        handle: "paged-bars",
      }}
      expand={expand}
    />,
  );

  fireEvent.click(screen.getByRole("button", { name: "Bars" }));

  // Scroll to page 1 (rows 100..103).
  const viewport = container.querySelector(".table-viewport")!;
  Object.defineProperty(viewport, "scrollTop", { value: 100 * 27, configurable: true });
  fireEvent.scroll(viewport);

  expect(await screen.findByText(/"row 102"/)).toBeInTheDocument();
  expect(expand).toHaveBeenCalledWith("paged-bars", "100");

  const findRow = (label: string) =>
    Array.from(container.querySelectorAll(".table-row")).find((row) =>
      row.textContent?.includes(label),
    )!;

  // 50 stays at 50% of page 0's max (100), not rescaled to 250.
  const row100Cell = findRow("row 100").querySelectorAll('[role="cell"]')[1];
  expect(row100Cell.querySelector<HTMLElement>(".table-bar-fill")?.style.width).toBe("50%");

  // 250 exceeds page 0's max (100) and clamps to a full 100% bar.
  const row101Cell = findRow("row 101").querySelectorAll('[role="cell"]')[1];
  expect(row101Cell.querySelector<HTMLElement>(".table-bar-fill")?.style.width).toBe("100%");

  // -25 renders no bar track while keeping the value visible.
  const row102Cell = findRow("row 102").querySelectorAll('[role="cell"]')[1];
  expect(row102Cell.querySelector(".table-bar-track")).toBeNull();
  expect(row102Cell.textContent).toContain("-25");

  // 0 still renders a 0% bar track.
  const row103Cell = findRow("row 103").querySelectorAll('[role="cell"]')[1];
  expect(row103Cell.querySelector<HTMLElement>(".table-bar-fill")?.style.width).toBe("0%");
});

test("wide decimals arriving on later pages widen the column without rescaling first-page bars", async () => {
  const firstPage: DumpNode[][] = Array.from({ length: 100 }, (_, i) => [
    { kind: "string", v: `row ${i}` },
    { kind: "primitive", v: (i % 9) + 1 }, // 1-digit values only on page 0 (max = 9)
  ]);
  const secondPage: DumpNode[][] = [
    [{ kind: "string", v: "row 100" }, { kind: "primitive", v: 1234567890.123456 }],
    [{ kind: "string", v: "row 101" }, { kind: "primitive", v: 4.5 }],
  ];
  const expand = vi.fn(async () => ({
    kind: "table" as const,
    type: "list",
    columns: [{ name: "label" }, { name: "precise" }],
    rows: secondPage,
    total: 102,
    totalKnown: true,
    next: null,
    handle: "paged-wide",
  }));

  const parseNumericMinPx = (head: HTMLElement) => {
    const matches = Array.from(
      head.style.gridTemplateColumns.matchAll(/minmax\((\d+)px,/g),
    ).map((m) => Number(m[1]));
    return matches[1];
  };

  const { container } = render(
    <DumpTree
      node={{
        kind: "table",
        type: "list",
        columns: [{ name: "label" }, { name: "precise" }],
        rows: firstPage,
        total: 102,
        totalKnown: true,
        next: "100",
        handle: "paged-wide",
      }}
      expand={expand}
    />,
  );

  const head = container.querySelector<HTMLElement>(".table-head")!;
  const initialOffMin = parseNumericMinPx(head);
  expect(initialOffMin).toBe(84);

  // Scroll to page 2 so the 17-character decimal arrives.
  const viewport = container.querySelector(".table-viewport")!;
  Object.defineProperty(viewport, "scrollTop", { value: 100 * 27, configurable: true });
  fireEvent.scroll(viewport);

  expect(await screen.findByText("1234567890.123456")).toBeInTheDocument();
  expect(screen.getByText("1234567890.123456")).toHaveAttribute("title", "1234567890.123456");

  // With Bars off, the numeric column widens to accommodate the 17-character value.
  const grownOffMin = parseNumericMinPx(head);
  expect(grownOffMin).toBeGreaterThan(initialOffMin);
  expect(grownOffMin).toBeGreaterThanOrEqual(177);

  // Turning Bars on widens further for both bar track and full number, while keeping page-0 scale (max = 9).
  fireEvent.click(screen.getByRole("button", { name: "Bars" }));
  const grownOnMin = parseNumericMinPx(head);
  expect(grownOnMin).toBeGreaterThanOrEqual(308);

  const findRow = (label: string) =>
    Array.from(container.querySelectorAll(".table-row")).find((row) =>
      row.textContent?.includes(label),
    )!;
  expect(
    findRow("row 100").querySelectorAll('[role="cell"]')[1].querySelector<HTMLElement>(".table-bar-fill")?.style.width,
  ).toBe("100%");
  expect(
    findRow("row 101").querySelectorAll('[role="cell"]')[1].querySelector<HTMLElement>(".table-bar-fill")?.style.width,
  ).toBe("50%");
});
