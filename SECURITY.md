# Security Policy

## Supported Versions

Security fixes are provided for the latest tagged release of CodingPad.

| Version | Supported |
| --- | --- |
| Latest tagged release | Yes |
| Older releases | No |

## Scope

CodingPad runs user-authored scripts and queries with the local user's privileges by design.

- **In scope:** Secrets vault and credential handling, the installer and updater, the release pipeline, kernel isolation bugs, and unintended code execution triggered merely by opening a file without the user choosing to run it.
- **Out of scope:** Effects of code or SQL statements that the user intentionally chose to run (for example, a script deleting local files or making network requests).
- **Bundled third-party tools:** Vulnerabilities in upstream tools such as `dncdbg`, `uv`, `tsgo`, or `rust-analyzer` should be reported to their respective upstream projects.

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues or pull requests.**

Instead, report them privately using GitHub's [Private Vulnerability Reporting](https://github.com/joeizang/codingpad/security/advisories/new) for this repository. If Private Vulnerability Reporting is unavailable, contact `@joeizang` privately using the contact information on their GitHub profile.

Please include as much of the following as you can:

- A description of the vulnerability and its potential impact.
- Affected component (for example: desktop app, language kernel, database connection/vault, CLI, or installer).
- Steps to reproduce or a minimal proof of concept.
- The CodingPad version and operating system you tested on.

## What to Expect

- Reports are reviewed on a best-effort basis by the project maintainer.
- Once confirmed, we will work on a fix and coordinate disclosure before publishing details.
- Please allow reasonable time for a fix to be released before disclosing the issue publicly.
