/** One line of the kernel protocol. Rust's JSON decoder requires strings to contain well-formed Unicode. */
export function encodeMessage(message: object) {
  return JSON.stringify({ jsonrpc: "2.0", ...message }, (_, value) =>
    typeof value === "string" ? value.toWellFormed() : value,
  ) + "\n";
}

/** What a script that ends its worker or process is reported with. */
export function exitedEarly(code: number) {
  return `TypeScript worker exited before completing the run (${code}).\n`;
}
