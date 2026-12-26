// Runs one script for Debug. Bun's inspector can't see into a worker, so unlike
// in kernel.ts the script runs on this process's main thread, and the process is
// never used for another run. Its results can be expanded until it is closed.
import { once } from "node:events";
import { createConnection } from "node:net";
import { debugHelper } from "./debugHelper.ts";
import { missingHandle, type PageRequest } from "./dump.ts";
import { encodeMessage, exitedEarly } from "./message.ts";
import { run, type KernelPort, type Script } from "./run.ts";

type Request =
  | { id: number; method: "run"; params: Omit<Script, "runId"> }
  | { id: number; method: "expand" | "export_rows"; params: PageRequest };
type Reply = { ok: boolean } | { id: number } | { disposed: true } | { method: string; params: object };

// A process that the script forks inherits these, and would wait for a debugger.
process.execArgv = process.execArgv.filter((argument) => !argument.startsWith("--inspect"));

const { port, token, helper } = JSON.parse(await Bun.stdin.text()) as { port: number; token: string; helper: string };
const socket = createConnection({ host: "127.0.0.1", port });
await once(socket, "connect");
socket.setNoDelay(true);
socket.write(Buffer.from(token, "hex"));

/** Lets the bridge see, before it is needed, how this version of Bun reports a function. */
function probe() {
  debugger;
}
probe();

let runId: number | undefined;
let answer: Parameters<KernelPort["on"]>[1] | undefined;

function send(message: object) {
  socket.write(encodeMessage(message));
}

function notify(method: string, params: object) {
  if (runId !== undefined) send({ method, params: { runId, ...params } });
}

const helpers = debugHelper((failure) => notify("breakpoint_error", failure));
Object.defineProperty(globalThis, helper, { value: helpers });

function finish(ok: boolean) {
  const id = runId;
  notify("run_finished", { ok });
  runId = undefined;
  send({ id, result: { ok } });
}

const kernelPort: KernelPort = {
  postMessage(message) {
    const reply = message as Reply;
    if ("ok" in reply) {
      if (runId !== undefined) finish(reply.ok);
    } else if ("method" in reply) {
      const written = reply.method === "stream" || reply.method === "dump";
      notify(reply.method, written && helpers.isEvaluating ? { ...reply.params, origin: "evaluate" } : reply.params);
    } else if ("id" in reply) {
      send(reply);
    } else {
      process.exit(0);
    }
  },
  on(_event, listener) { answer = listener; },
};

function start({ id, params }: Extract<Request, { method: "run" }>) {
  const { connection, sql_server_driver, secrets, secret_errors, ...script } = params;
  runId = id;
  const credentials = { connection, sql_server_driver, secrets, secret_errors };
  run(kernelPort, { ...script, runId: id, credentials }).catch(fail);
}

/** End the run as kernel.ts does when an error stops its worker. */
function fail(error: unknown) {
  notify("stream", { stream: "stderr", text: String(error) + "\n" + exitedEarly(1) });
  finish(false);
  socket.end(() => process.exit(1));
}

for (const event of ["uncaughtException", "unhandledRejection"] as const) {
  process.on(event, (error: unknown) => {
    // After the run an error is dropped, as in Run, so that its results stay.
    if (runId !== undefined && process.listenerCount(event) === 1) fail(error);
  });
}

process.on("exit", (code) => {
  if (runId === undefined) return;
  notify("stream", { stream: "stderr", text: exitedEarly(code) });
  finish(false);
});

// Split on "\n" alone: node:readline also ends lines at U+2028, which JSON allows.
let buffered = "";
socket.setEncoding("utf8");
socket.on("data", (text: string) => {
  const lines = (buffered + text).split("\n");
  buffered = lines.pop()!;
  for (const line of lines) {
    const request = JSON.parse(line) as Request;
    if (request.method === "run") start(request);
    else if (answer) answer(request);
    else send({ id: request.id, error: { code: -32001, message: missingHandle } });
  }
});
socket.on("error", () => process.exit(1));
socket.on("close", () => {
  if (!answer) process.exit(0);
  // Let suspended generators release what they hold. The host ends a stuck one.
  answer({ method: "dispose" });
});
