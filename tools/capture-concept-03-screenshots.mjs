#!/usr/bin/env node
/**
 * Capture before/after screenshots of the CodingPad desktop Vite build using
 * headless Chrome (CDP) with `@tauri-apps/api` IPC mocked in-page.
 *
 * Usage:
 *   node tools/capture-concept-03-screenshots.mjs --phase before
 *   node tools/capture-concept-03-screenshots.mjs --phase after
 */

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dirname, "..");
const DIST_DIR = path.join(REPO_ROOT, "apps", "desktop", "dist");

function outDirForSuite(suite) {
  return path.join(
    REPO_ROOT,
    "docs",
    "screenshots",
    suite === "sidebar" ? "concept-03-sidebar" : "concept-03",
  );
}

const MIME_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff2": "font/woff2",
  ".ttf": "font/ttf",
  ".json": "application/json; charset=utf-8",
};

function parseArgs(argv) {
  let phase = "after";
  let suite = "shell";
  let chromePath = process.env.CHROME_PATH || "";
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === "--phase" && argv[i + 1]) {
      phase = argv[++i];
    } else if (argv[i] === "--suite" && argv[i + 1]) {
      suite = argv[++i];
    } else if (argv[i] === "--chrome" && argv[i + 1]) {
      chromePath = argv[++i];
    }
  }
  return { phase, suite, chromePath };
}

function findChrome(explicitPath) {
  if (explicitPath && fs.existsSync(explicitPath)) return explicitPath;
  const cacheDir = path.join(os.homedir(), ".cache", "ms-playwright");
  if (fs.existsSync(cacheDir)) {
    const entries = fs.readdirSync(cacheDir).sort().reverse();
    for (const prefix of ["chromium_headless_shell-", "chromium-"]) {
      for (const entry of entries) {
        if (!entry.startsWith(prefix)) continue;
        const candidates = [
          path.join(cacheDir, entry, "chrome-headless-shell-linux64", "chrome-headless-shell"),
          path.join(cacheDir, entry, "chrome-linux64", "chrome"),
          path.join(cacheDir, entry, "chrome-linux", "chrome"),
        ];
        for (const candidate of candidates) {
          if (fs.existsSync(candidate)) return candidate;
        }
      }
    }
  }
  for (const bin of ["/usr/bin/chromium", "/usr/bin/google-chrome"]) {
    if (fs.existsSync(bin)) return bin;
  }
  throw new Error("Could not locate headless Chrome binary under ~/.cache/ms-playwright or /usr/bin");
}

function startStaticServer(rootDir) {
  return new Promise((resolve, reject) => {
    const server = http.createServer((req, res) => {
      const urlPath = new URL(req.url || "/", "http://127.0.0.1").pathname;
      const safePath = path.normalize(urlPath).replace(/^(\.\.[/\\])+/, "");
      let filePath = path.join(rootDir, safePath === "/" ? "index.html" : safePath);
      if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
        filePath = path.join(rootDir, "index.html");
      }
      const ext = path.extname(filePath).toLowerCase();
      res.writeHead(200, { "Content-Type": MIME_TYPES[ext] || "application/octet-stream" });
      fs.createReadStream(filePath).pipe(res);
    });
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      resolve({ server, url: `http://127.0.0.1:${address.port}` });
    });
  });
}

function createTauriMockScript(suite = "shell") {
  const sidebarSuite = suite === "sidebar";
  return `(() => {
    const SIDEBAR_SUITE = ${JSON.stringify(sidebarSuite)};
    const callbacks = new Map();
    let nextCallbackId = 1;

    function sendChannel(channelArg, events) {
      if (!channelArg) return;
      const id = typeof channelArg === "object" && "id" in channelArg ? channelArg.id : null;
      const cb = id != null ? callbacks.get(id) : null;
      if (!cb) return;
      events.forEach((message, index) => {
        cb({ index, message });
      });
    }

    const ALL_MOCK_SCRIPTS = [
      { name: "revenue.py", path: "/home/user/Documents/CodingPad/revenue.py", folder: "CodingPad" },
      { name: "orders.sql", path: "/home/user/Documents/CodingPad/orders.sql", folder: "CodingPad" },
      { name: "Parse.cs", path: "/home/user/Documents/CodingPad/Parse.cs", folder: "CodingPad" },
      { name: "fetch.ts", path: "/home/user/Documents/CodingPad/fetch.ts", folder: "CodingPad" },
      { name: "stats.py", path: "/home/user/Documents/CodingPad/stats.py", folder: "CodingPad" },
      { name: "quarterly_report.sql", path: "/home/user/Documents/CodingPad/reports/quarterly_report.sql", folder: "CodingPad/reports" },
      { name: "cohort.py", path: "/home/user/Analytics/cohort.py", folder: "Analytics" },
      { name: "retention.rs", path: "/home/user/Analytics/metrics/retention.rs", folder: "Analytics/metrics" },
    ];

    window.__TAURI_INTERNALS__ = {
      transformCallback(callback, once = false) {
        const id = nextCallbackId++;
        callbacks.set(id, (payload) => {
          if (once) callbacks.delete(id);
          return callback(payload);
        });
        return id;
      },
      unregisterCallback(id) {
        callbacks.delete(id);
      },
      metadata: {
        currentWindow: { label: "main" },
        currentWebview: { label: "main", windowLabel: "main" },
      },
      async invoke(command, args = {}) {
        switch (command) {
          case "load_library_settings":
            return {
              libraryPath: "/home/user/Documents/CodingPad",
              pinnedFolders: ["/home/user/Analytics"],
            };
          case "list_folder":
            if (args.path === "/home/user/Analytics") {
              return [
                { name: "cohort.py", path: "/home/user/Analytics/cohort.py", isDir: false },
              ];
            }
            return [
              { name: "revenue.py", path: "/home/user/Documents/CodingPad/revenue.py", isDir: false },
              { name: "orders.sql", path: "/home/user/Documents/CodingPad/orders.sql", isDir: false },
              { name: "Parse.cs", path: "/home/user/Documents/CodingPad/Parse.cs", isDir: false },
              { name: "fetch.ts", path: "/home/user/Documents/CodingPad/fetch.ts", isDir: false },
            ];
          case "find_scripts": {
            const q = String(args.query || "").trim().toLowerCase();
            if (!q) return { matches: [], truncated: false, stoppedEarly: false, warnings: [] };
            const matches = ALL_MOCK_SCRIPTS.filter((item) =>
              item.name.toLowerCase().includes(q),
            );
            return { matches, truncated: false, stoppedEarly: false, warnings: [] };
          }
          case "list_connections":
            return [
              { id: "conn-1", name: "analytics-pg", kind: "postgres" },
            ];
          case "list_secrets":
            return [
              { name: "PG_READONLY", origin: "vault" },
              { name: "STRIPE_API_KEY", origin: "vault" },
            ];
          case "connection_schema":
            return {
              kind: "sqlite",
              tables: [
                {
                  schema: "main",
                  name: "orders",
                  columns: [
                    { name: "id", dataType: "INTEGER", primaryKey: true, references: [] },
                    {
                      name: "customer_id",
                      dataType: "INTEGER",
                      primaryKey: false,
                      references: [{ schema: "main", table: "customers", column: "id" }],
                    },
                    { name: "order_date", dataType: "TEXT", primaryKey: false, references: [] },
                    { name: "status", dataType: "TEXT", primaryKey: false, references: [] },
                    { name: "total_cents", dataType: "INTEGER", primaryKey: false, references: [] },
                  ],
                },
                {
                  schema: "main",
                  name: "customers",
                  columns: [
                    { name: "id", dataType: "INTEGER", primaryKey: true, references: [] },
                    { name: "name", dataType: "TEXT", primaryKey: false, references: [] },
                    { name: "region", dataType: "TEXT", primaryKey: false, references: [] },
                  ],
                },
                {
                  schema: "main",
                  name: "products",
                  columns: [
                    { name: "id", dataType: "INTEGER", primaryKey: true, references: [] },
                    { name: "sku", dataType: "TEXT", primaryKey: false, references: [] },
                    { name: "price_cents", dataType: "INTEGER", primaryKey: false, references: [] },
                  ],
                },
              ],
            };
          case "list_samples":
            return [
              {
                id: "python/hello",
                name: "hello.py",
                title: "Hello, world!",
                language: "python",
                source: "from codingpad import dump\\nprint('Hi')\\ndump(42)\\n",
              },
              {
                id: "sql/orders",
                name: "orders.sql",
                title: "Orders and totals",
                language: "sql",
                source: "-- codingpad: connection=codingpad-sample\\nSELECT * FROM orders LIMIT 5;\\n",
              },
              {
                id: "csharp/linq",
                name: "linq.cs",
                title: "LINQ queries",
                language: "csharp",
                source: "Enumerable.Range(1, 5).Dump();\\n",
              },
              {
                id: "typescript/fetch",
                name: "fetch.ts",
                title: "Async collections",
                language: "typescript",
                source: "import { dump } from 'codingpad';\\ndump([1, 2, 3]);\\n",
              },
              {
                id: "rust/iterators",
                name: "iterators.rs",
                title: "Iterator pipelines",
                language: "rust",
                source: "use codingpad::dump;\\ndump(vec![1, 2, 3]);\\n",
              },
            ];
          case "read_script":
            if (args.path?.endsWith(".sql")) {
              return {
                path: args.path,
                name: args.path.split("/").pop(),
                source: "-- codingpad: connection=codingpad-sample\\n\\nSELECT id, customer, status, total\\nFROM orders\\nORDER BY order_date DESC\\nLIMIT 6;\\n",
              };
            }
            if (args.path?.endsWith("stats.py")) {
              return {
                path: args.path,
                name: "stats.py",
                source: "# bar-scale-probe\\nfrom codingpad import dump\\n",
              };
            }
            return {
              path: args.path,
              name: args.path.split("/").pop(),
              source: "from codingpad import dump\\nprint('Loaded')\\n",
            };
          case "begin_sql_run":
            return null;
          case "run_sql":
            return {
              ok: true,
              stopped: false,
              tables: [
                {
                  id: "sql-tbl-1",
                  kind: "table",
                  type: "query",
                  handle: "sql-h1",
                  columns: [
                    { name: "id" },
                    { name: "customer" },
                    { name: "status" },
                    { name: "total" },
                  ],
                  rows: [
                    [{ kind: "primitive", v: 1048 }, { kind: "string", v: "Northwind Co." }, { kind: "string", v: "paid" }, { kind: "primitive", v: 1840 }],
                    [{ kind: "primitive", v: 1047 }, { kind: "string", v: "Kestrel Labs" }, { kind: "string", v: "paid" }, { kind: "primitive", v: 920 }],
                    [{ kind: "primitive", v: 1046 }, { kind: "string", v: "Alder Studio" }, { kind: "string", v: "pending" }, { kind: "primitive", v: 1460 }],
                    [{ kind: "primitive", v: 1045 }, { kind: "string", v: "Lumen Works" }, { kind: "string", v: "paid" }, { kind: "primitive", v: 2310 }],
                    [{ kind: "primitive", v: 1044 }, { kind: "string", v: "Bramble Tech" }, { kind: "string", v: "paid" }, { kind: "primitive", v: 680 }],
                  ],
                  total: 5,
                  totalKnown: true,
                  next: null,
                },
              ],
            };
          case "expand_node": {
            if (args.handle === "tbl-scale-h1" && args.cursor === "100") {
              return {
                node: {
                  kind: "table",
                  type: "list",
                  handle: "tbl-scale-h1",
                  columns: [
                    { name: "customerID" },
                    { name: "FiscalYearStart" },
                    { name: "score" },
                    { name: "precise" },
                    { name: "lateWide" },
                  ],
                  rows: [
                    [
                      { kind: "primitive", v: 201 },
                      { kind: "primitive", v: 2026 },
                      { kind: "primitive", v: 50 },
                      { kind: "primitive", v: 2.5 },
                      { kind: "primitive", v: 1234567890.123456 },
                    ],
                    [
                      { kind: "primitive", v: 202 },
                      { kind: "primitive", v: 2026 },
                      { kind: "primitive", v: 250 },
                      { kind: "primitive", v: 3.5 },
                      { kind: "primitive", v: 7 },
                    ],
                    [
                      { kind: "primitive", v: 203 },
                      { kind: "primitive", v: 2026 },
                      { kind: "primitive", v: -25 },
                      { kind: "primitive", v: 4.5 },
                      { kind: "primitive", v: 8 },
                    ],
                    [
                      { kind: "primitive", v: 204 },
                      { kind: "primitive", v: 2026 },
                      { kind: "primitive", v: 0 },
                      { kind: "primitive", v: 5.5 },
                      { kind: "primitive", v: 9 },
                    ],
                  ],
                  total: 104,
                  totalKnown: true,
                  next: null,
                },
              };
            }
            return null;
          }
          case "run_script": {
            if (SIDEBAR_SUITE && String(args.source || "").includes("bar-scale-probe")) {
              const probeRows = [
                [
                  { kind: "primitive", v: 101 },
                  { kind: "primitive", v: 2025 },
                  { kind: "primitive", v: 99 },
                  { kind: "primitive", v: 1234567890.123456 },
                  { kind: "primitive", v: 5 },
                ],
                [
                  { kind: "primitive", v: 102 },
                  { kind: "primitive", v: 2026 },
                  { kind: "primitive", v: 100 },
                  { kind: "primitive", v: 1.5 },
                  { kind: "primitive", v: 9 },
                ],
              ];
              for (let i = 2; i < 100; i += 1) {
                probeRows.push([
                  { kind: "primitive", v: 101 + i },
                  { kind: "primitive", v: 2026 },
                  { kind: "primitive", v: 50 },
                  { kind: "primitive", v: 1.5 },
                  { kind: "primitive", v: (i % 8) + 1 },
                ]);
              }
              sendChannel(args.onEvent, [
                {
                  method: "dump",
                  params: {
                    runId: 1,
                    node: {
                      id: "tbl-scale",
                      kind: "table",
                      type: "list",
                      handle: "tbl-scale-h1",
                      columns: [
                        { name: "customerID" },
                        { name: "FiscalYearStart" },
                        { name: "score" },
                        { name: "precise" },
                        { name: "lateWide" },
                      ],
                      rows: probeRows,
                      total: 104,
                      totalKnown: true,
                      next: "100",
                    },
                  },
                },
              ]);
              return { ok: true };
            }
            if (SIDEBAR_SUITE) {
              sendChannel(args.onEvent, [
                {
                  method: "dump",
                  params: {
                    runId: 1,
                    node: {
                      id: "tbl-rev",
                      kind: "table",
                      type: "list",
                      handle: "tbl-h1",
                      columns: [
                        { name: "id" },
                        { name: "month" },
                        { name: "year" },
                        { name: "revenue" },
                      ],
                      rows: [
                        [{ kind: "primitive", v: 1 }, { kind: "string", v: "Jan" }, { kind: "primitive", v: 2026 }, { kind: "primitive", v: 3200 }],
                        [{ kind: "primitive", v: 2 }, { kind: "string", v: "Feb" }, { kind: "primitive", v: 2026 }, { kind: "primitive", v: 3800 }],
                        [{ kind: "primitive", v: 3 }, { kind: "string", v: "Mar" }, { kind: "primitive", v: 2026 }, { kind: "primitive", v: 3400 }],
                        [{ kind: "primitive", v: 4 }, { kind: "string", v: "Apr" }, { kind: "primitive", v: 2026 }, { kind: "primitive", v: 4200 }],
                        [{ kind: "primitive", v: 5 }, { kind: "string", v: "May" }, { kind: "primitive", v: 2026 }, { kind: "primitive", v: 4600 }],
                        [{ kind: "primitive", v: 6 }, { kind: "string", v: "Jun" }, { kind: "primitive", v: 2026 }, { kind: "primitive", v: 5400 }],
                      ],
                      total: 6,
                      totalKnown: true,
                      next: null,
                    },
                  },
                },
                {
                  method: "dump",
                  params: {
                    runId: 1,
                    node: { id: "d2", kind: "string", v: "$24,600" },
                  },
                },
              ]);
              return { ok: true };
            }
            sendChannel(args.onEvent, [
              {
                method: "stream",
                params: { runId: 1, stream: "stdout", text: "Hello from CodingPad!\\n" },
              },
              {
                method: "dump",
                params: {
                  runId: 1,
                  node: {
                    id: "d1",
                    kind: "object",
                    type: "dict",
                    fields: [
                      { name: "name", value: { kind: "string", v: "Ada" } },
                      {
                        name: "languages",
                        value: {
                          kind: "list",
                          type: "list",
                          items: [
                            { kind: "string", v: "Python" },
                            { kind: "string", v: "C#" },
                            { kind: "string", v: "Rust" },
                          ],
                          truncated: false,
                        },
                      },
                    ],
                    truncated: false,
                  },
                },
              },
              {
                method: "dump",
                params: {
                  runId: 1,
                  node: { id: "d2", kind: "primitive", v: 42 },
                },
              },
            ]);
            return { ok: true };
          }
          case "start_language_server": {
            const uri = "file:///scratch/Scratch1.py";
            setTimeout(() => {
              sendChannel(args.onEvent, [
                {
                  method: "textDocument/publishDiagnostics",
                  params: { uri, diagnostics: [] },
                },
              ]);
            }, 30);
            return { uri };
          }
          case "request_language_server": {
            if (args.method === "textDocument/hover") {
              return {
                contents: {
                  kind: "markdown",
                  value:
                    "\`\`\`python\\n(function) def dump(value: Any) -> None\\n\`\`\`\\n\\nDisplay a value as an expandable tree or table in CodingPad Results.",
                },
              };
            }
            if (args.method === "textDocument/completion") {
              return {
                isIncomplete: false,
                items: [
                  {
                    label: "dump",
                    kind: 3,
                    detail: "(value: Any) -> None",
                    documentation: {
                      kind: "markdown",
                      value: "Display a rich value in Results.",
                    },
                  },
                  {
                    label: "cache",
                    kind: 3,
                    detail: "(key: str, factory: () -> T) -> T",
                    documentation: {
                      kind: "markdown",
                      value: "Keep an expensive value warm across script runs.",
                    },
                  },
                  {
                    label: "secret",
                    kind: 3,
                    detail: "(name: str) -> str",
                    documentation: {
                      kind: "markdown",
                      value: "Read a named secret from the OS password vault.",
                    },
                  },
                ],
              };
            }
            return null;
          }
          case "begin_language_server_session":
          case "change_language_server":
          case "close_script":
          case "stop_script":
          case "reset_script":
          case "take_pending_crash":
          case "check_for_update":
          case "ui_ready":
            return null;
          default:
            return null;
        }
      },
    };
  })();`;
}

async function launchChrome(chromePath) {
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "codingpad-chrome-"));
  const proc = spawn(
    chromePath,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-sandbox",
      "--disable-dev-shm-usage",
      "--remote-debugging-port=0",
      "--window-size=1500,920",
      `--user-data-dir=${userDataDir}`,
      "about:blank",
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );

  const wsUrl = await new Promise((resolve, reject) => {
    let stderr = "";
    const timer = setTimeout(() => {
      reject(new Error(`Timed out waiting for Chrome DevTools URL. stderr:\n${stderr}`));
    }, 15000);
    proc.stderr.on("data", (chunk) => {
      stderr += chunk.toString();
      const match = /DevTools listening on (ws:\/\/[^\s]+)/.exec(stderr);
      if (match) {
        clearTimeout(timer);
        resolve(match[1]);
      }
    });
    proc.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`Chrome exited early (${code}). stderr:\n${stderr}`));
    });
  });

  const baseHttp = wsUrl.replace(/^ws:/, "http:").replace(/\/devtools\/browser\/.*$/, "");
  const targets = await (await fetch(`${baseHttp}/json/list`)).json();
  const pageTarget = targets.find((t) => t.type === "page") || targets[0];
  if (!pageTarget?.webSocketDebuggerUrl) {
    throw new Error(`No page target found: ${JSON.stringify(targets)}`);
  }

  return {
    proc,
    userDataDir,
    pageWsUrl: pageTarget.webSocketDebuggerUrl,
  };
}

class CdpClient {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.nextId = 1;
    this.pending = new Map();
    this.ready = new Promise((resolve, reject) => {
      this.ws.addEventListener("open", () => resolve());
      this.ws.addEventListener("error", (err) => reject(err));
    });
    this.ws.addEventListener("message", (event) => {
      const msg = JSON.parse(event.data.toString());
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(`${msg.error.message} (${msg.error.code})`));
        else resolve(msg.result);
      }
    });
  }

  async send(method, params = {}) {
    await this.ready;
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval(expression) {
    const result = await this.send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (result.exceptionDetails) {
      throw new Error(`Eval error: ${JSON.stringify(result.exceptionDetails)}`);
    }
    return result.result?.value;
  }

  async waitFor(expression, description, timeoutMs = 15000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const value = await this.eval(expression);
      if (value) return value;
      await sleep(100);
    }
    throw new Error(`Timed out waiting for: ${description}`);
  }

  async screenshot(filePath) {
    const { data } = await this.send("Page.captureScreenshot", { format: "png" });
    fs.writeFileSync(filePath, Buffer.from(data, "base64"));
  }

  close() {
    this.ws.close();
  }
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function captureViewport(cdp, url, outDir, phase, width, height) {
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width,
    height,
    deviceScaleFactor: 1,
    mobile: false,
  });

  // Load clean page with cleared localStorage
  await cdp.send("Page.navigate", { url });
  await cdp.waitFor(
    `Boolean(document.querySelector(".monaco-editor .view-line") && document.querySelector(".run-button"))`,
    "Monaco editor and Run button",
  );
  await cdp.eval(`localStorage.clear();`);
  await cdp.send("Page.reload", { ignoreCache: true });
  await cdp.waitFor(
    `Boolean(document.querySelector(".monaco-editor .view-line") && document.querySelector(".run-button"))`,
    "reloaded Monaco editor",
  );
  // Wait for bundled web fonts and mock LSP diagnostics
  await cdp.eval(`document.fonts.ready`);
  await cdp.waitFor(
    `document.body.innerText.includes("No type problems")`,
    "mock LSP ready",
  );
  await sleep(300);

  // 1. Run Python script -> capture output in Results
  await cdp.eval(`document.querySelector(".run-button").click()`);
  await cdp.waitFor(
    `document.querySelector(".results")?.textContent?.includes("Hello from CodingPad!")`,
    "Python script output in Results",
  );
  await sleep(250);
  const resultsShot = path.join(outDir, `${phase}-${width}x${height}-results.png`);
  await cdp.screenshot(resultsShot);
  console.log("Captured", path.relative(REPO_ROOT, resultsShot));

  // 2. Hide sidebar -> capture sidebar hidden
  await cdp.eval(`document.querySelector(".sidebar-toggle").click()`);
  await cdp.waitFor(
    `document.querySelector(".sidebar")?.hasAttribute("hidden")`,
    "sidebar hidden",
  );
  await sleep(250);
  const hiddenShot = path.join(outDir, `${phase}-${width}x${height}-sidebar-hidden.png`);
  await cdp.screenshot(hiddenShot);
  console.log("Captured", path.relative(REPO_ROOT, hiddenShot));

  // Restore sidebar before hover & completion captures
  await cdp.eval(`document.querySelector(".sidebar-toggle").click()`);
  await cdp.waitFor(
    `!document.querySelector(".sidebar")?.hasAttribute("hidden")`,
    "sidebar restored",
  );
  await sleep(250);

  // Locate the word "dump" in line 1 of the Monaco editor
  const dumpBox = await cdp.eval(`(() => {
    const lines = Array.from(document.querySelectorAll(".monaco-editor .view-line"));
    for (const line of lines) {
      const text = line.textContent || "";
      const idx = text.indexOf("dump");
      if (idx === -1) continue;
      const walker = document.createTreeWalker(line, NodeFilter.SHOW_TEXT);
      let node;
      while ((node = walker.nextNode())) {
        const pos = (node.nodeValue || "").indexOf("dump");
        if (pos !== -1) {
          const range = document.createRange();
          range.setStart(node, pos);
          range.setEnd(node, pos + 4);
          const rect = range.getBoundingClientRect();
          if (rect.width > 0 && rect.height > 0) {
            return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, right: rect.right };
          }
        }
      }
    }
    return null;
  })()`);
  if (!dumpBox) {
    throw new Error("Could not find 'dump' token in Monaco editor");
  }

  // 3. Hover over "dump" -> capture Monaco hover tooltip
  await cdp.send("Input.dispatchMouseEvent", {
    type: "mouseMoved",
    x: dumpBox.x,
    y: dumpBox.y,
  });
  await cdp.waitFor(
    `(() => {
      const hover = document.querySelector(".monaco-hover:not(.hidden)");
      if (!hover) return false;
      const r = hover.getBoundingClientRect();
      return r.width > 20 && r.height > 10 && hover.textContent.includes("dump");
    })()`,
    "Monaco hover tooltip",
    8000,
  );
  await sleep(200);
  const hoverShot = path.join(outDir, `${phase}-${width}x${height}-hover.png`);
  await cdp.screenshot(hoverShot);
  console.log("Captured", path.relative(REPO_ROOT, hoverShot));

  // Move mouse away to dismiss hover
  await cdp.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 10, y: 10 });
  await sleep(250);

  // 4. Click at the end of "dump" and trigger Ctrl+. -> capture completion list
  await cdp.send("Input.dispatchMouseEvent", {
    type: "mousePressed",
    x: dumpBox.right,
    y: dumpBox.y,
    button: "left",
    clickCount: 1,
  });
  await cdp.send("Input.dispatchMouseEvent", {
    type: "mouseReleased",
    x: dumpBox.right,
    y: dumpBox.y,
    button: "left",
    clickCount: 1,
  });
  await sleep(150);
  await cdp.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    modifiers: 2, // Ctrl
    key: ".",
    code: "Period",
    windowsVirtualKeyCode: 190,
  });
  await cdp.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    modifiers: 2,
    key: ".",
    code: "Period",
    windowsVirtualKeyCode: 190,
  });
  await cdp.waitFor(
    `(() => {
      const widget = document.querySelector(".suggest-widget.visible");
      if (!widget) return false;
      const r = widget.getBoundingClientRect();
      return r.width > 40 && r.height > 20 && widget.textContent.includes("dump");
    })()`,
    "Monaco completion list",
    8000,
  );
  await sleep(250);
  const completionsShot = path.join(outDir, `${phase}-${width}x${height}-completions.png`);
  await cdp.screenshot(completionsShot);
  console.log("Captured", path.relative(REPO_ROOT, completionsShot));
}

async function captureEdgeCase(cdp, url, outDir, filename, width, height, splitValue) {
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width,
    height,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await cdp.send("Page.navigate", { url });
  await cdp.waitFor(
    `Boolean(document.querySelector(".monaco-editor .view-line") && document.querySelector(".run-button"))`,
    `Monaco editor at ${width}x${height}`,
  );
  await cdp.eval(`(() => {
    localStorage.clear();
    ${splitValue !== undefined ? `localStorage.setItem("codingpad.editorSplit", ${JSON.stringify(String(splitValue))});` : ""}
  })()`);
  await cdp.send("Page.reload", { ignoreCache: true });
  await cdp.waitFor(
    `Boolean(document.querySelector(".monaco-editor .view-line") && document.querySelector(".run-button"))`,
    `reloaded Monaco editor at ${width}x${height}`,
  );
  await cdp.eval(`document.fonts.ready`);
  await cdp.waitFor(
    `document.body.innerText.includes("No type problems")`,
    `mock LSP ready at ${width}x${height}`,
  );
  await sleep(250);
  await cdp.eval(`document.querySelector(".run-button").click()`);
  await cdp.waitFor(
    `document.querySelector(".results")?.textContent?.includes("Hello from CodingPad!")`,
    `Python script output at ${width}x${height}`,
  );
  await sleep(250);

  const metrics = await cdp.eval(`(() => {
    const workspace = document.querySelector(".workspace")?.getBoundingClientRect();
    const editor = document.querySelector(".editor-pane")?.getBoundingClientRect();
    const results = document.querySelector(".results-pane")?.getBoundingClientRect();
    const copy = document.querySelector('button[aria-label="Copy"]')?.getBoundingClientRect();
    const clear = document.querySelector('button[aria-label="Clear"]')?.getBoundingClientRect();
    const lang = document.querySelector(".context-lang b");
    const statusbar = document.querySelector(".statusbar")?.getBoundingClientRect();
    return {
      workspace: workspace && { right: Math.round(workspace.right), bottom: Math.round(workspace.bottom) },
      editor: editor && { width: Math.round(editor.width), height: Math.round(editor.height), right: Math.round(editor.right), bottom: Math.round(editor.bottom) },
      results: results && { width: Math.round(results.width), height: Math.round(results.height), right: Math.round(results.right), bottom: Math.round(results.bottom) },
      copy: copy && { width: Math.round(copy.width), right: Math.round(copy.right) },
      clear: clear && { width: Math.round(clear.width), right: Math.round(clear.right) },
      langTruncated: lang ? lang.scrollWidth > lang.clientWidth + 1 : null,
      statusbarBottom: statusbar ? Math.round(statusbar.bottom) : null,
    };
  })()`);

  if (metrics.results.right > width + 1) {
    throw new Error(`${filename}: results pane overflows right (${metrics.results.right} > ${width})`);
  }
  if (metrics.results.bottom > height + 1) {
    throw new Error(`${filename}: results pane overflows bottom (${metrics.results.bottom} > ${height})`);
  }
  if (!metrics.copy || metrics.copy.width < 16 || metrics.copy.right > width + 1) {
    throw new Error(`${filename}: Copy button clipped (${JSON.stringify(metrics.copy)})`);
  }
  if (!metrics.clear || metrics.clear.width < 16 || metrics.clear.right > width + 1) {
    throw new Error(`${filename}: Clear button clipped (${JSON.stringify(metrics.clear)})`);
  }
  if (metrics.langTruncated) {
    throw new Error(`${filename}: Language label is truncated`);
  }

  const outPath = path.join(outDir, filename);
  await cdp.screenshot(outPath);
  console.log("Captured", path.relative(REPO_ROOT, outPath), JSON.stringify(metrics));
}

async function loadCleanApp(cdp, url, width, height) {
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width,
    height,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await cdp.send("Page.navigate", { url });
  await cdp.waitFor(
    `Boolean(document.querySelector(".monaco-editor .view-line") && document.querySelector(".run-button"))`,
    `Monaco editor at ${width}x${height}`,
  );
  await cdp.eval(`localStorage.clear();`);
  await cdp.send("Page.reload", { ignoreCache: true });
  await cdp.waitFor(
    `Boolean(document.querySelector(".monaco-editor .view-line") && document.querySelector(".run-button"))`,
    `reloaded Monaco editor at ${width}x${height}`,
  );
  await cdp.eval(`document.fonts.ready`);
  await cdp.waitFor(
    `document.body.innerText.includes("No type problems")`,
    `mock LSP ready at ${width}x${height}`,
  );
  await sleep(250);
}

async function assertSidebarAndTableBounds(cdp, label, width, height, { expectBarsOn = false } = {}) {
  const report = await cdp.eval(`(() => {
    const W = ${width};
    const H = ${height};
    const issues = [];
    const rectOf = (el) => {
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return {
        left: Math.round(r.left),
        top: Math.round(r.top),
        right: Math.round(r.right),
        bottom: Math.round(r.bottom),
        width: Math.round(r.width),
        height: Math.round(r.height),
      };
    };
    const checkBox = (name, el, { minWidth = 0, minHeight = 0 } = {}) => {
      const r = rectOf(el);
      if (!r) {
        issues.push(\`missing \${name}\`);
        return null;
      }
      if (r.right > W + 1) issues.push(\`\${name} overflows right (\${r.right} > \${W})\`);
      if (r.bottom > H + 1) issues.push(\`\${name} overflows bottom (\${r.bottom} > \${H})\`);
      if (r.left < -1) issues.push(\`\${name} overflows left (\${r.left} < 0)\`);
      if (r.width < minWidth) issues.push(\`\${name} too narrow (\${r.width} < \${minWidth})\`);
      if (r.height < minHeight) issues.push(\`\${name} too short (\${r.height} < \${minHeight})\`);
      return r;
    };

    checkBox("sidebar", document.querySelector(".sidebar"), { minWidth: 180, minHeight: 200 });
    checkBox("sidebar-scroll", document.querySelector(".sidebar-scroll"), { minWidth: 150, minHeight: 110 });
    checkBox("workspace", document.querySelector(".workspace"), { minWidth: 180, minHeight: 200 });
    checkBox("editor-pane", document.querySelector(".editor-pane"), { minWidth: 150, minHeight: 100 });
    checkBox("results-pane", document.querySelector(".results-pane"), { minWidth: 150, minHeight: 100 });
    checkBox("statusbar", document.querySelector(".statusbar"), { minWidth: W - 2, minHeight: 24 });
    checkBox("run-button", document.querySelector(".run-button"), { minWidth: 50, minHeight: 24 });
    checkBox("copy-button", document.querySelector('button[aria-label="Copy"]'), { minWidth: 20, minHeight: 20 });
    checkBox("clear-button", document.querySelector('button[aria-label="Clear"]'), { minWidth: 20, minHeight: 20 });

    const explorerTab = document.querySelector('button[role="tab"]#sidebar-tab-explorer');
    const schemaTab = document.querySelector('button[role="tab"]#sidebar-tab-schema');
    checkBox("explorer-tab", explorerTab, { minWidth: 50, minHeight: 20 });
    checkBox("schema-tab", schemaTab, { minWidth: 50, minHeight: 20 });
    if (explorerTab && explorerTab.scrollWidth > explorerTab.clientWidth + 1) {
      issues.push("Explorer tab text truncated");
    }
    if (schemaTab && schemaTab.scrollWidth > schemaTab.clientWidth + 1) {
      issues.push("Schema tab text truncated");
    }

    checkBox("connections-manage", document.querySelector('button[aria-label="Connections"]'), { minWidth: 36, minHeight: 14 });
    checkBox("secrets-manage", document.querySelector('button[aria-label="Secrets"]'), { minWidth: 36, minHeight: 14 });

    const lang = document.querySelector(".context-lang b");
    if (lang && lang.scrollWidth > lang.clientWidth + 1) {
      issues.push("Language label truncated");
    }

    const barsBtn = document.querySelector(".bars-toggle");
    if (barsBtn) {
      checkBox("bars-toggle", barsBtn, { minWidth: 40, minHeight: 20 });
      if (barsBtn.scrollWidth > barsBtn.clientWidth + 1) {
        issues.push("Bars button truncated");
      }
    }
    // Results sits under the editor and scrolls, so the table footer can start
    // below the fold. Scroll it into view, check it, then restore the scroll.
    const resultsScroller = document.querySelector(".results");
    const savedScrollTop = resultsScroller ? resultsScroller.scrollTop : 0;
    for (const exportLabel of ["Export CSV", "Export Excel"]) {
      const btn = Array.from(document.querySelectorAll(".table-footer button")).find(
        (b) => b.textContent?.trim() === exportLabel,
      );
      if (btn) {
        btn.scrollIntoView({ block: "nearest" });
        checkBox(exportLabel, btn, { minWidth: 60, minHeight: 18 });
      }
    }
    if (resultsScroller) resultsScroller.scrollTop = savedScrollTop;

    if (${JSON.stringify(expectBarsOn)}) {
      const tracks = Array.from(document.querySelectorAll(".table-bar-track"));
      if (tracks.length === 0) {
        issues.push("Expected inline bars to be rendered when Bars is on");
      }
      for (const cell of document.querySelectorAll(".table-cell.numeric")) {
        const track = cell.querySelector(".table-bar-track");
        const val = cell.querySelector(".table-num-val");
        if (track && val) {
          const tr = track.getBoundingClientRect();
          const vr = val.getBoundingClientRect();
          if (tr.right > vr.left + 0.5) {
            issues.push(\`bar overlaps number (\${Math.round(tr.right)} > \${Math.round(vr.left)})\`);
          }
        }
      }
      // Verify id and year columns have NO bars even when Bars is on, and bar
      // tracks in any bar-eligible column share a fixed width independent of digit count.
      const headers = Array.from(document.querySelectorAll('.table-head [role="columnheader"]')).map((h) => h.textContent?.trim());
      const rows = Array.from(document.querySelectorAll(".table-row"));
      const columnBars = new Map();
      for (const row of rows) {
        const cells = Array.from(row.querySelectorAll('[role="cell"]'));
        headers.forEach((name, idx) => {
          const cell = cells[idx];
          if (!cell) return;
          const numVal = cell.querySelector(".table-num-val");
          if (numVal && numVal.scrollWidth > numVal.clientWidth + 1) {
            issues.push(\`Numeric value clipped in "\${name}": "\${numVal.textContent}" (\${numVal.scrollWidth} > \${numVal.clientWidth})\`);
          }
          const track = cell.querySelector(".table-bar-track");
          if ((name === "id" || name === "year" || name === "customerID" || name === "FiscalYearStart") && track) {
            issues.push(\`Excluded column "\${name}" rendered a bar\`);
          }
          if (track) {
            const fill = cell.querySelector(".table-bar-fill");
            const val = Number(numVal?.textContent);
            const list = columnBars.get(name) || [];
            list.push({
              value: val,
              trackWidth: track.getBoundingClientRect().width,
              fillWidth: fill ? fill.getBoundingClientRect().width : 0,
            });
            columnBars.set(name, list);
          }
        });
      }
      for (const [colName, samples] of columnBars.entries()) {
        const refTrack = samples[0].trackWidth;
        for (const sample of samples) {
          if (Math.abs(sample.trackWidth - refTrack) > 0.5) {
            issues.push(\`Column "\${colName}" bar track width varies across rows (\${sample.trackWidth.toFixed(1)} vs \${refTrack.toFixed(1)})\`);
          }
        }
        for (let i = 0; i < samples.length; i += 1) {
          for (let j = 0; j < samples.length; j += 1) {
            if (samples[i].value < samples[j].value && samples[i].fillWidth >= samples[j].fillWidth) {
              issues.push(\`Column "\${colName}" bar length inverted: \${samples[i].value} (\${samples[i].fillWidth.toFixed(1)}px) >= \${samples[j].value} (\${samples[j].fillWidth.toFixed(1)}px)\`);
            }
          }
        }
      }
    } else {
      for (const numVal of document.querySelectorAll(".table-num-val")) {
        if (numVal.scrollWidth > numVal.clientWidth + 1) {
          issues.push(\`Numeric value clipped with Bars off: "\${numVal.textContent}" (\${numVal.scrollWidth} > \${numVal.clientWidth})\`);
        }
      }
    }

    return {
      issues,
      sidebarScrollHeight: Math.round(document.querySelector(".sidebar-scroll")?.getBoundingClientRect().height ?? 0),
      sidebarBottomHeight: Math.round(document.querySelector(".sidebar-bottom")?.getBoundingClientRect().height ?? 0),
    };
  })()`);
  if (report.issues.length > 0) {
    throw new Error(`${label} (${width}x${height}) failed bounds check:\n  - ${report.issues.join("\n  - ")}`);
  }
  return report;
}

async function captureSidebarSuite(cdp, url, outDir, phase) {
  const sizes = [
    [1500, 920],
    [1200, 800],
    [901, 480],
    [800, 900],
    [640, 800],
  ];

  for (const [width, height] of sizes) {
    await loadCleanApp(cdp, url, width, height);
    // At <=640px the sidebar starts hidden; open it via the toggle to verify layout.
    if (width <= 640) {
      await cdp.eval(`document.querySelector(".sidebar-toggle").click()`);
      await cdp.waitFor(
        `!document.querySelector(".sidebar")?.hasAttribute("hidden")`,
        `sidebar opened at ${width}x${height}`,
      );
      await sleep(200);
    }

    // Run script so table dump appears in Results
    await cdp.eval(`document.querySelector(".run-button").click()`);
    await cdp.waitFor(
      `document.querySelector(".table") && document.querySelector(".results")?.textContent?.includes("5400")`,
      `table dump in Results at ${width}x${height}`,
    );
    await sleep(250);

    if (phase === "after") {
      const metrics = await assertSidebarAndTableBounds(cdp, `${phase}-${width}x${height}-explorer-table`, width, height);
      console.log("Bounds OK", `${width}x${height} (Bars off)`, JSON.stringify(metrics));
    }
    const shot = path.join(outDir, `${phase}-${width}x${height}-explorer-table.png`);
    await cdp.screenshot(shot);
    console.log("Captured", path.relative(REPO_ROOT, shot));

    if (phase === "after") {
      // Also verify Bars ON at every viewport size for zero bar/number overlap
      await cdp.eval(`document.querySelector(".bars-toggle").click()`);
      await cdp.waitFor(
        `document.querySelector(".bars-toggle")?.getAttribute("aria-pressed") === "true"`,
        `Bars toggle on at ${width}x${height}`,
      );
      await sleep(150);
      const barsMetrics = await assertSidebarAndTableBounds(
        cdp,
        `${phase}-${width}x${height}-bars-on`,
        width,
        height,
        { expectBarsOn: true },
      );
      console.log("Bounds OK", `${width}x${height} (Bars on)`, JSON.stringify(barsMetrics));
      if (width === 1500) {
        const barsShot = path.join(outDir, `${phase}-${width}x${height}-table-bars-on.png`);
        await cdp.screenshot(barsShot);
        console.log("Captured", path.relative(REPO_ROOT, barsShot));
      }
    }
  }

  // Feature shots at 1500x920
  await loadCleanApp(cdp, url, 1500, 920);
  if (phase === "before") {
    // Open orders.sql to show SchemaPanel in the sidebar on origin/master
    await cdp.eval(`(() => {
      const btn = Array.from(document.querySelectorAll(".sidebar button")).find(
        (b) => b.textContent?.trim() === "orders.sql",
      );
      btn?.click();
    })()`);
    await cdp.waitFor(
      `document.querySelector(".sidebar")?.textContent?.includes("main.orders")`,
      "SchemaPanel on master",
    );
    await sleep(250);
    const schemaBefore = path.join(outDir, `before-1500x920-schema.png`);
    await cdp.screenshot(schemaBefore);
    console.log("Captured", path.relative(REPO_ROOT, schemaBefore));
    return;
  }

  // After-only feature shots at 1500x920:
  // 1. Expand Samples
  await cdp.eval(`document.querySelector(".samples-toggle").click()`);
  await cdp.waitFor(
    `document.querySelector(".sidebar")?.textContent?.includes("Opening one makes an unsaved copy.")`,
    "Samples expanded",
  );
  await sleep(200);
  const samplesShot = path.join(outDir, `after-1500x920-samples-expanded.png`);
  await cdp.screenshot(samplesShot);
  console.log("Captured", path.relative(REPO_ROOT, samplesShot));

  // Collapse Samples back
  await cdp.eval(`document.querySelector(".samples-toggle").click()`);
  await sleep(100);

  // 2. Find scripts with results (triggered via Ctrl+P from inside Monaco!)
  await cdp.eval(`document.querySelector(".monaco-editor textarea")?.focus()`);
  await sleep(100);
  await cdp.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    modifiers: 2, // Ctrl
    key: "p",
    code: "KeyP",
    windowsVirtualKeyCode: 80,
  });
  await cdp.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    modifiers: 2,
    key: "p",
    code: "KeyP",
    windowsVirtualKeyCode: 80,
  });
  await cdp.waitFor(
    `document.activeElement === document.querySelector('input[aria-label="Find scripts"]')`,
    "Ctrl+P focuses Find scripts from Monaco",
  );
  await cdp.eval(`(() => {
    const input = document.querySelector('input[aria-label="Find scripts"]');
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
    setter.call(input, "re");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await cdp.waitFor(
    `document.querySelector(".find-results")?.textContent?.includes("retention.rs")`,
    "Find results rendered",
  );
  await sleep(200);
  const findShot = path.join(outDir, `after-1500x920-find.png`);
  await cdp.screenshot(findShot);
  console.log("Captured", path.relative(REPO_ROOT, findShot));

  // Clear Find via Escape
  await cdp.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
    windowsVirtualKeyCode: 27,
  });
  await cdp.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
    windowsVirtualKeyCode: 27,
  });
  await cdp.waitFor(
    `!document.querySelector(".find-results")`,
    "Find cleared on Escape",
  );

  // 3. Schema tab with sample connection (open orders.sql, then click Schema tab, expand main.orders)
  await cdp.eval(`(() => {
    const btn = Array.from(document.querySelectorAll(".sidebar .tree-file")).find(
      (b) => b.textContent?.includes("orders.sql"),
    );
    btn?.click();
  })()`);
  await cdp.waitFor(
    `document.querySelector(".context-connection.attached")?.textContent?.includes("codingpad-sample")`,
    "orders.sql attached to codingpad-sample",
  );
  await cdp.eval(`document.querySelector('#sidebar-tab-schema').click()`);
  await cdp.waitFor(
    `document.querySelector(".schema-panel")?.textContent?.includes("main.orders")`,
    "Schema panel visible",
  );
  await cdp.eval(`(() => {
    const btn = Array.from(document.querySelectorAll(".schema-table button")).find(
      (b) => b.textContent?.includes("main.orders"),
    );
    btn?.click();
  })()`);
  await cdp.waitFor(
    `document.querySelector(".schema-panel")?.textContent?.includes("customer_id")`,
    "main.orders columns expanded",
  );
  // Run SQL too so Results shows SQL table alongside Schema
  await cdp.eval(`document.querySelector(".run-button").click()`);
  await cdp.waitFor(
    `document.querySelector(".results")?.textContent?.includes("Northwind Co.")`,
    "SQL table result",
  );
  await sleep(200);
  const schemaShot = path.join(outDir, `after-1500x920-schema.png`);
  await cdp.screenshot(schemaShot);
  console.log("Captured", path.relative(REPO_ROOT, schemaShot));

  // 4. Switch back to Python tab + Explorer and capture Monaco hover tooltip
  await cdp.eval(`(() => {
    const tab = Array.from(document.querySelectorAll(".tab-open")).find(
      (b) => b.textContent?.includes("Scratch 1.py"),
    );
    tab?.click();
    document.querySelector("#sidebar-tab-explorer")?.click();
  })()`);
  await cdp.waitFor(
    `document.querySelector(".monaco-editor .view-line")?.textContent?.includes("dump")`,
    "Python tab active",
  );
  await sleep(250);
  const dumpBox = await cdp.eval(`(() => {
    const lines = Array.from(document.querySelectorAll(".monaco-editor .view-line"));
    for (const line of lines) {
      const text = line.textContent || "";
      if (!text.includes("dump")) continue;
      const walker = document.createTreeWalker(line, NodeFilter.SHOW_TEXT);
      let node;
      while ((node = walker.nextNode())) {
        const pos = (node.nodeValue || "").indexOf("dump");
        if (pos !== -1) {
          const range = document.createRange();
          range.setStart(node, pos);
          range.setEnd(node, pos + 4);
          const rect = range.getBoundingClientRect();
          if (rect.width > 0 && rect.height > 0) {
            return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
          }
        }
      }
    }
    return null;
  })()`);
  if (!dumpBox) throw new Error("Could not find 'dump' token in Monaco editor");
  await cdp.send("Input.dispatchMouseEvent", {
    type: "mouseMoved",
    x: dumpBox.x,
    y: dumpBox.y,
  });
  await cdp.waitFor(
    `(() => {
      const hover = document.querySelector(".monaco-hover:not(.hidden)");
      if (!hover) return false;
      const r = hover.getBoundingClientRect();
      return r.width > 20 && r.height > 10 && hover.textContent.includes("dump");
    })()`,
    "Monaco hover tooltip",
    8000,
  );
  await sleep(200);
  const hoverShot = path.join(outDir, `after-1500x920-hover.png`);
  await cdp.screenshot(hoverShot);
  console.log("Captured", path.relative(REPO_ROOT, hoverShot));

  // 5. DOM-bounds probe for 99-vs-100 bar proportionality and unclipped wide decimals
  await cdp.eval(`(() => {
    const input = document.querySelector('input[aria-label="Find scripts"]');
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
    setter.call(input, "stats");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  })()`);
  await cdp.waitFor(
    `document.querySelector(".find-results")?.textContent?.includes("stats.py")`,
    "stats.py in Find results",
  );
  await cdp.eval(`document.querySelector(".find-results .find-result")?.click()`);
  await cdp.waitFor(
    `document.querySelector(".tab.active")?.textContent?.includes("stats.py")`,
    "stats.py tab active",
  );
  await cdp.eval(`document.querySelector(".run-button").click()`);
  await cdp.waitFor(
    `document.querySelector(".results")?.textContent?.includes("1234567890.123456")`,
    "bar-scale-probe table rendered",
  );
  await sleep(150);
  await assertSidebarAndTableBounds(cdp, "bar-scale-probe (Bars off)", 1500, 920, { expectBarsOn: false });
  await cdp.eval(`document.querySelector(".bars-toggle").click()`);
  await cdp.waitFor(
    `document.querySelector(".bars-toggle")?.getAttribute("aria-pressed") === "true"`,
    "bar-scale-probe Bars on",
  );
  await sleep(150);
  await assertSidebarAndTableBounds(cdp, "bar-scale-probe (Bars on)", 1500, 920, { expectBarsOn: true });
  const scaleProbe = await cdp.eval(`(() => {
    const rows = Array.from(document.querySelectorAll(".table-row"));
    const scoreCells = rows.map((r) => r.querySelectorAll('[role="cell"]')[2]);
    const track99 = scoreCells[0].querySelector(".table-bar-track").getBoundingClientRect().width;
    const fill99 = scoreCells[0].querySelector(".table-bar-fill").getBoundingClientRect().width;
    const track100 = scoreCells[1].querySelector(".table-bar-track").getBoundingClientRect().width;
    const fill100 = scoreCells[1].querySelector(".table-bar-fill").getBoundingClientRect().width;
    const wideVal = rows[0].querySelectorAll('[role="cell"]')[3].querySelector(".table-num-val");
    return {
      track99,
      fill99,
      track100,
      fill100,
      ratio: fill99 / fill100,
      wideClipped: wideVal.scrollWidth > wideVal.clientWidth + 1,
    };
  })()`);
  if (Math.abs(scaleProbe.track99 - scaleProbe.track100) > 0.5) {
    throw new Error(`Bar track width differed for 99 vs 100: ${JSON.stringify(scaleProbe)}`);
  }
  if (!(scaleProbe.fill99 < scaleProbe.fill100) || Math.abs(scaleProbe.ratio - 0.99) > 0.02) {
    throw new Error(`Bar fill not proportional for 99 vs 100: ${JSON.stringify(scaleProbe)}`);
  }
  if (scaleProbe.wideClipped) {
    throw new Error(`Wide decimal clipped: ${JSON.stringify(scaleProbe)}`);
  }

  // Scroll to page 2 where `lateWide` jumps from 1-digit values (1..9) to 1234567890.123456.
  await cdp.eval(`(() => {
    const vp = document.querySelector(".table-viewport");
    vp.scrollTop = 100 * 27;
    vp.dispatchEvent(new Event("scroll"));
  })()`);
  await cdp.waitFor(
    `Array.from(document.querySelectorAll(".table-row")).some((r) => r.querySelectorAll('[role="cell"]')[4]?.textContent?.includes("1234567890.123456"))`,
    "page-2 wide decimal rendered",
  );
  await sleep(150);
  const page2BarsOn = await cdp.eval(`(() => {
    const rows = Array.from(document.querySelectorAll(".table-row"));
    const findRowById = (id) => rows.find((r) => r.querySelectorAll('[role="cell"]')[0]?.textContent?.trim() === String(id));
    const r201 = findRowById(201);
    const r202 = findRowById(202);
    const r203 = findRowById(203);
    const lateWideCell = r201.querySelectorAll('[role="cell"]')[4];
    const lateWideVal = lateWideCell.querySelector(".table-num-val");
    const lateWideTrack = lateWideCell.querySelector(".table-bar-track");
    const lateWideFill = lateWideCell.querySelector(".table-bar-fill");
    const lateSevenFill = r202.querySelectorAll('[role="cell"]')[4].querySelector(".table-bar-fill");
    const score50Fill = r201.querySelectorAll('[role="cell"]')[2].querySelector(".table-bar-fill");
    const score250Fill = r202.querySelectorAll('[role="cell"]')[2].querySelector(".table-bar-fill");
    const scoreNegTrack = r203.querySelectorAll('[role="cell"]')[2].querySelector(".table-bar-track");
    const tr = lateWideTrack.getBoundingClientRect();
    const vr = lateWideVal.getBoundingClientRect();
    return {
      wideScrollWidth: lateWideVal.scrollWidth,
      wideClientWidth: lateWideVal.clientWidth,
      wideClipped: lateWideVal.scrollWidth > lateWideVal.clientWidth + 1,
      barOverlaps: tr.right > vr.left + 0.5,
      lateSevenRatio: lateSevenFill.getBoundingClientRect().width / lateWideFill.getBoundingClientRect().width,
      score50Ratio: score50Fill.getBoundingClientRect().width / score250Fill.getBoundingClientRect().width,
      negHasBar: Boolean(scoreNegTrack),
    };
  })()`);
  if (page2BarsOn.wideClipped || page2BarsOn.barOverlaps) {
    throw new Error(`Page-2 wide decimal failed with Bars on: ${JSON.stringify(page2BarsOn)}`);
  }
  if (Math.abs(page2BarsOn.lateSevenRatio - 7 / 9) > 0.03) {
    throw new Error(`Page-2 wide decimal rescaled page-0 bars: ${JSON.stringify(page2BarsOn)}`);
  }
  if (Math.abs(page2BarsOn.score50Ratio - 0.5) > 0.03 || page2BarsOn.negHasBar) {
    throw new Error(`Page-2 score bar scaling failed: ${JSON.stringify(page2BarsOn)}`);
  }

  // Also verify page-2 wide decimal is unclipped with Bars OFF.
  await cdp.eval(`document.querySelector(".bars-toggle").click()`);
  await cdp.waitFor(
    `document.querySelector(".bars-toggle")?.getAttribute("aria-pressed") === "false"`,
    "bar-scale-probe Bars off on page 2",
  );
  await sleep(150);
  const page2BarsOff = await cdp.eval(`(() => {
    const rows = Array.from(document.querySelectorAll(".table-row"));
    const r201 = rows.find((r) => r.querySelectorAll('[role="cell"]')[0]?.textContent?.trim() === "201");
    const lateWideVal = r201.querySelectorAll('[role="cell"]')[4].querySelector(".table-num-val");
    return {
      wideScrollWidth: lateWideVal.scrollWidth,
      wideClientWidth: lateWideVal.clientWidth,
      wideClipped: lateWideVal.scrollWidth > lateWideVal.clientWidth + 1,
    };
  })()`);
  if (page2BarsOff.wideClipped) {
    throw new Error(`Page-2 wide decimal clipped with Bars off: ${JSON.stringify(page2BarsOff)}`);
  }
  console.log("Bar scale & wide decimal probe OK", JSON.stringify({ scaleProbe, page2BarsOn, page2BarsOff }));
}

async function main() {
  const { phase, suite, chromePath } = parseArgs(process.argv.slice(2));
  const outDir = outDirForSuite(suite);
  if (!fs.existsSync(path.join(DIST_DIR, "index.html"))) {
    throw new Error(`Missing build output at ${DIST_DIR}. Run 'npm --prefix apps/desktop run build' first.`);
  }
  fs.mkdirSync(outDir, { recursive: true });
  const chromeBin = findChrome(chromePath);
  const { server, url } = await startStaticServer(DIST_DIR);
  const chrome = await launchChrome(chromeBin);
  const cdp = new CdpClient(chrome.pageWsUrl);
  try {
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
      source: createTauriMockScript(suite),
    });
    if (suite === "sidebar") {
      await captureSidebarSuite(cdp, url, outDir, phase);
    } else {
      for (const [width, height] of [
        [1500, 920],
        [800, 900],
      ]) {
        await captureViewport(cdp, url, outDir, phase, width, height);
      }
      if (phase === "after") {
        await captureEdgeCase(cdp, url, outDir, "after-1200x800-split85.png", 1200, 800, 0.85);
        await captureEdgeCase(cdp, url, outDir, "after-901x480-results.png", 901, 480);
        await captureEdgeCase(cdp, url, outDir, "after-901x480-split85.png", 901, 480, 0.85);
        await captureEdgeCase(cdp, url, outDir, "after-900x480-stacked-split85.png", 900, 480, 0.85);
      }
    }
  } finally {
    cdp.close();
    chrome.proc.kill("SIGTERM");
    server.close();
    fs.rmSync(chrome.userDataDir, { recursive: true, force: true });
  }
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
