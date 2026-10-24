# Pi RPC recordings (spike S3)

Recorded 2026-10-23 with Pi 1.2.0, `openai-codex/gpt-6-luna`, thinking minimal, in disposable `/tmp/demi-spikes/s3` directories. Moved here from `spikes/s3-pi-live/fixtures/` for the codec tests (M1 ticket 05).

Format: one JSON object per line, `{"t": seconds since spawn, "dir": "in"|"out"|"err"|"meta"|"note", "rec": record}`. `out` records are raw Pi stdout records; `in` records are what the spike wrote to Pi's stdin.

Scrubbing (`spikes/s3-pi-live/scrub_fixture.py`) replaced home paths, the hostname, system-prompt bodies, `get_commands` payloads and reasoning/text signatures. The owner allowed keeping these recordings on condition that paths and user identity are fake and no real environment values or secrets remain (Q26). Regex scrubbing cannot prove every payload is free of private information, so the owner's final check of these files is still outstanding.
