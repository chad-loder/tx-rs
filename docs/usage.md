# Usage

Every command and option. `tx -h` prints the same, shorter.

```
tx SUBCOMMAND [REGEX | FILE:LINE | [FILE:]LO-HI | PATH... | GLOB...] [options]
```

## Search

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

## Read

| | |
|---|---|
| `cite FILE:LINE ...` | each record in full; `-` reads citations from stdin |
| `span [FILE:]LO-HI` | everything between two lines, in order: prompts, replies, calls and results |
| `files` | the transcripts a search would scan |
| `records [KIND [REGEX]]` | what the verbs leave out; no KIND lists every kind with counts |

`FILE` is a path, a file name, or a session id prefix, as printed in results.

## Count

| | |
|---|---|
| `stats [PATH ...]` | per transcript: calls by tool, errors, wall time, tokens, files read; `--by tool\|file` |
| `reads [GLOB ...]` | files read and their line ranges, by `Read`, `read_file`, MCP reads, or `cat`/`head`/`sed -n`/`grep`, or `Get-Content`/`Select-String` |
| `errors` | failed tool calls, with the input and the line naming the error |

## Narrow

Filter options repeat to add values; each has an `--exclude-` twin.

| | |
|---|---|
| `--this-session` | the conversation `tx` runs in |
| `-s STR` | a session id or folder containing STR |
| `--subagents` | also the agents a conversation dispatched |
| `--cwd GLOB` | conversations started in or below a directory; `'DIR/**'` for only below. A trailing `/` makes no difference |
| `--since`, `--until WHEN` | `2026-09-17`, `'2026-09-17 04:18'` (local time), or a duration back from now: `90s`, `1h30m`, `2d`; `--until +15m` counts from `--since` |
| `--tool GLOB` | tool name, e.g. `Bash`, `'mcp__*'`; `Bash` also names `PowerShell` and the other agents' shells, and `Read` their file readers |
| `--VERB REGEX` | another pattern for that verb, ORed with the first; `--exclude-VERB` drops matches |
| `-w` | whole words |
| `-A`, `-B`, `-C N` | context, counted in turns |
| `--from-line`, `--to-line N` | line bounds inside each transcript |
| `--harness NAME` | only this harness's transcripts: `claude`, `antigravity`, `codex`; default every harness |
| `--root DIR` | where to look instead of each harness's own directories |

Windows paths print with `/`, as in `C:/work/app`, and match without regard to
case. A glob may separate with `\` when it starts with a drive, and always on
Windows: `--cwd 'C:\work\*'`.

## Output

| | |
|---|---|
| default | `LINE TIME ROLE TEXT`, grouped under each transcript's name |
| `-on`, `--toon` | one [TOON](https://github.com/toon-format/toon) table: the cheapest form for a model |
| `-oj`, `--json` | one object per line; tool calls come back as objects |
| `--tsv` | tab-separated, transcript and line first |
| `-n N` | row cap, default 40, cut from the middle so the first and latest hits stay; `-n 0` for all |
| `-T` | times to the second |
| `-W N` | text width |

Machine formats are uncapped and in UTC. JSON and TOON keep newlines; TSV
puts each row on one line. A tool result over
2000 characters keeps its error lines, head and tail, with the omitted range
marked; `tx cite` prints it whole.

## Patterns

Patterns use ripgrep's regex syntax and are case-sensitive; start one with
`(?i)` to fold case. `^` and `$` anchor each line, and `''` matches
everything. There is no lookaround or backreference: use `--exclude-VERB`,
or pipe one search into another.

## Exit status and environment

`0` found, `1` nothing matched, `2` error.

| | |
|---|---|
| `TX_ROOT` | default `--root` |
| `TX_LIMIT` | default `-n` |
| `TX_FORMAT` | default format: `plain`, `tsv`, `json` or `toon`; a format option wins |
| `TX_WIDTH` | default `-W` |
| `TX_JOBS` | scan threads; default the performance cores |

## Agents

| Agent | `--harness` | Transcripts read from |
|---|---|---|
| Claude Code | `claude` | `~/.claude/projects` |
| Google Antigravity (app, IDE, `agy` CLI) | `antigravity` | `~/.gemini/antigravity*/brain` |
| OpenAI Codex | `codex` | `~/.codex` (or `$CODEX_HOME`) |

Every command searches all three at once and works the same way on each.
