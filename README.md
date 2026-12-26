# CodingPad

CodingPad is a desktop scratchpad for **Python, C#, TypeScript, Rust, and SQL**.
Write a short script, run it, and inspect the output beside your code. Use it
to try an idea, explore a database, or save a script you want to run again.

## Install CodingPad

Download the installer for your operating system from the
[latest release](https://github.com/joeizang/codingpad/releases/latest).

CodingPad releases support Linux and Windows. macOS is shelved for now (D85);
0.4.0 was the last release with Mac disk images.

### Windows

Run the `_x64-setup.exe` installer. If Windows shows a SmartScreen prompt, see
the [first-launch steps for Windows](TECHNICAL_REFERENCE.md#windows).

### Linux

Install the `.deb` on Debian or Ubuntu, or the `.rpm` on Fedora. For the
AppImage, make the downloaded file executable and open it. See the
[Linux install commands](TECHNICAL_REFERENCE.md#linux).

## Run your first example

1. Open **CodingPad** and find **Samples** in the sidebar.
2. Expand **SQL** and open **Orders and totals**. CodingPad opens an editable
   copy connected to the bundled SQLite database.
3. Click **Run**, or press **Ctrl+Enter** (**Cmd+Enter** on macOS). The **Results**
   pane shows a table of orders, customers, and totals.
4. Change `ORDER BY o.ordered_at` to `ORDER BY o.ordered_at DESC` and run again to
   show the newest orders first. Use **Export CSV** or **Export Excel** below
   the table if you want a copy of the results.

## Write and save a script

Click **+** and pick a language, or choose **Open file…** in the sidebar to
open an existing script.

| Language | What you need |
| --- | --- |
| Python (`.py`) | Python 3.10+ and `uv`. If `uv` is missing, choose **Install uv and run** when prompted. If Python is missing too, [install Python before rerunning](TECHNICAL_REFERENCE.md#first-launch). |
| C# (`.cs`) | .NET 10 or later. If prompted, choose **Install .NET and run**. |
| TypeScript (`.ts`) | Bun. If prompted, choose **Install Bun and run**. |
| Rust (`.rs`) | Cargo and rustc. If prompted, choose **Install Rust and run**. |
| SQL (`.sql`) | A saved connection. Choose **codingpad-sample** for the included database, or click **Manage…** in the sidebar’s **Connections** section to add SQLite, PostgreSQL, or SQL Server. |

In a Python tab, try this and click **Run**:

```python
print("Scores")
[{"name": "Ada", "score": 10}, {"name": "Grace", "score": 20}]
```

**Results** shows the printed text and displays the final expression as a table.
To inspect values elsewhere in a script, use `dump(value)` in Python,
`import { dump } from "codingpad"` and `dump(value)` in TypeScript, or
`value.Dump()` in C#. In Rust, call `codingpad::dump(value)`. Expand a result to
explore nested data, and click a line link in an error to jump to the code.

Press **Ctrl+S** (**Cmd+S** on macOS) to save your work as an ordinary source
file. The sidebar starts with your library in `Documents/CodingPad`, and you
can pin other folders to keep frequently used scripts on hand.

## Debug a Python, C# or TypeScript script

1. In a Python, C# or TypeScript tab, click the editor margin beside a line to
   toggle a breakpoint (**F9**). For a conditional breakpoint, right-click the line and choose
   **Add Conditional Breakpoint…**, or press **Shift+F9**. Enter a Boolean
   expression such as `i == 50` and click **Save**. An invalid condition is
   marked in the margin and disabled for that run. Breakpoints last until you
   close the tab.
2. Click **Debug** or press **F5**. **Run** ignores breakpoints. While paused,
   use **Continue** (**F5**), **Step over** (**F10**), **Step into** (**F11**),
   or **Step out** (**Shift+F11**). Stepping stays in your script. Click
   **External** in the **Call stack** to see library and kernel frames.
3. To pause where an exception is thrown in C# or TypeScript, open **Exceptions**
   and choose **Uncaught exceptions** or **All exceptions**. While debugging, the
   choices are at the bottom of the side panel. In a C# script that uses `await`,
   choose **All exceptions**.
4. Expand values in **Variables** and use **Show more** to page through large
   collections. Hover over a variable to look up its value. Use **Evaluate** to
   run an expression in the selected script frame. In Python and C#, **Results**
   labels output written by the expression **Evaluate:**.
5. Add an expression under **Watch** to see its value at every pause, in the
   selected script frame. Click it to edit it. Watches last until you close the
   tab.

**Stop** discards the debug kernel and preserves the warm Run kernel's cached
values. Debugging is available in the desktop app only. The Linux and Windows
installers bundle debugpy for Python, dncdbg for C#, and CodeLLDB for Rust.
TypeScript debugging uses the Bun that runs your scripts and an adapter built into
CodingPad, so there is nothing else to download. There, **Step over** follows an
`await` to the next line, but workers that a script starts can't be debugged.

Python and Rust debugging ship in 0.6, and TypeScript debugging in 0.7.
See the debugger references for [Python](TECHNICAL_REFERENCE.md#python-debugging-m10),
[C#](TECHNICAL_REFERENCE.md#c-debugging-m9),
[TypeScript](TECHNICAL_REFERENCE.md#typescript-debugging-m12), and
[Rust](TECHNICAL_REFERENCE.md#rust-debugging-m11) for Evaluate limits and adapter setup.

## Debug a Rust script

Breakpoints, **Debug** (**F5**), stepping, the **Call stack**, **Variables**,
hover, **Watch** and **Evaluate** work as they do for the other languages, with
these differences:

- Conditions, **Watch** and **Evaluate** accept a subset of Rust that reads
  values, such as `i == 50`, `items[3].name`, `scores["ada"]` or
  `names.len() > 2`. They never run your code, so calls to your own functions,
  macros and assignments are refused.
- **Exceptions** offers **Panics**, which pauses where the script panics, even if
  the panic is caught.
- On Windows, a map can't be searched by key, and `BTreeMap` entries may be
  missing from **Variables**.

The Linux and Windows installers bundle CodeLLDB, so debugging works offline once
you have Rust. See the
[Rust debugger reference](TECHNICAL_REFERENCE.md#rust-debugging-m11) for details.

## Learn more

- Try more of the built-in **Samples** to see collections, queries, and richer output.
- See the reference for [database connections](TECHNICAL_REFERENCE.md#sql-scripts-m30),
  [secrets](TECHNICAL_REFERENCE.md#secrets), and
  [running scripts from the terminal](TECHNICAL_REFERENCE.md#run-from-the-terminal-m41).
- See the [technical reference](TECHNICAL_REFERENCE.md) for
  [building from source](TECHNICAL_REFERENCE.md#develop-locally), the repository
  layout, and release and development workflows.
- Want to contribute? Read [CONTRIBUTING.md](CONTRIBUTING.md), our
  [Code of Conduct](CODE_OF_CONDUCT.md), and our [Security Policy](SECURITY.md).

CodingPad is dual-licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE).
