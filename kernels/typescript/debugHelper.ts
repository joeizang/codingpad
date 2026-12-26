// What the bridge calls in the debug kernel: breakpoint conditions, and what
// Bun's inspector can't tell about a value. Except for conditions, `evaluating` and
// `describe`, none of it runs the script's code.
import { errorDetails } from "./errors.ts";
import { dump } from "./runtime.ts";

type Failure = { breakpoint: object; version: number; message: string };
type Conditions = { version: number; breakpoints: object[] };
/** What an object has at a key. An accessor's value would take running it. */
type Slot = [key: PropertyKey, accessor: boolean, value: unknown];

/** Why a condition can't even be tried. */
class InvalidCondition extends Error {}

// Taken before the script can replace them.
const { getOwnPropertyDescriptor, keys } = Object;
const { apply } = Reflect;
const { toISOString } = Date.prototype;
const { then } = Promise.prototype;

function errorText(error: unknown) {
  if (error instanceof InvalidCondition) return error.message;
  const { type, message } = errorDetails(error, "", "");
  return message ? `${type}: ${message}` : type;
}

function slots(value: object, names: Iterable<PropertyKey>) {
  const found: Slot[] = [];
  for (const name of names) {
    const slot = getOwnPropertyDescriptor(value, name);
    if (slot) found.push([name, !("value" in slot), slot.value]);
  }
  // In one array, as each object takes the bridge another request to read.
  return found.flat();
}

/** `report` sends the supervisor a condition that failed. */
export function debugHelper(report: (failure: Failure) => void) {
  const failed = new Set<string>();
  const identities = new WeakMap<object, number>();
  let lastIdentity = 0;
  let watched: number[] = [];
  return {
    /** For Evaluate, as Bun drops the script's own import if nothing uses it. */
    dump,
    /** Whether code from Evaluate or Watch is running, to label its output. */
    isEvaluating: false,
    /**
     * Run an expression from Evaluate or Watch. The script is paused and can't run
     * meanwhile. What the expression leaves for later runs when this is over.
     */
    evaluating<T>(expression: () => T): T {
      this.isEvaluating = true;
      try {
        return expression();
      } finally {
        this.isEvaluating = false;
      }
    },

    /** Whether the last conditions checked were true. */
    held: false,

    /** Whether to pause at a breakpoint of Bun's, given the conditions there. One that fails is not tried again. */
    stops(id: number, tests: (() => unknown)[], conditions: () => Conditions) {
      this.held = false;
      for (let index = 0; index < tests.length && !this.held; index++) {
        const key = `${id}:${index}`;
        if (failed.has(key)) continue;
        try {
          this.held = Boolean(tests[index]());
        } catch (error) {
          failed.add(key);
          const { version, breakpoints } = conditions();
          report({ version, breakpoint: breakpoints[index], message: errorText(error) });
        }
      }
      return this.held || watched.includes(id);
    },
    invalid(message: string): never {
      throw new InvalidCondition(message);
    },
    /** Pause at these breakpoints even if their conditions are false. */
    watch(ids: number[]) { watched = ids; },

    /** The items of an array from an index on. */
    items(array: object, start: number, end: number) {
      return slots(array, Array.from({ length: end - start }, (_, index) => start + index));
    },
    /** What a short array has besides its items. */
    named(array: object, length: number) {
      return slots(array, keys(array).filter((key) => !(/^\d+$/.test(key) && Number(key) < length)));
    },
    date(value: Date) { return apply(toISOString, value, []); },

    /** A number that only this very error has. */
    identify(error: object) {
      let identity = identities.get(error);
      if (identity === undefined) identities.set(error, identity = ++lastIdentity);
      return identity;
    },
    /** How many functions are on the stack or, as far as Bun knows, waiting for those that are. */
    stackDepth() {
      const { stackTraceLimit, prepareStackTrace } = Error;
      try {
        Error.stackTraceLimit = Infinity;
        // The script's own would run here.
        Error.prepareStackTrace = undefined;
        return new Error().stack?.split("\n").length ?? 0;
      } finally {
        Error.stackTraceLimit = stackTraceLimit;
        Error.prepareStackTrace = prepareStackTrace;
      }
    },
    describe(error: unknown) {
      const { type, message, causes } = errorDetails(error, "", "");
      return { type, message, causes };
    },
    /** A promise that only Evaluate made must not end the run when it is rejected. */
    handle(promise: unknown) { apply(then, promise, [undefined, () => {}]); },
  };
}
