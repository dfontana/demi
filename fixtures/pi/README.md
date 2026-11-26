# Recorded Pi RPC fixtures

These are scrubbed live Pi 1.2.0 captures from disposable directories. Each JSONL record has elapsed seconds `t`, direction `dir` (`in`, `out`, `err`, `meta` or `note`), and a `rec` payload. `out` records hold raw Pi stdout; `in` records hold the commands supplied to Pi. These are not synthetic inputs or a claim about every supported version.

Keep paths and identities fictitious; no real environment values, credentials, hostnames, system prompts or reasoning/text signatures may remain. Live recording needs explicit owner authorization; review scrubbing before committing any new recording. See [the supplemental synthetic fixtures](../../crates/demi-adapters/tests/fixtures/README.md).
