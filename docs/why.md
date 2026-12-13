# Why tx exists

For a while I tried to give coding agents a memory. I wrote project memory
files by hand, then had the agent write them, then moved on to knowledge graphs
and embedding retrieval over notes. All of them depended on someone deciding
ahead of time what would matter later and keeping it up to date, and in
practice nobody did, so the agent ended up trusting a summary that had drifted
from what actually happened and still asked me questions I had answered the
week before.

What worked better, in the spirit of [the bitter
lesson](http://www.incompleteideas.net/IncIdeas/BitterLesson.html), was
searching the transcripts the agents already write (Claude Code's under
`~/.claude/projects`, and now Antigravity's and Codex's too), so `tx` makes searching past work natural and efficient for an agent without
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
`FILE:LINE` for the full record. A few lines in the agent's instructions file are enough for an
agent to start using it, and it has done more for me than any of the memory
systems did.

The help text and error messages are written for the same reader and kept
short, since every line costs tokens. Misuse is rare, and when it happens the
error names the bad input and says what would work instead, so the agent gets
back on track in one more call.

It scans 7 GB of transcripts in about half a second on a laptop, which is fast
enough to run on every question.
