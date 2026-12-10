# Contributing

## Setup

```sh
mise install   # pinned rust, just, nextest, deny, llvm-cov, typos
just setup     # crate downloads
```

`just check` runs every gate CI runs.

## Compatibility

Output bytes, exit status and error text are interfaces: scripts and agents
match on them. A change to any of them is a breaking change, made on purpose
and covered by a test.

Patterns use the `regex` crate's syntax. A pattern that needs lookaround needs
a rewrite without it, not another engine.

## Code

- Every module starts with a `//!` doc: what it owns, and which corpus trap, if
  any, it handles. Every public item has a `///` doc. A module over about 400
  lines splits into a directory.
- Tests live in a `#[cfg(test)] mod tests` at the bottom of the file, with
  `rstest` `#[case]` tables for parametrized cases.
- Errors are values. A user-facing error message names the bad input and how
  to fix it. No `unwrap` or `expect` outside tests; no `panic!` on any argument
  or transcript content.
- No global mutable state. Pass configuration in.
- Prefer borrowing (`&str`, `&[u8]`) over owning in hot paths. Allocate where
  it makes the code clearer and a profile shows no cost.
- `clippy::pedantic` is on. An `#[allow]` needs a `reason`.

## Comments and prose

- Write a comment only where a competent reader would misread the code or
  "fix" it back. State what the code does now, in the present tense.
- No history of the code, no narration of the choices behind it, no
  pointers to trackers or plans, no first person.
- American spelling.

## Before you commit

```sh
just lint test
```

Commit messages are one line, `type(scope): what changed`, imperative.
