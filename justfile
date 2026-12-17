set shell := ["bash", "-euo", "pipefail", "-c"]
set no-exit-message

# Recipes kept outside the repository, when present.
import? '.local/justfile'

ok_msg := '''\033[32m  ok\033[0m'''

[private]
default:
    @just --list

# --- Quality ---

[doc('Every gate CI runs: lint, test, deny')]
[group('quality')]
check: lint test deny
    @printf '%b  %s\n' "{{ ok_msg }}" "check" >&2

[doc('Format check, clippy on every target, rustdoc with warnings as errors, typos')]
[group('quality')]
lint:
    cargo fmt --check
    cargo clippy --all-targets --locked -- -D warnings
    RUSTDOCFLAGS='-D warnings' cargo doc --no-deps --locked --quiet
    typos
    @printf '%b  %s\n' "{{ ok_msg }}" "lint" >&2


[doc('Unit, integration and doc tests')]
[group('quality')]
test:
    cargo nextest run --locked --no-tests=pass
    cargo test --doc --locked --quiet

[doc('Advisories, licenses, sources and duplicate crates')]
[group('quality')]
deny:
    cargo deny --locked check

[doc('Line coverage with a floor')]
[group('quality')]
cov floor="85":
    cargo llvm-cov nextest --locked --fail-under-lines {{ floor }}

[doc('Fix formatting and auto-fixable clippy lints')]
[group('quality')]
fix:
    cargo clippy --fix --allow-dirty --allow-staged --all-targets
    cargo fmt

# --- Build ---

[doc('Release build')]
[group('build')]
build:
    cargo build --release --locked

[doc('Install the release binary as `tx` in ~/.cargo/bin')]
[group('build')]
install:
    cargo install --path . --locked --force

# --- Dev ---

[doc('Turn on the pre-push check, install pinned tools and fetch crates')]
[group('dev')]
setup:
    git config core.hooksPath .githooks
    mise install
    cargo fetch --locked
