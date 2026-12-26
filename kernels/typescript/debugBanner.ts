// What Bun prints on standard error about its inspector. Nothing here depends on
// Bun, so the desktop's tests can import it.

/**
 * The inspector's WebSocket URL in what Bun has printed so far. Output arrives in
 * pieces, so a line counts only once it has ended.
 */
export function inspectorUrl(text: string): string | null {
  return /^[ \t]*(ws:\/\/127\.0\.0\.1:\d+\/[0-9a-f]+)[ \t]*\r?\n/m.exec(text)?.[1] ?? null;
}

/** The rest of the output. */
export function withoutBanner(text: string) {
  return text.replace(/^-+ Bun Inspector -+\r?\n|^(Listening( on unix:.*|:)|Inspect in browser:|\s+(ws:\/\/|https:\/\/debug\.bun\.sh).*)\r?\n/gm, "");
}
