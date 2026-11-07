# Supplemental Pi codec fixtures

`pi-1.4.0-aborted-stop-reason.jsonl` is a **synthetic compatibility input**, not a recording from a live Pi process. It captures the statically verified Pi 1.4.0 shape where an interrupted assistant response has `stopReason: "aborted"`, followed by `agent_settled{aborted:true}`. It exercises the codec's interrupted-turn mapping without changing or misrepresenting the five recorded S3 fixtures in `fixtures/pi/`.

`pi-1.5.0-crafted-images.jsonl` is also **crafted, not recorded**. It follows the image shapes read statically from the installed Pi 1.5.0 (`pi-ai` `ImageContent {type:"image", data, mimeType}`; a user message's `content` is text and image blocks; the `read` tool returns a text note plus an image block for image files). The payload is a 1×1 PNG. It exercises image decoding in user messages and tool results; no live Pi run produced it.
