# tx

Search Claude Code, Antigravity and Codex session transcripts.

```sh
tx heard caddy                  # what I asked for
tx said '(?i)decided' -on       # what the agent concluded
tx ran 'git push' --since 2d    # commands it ran
tx cite 25d17901.jsonl:4120     # one record, in full
```

## Why

For a while I tried to give coding agents a memory. I wrote project memory
files by hand, then had the agent write them, then moved on to knowledge graphs
and embedding retrieval over notes. All of them depended on someone deciding
ahead of time what would matter later and keeping it up to date, and in
practice nobody did, so the agent ended up trusting a summary that had drifted
from what actually happened and still asked me questions I had answered the
week before.

What worked better, in the spirit of [the bitter
lesson](http://www.incompleteideas.net/IncIdeas/BitterLesson.html), was
searching the transcripts Claude Code already writes to `~/.claude/projects`,
so `tx` makes searching past work natural and efficient for an agent without
blowing up its token count.

The verbs are named for who did what. `heard` searches what the user typed,
`said` what the agent wrote back, `ran` the shell commands it ran and `called`
any tool call at all, and `cite` prints one record in full so an agent can
read the hit it found. `span` replays a stretch of conversation in order, and
`stats`, `reads` and `errors` count what the tools did.

I designed `tx` to feel familiar to a model that has spent its training on
grep and ripgrep, so the regexes, `-w`, `-C 2`, `-n` and `FILE:LINE` citations
all behave the way it expects. The verb names came out of an ablation harness
that gave agents a task and nothing but `tx --help`, and I kept renaming and
reshaping them until every agent I tried used them correctly on the first
attempt.

Most of the work is in parsing the JSONL correctly and presenting it
consistently. Ripgrep over the raw files returns whole multi-kilobyte records
per hit, can't anchor `^` inside JSON-escaped text, and mostly matches what the
harness re-injects (`CLAUDE.md`, reminders, compaction summaries) rather than
anything the user typed. `tx` decodes each record into a short row of line,
time, role and text, keeps only what the verb asked about, and cites
`FILE:LINE` for the full record. A few lines in `CLAUDE.md` are enough for an
agent to start using it, and it has done more for me than any of the memory
systems did.

The help text and error messages are written for the same reader and kept
short, since every line costs tokens. Misuse is rare, and when it happens the
error names the bad input and says what would work instead, so the agent gets
back on track in one more call.

It scans 7 GB of transcripts in about half a second on a laptop, which is fast
enough to run on every question.

## Install

With [Homebrew](https://brew.sh), on macOS or Linux:

```sh
brew install chad-loder/tap/tx
```

Or from [crates.io](https://crates.io/crates/tx-rs), with Rust 1.88 or later.
The package is `tx-rs`; the command it installs is `tx`.

```sh
cargo install --locked tx-rs   # compiles from source
cargo binstall tx-rs           # downloads the release binary
```

Each [release](https://github.com/chad-loder/tx-rs/releases) carries static
binaries for macOS and Linux on arm64 and x86_64, built by GitHub Actions with
signed build provenance. To check a download:

```sh
gh attestation verify tx-v0.1.1-aarch64-apple-darwin.tar.gz --repo chad-loder/tx-rs
```

Then tell your agent about it in `~/.claude/CLAUDE.md`, for example:

```markdown
## Past decisions

Run `tx` before re-deriving a decision, guessing why something is the way it
is, or asking me to repeat myself. `tx` searches every Claude Code transcript
on this machine.

- `tx heard <regex>` — find what I asked for.
- `tx said <regex>` — find what you concluded.
- `tx ran <regex>` — find commands run.
- `tx cite <file>:<line>` — read one record in full.
- Narrow with `--this-session`, `-s <id>`, `--cwd <dir>`, `--since`/`--until`
  (dates or durations like `2d`). Add `-on` for the cheapest output.
- Regexes are ripgrep syntax and case-sensitive; start one with `(?i)` to fold
  case. No lookaround or backreferences: use `--exclude-<verb>` or a second
  search.
- Cite what you find as `<transcript>:<line>`. Don't paraphrase from memory.
```

A shorter one should work as well, since `tx -h` covers the rest:

```markdown
Run `tx` before re-deriving a decision or asking me to repeat myself. `tx`
searches every Claude Code transcript on this machine: `tx heard`, `said`,
`ran` and `cite`; `tx -h` for the rest. Cite hits as `<transcript>:<line>`.
```

## Usage

```
tx SUBCOMMAND [REGEX | FILE:LINE | [FILE:]LO-HI | PATH... | GLOB...] [options]
```

### Search

| | |
|---|---|
| `heard REGEX` | what the user typed, and files they attached (`--no-attachments` drops those) |
| `said REGEX` | the agent's text and thinking |
| `ran REGEX` | shell commands: each agent's shell (`Bash`, `run_command`, `exec_command`) and MCP shell tools |
| `called REGEX` | any tool call, by its input; `--tool GLOB` matches the tool name |
| `when REGEX` | a per-day histogram of `heard` hits |

The verbs skip harness noise: reminders, hook output, interruptions, files
re-read after compaction. Inside a session, `tx` leaves out its own pending
call.

### Read

| | |
|---|---|
| `cite FILE:LINE ...` | each record in full; `-` reads citations from stdin |
| `span [FILE:]LO-HI` | everything between two lines, in order: prompts, replies, calls and results |
| `files` | the transcripts a search would scan |
| `records [KIND [REGEX]]` | what the verbs leave out; no KIND lists every kind with counts |

`FILE` is a path, a file name, or a session id prefix, as printed in results.

### Count

| | |
|---|---|
| `stats [PATH ...]` | per transcript: calls by tool, errors, wall time, tokens, files read; `--by tool\|file` |
| `reads [GLOB ...]` | files read and their line ranges, by `Read`, `read_file`, MCP reads, or `cat`/`head`/`sed -n`/`grep` |
| `errors` | failed tool calls, with the input and the line naming the error |

### Narrow

Filter options repeat to add values; each has an `--exclude-` twin.

| | |
|---|---|
| `--this-session` | the conversation `tx` runs in |
| `-s STR` | a session id or folder containing STR |
| `--subagents` | also the agents a conversation dispatched |
| `--cwd GLOB` | conversations started in or below a directory |
| `--since`, `--until WHEN` | `2026-09-17`, `'2026-09-17 04:18'` (local time), or a duration back from now: `90s`, `1h30m`, `2d`; `--until +15m` counts from `--since` |
| `--tool GLOB` | tool name, e.g. `Bash`, `'mcp__*'`; `Bash` also names the other agents' shells, and `Read` their file readers |
| `--VERB REGEX` | another pattern for that verb, ORed with the first; `--exclude-VERB` drops matches |
| `-w` | whole words |
| `-A`, `-B`, `-C N` | context, counted in turns |
| `--from-line`, `--to-line N` | line bounds inside each transcript |
| `--harness NAME` | only this harness's transcripts: `claude`, `antigravity`, `codex`; default every harness |
| `--root DIR` | where to look instead of each harness's own directories |

### Output

| | |
|---|---|
| default | `LINE TIME ROLE TEXT`, grouped under each transcript's name |
| `-on`, `--toon` | one [TOON](https://github.com/toon-format/toon) table: the cheapest form for a model |
| `-oj`, `--json` | one object per line; tool calls come back as objects |
| `--tsv` | tab-separated, transcript and line first |
| `-n N` | row cap, default 40, cut from the middle so the first and latest hits stay; `-n 0` for all |
| `-T` | times to the second |
| `-W N` | text width |

Machine formats are uncapped, in UTC, and keep newlines. A tool result over
2000 characters keeps its error lines, head and tail, with the omitted range
marked; `tx cite` prints it whole.

### Patterns

Patterns use ripgrep's regex syntax and are case-sensitive; start one with
`(?i)` to fold case. `^` and `$` anchor each line, and `''` matches
everything. There is no lookaround or backreference: use `--exclude-VERB`,
or pipe one search into another.

### Exit status and environment

`0` found, `1` nothing matched, `2` error.

| | |
|---|---|
| `TX_ROOT` | default `--root` |
| `TX_LIMIT` | default `-n` |
| `TX_FORMAT` | default format: `plain`, `tsv`, `json` or `toon`; a format option wins |
| `TX_WIDTH` | default `-W` |
| `TX_JOBS` | scan threads; default the performance cores |

### Harnesses

`tx` searches every harness's transcripts at once: Claude Code's under
`~/.claude/projects`, Google Antigravity's (the app, the IDE and the `agy`
CLI) under `~/.gemini/antigravity*/brain`, and OpenAI Codex's under
`~/.codex/sessions` and `~/.codex/archived_sessions` (or `$CODEX_HOME`). Every
verb, filter and report reads them alike. An Antigravity conversation is cited
as `<id>.jsonl:LINE`, a Codex thread by its `rollout-<time>-<id>.jsonl` file.

```sh
tx ran 'git push'                         # under every harness
tx --harness antigravity heard caddy      # only Antigravity's conversations
```

`--harness` repeats to name several, and `tx files` shows by its path which
harness a transcript is. A tool one harness has under another name is one tool:
`--tool Bash` also selects Antigravity's `run_command` and Codex's
`exec_command`, and `--tool Read` Antigravity's `read_file`. The kinds
`tx records` names hold under every harness where it has them: a Codex
thread's environment context is `environment`, a turn the user stopped
`interrupted`. `--this-session` is the conversation `tx`
runs in, whichever harness that is. `--cwd` matches an Antigravity conversation
by the workspaces it was opened on; one started outside any workspace matches
no `--cwd`; a Codex thread by the directory its first line records.

Codex writes each message twice in a current thread; `tx` reads the one copy
every thread has. An agent a thread spawned is a thread of its own beside its
parent's: `--subagents` includes it, and `-s` with the parent's id selects both.
A thread Codex has compressed (`.jsonl.zst`) is read, and cited under the name
it had. Codex does not record whether a call succeeded. A command that failed
is an error by its exit status, and so is a call Codex refused, could not parse
or the user stopped, in any of the ways Codex 0.177 words those; a tool that
failed in words of its own is not counted.

Antigravity keeps a file attached to a prompt as a copy beside the
conversation, named `media_<time>_<random>.<ext>`, not in the transcript.
`heard` opens the copies whose type is text (`text/*`, JSON, XML, YAML and the
like) and searches them as it does Claude Code's attached files;
`--no-attachments` leaves them out. Images and other types are never opened:
`cite` shows each as `[file TYPE PATH]`.

## Recipes

```sh
tx files --cwd . --since 1w                     # sessions started here this week
tx heard '' --cwd . --since 1d -n 30            # what I asked for today
tx said '(?i)todo|still open|next step' --cwd . --since 2d
tx ran '(^|&& )git .*commit' --cwd . --since 3d # what got committed
tx heard '' --this-session --since '2026-09-17 04:15' --until +7m
tx said ERROR --tsv | cut -f1,2 | tx cite -     # read every hit in full
tx span 120-180 --this-session                  # each call beside its result
tx ran 'rm -rf' -C 2                            # the exchange around each one
tx errors --tool Bash --since 1d
tx reads '**/.env*' --since 1w                  # env files read this week
tx stats --by file --cwd . --since 1d           # files worked on, most read first
```

## License

MIT
