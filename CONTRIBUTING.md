# Contributing to CodingPad

Thank you for your interest in contributing to CodingPad. CodingPad is a focused desktop scratchpad for Python, C#, TypeScript, Rust, and SQL, and these guidelines exist to keep the project coherent, maintainable, and respectful of everyone's time.

## Project Direction and Decision Making

CodingPad has an opinionated product scope and architecture. Not every feature request or well-written pull request will be accepted—even if it passes all tests and CI checks.

Final decisions on roadmap, feature scope, design, and what gets merged rest with the project maintainer. If a proposed change does not fit the project's direction, it may be declined or closed.

## Before Writing Code (Issue-First Workflow)

- **New features, UX changes, language/runtime changes, and non-trivial refactors:** Open a feature request issue first and wait for maintainer approval before writing code or opening a pull request. Unsolicited pull requests for unapproved features may be closed without review so you do not spend time on work that will not be merged.
- **Bug fixes and documentation fixes:** Small, clearly scoped bug fixes (with a reproduction or test) and typo/documentation fixes may be opened directly as a pull request, though linking an existing issue is appreciated.

## Development Setup

See [TECHNICAL_REFERENCE.md](TECHNICAL_REFERENCE.md#develop-locally) for prerequisites and local build instructions.

Before opening a pull request or requesting review, run the full local verification suite from the repository root:

```sh
just check
```

This runs the same formatting, linting, build, and test checks that CI runs (see [justfile](justfile) and [.github/workflows/ci.yml](.github/workflows/ci.yml)).

## Pull Request Standards

- **Keep PRs focused:** Address one issue or concern per pull request. Avoid bundling unrelated refactors, formatting changes, or drive-by edits.
- **Fill out the PR template:** Link the approved issue, explain what changed and why, and include verification evidence (test output or screenshots for UI changes).
- **Include tests:** Bug fixes should include a regression test; approved features should include unit or integration tests.
- **Keep history clean:** The `master` branch enforces linear history. Be prepared to rebase if requested.
- **All checks must pass:** CI must be green and all review comments must be resolved before a PR can be merged.

## AI-Assisted Contributions

AI coding tools are allowed, subject to strict human ownership:

1. **Disclose it:** Note in the pull request description if AI tools were used to generate code, tests, or documentation.
2. **Understand every line:** You must be able to explain every change in your diff and answer design or implementation questions during review.
3. **Verify locally:** Do not submit code you have not built and tested yourself with `just check`.

Unreviewed, low-effort, or mass-generated AI pull requests will be closed without review.

## Review Process

- Reviews are conducted on a best-effort basis; please do not repeatedly ping for attention.
- When changes are requested, address each comment or clearly explain your reasoning before re-requesting review.
- The maintainer may push follow-up adjustments to a PR branch (if allowed), ask for a different approach, or close stale PRs.

## Licensing

CodingPad is dual-licensed under the [MIT License](LICENSE-MIT) and the [Apache License, Version 2.0](LICENSE-APACHE). By submitting a contribution, you agree that your contribution will be licensed under both licenses without additional terms or conditions.

## Community and Security

- All participants are expected to follow the [Code of Conduct](CODE_OF_CONDUCT.md).
- To report a security vulnerability, follow [SECURITY.md](SECURITY.md) rather than opening a public issue.
