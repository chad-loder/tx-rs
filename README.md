# tx

Search what you and your coding agents said and did, across every past
session. **No setup or maintenance required. Use it the way you'd use
`grep`.** `tx` reads the transcripts Claude Code, Antigravity and Codex already
write.

```sh
tx heard caddy                  # what I asked for
tx said '(?i)decided'           # what the agent concluded
tx ran 'git push' --since 2d    # commands it ran
tx cite 25d17901:4120           # one record, in full
```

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

On Windows, either command works. Without Rust, download the x64 or arm64 zip
from the [latest release](https://github.com/chad-loder/tx-rs/releases/latest)
and put `tx.exe` on your `PATH`.

Then tell your agent about it in its instructions file (`~/.claude/CLAUDE.md`,
`AGENTS.md` and the like):

```markdown
## Past decisions

Run `tx` before re-deriving a decision, guessing why something is the way it
is, or asking me to repeat myself. It searches every agent transcript on this
machine: `tx heard` (what I asked), `said` (what you concluded), `ran`
(commands run) and `cite <file>:<line>` (one record in full); `tx -h` for the
rest. Cite what you find as `<transcript>:<line>`; don't paraphrase from memory.
```

## What it does

- **Verbs named for who did what.** `heard` searches what the user typed,
  `said` what the agent wrote, `ran` the shell commands, `called` any tool
  call. An agent given only `tx --help` uses them correctly on the first try.
- **Hits are short rows, with a citation.** Each is a line number, time, role
  and text; `tx cite FILE:LINE` prints the whole record when one is worth
  reading.
- **Only the conversation is searched.** Reminders, hook output, compaction
  summaries and files the harness re-reads are left out, so a hit is something
  a person or the agent actually wrote or ran. `tx records` reaches the rest.
- **It works like grep.** ripgrep's regex syntax, `-w`, `-C 2`, `-n`.
- **One search covers every agent.** Claude Code, Google Antigravity and
  OpenAI Codex transcripts read alike; `--harness NAME` keeps to one.
- **Fast enough to run on every question.** 7 GB of transcripts in about half
  a second on a laptop.
- **Read-only and local.** It makes no network requests.

## Commands

| | |
|---|---|
| `heard REGEX` | what the user typed, and files they attached |
| `said REGEX` | the agent's text and thinking |
| `ran REGEX` | shell commands |
| `called REGEX` | any tool call, by its input |
| `when REGEX` | which days it came up |
| `cite FILE:LINE` | one record in full |
| `span [FILE:]LO-HI` | a stretch of conversation, in order |
| `stats`, `reads`, `errors` | what the tools did: calls and tokens, files read, failures |
| `denied [REGEX]` | calls the harness refused before they ran, and who refused |

Narrow any of them with `--this-session`, `-s ID`, `--cwd DIR`, `--since 2d`
or `--tool GLOB`. `tx -h` lists every option; so does
[docs/usage.md](docs/usage.md).

## Recipes

Pick up where a directory's work left off:

```sh
tx files --cwd . --since 1w                     # sessions started here this week
tx heard '' --cwd . --since 1d -n 30            # what I asked for today
tx said '(?i)todo|still open|next step|not yet' --cwd . --since 2d
tx stats --by file --cwd . --since 1d           # files worked on, most read first
```

Recall how something was done, in any session:

```sh
tx ran '(ssh|scp|rsync) .*staging' -on | tail -5   # the commands last used on a host
tx ran pytest --this-session -on | tail -3         # how it was run before a compaction
tx said '(?i)signing key|ssh-add' -on | tail -5    # what was concluded about a topic
tx heard '(?i)prune|clean ?up' --since 2w          # what I said about it
tx heard '' -s 25d17901 -n 0                       # every prompt of one session
tx when caddy                                      # the days it came up
```

Read around a hit:

```sh
tx cite 25d17901:4120                           # one record whole, by session id prefix
tx said '(?i)root cause' --since 1d --tsv | cut -f1,2 | tx cite -
tx span 120-180 --this-session                  # each call beside its result
tx span : --this-session --since '2026-09-17 04:15' --until +7m   # the same, by the clock
tx ran 'rm -rf' -C 2                            # the exchange around each one
```

See what the tools did:

```sh
tx errors --since 1h                            # what just failed
tx errors --tool Bash --subagents --since 1d    # failed commands, agents' included
tx denied --by classifier --since 1w            # what auto mode refused, and why
tx called '(?i)handover' --tool Write --since 3h   # files written, by what went in them
tx reads '**/.env*' --since 1w                  # env files read this week
```

## More

- [Usage](docs/usage.md): every command, option and output format
- [Why tx exists](docs/why.md): what was tried before it, and how the verbs
  were chosen
- [Security](SECURITY.md): reporting a problem, and verifying a download

## License

MIT
