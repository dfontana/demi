# Helix behavior in the prompt editor

[Helix 25.07.1](https://github.com/helix-editor/helix/tree/25.07.1) is the reference for supported editing semantics, not Pi's helix-mode or Vim. Demi uses the pinned `helix-core` and `helix-stdx` libraries (MPL-2.0); the prompt command layer is Demi's. The editor tests retain their regression IDs. Use the pinned upstream commands and selection model to interpret them: a selection is not the same as Select mode, and a block cursor covers a grapheme.

The prompt editor is intentionally a subset. Enter submits, Alt+Enter queues a follow-up, and Ctrl+G opens the external editor. Slash is for harness commands, not Helix search. Vertical movement follows soft wraps to match the displayed prompt. Use your terminal's paste; bracketed paste is literal text (with line endings normalized to LF), never input events or a submission. At a fresh Normal-mode command, Demi reserves `d` and `p` for Directors and Projects, and `m` opens the current message when there is one. Use Select mode for the editor commands on those keys.

The buffer's private CRLF sentinel supports an EOF block cursor without a visible extra line. A bare LF would merge with a user's trailing CR and change grapheme movement and deletion. Preserve real user line endings in typed or programmatically supplied text; the private sentinel must never leak into the submitted prompt.
