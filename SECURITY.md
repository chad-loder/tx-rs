# Security

Report a vulnerability privately through
[GitHub's security advisories](https://github.com/chad-loder/tx-rs/security/advisories/new),
not in a public issue.

`tx` only reads local transcript files and writes to stdout; it makes no
network requests. Transcripts can hold secrets that passed through a session,
so treat `tx` output with the same care as the transcripts themselves.
