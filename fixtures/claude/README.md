# Claude Code recordings (spike S4)

Recorded 2026-10-23/24 with Claude Code 2.1.310, `--model haiku --effort low` (`claude-haiku-5-5`), on the owner's subscription, in disposable `/tmp/demi-s4-*` git repos. Moved here from `spikes/s4-claude-live/fixtures/` for the M4 Claude codec; no test reads them yet. The spike's driver, scrubber and full write-up are in jj change `rsxmxkny` (commit `6e03f31d`); its findings are in [REFERENCE › Claude Code headless](../../docs/REFERENCE.md#claude-code-headless-v21310).

Format: the first line of each file is a `{"_fixture": {…}}` header (source log, version, model). Its `"status": "pending owner review"` predates the approval below.
- `stream-*.jsonl`: one `{"t": seconds since spawn, "dir": "in"|"out"|"meta", "rec": record}` per line, from `claude -p` stream-json with the flags in REFERENCE.
- `transcript-*.jsonl`: scrubbed copies of Claude's own session JSONL (`~/.claude/projects/…`), for hydration.

Scrubbing (the spike's `scrub.py`) replaced home paths with `/home/USER`, e-mail addresses with `user@example.invalid`, MCP connector ids and messaging-socket paths; redacted signatures, account, organization, user and machine ids; trimmed long lists (commands, models, skills, tools, plugins); elided system-prompt and environment attachments; and dropped full API-request records. The owner allowed keeping these recordings on condition that paths and user identity are fake and no real environment values or secrets remain (Q26), and approved them for commit on 2026-10-24.
