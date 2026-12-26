// What the debug kernel and the bridge share about a script's text. Nothing here
// depends on Bun, so the desktop's tests can import it.

/** Pauses before the script's first statement, when its breakpoints can be set. */
export const FIRST_PAUSE = "debugger;";

/** What run.ts puts before a final expression to dump it. */
export const FINAL_DUMP_MODULE = "codingpad:internal";
export const FINAL_DUMP_PREFIX = `;(await import("${FINAL_DUMP_MODULE}")).dumpFinal((`;

/** Lines count from 1 and columns from 0. */
export type Position = { line: number; column: number };

export function escapeRegExp(text: string) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Just My Code: matches the URL of every script except this one. */
export function externalScripts(url: string) {
  return `^(?!${escapeRegExp(url)}$).*$`;
}

/** Whether two paths or `file:` URLs name the same script. */
export function sameScript(left: string, right: string, windows: boolean) {
  const [first, second] = [left, right].map((name) => {
    if (name.startsWith("file:")) {
      const path = name.replace(/^file:\/*(?=[A-Za-z]:|\/)/, "");
      try { name = decodeURIComponent(path); } catch { name = path; }
    }
    return windows ? name.replaceAll("/", "\\").toLowerCase() : name;
  });
  return first === second;
}

/** What ends a line for Bun, which counts U+2028 and U+2029 as JavaScript does. */
const BUN_LINE_END = /\r\n|[\n\r\u2028\u2029]/g;

/** A place in a source as Bun reports it. */
export function bunPosition(source: string, offset: number): Position {
  const lines = source.slice(0, offset).split(BUN_LINE_END);
  return { line: lines.length, column: lines.at(-1)!.length };
}

/** A script's lines as the editor shows them, with U+2028 and U+2029 inside a line. */
export function editorLines(source: string): string[] {
  return source.split(/\r\n|[\n\r]/);
}

/** Translate Bun's positions in a source to the editor's. */
export function bunToEditor(source: string): (position: Position) => Position {
  // Where each of Bun's lines starts in the editor.
  const starts: Position[] = [{ line: 1, column: 0 }];
  let previous = 0;
  for (const { 0: lineEnd, index } of source.matchAll(BUN_LINE_END)) {
    const { line, column } = starts.at(-1)!;
    const next = index + lineEnd.length;
    starts.push(/[\u2028\u2029]/.test(lineEnd)
      ? { line, column: column + next - previous }
      : { line: line + 1, column: 0 });
    previous = next;
  }
  return ({ line, column }) => {
    const start = starts[line - 1];
    // The kernel can add lines after the source.
    if (!start) return { line: starts.at(-1)!.line + line - starts.length, column };
    return { line: start.line, column: start.column + column };
  };
}

/**
 * Where the first pause goes. A shebang has to stay ahead of it. A script that is
 * nothing but a shebang has no such place.
 */
function firstPauseOffset(source: string): number | null {
  if (!source.startsWith("#!")) return 0;
  const lineEnd = source.matchAll(BUN_LINE_END).next().value;
  return lineEnd ? lineEnd.index + lineEnd[0].length : null;
}

/**
 * Add the first pause to a script. The code after it stays on its line, which is
 * `firstPauseLine`, but moves right by the length of the pause.
 */
export function withFirstPause(source: string): string {
  const offset = firstPauseOffset(source);
  return offset === null ? source : source.slice(0, offset) + FIRST_PAUSE + source.slice(offset);
}

/** Bun's line of a script's first pause, which is the same with and without it. */
export function firstPauseLine(source: string): number | null {
  const offset = firstPauseOffset(source);
  return offset === null ? null : offset > 0 ? 2 : 1;
}

type Segment = {
  /** In the JavaScript that Bun runs. Both count from 0, as in its inspector. */
  generatedLine: number;
  generatedColumn: number;
  /** In the source that Bun was given. Both count from 0. */
  line: number;
  column: number;
};

const BASE64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/** Decode the `mappings` of a source map with a single source. */
export function decodeMappings(mappings: string): Segment[] {
  const segments: Segment[] = [];
  let line = 0;
  let column = 0;
  mappings.split(";").forEach((entry, generatedLine) => {
    let generatedColumn = 0;
    for (const text of entry ? entry.split(",") : []) {
      const fields: number[] = [];
      let value = 0;
      let shift = 0;
      for (const digit of text) {
        const bits = BASE64.indexOf(digit);
        value |= (bits & 31) << shift;
        if (bits & 32) {
          shift += 5;
        } else {
          fields.push(value & 1 ? -(value >>> 1) : value >>> 1);
          value = shift = 0;
        }
      }
      generatedColumn += fields[0];
      if (fields.length < 4) continue;
      line += fields[2];
      column += fields[3];
      const previous = segments.at(-1);
      // Bun starts each generated line by repeating the position it was at,
      // which is not where the code on that line comes from.
      const repeats = generatedColumn === 0 && previous?.line === line && previous.column === column;
      if (!repeats) segments.push({ generatedLine, generatedColumn, line, column });
    }
  });
  return segments;
}

/** Generated code, and where the editor shows it. */
type Mapped = Pick<Segment, "generatedLine" | "generatedColumn"> & Position;

/** Translates between the editor's lines and the JavaScript that Bun runs. */
export class SourceMap {
  readonly #generated: Mapped[];
  /** What a breakpoint can be put on, in the order of the source. */
  readonly #original: Mapped[];

  /** `contents` is what Bun was given, with the first pause in it. */
  constructor(mappings: string, private readonly contents: string) {
    // A script that this one imports has no such pause.
    const pauseOffset = firstPauseOffset(contents);
    const hasPause = pauseOffset !== null && contents.startsWith(FIRST_PAUSE, pauseOffset);
    const pauseLine = hasPause ? firstPauseLine(contents) : null;
    // Take out what the kernel added, last first, to get the editor's text.
    const dumpOffset = contents.lastIndexOf(FINAL_DUMP_PREFIX);
    const dumpStart = dumpOffset < 0 ? null : bunPosition(contents, dumpOffset);
    let source = dumpOffset < 0
      ? contents
      : contents.slice(0, dumpOffset) + contents.slice(dumpOffset + FINAL_DUMP_PREFIX.length);
    if (hasPause) source = source.slice(0, pauseOffset) + source.slice(pauseOffset + FIRST_PAUSE.length);
    const toEditor = bunToEditor(source);

    const original: Mapped[] = [];
    this.#generated = decodeMappings(mappings).map(({ generatedLine, generatedColumn, line: index, column }) => {
      const line = index + 1;
      const isFirstPause = line === pauseLine && column < FIRST_PAUSE.length;
      if (line === dumpStart?.line && column > dumpStart.column) {
        column = Math.max(dumpStart.column, column - FINAL_DUMP_PREFIX.length);
      }
      if (line === pauseLine) column = Math.max(0, column - FIRST_PAUSE.length);
      const mapped = { generatedLine, generatedColumn, ...toEditor({ line, column }) };
      if (!isFirstPause) original.push(mapped);
      return mapped;
    });
    this.#original = original.sort((left, right) => left.line - right.line || left.column - right.column
      || left.generatedLine - right.generatedLine || left.generatedColumn - right.generatedColumn);
  }

  /** From the `data:` URL that Bun reports with a script, if it can be read. */
  static fromUrl(url: string | undefined): SourceMap | null {
    const data = /^data:application\/json[^,]*;base64,(.*)$/s.exec(url ?? "")?.[1];
    if (!data) return null;
    try {
      const json = new TextDecoder().decode(Uint8Array.from(atob(data), (byte) => byte.charCodeAt(0)));
      const { mappings, sourcesContent } = JSON.parse(json) as { mappings: string; sourcesContent?: string[] };
      return new SourceMap(mappings, sourcesContent?.[0] ?? "");
    } catch {
      return null;
    }
  }

  /** Whether the script has a name, which Bun would otherwise have made up. */
  mentions(name: string) {
    const word = `(?<![\\p{ID_Continue}$])${escapeRegExp(name)}(?![\\p{ID_Continue}$])`;
    return new RegExp(word, "u").test(this.contents);
  }

  /** The editor position of generated code. */
  toEditor(generatedLine: number, generatedColumn: number): Position | null {
    // The last segment that starts at or before the position.
    let low = 0;
    let high = this.#generated.length;
    while (low < high) {
      const middle = (low + high) >> 1;
      const segment = this.#generated[middle];
      const after = segment.generatedLine > generatedLine
        || segment.generatedLine === generatedLine && segment.generatedColumn > generatedColumn;
      if (after) high = middle;
      else low = middle + 1;
    }
    let segment = this.#generated[low - 1];
    // Code can start before the first segment of its line, once repeats are gone.
    const next = this.#generated[low];
    if (segment?.generatedLine !== generatedLine && next?.generatedLine === generatedLine) segment = next;
    return segment ? { line: segment.line, column: segment.column } : null;
  }

  /** The generated code to break on for an editor line: its own, or the next there is. */
  toGenerated(line: number): { line: number; column: number } | null {
    const segment = this.#original.find((candidate) => candidate.line >= line);
    if (!segment) return null;
    // A statement that starts a generated line may follow punctuation of its own.
    const startsLine = !this.#generated.some((other) =>
      other.generatedLine === segment.generatedLine && other.generatedColumn < segment.generatedColumn);
    return { line: segment.generatedLine, column: startsLine ? 0 : segment.generatedColumn };
  }
}
