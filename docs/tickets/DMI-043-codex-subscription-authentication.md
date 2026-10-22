# DMI-043 — Codex subscription authentication

- **Phase / priority:** Phase 1 product capability / P1
- **Status:** In progress — source implementation handed off; coordinator-owned final six-check validation and one read-only independent source review are pending. No acceptance or review verdict is claimed.
- **Depends on:** [DMI-005](done/DMI-005-rig-low-level-spike.md) (accepted low-level Rig reuse), [DMI-033](done/DMI-033-model-pool-and-session-defaults.md) (model identity, constraints, exact routing), [DMI-042](done/DMI-042-tui-first-cli-retirement.md) (current TUI-first launch surface)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Goal and boundary

Add an explicit ChatGPT/Codex subscription-authenticated provider path to the current TUI, distinct from the existing billed OpenAI API-key provider. Reuse the already pinned Rig 0.44.0 ChatGPT/Codex Responses backend and `Authenticator`; do not reimplement OAuth or require a Rig upgrade for this feature. Keep the provider-neutral durable loop, existing API-key OpenAI identity/routing, and default scripted zero-network launch separate and unchanged.

The current feature work is not the formal integrated DMI-015 acceptance test. It does not authorize live provider calls, credential inspection, real login, or use of a real user's credential cache/state. DMI-015 remains ready but unrun and unaccepted; neither ticket's status here claims MVP completion.

## Bounded contract

- **Separate provider identity and routing.** Give subscription-authenticated ChatGPT/Codex models an identity distinct from billed API-key `openai` models. Select the subscription path explicitly; never silently substitute between credential types or route/fallback to another provider. Preserve DMI-033's supported-model eligibility, thinking/context constraints, and exact durable model pins across foreground and worker turns.
- **Explicit in-TUI login.** Provide a responsive user-invoked device-code login flow with visible verification instructions. Login does not run at TUI startup, during paused reopen, or as an implicit side effect of a provider request. It must be possible to cancel the flow without blocking ordinary TUI control.
- **Demi-owned private cache.** Persist subscription credentials only in a private user-level cache owned by Demi. Do not import, discover, or reuse Pi or Codex CLI credentials/caches. Do not place credentials in model configuration, the Demi database/transcript/mail/events, task errors, or logs. The implementation must use appropriately private storage for supported Linux/macOS hosts and disclose any residual same-user/OS limitations rather than claiming a secure vault.
- **Refresh boundary.** Refresh cached authentication only while servicing explicitly initiated work or an explicit login/authentication action. Paused startup/reopen must not refresh or contact the authentication service. A provider request may use already available credentials, but must not start an implicit device-auth/login flow; unavailable or expired authentication returns a bounded actionable error.
- **Provider and durability semantics.** Adapt Rig's Codex/Responses behavior to Demi's existing host-neutral provider contract. Preserve exact assistant tool-call IDs and tool-result pairing, normalized usage and result metadata, durable intent-before-external-call ordering, run/generation fencing, and the existing no-hidden-agent-loop/no-implicit-retry behavior. Do not weaken cancellation/join behavior or claim exactly-once effects.
- **TUI state.** Login and cancellation leave an unsent editor draft intact, do not submit user input, and do not implicitly resume or schedule a paused agent. Authentication work must not freeze TUI responsiveness; cancelled work is joined before its owning state is discarded.
- **Safe diagnostics.** Authentication, refresh, and provider failures are bounded and secret-safe. They must not echo access/refresh tokens, device codes, response bodies, raw error chains, or other credential material into terminal status, transcript, database, or logs.
- **Platform and authority.** Support only the project's Linux/macOS target policy. Do not change ADR-0005 native OS-user authority or imply that provider credentials are isolated from native shell (which inherits the launching environment). Do not claim macOS parity until tested; unsupported host capabilities fail closed.

## Implemented choices and runnable usage — verification pending

The implementation selects the subscription route explicitly with `--provider codex`; canonical configured IDs are `openai-codex/<configured-id>`. It reuses the version-1 model-pool format, requires distinct `default` and `cheap` model selections, and never remotely verifies model availability or account entitlement. See the [README example](../../README.md#explicit-codex-subscription-usage--dmi-043-in-progress) for a runnable config/command. The billed API-key `--provider openai` route stays distinct. Codex does not require/read `OPENAI_API_KEY` and has no credential/provider fallback; default launch remains scripted and zero-network. All explicit thinking controls are unsupported and rejected, including `off`, rather than silently ignored.

In the Codex TUI, `/login` is discoverable through slash completion and `/help`; picker selection inserts it and a later Enter submits it. A transient full-screen dialog displays the verification URL and device code when needed. Escape cancels authentication only; Enter closes a finished dialog. Authentication remains asynchronously cancellable/joined and preserves the editor draft. Login does not submit draft/input, resume/schedule agents, or retry prior failed/uncertain work. Startup and paused reopen do not read/create the cache or contact auth/provider services. Only explicit login or user-initiated provider work can read/refresh a saved session; provider work never initiates device-code login. A missing/unusable cache leads to fixed `/login` guidance, not API-key fallback.

The exact cache is `$XDG_STATE_HOME/demi/auth/chatgpt.json` when XDG is absolute, else `$HOME/.local/state/demi/auth/chatgpt.json` when HOME is absolute. Missing Demi auth directories are created with mode `0700`, and a new regular JSON cache file with mode `0600`; existing state is checked for private permissions/ownership. Unsafe/unrelated existing state is refused, not changed or deleted. These mode bits do not encrypt the OAuth tokens: there is no OS keychain/vault, same-user/root protection, secure zeroization, Pi/Codex CLI cache import, or cross-process lock. Rig writes directly/non-atomically; a crash may leave malformed private cache data that is refused on later access. There is no logout/account-switch UI, and `/login` may reuse/refresh an existing usable session. Native shell retains ordinary OS-user authority and can access same-user files. No macOS execution/parity claim is made.

## Deterministic acceptance evidence

Use disposable temporary user-state/cache roots and loopback or in-process deterministic fixtures only. Tests must cover:

1. The default scripted TUI remains zero-network and does not inspect credentials; the existing OpenAI API-key route remains separate from subscription routing.
2. TUI login is explicitly initiated, responsive, cancellable/joined, draft-preserving, and does not resume or submit work. Paused startup/reopen makes no auth refresh/device-code request.
3. Private Demi-owned cache read/write and refresh behavior, including isolation from Pi/Codex CLI paths; no fixture touches real user state.
4. Explicitly initiated work can use/refresh the synthetic subscription credential without weakening exact model pins/constraints, tool pairing, usage, durability, or result fencing. Provider requests never initiate device login.
5. Expired/unavailable auth, cancellation, malformed/oversized fixture responses, and provider errors remain bounded and secret-safe.

No automated test or manual smoke may use actual credentials, network access beyond owned local fixtures, a real login/device code, a live provider, or the user's real config/cache/database/workspace. Live compatibility is not an acceptance requirement for this ticket.

## Scoped implementation evidence and final gate — pending

The implementation handoff reports the following scoped offline results (not ticket acceptance and not the coordinator's final six checks):

- `cargo +1.96.1 fmt --all -- --check` — PASS.
- `cargo +1.96.1 clippy -p demi-provider -p demi-cli --all-targets --locked --offline -- -D warnings` — PASS.
- `cargo +1.96.1 test -p demi-provider -p demi-cli --locked --offline` — **106 passed / 0 ignored**. Codex-specific test names include `private_path_modes_regular_files_and_redacted_debug`, `no_cache_never_prompts_or_contacts_auth_on_ordinary_work`, `rig_device_prompt_exchange_private_save_and_cached_reuse`, `cancel_and_errors_are_bounded_and_repeated_login_is_safe`, `login_timeout_clears_device_poll_and_explicit_invalid_grant_can_reauthenticate`, `refresh_is_serialized_across_models_and_errors_never_start_device_flow`, `canonical_subscription_wire_usage_redaction_and_tool_result_identity`, `errors_truncation_and_cancellation_do_not_fallback_or_leak`, `missing_session_never_dispatches_backend_or_device_flow_or_invents_http_status`, `malformed_snapshot_receipts_and_oversize_streams_fail_closed`, and `configured_pool_exposes_only_selected_backend_and_rejects_thinking`.
- TUI tests include `modal_actual_keys_render_and_escape_cancel_only_auth_preserving_draft`, `success_expiry_error_close_keys_are_responsive_and_quit_joins`, `actual_login_submission_uses_saved_session_without_resuming_or_sending_draft`, and `login_discovery_is_subscription_only_and_cache_is_untouched_on_open`. `routed_codex_paused_login_exact_ledger_usage_and_joined_shutdown_unknown_restart` exercises routed paused/login/ledger/reopen behavior. The focused PTY `codex_paused_start_smoke` passed.
- `cargo +1.96.1 build -p demi-cli --locked --offline` — PASS. The unchanged `demi-core` independently reports **334 passed / 1 ignored** on Rust 1.89.0; no core source changed, so this is not Codex-specific evidence.

The standard whole `python3 scripts/smoke_tui.py` suite is **not consistently green**: one retry passed, an earlier run timed out in the existing worker-tree/import `resumed` predicate, and the final-source run timed out in the existing conversation-tree `UI observes new paused activation token before send` predicate despite activation rows and PAUSED terminal output. This remains unresolved; do not count the focused Codex PTY or an earlier whole-suite pass as the final PTY check. See implementation logs `/tmp/codex-{fmt,clippy,tests,build,core-msrv}.log`, `/tmp/codex-focused-pty-final.log`, `/tmp/codex-pty-retry.log`, `/tmp/codex-pty.log`, and `/tmp/codex-pty-final.log`.

Coordinator must run the full six project checks and one read-only independent source review. Keep this ticket In progress until actual results are recorded; no review verdict is available yet. Preserve the historical DMI-037–042 review chronology and the accepted pre-feature parent validation as historical evidence; the old **620 workspace tests / 11 ignored and 334 `demi-core` tests / 1 ignored** are not DMI-043 implementation evidence.

## Non-goals

- Replacing, merging, or aliasing the billed OpenAI API-key provider.
- Reusing credentials from Pi/Codex CLI or implementing a shared/global credential broker.
- OAuth protocol reimplementation, Rig dependency upgrade, live-provider compatibility certification, or real-account testing.
- Changing native shell authority, credential inheritance, model policy, TUI paused-reopen behavior, or DMI-015's separate integrated acceptance contract.
- Claiming DMI-015 acceptance, MVP/Self-host completion, universal credential secrecy, or cross-platform parity.
