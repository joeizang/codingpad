import { Console } from "node:console";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { Writable } from "node:stream";
import { StringDecoder } from "node:string_decoder";
import { cache, db, dump, html, image, live, secret, setDumpSink, setRunHelpers } from "./runtime.ts";
import { Dumps, type PageRequest } from "./dump.ts";
import { errorDetails } from "./errors.ts";
import { databaseSession, type Connection } from "./database.ts";
import {
  FINAL_DUMP_MODULE, FINAL_DUMP_PREFIX as prefix, FIRST_PAUSE, bunPosition, escapeRegExp, firstPauseLine,
  withFirstPause,
} from "./debugSource.ts";
import { parentPort, workerData } from "node:worker_threads";

type Credentials = {
  connection: Connection | null;
  sql_server_driver: string | null;
  secrets: Record<string, string>;
  secret_errors: Record<string, string>;
};

export type Script = {
  runId: number;
  source: string;
  path: string | null;
  /** For Debug, where an unsaved script is taken to be. */
  source_path?: string;
  /** Set for Debug. Bun takes a script that uses `require` for CommonJS, unless told otherwise. */
  debug?: { uses_require: boolean };
  final_expression: { start: number; end: number; append: boolean } | null;
} & Credentials;

type WorkerScript = Omit<Script, keyof Credentials> & { credentials: Credentials };

/** What the kernel is told about the run, and what it asks of its results. */
export type KernelPort = {
  postMessage(message: object): void;
  on(event: "message", listener: (message: { method: "dispose" } | {
    id: number; method: "expand" | "export_rows"; params: PageRequest;
  }) => void): unknown;
};

export async function run(port: KernelPort, {
  runId, source, path: scriptPath, source_path: sourcePath, final_expression: finalExpression, debug,
  credentials: { connection, sql_server_driver: sqlServerDriver, secrets, secret_errors: secretErrors },
}: WorkerScript) {
  // Bun refuses a shebang after a byte order mark in what a plugin gives it.
  if (source.startsWith("\uFEFF")) {
    source = source.slice(1);
    finalExpression &&= { ...finalExpression, start: finalExpression.start - 1, end: finalExpression.end - 1 };
  }
  let running = true;
  const notify = (method: string, params: object) => {
    if (running) port.postMessage({ method, params });
  };
  const capture = (stream: "stdout" | "stderr") => {
    const decoder = new StringDecoder("utf8");
    const emit = (text: string) => {
      if (text) notify("stream", { stream, text });
    };
    const output = new Writable({
      write(chunk: Buffer, _encoding, done) {
        emit(decoder.write(chunk));
        done();
      },
    });
    return { output, flush: () => emit(decoder.end()) };
  };
  const stdout = capture("stdout");
  const stderr = capture("stderr");
  process.stdout.write = stdout.output.write.bind(stdout.output);
  process.stderr.write = stderr.output.write.bind(stderr.output);
  globalThis.console = Object.assign(new Console({ stdout: stdout.output, stderr: stderr.output }), {
    write(...data: Parameters<typeof console.write>) {
      let bytes = 0;
      for (const value of data) {
        const chunk = typeof value === "string" ? Buffer.from(value) : Buffer.from(
          ArrayBuffer.isView(value) ? value.buffer : value,
          ArrayBuffer.isView(value) ? value.byteOffset : 0,
          value.byteLength,
        );
        stdout.output.write(chunk);
        bytes += chunk.length;
      }
      return bytes;
    },
  });

  const windows = process.platform === "win32";
  const resolvedPath = resolve(scriptPath ?? sourcePath ?? "scratch.ts");
  // Bun can normalize the drive letter when resolving a file URL.
  const path = windows ? resolvedPath.replace(/^[A-Z]:/, (drive) => drive.toLowerCase()) : resolvedPath;
  const location = (offset: number) => bunPosition(source, offset);
  const insertion = finalExpression && !finalExpression.append
    ? {
      ...location(finalExpression.start),
      length: prefix.length,
      endLine: location(finalExpression.end).line,
      endColumn: location(finalExpression.end).column
        + (location(finalExpression.end).line === location(finalExpression.start).line ? prefix.length : 0),
    }
    : undefined;
  const pauseLine = debug ? firstPauseLine(source) : null;
  const pause = pauseLine === null ? undefined : { line: pauseLine, length: FIRST_PAUSE.length };
  const dumps = new Dumps(runId, notify, (error) => errorDetails(error, path, source, insertion, pause));
  setDumpSink((value) => dumps.dump(value));
  let contents = finalExpression
    ? withFinalDump(source, finalExpression, prefix)
    : source;
  if (debug) {
    contents = withFirstPause(contents);
    // Its first pause would never be reached as CommonJS.
    if (debug.uses_require) contents += "\nexport {};";
  }
  const database = databaseSession(connection, sqlServerDriver);
  setRunHelpers({ db: database.db, secrets, secretErrors });
  Object.assign(globalThis, { db, secret });

  // Match only the editor snapshot. Bun's runtime onLoad expects a result
  // for every match, so unrelated files must fall through before the hook.
  const pattern = windows ? path.split(/[\\/]/).map(escapeRegExp).join("[\\\\/]") : escapeRegExp(path);
  const filter = new RegExp(`^${pattern}$`, windows ? "i" : "");
  Bun.plugin({
    name: "CodingPad script",
    setup(builder) {
      builder.module("codingpad", () => ({ loader: "object", exports: { cache, db, dump, html, image, live, secret } }));
      builder.module(FINAL_DUMP_MODULE, () => ({
        loader: "object",
        exports: { dumpFinal: (value: unknown) => { if (value !== undefined) dump(value); } },
      }));
      builder.onResolve({ filter }, () => ({ path, namespace: "file" }));
      builder.onLoad({ filter }, () => ({ loader: "ts", contents }));
    },
  });
  let ok = true;
  try {
    await import(pathToFileURL(path).href);
  } catch (error) {
    ok = false;
    notify("dump", { node: dumps.error(error) });
  }
  await dumps.finish();
  try {
    await database.close();
  } catch (error) {
    ok = false;
    notify("dump", { node: dumps.error(error) });
  }
  stdout.flush();
  stderr.flush();
  running = false;

  if (dumps.canExpand) {
    port.on("message", async (request) => {
      if (request.method === "dispose") {
        await dumps.dispose();
        port.postMessage({ disposed: true });
      } else {
        port.postMessage({ id: request.id, ...await dumps.page(request.params, request.method === "export_rows") });
      }
    });
  }
  port.postMessage({ ok, retain: dumps.canExpand });
}

function withFinalDump(source: string, { start, end, append }: NonNullable<Script["final_expression"]>, prefix: string) {
  const expression = source.slice(start, end);
  const wrapped = `${prefix}${expression}))`;
  // Leave directive prologues in place. Only their literal value is appended.
  return append
    ? `${source}\n${wrapped};`
    : source.slice(0, start) + wrapped + source.slice(end);
}

if (parentPort) {
  parentPort.ref();
  // User modules can import workerData. Keep credentials in this run's closure.
  const { credentials, ...script } = workerData as WorkerScript;
  delete workerData.credentials;
  await run(parentPort, { ...script, credentials });
}
