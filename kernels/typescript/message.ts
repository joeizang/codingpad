/** One line of the kernel protocol. Rust's JSON decoder requires strings to contain well-formed Unicode. */
export function encodeMessage(message: object) {
  return JSON.stringify({ jsonrpc: "2.0", ...message }, (_, value) =>
    typeof value === "string" ? value.toWellFormed() : value,
  ) + "\n";
}

/**
 * The lines of a stream of JSON messages. Only "\n" ends one: node:readline also
 * splits at U+2028 and U+2029, which JSON allows in a string.
 */
export async function* messageLines(input: NodeJS.ReadStream) {
  let rest = "";
  for await (const text of input.setEncoding("utf8") as AsyncIterable<string>) {
    const lines = text.split("\n");
    lines[0] = rest + lines[0];
    rest = lines.pop()!;
    for (const line of lines) yield line.endsWith("\r") ? line.slice(0, -1) : line;
  }
}

/** What a script that ends its worker or process is reported with. */
export function exitedEarly(code: number) {
  return `TypeScript worker exited before completing the run (${code}).\n`;
}
