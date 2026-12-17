# Contributing

## Setup

```sh
mise install   # pinned rust, just, nextest, deny, llvm-cov, typos
just setup     # crate downloads, and `just check` before each `git push`
just install   # build and install `tx` from this checkout
```

Without mise, a Rust toolchain at the `rust-version` in `Cargo.toml` builds
and installs it with `cargo install --path . --locked`.

## Compatibility

Output, exit status and error text are interfaces: scripts and agents match on
them. Change them on purpose, with a test.

## Code

- Errors are values. A user-facing error names the bad input and how to fix
  it. No `unwrap`, `expect` or `panic!` on any argument or transcript content.
- `clippy::pedantic` is on. An `#[allow]` needs a `reason`.
- Tests live in a `#[cfg(test)] mod tests` at the bottom of the file.
- Comment where a reader would otherwise misread the code, not to narrate it.

## Before you open a pull request

```sh
just check
```

CI runs the same command on Linux, macOS and Windows.

After adding a workflow or changing a `uses:` line, regenerate
`.github/workflows/actions.lock`, or the workflow will not run:

```sh
gh extension install github/gh-actions-lock   # once
gh actions-lock
```
