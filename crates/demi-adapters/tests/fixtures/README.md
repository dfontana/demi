# Supplemental Pi codec fixtures

`pi-1.4.0-aborted-stop-reason.jsonl` is a **synthetic compatibility input**, not a recording from a live Pi process. It captures the statically verified Pi 1.4.0 shape where an interrupted assistant response has `stopReason: "aborted"`, followed by `agent_settled{aborted:true}`. It exercises the codec's interrupted-turn mapping without changing or misrepresenting the five recorded S3 fixtures in `fixtures/pi/`.
