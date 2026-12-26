// The values of a paused script, as Bun's inspector describes them, in the form
// of the Debug Adapter Protocol. Reading them runs none of the script's code,
// except that Bun describes an error with the error's own toString.
import { dumpString } from "./dumpString.ts";

type Json = Record<string, any>;
type Send = (method: string, params: Json) => Promise<Json>;

/** Something with a name. `remote` is undefined for an accessor, whose value would take running it. */
export type Row = { name: string; remote: Json | undefined };

export type Variable = {
  name: string;
  value: string;
  type: string;
  variablesReference: number;
  namedVariables?: number;
  indexedVariables?: number;
  /** A string's whole length, when `value` has only its start. */
  length?: number;
};

type Container = {
  /** Its items, such as an array's, which come before its named rows. */
  size: number;
  items?: (start: number, end: number) => Promise<Row[]>;
  named: (end: number) => Promise<Row[]>;
};

/** What Bun is to keep until the script resumes. */
const GROUP = "codingpad";
const PAGE = 100;
const MAX_LINE = 200;
/** Of an error, which has all of its own properties hidden. Others only say where it is from. */
const ERROR_PROPERTIES = new Set(["message", "cause", "errors", "stack"]);
const COLLECTIONS = new Set(["map", "set", "weakmap", "weakset"]);
/** What Bun 1.4 says of a built-in iterator, which it fails to describe. */
const ITERATOR = "ReferenceError: Symbol.toStringTag is not defined";

function line(text: string) {
  const short = text.replace(/\s+/g, " ");
  return short.length > MAX_LINE ? `${short.slice(0, MAX_LINE)}…` : short;
}

function typeName({ subtype, className }: Json): string {
  return subtype === "proxy" ? "Proxy" : className ?? "Object";
}

/** A function without its body, unless it is an arrow function, which has little else. */
function signature(source: string) {
  if (/^(?:async )?(?:\([^)]*\)|[\p{ID_Continue}$]+) =>/u.test(source)) return source;
  const [, async = "", head] = /^(async )?(?:function ?)?([^]*?\)) \{/.exec(source) ?? [undefined, undefined, source];
  return async + head;
}

/** A property's name as code would have it. */
function propertyName({ name, symbol }: Json): string {
  if (symbol) return `[${line(name)}]`;
  return /^(?:#?[\p{ID_Start}$_][\p{ID_Continue}$]*|\d+)$/u.test(name) ? name : line(JSON.stringify(name));
}

export class Values {
  #containers: Container[] = [];

  /** `helper` is the name of the kernel's debugHelper. */
  constructor(private readonly send: Send, private readonly helper: string) {}

  /** Let go of everything, as the script is about to resume. */
  release() {
    this.#containers = [];
    return this.send("Runtime.releaseObjectGroup", { objectGroup: GROUP });
  }

  /** Evaluate JavaScript in a frame. It can neither pause the script nor end the pause. */
  async evaluate(callFrameId: string, expression: string): Promise<{ result: Json; wasThrown: boolean }> {
    const { result, wasThrown } = await this.send("Debugger.evaluateOnCallFrame", {
      callFrameId, expression, objectGroup: GROUP, doNotPauseOnExceptionsAndMuteConsole: true,
    });
    return { result, wasThrown };
  }

  /** Call one of the helper's functions with a value. `byValue` asks for data rather than for an object. */
  async call(method: string, { objectId }: Json, rest: number[] = [], byValue = false): Promise<Json> {
    const { result, wasThrown } = await this.send("Runtime.callFunctionOn", {
      objectId,
      functionDeclaration: `function () { return ${this.helper}.${method}(${["this", ...rest].join(", ")}); }`,
      returnByValue: byValue,
      doNotPauseOnExceptionsAndMuteConsole: true,
    });
    if (wasThrown) throw new Error(line(result.description ?? String(result.value)));
    return result;
  }

  // --- Rows -------------------------------------------------------------------

  /** An object's own properties, without the hidden ones unless they are `isShown`. Reads as many as it is asked for. */
  properties(objectId: string, isShown = (_name: string) => false): Container["named"] {
    const rows: Row[] = [];
    let offset = 0;
    let done = false;
    return async (end) => {
      while (!done && rows.length < end) {
        const { properties, internalProperties = [] } = await this.send("Runtime.getProperties", {
          objectId, ownProperties: true, fetchStart: offset, fetchCount: PAGE,
        });
        // What a promise or a proxy has inside, if it is one.
        if (offset === 0) rows.push(...internalProperties.map(({ name, value }: Json) => ({ name: `[[${name}]]`, remote: value })));
        const own = (properties as Json[]).filter(({ name, enumerable }) => name !== "__proto__" || enumerable);
        rows.push(...own
          .filter(({ name, enumerable, isPrivate }) => enumerable || isPrivate || isShown(name))
          .map((property) => ({ name: propertyName(property), remote: property.value })));
        offset += PAGE;
        done = own.length < PAGE;
      }
      return rows;
    };
  }

  /** The elements of an array that has no holes. */
  async elements({ objectId }: Json): Promise<Json[]> {
    const values: Json[] = [];
    for (;;) {
      const { properties } = await this.send("Runtime.getProperties", {
        objectId, ownProperties: true, fetchStart: values.length, fetchCount: PAGE,
      });
      const page = (properties as Json[]).filter(({ name }) => name !== "__proto__");
      values.push(...page.map(({ value }) => value));
      if (page.length < PAGE) return values;
    }
  }

  /** Read what the helper's `slots` gives. */
  async #slots(slots: Json, toName: (key: Json) => string): Promise<Row[]> {
    const values = await this.elements(slots);
    return Array.from({ length: values.length / 3 }, (_, index) => {
      const [key, accessor, remote] = values.slice(index * 3);
      return { name: toName(key), remote: accessor.value ? undefined : remote };
    });
  }

  async #entries(objectId: string, start: number, end: number): Promise<Row[]> {
    const { entries } = await this.send("Runtime.getCollectionEntries", {
      objectId, objectGroup: GROUP, fetchStart: start, fetchCount: end - start,
    });
    return Promise.all((entries as Json[]).map(async ({ key, value }, index) => {
      if (!key) return { name: `[${start + index}]`, remote: value };
      if (!key.objectId) return { name: `[${line(this.#text(key))}]`, remote: value };
      // The key can be expanded too.
      const rows = [{ name: "key", remote: key }, { name: "value", remote: value }];
      return { name: `entry ${start + index}`, remote: { type: "entry", text: `${this.#text(key)} => ${line(this.#text(value))}`, rows } };
    }));
  }

  /** Make rows that can be read as a page of variables. */
  list(rows: Row[]): number {
    return this.#refer({ size: 0, named: async () => rows });
  }

  #refer(container: Container) {
    return this.#containers.push(container);
  }

  /** A page of what a variable or a scope has. */
  async page(reference: number, start = 0, count = PAGE): Promise<Variable[]> {
    const container = this.#containers[reference - 1];
    if (!container) throw new Error("Variables are not available for this pause.");
    const end = start + count;
    const { size, items, named } = container;
    const rows = items && start < size ? await items(start, Math.min(end, size)) : [];
    if (end > size) rows.push(...(await named(end - size)).slice(Math.max(0, start - size), end - size));
    return Promise.all(rows.map((row) => this.describe(row)));
  }

  // --- Values -----------------------------------------------------------------

  /** A value on one line. */
  #text(remote: Json): string {
    const { type, subtype, value, description = "", size, text } = remote;
    if (text !== undefined) return text;
    if (subtype === "null") return "null";
    if (type === "undefined") return type;
    if (type === "string") return value === ITERATOR ? "Iterator" : JSON.stringify(value);
    if (type === "boolean") return String(value);
    if (type === "function") {
      return subtype === "class" ? line(/^class[^{]*/.exec(description)![0].trim()) : `ƒ ${line(signature(description))}`;
    }
    if (subtype === "array" || COLLECTIONS.has(subtype)) return `${typeName(remote)}(${size ?? 0})`;
    if (type === "object" && !["error", "regexp", "date"].includes(subtype)) return line(typeName(remote));
    return line(description);
  }

  /** A row as a variable, which can be expanded until the script resumes. */
  async describe({ name, remote }: Row): Promise<Variable> {
    if (!remote) return { name, value: "[Accessor]", type: "accessor", variablesReference: 0 };
    const { type, subtype, objectId, value } = remote;
    const plain = { name, value: this.#text(remote), type: subtype === "null" ? "null" : type as string, variablesReference: 0 };
    if (type === "entry") return { ...plain, variablesReference: this.list(remote.rows), namedVariables: 2 };
    if (type === "string") {
      if (value === ITERATOR) return { ...plain, type: "Iterator" };
      const { v, truncated, total } = dumpString(value);
      return truncated ? { ...plain, value: JSON.stringify(v), length: total } : plain;
    }
    if (!objectId || type === "symbol") return plain;
    if (type === "function") {
      if (subtype !== "class") return plain;
      return { ...plain, type: "class", variablesReference: this.#refer({ size: 0, named: this.properties(objectId) }) };
    }
    const object = { ...plain, type: line(typeName(remote)) };
    if (subtype === "regexp") return object;
    if (subtype === "date") {
      // The description leaves out the milliseconds. An invalid date has nothing else.
      const iso = await this.call("date", remote).catch(() => undefined);
      return typeof iso?.value === "string" ? { ...object, value: iso.value } : object;
    }
    const container = await this.#container(remote);
    const variable: Variable = { ...object, variablesReference: this.#refer(container) };
    if (!container.items) return variable;
    // The rest of a long array would take looking at all of its keys.
    const named = await container.named(Infinity);
    return { ...variable, indexedVariables: container.size, ...(named.length ? { namedVariables: named.length } : {}) };
  }

  async #container(remote: Json): Promise<Container> {
    const { subtype, className, objectId, size = 0 } = remote;
    if (subtype === "array") {
      const named = className === "Array" && size <= PAGE
        ? await this.#slots(await this.call("named", remote, [size]), ({ value }) => propertyName({ name: value }))
        : [];
      return {
        size,
        items: async (start, end) =>
          this.#slots(await this.call("items", remote, [start, end]), ({ value }) => `[${value}]`),
        named: async () => named,
      };
    }
    const named = this.properties(objectId, (name) => subtype === "error" && ERROR_PROPERTIES.has(name));
    if (!COLLECTIONS.has(subtype)) return { size: 0, named };
    return { size, items: (start, end) => this.#entries(objectId, start, end), named };
  }
}
