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
const OUT_DIR = path.join(REPO_ROOT, "docs", "screenshots", "concept-03");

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
  let chromePath = process.env.CHROME_PATH || "";
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === "--phase" && argv[i + 1]) {
      phase = argv[++i];
    } else if (argv[i] === "--chrome" && argv[i + 1]) {
      chromePath = argv[++i];
    }
  }
  return { phase, chromePath };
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

function createTauriMockScript() {
  return `(() => {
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
          case "list_connections":
            return [
              { id: "conn-1", name: "analytics-pg", kind: "postgres" },
            ];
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
            ];
          case "read_script":
            return {
              path: args.path,
              name: args.path.split("/").pop(),
              source: "from codingpad import dump\\nprint('Loaded')\\n",
            };
          case "run_script": {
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

async function captureViewport(cdp, url, phase, width, height) {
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
  const resultsShot = path.join(OUT_DIR, `${phase}-${width}x${height}-results.png`);
  await cdp.screenshot(resultsShot);
  console.log("Captured", path.relative(REPO_ROOT, resultsShot));

  // 2. Hide sidebar -> capture sidebar hidden
  await cdp.eval(`document.querySelector(".sidebar-toggle").click()`);
  await cdp.waitFor(
    `document.querySelector(".sidebar")?.hasAttribute("hidden")`,
    "sidebar hidden",
  );
  await sleep(250);
  const hiddenShot = path.join(OUT_DIR, `${phase}-${width}x${height}-sidebar-hidden.png`);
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
  const hoverShot = path.join(OUT_DIR, `${phase}-${width}x${height}-hover.png`);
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
  const completionsShot = path.join(OUT_DIR, `${phase}-${width}x${height}-completions.png`);
  await cdp.screenshot(completionsShot);
  console.log("Captured", path.relative(REPO_ROOT, completionsShot));
}

async function captureEdgeCase(cdp, url, filename, width, height, splitValue) {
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

  const outPath = path.join(OUT_DIR, filename);
  await cdp.screenshot(outPath);
  console.log("Captured", path.relative(REPO_ROOT, outPath), JSON.stringify(metrics));
}

async function main() {
  const { phase, chromePath } = parseArgs(process.argv.slice(2));
  if (!fs.existsSync(path.join(DIST_DIR, "index.html"))) {
    throw new Error(`Missing build output at ${DIST_DIR}. Run 'npm --prefix apps/desktop run build' first.`);
  }
  fs.mkdirSync(OUT_DIR, { recursive: true });
  const chromeBin = findChrome(chromePath);
  const { server, url } = await startStaticServer(DIST_DIR);
  const chrome = await launchChrome(chromeBin);
  const cdp = new CdpClient(chrome.pageWsUrl);
  try {
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
      source: createTauriMockScript(),
    });
    for (const [width, height] of [
      [1500, 920],
      [800, 900],
    ]) {
      await captureViewport(cdp, url, phase, width, height);
    }
    if (phase === "after") {
      await captureEdgeCase(cdp, url, "after-1200x800-split85.png", 1200, 800, 0.85);
      await captureEdgeCase(cdp, url, "after-901x480-results.png", 901, 480);
      await captureEdgeCase(cdp, url, "after-901x480-split85.png", 901, 480, 0.85);
      await captureEdgeCase(cdp, url, "after-900x480-stacked-split85.png", 900, 480, 0.85);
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
