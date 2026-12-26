# 02: Vision and scope

Decision numbers (D#) refer to [04-open-questions.md](04-open-questions.md). Terms follow [GLOSSARY.md](../GLOSSARY.md).

## One-liner
> An open-source, polyglot scratchpad: write a script in Python, C#, Rust, TypeScript or SQL, hit run, and *explore* the results, including your databases.

## Users (D1)
1. **Polyglot developers** who move between stacks and want one tool instead of four REPLs and a database client.
2. **Learners** who need runnable samples, rich output and a one-click setup.

## Principles
1. **Zero ceremony.** A script is one file. Dependencies are declared inline, and missing toolchains install in one click (D12).
2. **Native files.** Scripts are plain `.py`/`.cs`/`.rs`/`.ts`/`.sql` files that run without CodingPad (D10).
3. **One dump for every language.** The same rich, explorable output everywhere (D17, D22, D27).
4. **Instant feedback.** Warm kernels, a clean slate each run, and `cache()` for slow steps (D11, D38).
5. **Local-first and private.** No telemetry. Secrets stay in the OS vault (D23, D31).
6. **Free and open.** MIT OR Apache-2.0, with every feature included (D2).

## MVP feature set
- **Languages:** Python (uv), C# (in-memory Roslyn), Rust (shadow cargo projects), TypeScript (Bun), plus SQL scripts (D4, D18, D19, D5, D35).
- **Editor:** Monaco with language servers: basedpyright, Roslyn LSP, rust-analyzer and TypeScript 7 (D24, D26). TS/Python run despite type errors (D20).
- **Dump:** object trees with lazy nodes, virtualised tables, live updates, images, HTML, and CSV/Excel export. The last expression is auto-dumped (D22, D27).
- **Databases:** SQLite, PostgreSQL and SQL Server (D8). A database client in every language. Data contexts for C# (EF Core) and Python (SQLAlchemy 2.0) (D9).
- **Library:** a default library folder plus pinned folders (D21).
- **Secrets:** OS vault, with `secret("name")` (D23).
- **CLI:** `cpad run <script>` (D28), and `cpad mcp`, a local MCP server for the user's own agents, from 0.8 (D64, D76).
- **Learners:** built-in samples plus a bundled SQLite sample database (D14).
- **Platforms:** Development, milestone acceptance, and releases target Linux and
  Windows only. macOS is shelved, and the Homebrew cask stays at 0.4.0 (D85).
- **Distribution:** GitHub Releases, unsigned at first, with an update notice instead of an auto-updater (D29, D30).

## Milestones (D33, D34, D64, D74, D76)
Builds and tests run with `just`, locally and in GitHub Actions on Linux and Windows (D39, D43, D63).

| Milestone | Scope | Release |
|---|---|---|
| M1 | Foundations: skeleton first (D40), then full dump, run control, library, Python packages, basedpyright, `uv` install (D47). Closed by owner (D48) | |
| M2 | C# kernel: skeleton, full dump, run control, `#:package`/`#:property`/`#:sdk Web`, Roslyn LSP via shadow project, .NET SDK install (D49–D60). Closed by owner (D55) | |
| M3 | Databases: connections, schema panel, SQL scripts, database client, data contexts (Python + C#), secrets, export | |
| M4 | Polish: samples + sample DB, `cpad run`, update notice, "Report on GitHub", first-launch docs | **0.1 preview** |
| M5 | TypeScript (Bun) kernel | 0.2 |
| M6 | Rust kernel, shared build cache | 0.3 |
| M9 | C# debugger: Debug button, breakpoints, stepping, variables, call stack, conditional breakpoints, hover values, evaluate box, bundled dncdbg (D78–D84) | 0.4 |
| M10 | Python debugger, same feature set | 0.6 |
| M11 | Rust debugger, same feature set | 0.6 |
| M12 | TypeScript debugger, same feature set, with a debug adapter of CodingPad's own (D88) | 0.7 |
| M7 | MCP server: `cpad mcp` over stdio for the user's own agents, dump previews with paging, agent-gated connections, `Agent` library folder (D64–D70) | 0.8 |
| M8 | Scratchpad tools: clone, command palette, snippets, generated SQL, API samples, `bench()`, `chart()`, OAuth helper, regex tester | not assigned |

1.0 is not assigned to a milestone yet; it is reserved for a weighty milestone (D76).

## Debugger (D76–D82, D88)
All four scripting languages have a debugger. C# debugging shipped in 0.4, Python
and Rust debugging shipped together in 0.6, and TypeScript debugging ships in 0.7.
SQL scripts run through the database connection without a kernel, so they have no
debugger (D35, D76).
- A separate **Debug** button (F5); Run ignores breakpoints. Desktop app only.
- Margin breakpoints (conditional too), step over/into/out, continue, hover values, an evaluate box.
- Variables (built from the dump tree) and the call stack in a side panel on the right, shown only while debugging.
- Stepping stays inside your script. Breakpoints last while the tab is open.
- The C#, Python and Rust adapters are bundled in the installer. TypeScript's is part of CodingPad and runs on the user's Bun (D88).
- Stop while paused ends the session at once; the debug run's own kernel is discarded and the warm Run kernel keeps its `cache()` values (D81).
- Break on exceptions in C# and TypeScript, and on panics in Rust.
- A watch list, kept while the tab is open.

## Later, not yet scheduled
- `chart()` (D27).
- Data contexts for TypeScript (Drizzle) and Rust (D9). MySQL/MariaDB (D8). Drizzle and MySQL/MariaDB are on hold (D77).
- Speed work on the D38 targets, pushed to much later (D77).
- AI: bring-your-own-key, multi-provider including local models, with an MCP client for tools (D15, D64).
- Switch Python's language server to ty (D26). Bundled Chromium (CEF) once stable (D7).
- Code signing and auto-updates when budget allows (D30).

## Not planned
- Notebook/cells view (D16).
- Telemetry (D31).
- Collaboration and cloud hosting.
