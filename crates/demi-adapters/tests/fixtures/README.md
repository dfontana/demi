# Supplemental Pi codec fixtures

These inputs do not require any provider. `pi-1.4.0-aborted-stop-reason.jsonl` models the Pi 1.4.0 aborted stop reason followed by aborted settlement. `pi-1.5.0-crafted-images.jsonl` models Pi 1.5.0 user and tool image blocks with a 1×1 PNG.

`pi-1.7.0-offline-director-relays.jsonl` captures stdout from two witnessed director runs using the offline Pi SDK stub provider. System prompt text and volatile RPC IDs were replaced. Notably the asynchronous `message_start` snapshots already contain finished text, which is not proof of a completed response. The test reconstructs the typed Demi journal inputs separately. See [recorded Pi fixtures](../../../../fixtures/pi/README.md) for the separate scrubbed live captures.
