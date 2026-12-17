# Security

Report a vulnerability privately through
[GitHub's security advisories](https://github.com/chad-loder/tx-rs/security/advisories/new),
not in a public issue.

`tx` only reads local transcript files and writes to stdout; it makes no
network requests. Transcripts can hold secrets that passed through a session,
so treat `tx` output with the same care as the transcripts themselves.

## Verifying a download

Each [release](https://github.com/chad-loder/tx-rs/releases) carries static
binaries for macOS, Linux and Windows on arm64 and x86_64, built by GitHub Actions with
signed build provenance. To check one:

```sh
gh attestation verify tx-v0.4.0-aarch64-apple-darwin.tar.gz --repo chad-loder/tx-rs
```
