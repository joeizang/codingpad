# Contributing to CodingPad

Thank you for your interest in contributing to CodingPad. CodingPad is a focused desktop scratchpad for Python, C#, TypeScript, Rust, and SQL, and these guidelines exist to keep the project coherent, maintainable, and respectful of everyone's time.

## Project Direction and Decision Making

`@joeizang` maintains CodingPad and makes the final decision on roadmap, scope, design, and every merge. Decisions may be made without detailed explanation and are final.

CodingPad has an opinionated product scope and architecture. Not every feature request or well-written pull request will be accepted—even if it passes all tests and CI checks. Approval of an issue does not guarantee a pull request will be merged.

Examples of changes that are generally out of scope unless explicitly approved first include new programming languages, plugin or extension systems, and major UI or architecture overhauls.

## Before Writing Code (Issue-First Workflow)

- **New features, UX changes, language/runtime changes, and non-trivial refactors:** Open a feature request issue first and wait for maintainer approval before writing code or opening a pull request. **Approval** means `@joeizang` has added the `accepted` label or explicitly approved the proposal in a comment. Unsolicited pull requests for unapproved features may be closed without review so you do not spend time on work that will not be merged.
- **Bug fixes and documentation fixes:** Small, clearly scoped bug fixes (with a reproduction or test) and typo/documentation fixes may be opened directly as a pull request, though linking an existing issue is appreciated. The maintainer decides what counts as a small bug fix.
- **Questions:** Check [README.md](README.md) and [TECHNICAL_REFERENCE.md](TECHNICAL_REFERENCE.md) first; if something is unclear or broken, open a bug report or feature request as appropriate.

## Development Setup

See [TECHNICAL_REFERENCE.md](TECHNICAL_REFERENCE.md#develop-locally) for prerequisites and local build instructions.

Before opening a pull request or requesting review, run the local verification suite from the repository root:

```sh
just check
```

This runs the core of what CI runs (CI also runs additional integration and debugger checks; see [justfile](justfile) and [.github/workflows/ci.yml](.github/workflows/ci.yml)).

## Pull Request Standards

- **Keep PRs focused:** Address one issue or concern per pull request. Avoid bundling unrelated refactors, formatting changes, or drive-by edits.
- **Write a clear PR title:** PRs are squash-merged into `master` using the PR title as the commit title. Use a concise, descriptive title.
- **Fill out the PR template:** Link the approved issue, explain what changed and why, disclose any AI assistance, and include verification evidence (test output or screenshots for UI changes).
- **Include tests:** Bug fixes should include a regression test; approved features should include unit or integration tests.
- **Stay up to date:** Keep your branch up to date with `master` before merge; required CI checks must pass on an up-to-date branch.
- **Dependencies:** New third-party dependencies require maintainer approval, must use licenses compatible with MIT and Apache 2.0, and must be recorded in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- **All checks must pass:** CI must be green and all review comments must be resolved before a PR can be merged.

## AI-Assisted Contributions

AI coding tools are allowed, subject to strict human ownership:

1. **Disclose tool and scope:** In the pull request description, state which AI tool(s) were used and which parts of the PR (code, tests, docs) they generated.
2. **Understand every line:** You must be able to explain every change in your diff and answer design or implementation questions during review.
3. **Verify locally:** Do not submit code you have not built and tested yourself with `just check`.

Pull requests, issues, or review replies posted by autonomous agents without an accountable human contributor will be closed. Drive-by, unreviewed, low-effort, or mass-generated AI pull requests will be closed without review, and repeat offenders may be blocked.

## Review Process

- Reviews are conducted on a best-effort basis; please do not repeatedly ping for attention.
- When changes are requested, address each comment or clearly explain your reasoning before re-requesting review.
- The maintainer may push follow-up adjustments to a PR branch (if allowed), ask for a different approach, or close stale PRs (PRs with no author activity for 30 days may be closed).

## Licensing

CodingPad is dual-licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). By submitting a contribution, you certify that you wrote it or have the right to submit it under the same MIT or Apache 2.0 terms as the project, without additional terms or conditions.

## Community and Security

- All participants are expected to follow the [Code of Conduct](CODE_OF_CONDUCT.md).
- To report a security vulnerability, follow [SECURITY.md](SECURITY.md) rather than opening a public issue.
