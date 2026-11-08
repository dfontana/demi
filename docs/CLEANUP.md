# Code-quality cleanup checklist

Review of 2026-11-07 covering every crate and `bridge/src` (generated `protocol.ts` excluded).
It looks for dead code, magic values and hardcoded strings, and code that is overcomplicated or duplicated.
Six reviewers each read one area.
Every "unused" claim was checked with `rg` across `crates/` and `bridge/`, and a sample of the findings was re-checked by hand.
Line numbers are from parent `5f349b94` and will drift as items land. Search by symbol name when they do.

Severity: **high**, the code is wrong or brittle in a way that matters soon. **med**, worth a dedicated change. **low**, tidy it when you touch that code.
Items that reach across crates come first, because fixing them removes several per-crate items at once.

---

## 0. Bugs found along the way

- [ ] **The TUI shows a stop reason as Rust `Debug` text.** `crates/demi-tui/src/app.rs:4786` uses `format!("stopped:{reason:?}").to_lowercase()`. A rate-limited stop then appears as `stopped:ratelimited { resets_at: some(timestamp(..)) }`. Match on `StopReason` the way the CLI does (`crates/demi/src/lib.rs:614`). _(med)_
- [ ] **The fake harness ignores `set_model` in usage.** `crates/demi-fake/src/lib.rs:403,406,449,496,514,539,552,555` hardcode `"fake"/"fake-1"` in every `message_start`, and the codec reads the usage model from `message_start` (`pi/codec.rs:748`). Add one `assistant_shell(st)` helper. The fake's model table is also inconsistent: `model_object` gives a 100k window but fake-2 is 200000 (`:602` vs `:780`). _(med)_
- [ ] **Registry domain errors surface as "Invalid parameter name".** `crates/demi-daemon/src/registry.rs:439,449,486,496` wrap director-uniqueness errors in `rusqlite::Error::InvalidParameterName`, so the owner sees "registry: Invalid parameter name: director.name: …". Return the crate's own error from a `with_tx` variant. _(med)_
- [ ] **The editor's crate doc contradicts the code.** `crates/demi-editor/src/lib.rs:16` says "`0`/`$` alias `gh`/`gl`". Nothing binds those keys, and `DIVERGENCES.md:29,80` says there are no vim aliases. Delete the clause. _(med)_
- [ ] **The TUI help never mentions the leader key.** `HELP` (`app.rs:4423`) leaves out `space` and the leader actions: attach, park, kill, resume, ctrl+r. See also §1 "Key bindings". _(low)_

---

## 1. Cross-cutting themes

### Theme and palette
- [ ] **No palette exists anywhere; colours are inlined.** `demi-tui/src/app.rs` has about 35 `Color::*` uses (Cyan ×20, Yellow ×9, Magenta, Green, Red, Blue). Only `MUTED` (`:63`) is named. `demi-render` uses scattered `.cyan()`, `.magenta()`, `.red()`, `.green()` and `.dim()` calls (`tool.rs:17-21,102,110,176`, `view.rs:118,132`, `markdown.rs:26,29,35,323`, `markup.rs:112`, `diff.rs:43`, `graphics.rs:275`). Only `THINKING_GRAY` is named. `demi-editor/src/widget.rs:40,44,108,139` has its own Cyan, Yellow and Red. The same meaning is spelled several ways:
  - "selected" is Cyan+BOLD+REVERSED (`app.rs:3616`, `:4366`).
  - "highlighted row" is REVERSED at `:3516`, `:3546` and `:3831`, but REVERSED|BOLD at `:3718`.
  - "attention" is Yellow at six sites.
  - `view.rs:116` describes the owner's text as "the agent name's cyan", so render depends on a choice made in the TUI.

  Fix: add a `theme` module in `demi-render`, which tui and editor both depend on or can take styles from. It should hold named `Style`s: `ACCENT`, `ATTENTION`, `SELECTED`, `HIGHLIGHT`, `ERROR`, `OK`, `MUTED`, `TOOL_NAME`, `CODE`, `OWNER`, `RUNNING`, `FAILURE`. Give `EditorView` a styles struct. _(med)_
- [ ] **Glyphs and separators are repeated literals.** `"› "` (`tool.rs:283,289`), `" · "` (`markup.rs:110-135`, `view.rs:137`) and `"…"` (`tool.rs:83,132`, `wrap.rs:142`). The status glyphs `○ ◐` mean one thing in render and another in `app.rs:4220`. Put them in named consts next to the palette. _(low)_

### Stringly-typed states
- [ ] **Workspace state is an untyped string spread over 5+ files.** `"creating"`, `"active"`, `"failed"` and `"forgotten"` are compared by hand in `agent.rs:868,1012,1035,1052,1067,1331,3075`, `daemon.rs:251,268,289,796,1555`, `registry.rs:177,1085,1092,1142,1155,1370`, `server.rs:850` and `delivery.rs:293`. `set_workspace_state(&str)` accepts any typo. Add `enum WorkspaceState` with `ToSql`/`FromSql`/`as_str`/`is_active`. _(high)_
- [ ] **Request, route and delivery states are strings too.** `'open'/'answering'/'answered'/'expired'/'cancelled'`, `'pending'/'delivered'` and `'claimed'` appear in `registry.rs:61,317-348,1024,1190-1311`, `server.rs:106,1034`, `delivery.rs:388`. `delivery_state` gets its SQL value by stripping JSON quotes from a serde string: `to_json(&outcome).trim_matches('"')`. Add `RequestState`, `RouteState` and `DeliveryState` enums. _(med)_
- [ ] **Protocol enums are turned into labels by a serde round-trip.** `crates/demi/src/lib.rs:622` (`to_value(other).unwrap()["state"]`), `:730`, `demi-daemon/src/delivery.rs:499`, and the hand-written `Role` match in `attach.rs:119`. Add `as_str()`/`Display` on `Lifecycle`, `RunStatus`, `TurnStatus` and `Role` in demi-protocol. That also fixes bug §0.1 at its source. _(med)_
- [ ] **"Is a turn active?" status sets are rebuilt by hand in 7 places.** `agent.rs:2195` (`control_busy`), `:2299` (`resume_text`), `:2386` (`retire_director`), `:2502` (`stop`), `:3031` (`settled`) and `:3169` (`after_record`); `admission.rs:268` (`mid_turn`). Each list includes or leaves out Error/Starting differently. Add named `RunStatus` predicates in demi-protocol. _(med)_
- [ ] **TUI status text is also used as state.** `kill_armed` compares `self.status` with the prompt (`app.rs:1966`). `:1222` checks `starts_with("Disconnected"/"Connecting")`, `:1414` checks `== SLASH_WAITING`, and `:2067` checks `== PATH_CHOICE`. Rewording a message changes behaviour. Keep a `StatusKind` enum next to the text. _(med)_

### Wire contracts that are shared only as literals
- [ ] **Daemon RPC method names are string literals on both ends.** `"hello"` ×11, `"agents.list"`, `"agents.compact"`, `"agents.configure"`, `"agents.models"`, `"agents.resume"`, `"attach.begin"`, `"requests.list"`, `"daemon.shutdown"`… These appear in `demi-daemon/src/server.rs`, `demi/src/lib.rs`, `demi/src/client.rs:39,42`, `demi/src/attach.rs:65,189` and the bridge. Add a `demi_protocol::daemon::method` consts module, have `ts.rs` emit it, and give the bridge a typed `Methods` map so `call<M>` checks the method name, params and result (`bridge/src/client.ts:17,120`). _(med)_
- [ ] **The CLI builds raw `json!` requests and reads replies by key, although typed structs exist.** In `crates/demi/src/lib.rs`:
  - spawn at `:651` (`SpawnSpec`/`SpawnResult`);
  - send at `:787` (`"follow_up"|"steer"|"auto"` instead of `SendMode`);
  - stop at `:890` (`StopMode`);
  - remove at `:953-972` (`r["keptEdits"]` instead of `RemoveResult`);
  - status at `:474` (`DaemonStatus`);
  - show at `:982`, `:1171` (`TranscriptPage`, `SessionUpdate`);
  - inbox/answer at `:1052-1102` (`InteractionRequest`/`RespondParams`).

  `client.rs:142-170` builds `hello` by hand too, and falls back quietly on `notificationSettings`. A protocol field rename then fails silently instead of failing to compile. Use the `demi_protocol` structs, as `TuiHost` already does. _(high)_
- [ ] **RPC errors are classified by substring.** `client.rs:160` checks `e.contains("protocol")` although `RpcError::VERSION` exists. `attach.rs:202-217` matches four English sentences copied from `demi-daemon/src/agent.rs:1579`. `call()` throws away `RpcError.code` (`client.rs:251`). Return the code, and give the attach refusals distinct codes. _(med)_
- [ ] **The shim file layout is spelled out by hand on both sides.** The names `events.{n}.log`, `stderr.{n}.log`, `exit.{n}.json`, `launch.{n}.json`, `shim.lock` and `runtime/s/<id>.sock` appear in:
  - `demi-daemon`: `agent.rs:1088,1114,1220,3372,3400,3406`, `daemon.rs:807,964`, `history.rs:202,261,303`, `shim.rs:97`, `attach.rs:214`;
  - `demi-shim/src/server.rs:125-236`, the writer side.

  Export path helpers from `demi_shim`, which the daemon already depends on, and add `Paths::shim_sock(id)`. _(med)_
- [ ] **The shim control protocol is hand-built JSON on both sides.** The ops `tick`, `read`, `write`, `close_stdin`, `signal` and `ack_exit` are built in `agent.rs:662,1155,1229,1924-1983,2535-2551,3315,3383`, with signal names as strings such as `"SIGTERM"`. The shim matches them in `demi-shim/src/server.rs:385-483`. Add a serde `enum ShimRequest` in `demi-shim` and use `nix::sys::signal::Signal`. _(med)_
- [ ] **The exit receipt and the `attach-exec` arguments are untyped.** `demi/src/exec.rs:86` writes `{"code","signal"}`, which `demi-daemon/src/daemon.rs:955` reads by key. `exec.rs:35-46` hand-parses the flags and `demi-daemon/src/attach.rs:211`/`daemon.rs:133` hand-build them. Add an `ExitReceipt` struct and flag consts. _(low)_
- [ ] **Message-envelope format and escaping exist three times.** `demi-daemon/src/delivery.rs:454-569` writes `<agent-result>`/`<agent-request>`/`<agent-message>` with its own `escape`/`unescape`. `demi-render/src/markup.rs:1-70,193` parses them with another `unescape`. `bridge/src/delivery.ts:46` and `requests.ts:42` produce "the same text" with no parity test. Move the tags, escaping and formatters into `demi_protocol::envelope`, and add a golden fixture that both the Rust and TS tests assert. _(med)_
- [ ] **Protocol constants are hand-copied into the bridge.** `tools.ts:326` (`MAX_WAIT_MS = 120_000`), `tools.ts:148` (a second literal `maximum: 120000`), the "120 seconds" text at `:145` and "16 KiB" at `:164`. The daemon's error message also hardcodes 120000 (`delivery.rs:184`). Have `ts.rs` emit `MAX_WAIT_MS` and `RESULT_TEXT_CAP`, and format the messages from those constants. _(med)_
- [ ] **Env var names are bare literals in several crates.** `DEMI_SOCKET`, `DEMI_AGENT_ID`, `DEMI_RUNTIME_DIR`, `DEMI_HEADLESS`, `DEMI_PARENT_ID`, `PI_CODING_AGENT_DIR`, `ZMX_DIR` and `ZMX_SESSION` appear in `demi-daemon/src/attach.rs:56,105-149,171,205`, `config.rs:431` (`reserved_env`), `paths.rs:27`, `demi/src/client.rs:152` and `demi-shim/src/server.rs:123`. Hoist the shared ones into `demi_protocol`. Add `Paths::zmx_dir()`, plus `start_lock()` and `daemon_log()` (`client.rs:394,406,412`). _(low)_
- [ ] **Harness tool names are known outside the adapter.**
  - `demi-render/src/acp.rs:109` checks `name == "dispatch"` to decide how a tool row renders.
  - `pi/codec.rs:998,1384,1394` compares against `"dispatch"`, `"edit"` and `"write"` instead of asking the classification table.
  - `pi/harness.rs:23` (`DEMI_BRIDGE_TOOL_NAMES`) and `tools.rs:25` (`PI_TOOLS`) list the same names twice.

  Key render off `ToolKind::Delegate`/`DemiMeta`, and have the codec use `Class::*`. _(med)_
- [ ] **The `"interrupted"` status detail is a magic string shared across crates.** It is produced at `pi/codec.rs:565` and checked at `notifications.rs:240`. Renaming it silently brings back "Agent finished" alerts on interrupt. Use a typed field on the status event. Likewise, `notifications.rs:228` matches the title text `"rate limit"` and ignores the configured `[rate_limit] patterns`. _(med)_
- [ ] **Pi knowledge lives in the daemon.** The thinking-level allowlist `"off"|…|"max"` is written out twice (`daemon.rs:646`, `config.rs:341`), and `validate_tool_selection` (`daemon.rs:925`) knows about Pi `--tools`. Move both behind `Harness::validate_thinking`/`validate_tools` in demi-adapters, next to `validate_prompt` (DESIGN §3). _(med)_
- [ ] **Protocol types are deserialized straight from Pi's wire JSON.** `pi/harness.rs:408` (`CompactResult`) and `:423` (`SessionStats`). As a result, demi-protocol and the generated TS carry Pi's field names, which breaks DESIGN §3. Add private Pi structs with an explicit mapping. `get_session_stats` is also parsed a second way in `pi/codec.rs:1171-1201`, and there are two parallel usage models: `control::SessionStats` and `agent::UsageSnapshot`, with `f64` vs `f32` percent. _(med)_

### Fields promised on the wire but never filled
- [ ] **`AgentRow.subagents_running`** is always `0` (`registry.rs:1361`), nothing reads it, yet it is a required wire field (`demi-protocol/src/agent.rs:260`). Remove it, or default and skip it. _(med)_
- [ ] **`ContextUsage::auto_compact_at`** is always `None` (`agent.rs:111`, written at `pi/codec.rs:1196`). **`DemiMeta::parent_tool_call_id`** (`meta.rs:51`) has zero references. _(low)_
- [ ] **`ControlResponse::Prompt(PromptDisposition)`'s payload is thrown away.** The daemon does `let _handled = matches!(…)` (`agent.rs:2793`), and `Unknown(String)`, including the `"missing"` sentinel, is never read. Turn it into a unit `PromptAccepted`, or act on the disposition. _(med)_

### Key bindings
- [ ] **Key bindings live in three hand-synced places.** The `HELP` text (`app.rs:4423`), `draw_leader` (`:4483`, a hand-laid-out copy of `leader_key` at `:1902`) and the match arms. The help text also states step sizes separately: "move 10 agents" (`:4441`). Drive help and the leader popup from one `LEADER` table, and add `WHEEL_ROWS`/`PAGE_ROWS` consts (3 at `:2454-2522,2993,2997`; 10 at `:2022,2036`). _(low)_

---

## 2. Per crate

### demi-tui (`app.rs`)

**Structure**
- [ ] **Split `app.rs` (5047 lines) into an `app/` module:**
  - `host.rs`: the traits, `:70-170`
  - `sync.rs`: snapshot, notify, hydration, `pump`, `complete`, `:801-1686`
  - `keys.rs`: key routing and slash commands, `:1688-2402`
  - `mouse.rs`
  - `inbox.rs`: `inbox_key`, `answer_inbox`, `draw_inbox`, `RequestForm`, `response_for`
  - `tree.rs`: `visible_agents`, `tree_row`, `natural_cmp`, the status/lifecycle helpers
  - `help.rs`
  - `text.rs`: `plain_text`, `compact`, `dollars`, `session_summary`, `slash_parts`, `unquote_path`

  `regressions.rs` moves under `app/`. _(med)_
- [ ] **`App` is a god-struct of about 95 fields with a hand-written 90-line `Default`** (`:247-462`). Group the fields into `InboxState`, `TranscriptState`, `PopupState`, `HitRects` and `LinkState`, and derive `Default` where possible. _(med)_
- [ ] **`draw_agent` re-indexes its layout parts.** `:3463` has `let parts = [parts[0], parts[1], parts[3]]`, and it builds `EditorView` twice (`:3416`, `:3467`). Destructure the layout into named rects once. _(low)_

**Overcomplicated / duplicated**
- [ ] **`apply_snapshot` re-implements `note_requests`.** `:805,817-830` is a copy of `:877-894`. Call `self.note_requests(true)`. _(med)_
- [ ] **`PickerKind` is matched in 7 places to reach parallel vectors** (`:1500-1530,1812,1829-1854,3679-3715`). Build a `Vec<PickerOption{value,label,detail}>` once, when the picker opens. _(med)_
- [ ] **The slash and `@` popups duplicate navigation and rendering** (`:2086-2095` vs `:2107-2116`; `:3497-3522` vs `:3527-3551`). Extract `step_popup` and `popup_rows`. _(med)_
- [ ] **`RequestForm` is rebuilt from JSON on every access.** `request_message` (`:4105`) builds the whole form, including `serde_json::to_value`, just to read `.message`. That happens per inbox row per frame (`:3825`), and `selected_form()` runs several times per key and per frame (`:3000,3016,3025,3289`). Cache it per request. _(med)_
- [ ] **`complete()` is a 340-line match** (`:1261-1599`); the `Models` arm is five levels deep. Split out `on_models`, `on_controlled` and `on_interrupted`. `key_with_worker` (`:1693`) and `input_key` (`:2055`) have the same shape. _(med)_
- [ ] **The keep-selection-in-view scroll logic is copied three times** (`:3340,3805,3942`). Make it one `scroll_into_view`. _(low)_
- [ ] **`draw_tree` clones every visible `AgentRow` each frame** (`:3333`). `has_children`/`tree_level` are O(n) per row, and `visible_agents` (`:3158`) does an O(n²) ancestor check. Return `(row, level, has_children)` from a single traversal. _(low)_
- [ ] **The editor-outcome `ExternalEditor`/`Yank` branches are duplicated** (`:2191-2205` vs `:3043-3057`). So is the terminal hand-off bookkeeping (`:509-525` vs `:642-654`); the editor path doesn't reset `title_request_count`. Extract `yank()` and `suspended(worker, f)`. _(low)_
- [ ] **`inbox_key` repeats alt+←/→, Esc and `?` across branches** (`:2954-3091`). Split it into list and detail handlers that share one common handler. _(low)_
- [ ] **Sentinel and tuple types.** `NO_DRAFT = u64::MAX` (`:56`) should be an `Option`. `deferred_slash`/`submit_after_picker` share a positional `(AgentId, String, SendMode, u64)` (`:258,346,1409,1485`), which should become a `PendingSubmit` struct. _(low)_
- [ ] **`tick_spinner` and `tick_mail_pulse` are identical** apart from the interval (`:572`, `:606`). Use a `Ticker` struct. _(low)_
- [ ] **The "bare `/name` draft" check is repeated four times** (`:2216,2660,2731,3555`), and each copy calls `editor.text()` again. Make it one `bare_slash()` helper. _(low)_
- [ ] **The `provider/id` model key is built inline three times** (`:1516,1833,3708`), allocating inside a `position` search. Make it one `model_key()`. _(low)_
- [ ] **`demi_editor::Mode::Insert` is written out ten times.** Add `Editor::is_inserting()`. _(low)_

**Magic values**
- [ ] **Layout numbers are unnamed:**
  - narrow breakpoint `92` (`:3253`) and tree width `clamp(25,42)` (`:3264`);
  - editor heights 5/4/3 (`:3420`) and `4 + editor_height` (`:3425`);
  - header `Length(2)`, which is tied to `draw_agent_header` (`:3431`);
  - picker 76×70% (`:3677`), inbox 35/65 (`:3767`), prompt 40% (`:3851`);
  - leader popup 62×7 (`:4484`) and `height - 2` (`:2039,2043`).

  Name the meaningful ones. _(low)_
- [ ] **Status messages are duplicated and worded inconsistently:**
  - "No focused agent" vs "No agent selected" for the same condition (`:1740,2172,2223` / `:1914,1941,2609`);
  - "Disconnected: {e}; reconnecting…" ×4;
  - "Unknown leader key" ×2, "No thinking levels…" ×2, "Loading slash commands…" ×2;
  - the clipboard messages ×3, in mixed case.

  Make them consts next to `SLASH_WAITING`. _(low)_

**Dead code**
- [ ] **`inbox_detail_rect`** is written every frame but read only by tests (`:328,438,3260,3792`). _(low)_
- [ ] **The `Host` trait's default methods** `commands`, `compact`, `configure`, `models`, `control` and `presence` (`:121-156`) exist only so `FakeHost` can skip them; the one real host overrides all six. Make them required. _(low)_
- [ ] **Redundant arms.** `Event::Resize(_, _) => {}` before `_ => {}` (`:721`); two arms build the same "changed nothing" string (`:1362,1368`). _(low)_
- [ ] **`requests_changed`** (`:871`) only calls `clamp_inbox()`. Inline it, or have it also set the `dirty = true` that every caller sets. `let _lines =` (`:3657`) hides a cache warm-up; write the call with a comment instead. _(low)_

### demi-tui (other files)
- [ ] **`graphics.rs`:** `DA1_KEY_GRACE` (`:148,250,275`) also bounds the APC filter; rename it `KEY_GRACE`. The probe id `i=31` is repeated (`:20,62,134`), and `Replies::feed` re-checks it by hand instead of using `REPLY_PREFIX`. `4096` (`:238,277`) should become `MAX_PENDING`. _(low)_
- [ ] **The OSC-2 title escape is duplicated** (`terminal.rs:51`, `app.rs:543`). Add one `set_title(out, &str)`. _(low)_
- [ ] **`worker.rs`:** the thread-spawn boilerplate appears four times (`:348,469,503,534`); add `spawn_named()`. The doc comment for `Interrupted` sits on `Dequeued` (`:277-285`). _(low)_
- [ ] **`files.rs`:** `impl Query` comes before `struct Query` (`:37-71`). `Entry.dir` duplicates the trailing `/` on the path (`:194`). _(low)_

### demi-render

**Dead code**
- [ ] **`graphics::MAX_BASE64`** (`graphics.rs:37`) is unused and duplicates `demi_adapters::pi::codec::MAX_IMAGE_BASE64`. Delete it. _(med)_
- [ ] **`StreamingMarkdown`** (`stream.rs`, re-exported at `lib.rs:27`) has no production caller; only `tests/regression.rs` uses it, and `finish()` is the same as `frame()`. Wire it in, or move it to the tests. _(med)_
- [ ] **Empty `impl Envelope<'_> {}`** (`markup.rs:191`). _(low)_
- [ ] **`ItemBody::Thinking.redacted`** is always `false` in production (`acp.rs:139`). _(low)_
- [ ] **Unused variants.** `ToolKind::{Edit,Todo,Mcp,Question,Other}` are never matched (`model.rs:12-21`). `ToolStatus::Cancelled` is never produced, because ACP cancelled maps to `Pending` (`acp.rs`); either map it or drop the variant. _(low)_
- [ ] **Public API used only by tests.** `Hit`/`hit` (`view.rs:13,298`), `body`/`tool_lines` (`tool.rs:143,298`), `markdown` (`markdown.rs:190`), `MAX_ROWS`/`dimensions`/`fit` (`graphics.rs:34,208,292`) and `lang_for_path` (`highlight.rs:31`). The non-`_gfx` wrappers exist only so tests can pass `None`. _(low)_

**Overcomplicated / duplicated**
- [ ] **Focus highlight and block indent are reimplemented by each row builder** (`tool.rs:121,156,206,237,245,250,258,277-294`; `view.rs:62,84-111`). Apply focus once in `view::render_item`, and use one `indent()` helper with one constant. _(med)_
- [ ] **Markdown is parsed many times per render** (`markdown.rs:217-254`, `markup.rs:333-351`). That is up to about 20 pulldown passes per streaming re-render, and `lines.remove(0)` in a loop (`:242`) is quadratic. Share one pass; use `drain(..n)`. _(low)_
- [ ] **`thinking_lines` builds the gist before the `expanded` early return** (`tool.rs:226`). _(low)_
- [ ] **`body_gfx` has a closure named `cap` that shadows the function `cap`** (`tool.rs:158` vs `:127`), and its extra `truncate` pass re-segments lines that are already fitted. Diff bodies skip `BODY_CAP`; confirm that's intended. _(low)_
- [ ] **`Placed.tool` re-computes `class()`** (`view.rs:230` vs `:74`). The positional 5-tuple `Key` (`key.2`, `key.3`) should be a struct. Items that render empty re-render on every layout miss. _(low)_
- [ ] **Three hand-rolled `Mutex<Option<HashMap>>` caches** (`graphics.rs:148,213,317`). Use `LazyLock` (as `highlight.rs:13` does), and name `16_384`, `1024`, `4096` and the `8×16` default cell size. _(low)_
- [ ] **Duplicated error strings and logic.** "too large to show" ×2 and "no diagram" ×2; `dimensions` and `prepare` repeat the same guard and key logic. The inline-code style is defined twice (`markdown.rs:25` vs `:323`). _(low)_

**Structure**
- [ ] **`Image` is defined in `graphics`** and re-exported into `model` (`model.rs:5`). Define it in `model.rs` instead. _(low)_

### demi-daemon: `agent.rs`, `daemon.rs`, `registry.rs`

**Structure**
- [ ] **Split `agent.rs`** (3429 lines, one `impl Actor` of about 2800). Its longest functions are `control_response` (245 lines), `command` (228), `on_record` (177), `launch` (145), `attach_begin` and `attach_poll` (130 each). Proposed `agent/` modules: `mod`, `ring`, `idle_park`, `launch`, `lease`, `control`, `send`, `stop`, `log` and `stale`. _(med)_
- [ ] **Group the `Actor` fields** (about 30, `:421-474`) into receipt and attach-state sub-structs with a `reset()`; they are always reset together (`:1103`, `:3364`). _(low)_
- [ ] **`history_tests` (`daemon.rs:1105-1608`) is mostly not about history,** and it hosts fixtures that `integration_tests.rs` uses. Move them to a `test_support` module. _(low)_

**Dead code**
- [ ] **`PendingControl::Models.{current_model,thinking}` and `Configure.model`** are carried forward and never read (`agent.rs:495-500,2247,2833-2931`). `Control.after_set_name` is redundant with the `action` change (`:506,2274,2966`). _(med)_
- [ ] **`auto_park_check` has a second gate that can never fail** (`agent.rs:719-778`): `if !eligible` at `:775` is unreachable. Make `auto_park_eligible` the single gate, so the predicate the tests check is the one production uses. _(med)_
- [ ] **`PendingDeliveryGuard` is a trait with a single impl,** behind `Arc<dyn …>` (`daemon.rs:39-60,101`). Replace it with a `Registry::has_pending_delivery` method. `lib.rs:17,23` re-exports `PendingDeliveryGuard`, `RegistryPendingDeliveries` and `RESUME_MESSAGE` with no users outside the crate, and `pub mod registry` can be private. _(med)_
- [ ] **`Config::resume_message`** is always `RESUME_MESSAGE` (`daemon.rs:84,137,1153`). `idle_park_after` always equals `idle_park_minutes*60` (`:99,126`). _(low)_
- [ ] **`LaunchRecord::child_pid`** is SELECTed but never read (`registry.rs:159,979,1000`). _(low)_
- [ ] **The "legacy" stop-intent format is still what `set_stop_intent` writes** (`registry.rs:82-105,775`). Write `StopIntent` everywhere and drop the string branch, or at least fix the comment. _(low)_
- [ ] **The request-route backfill migration runs on every open** (`registry.rs:273`), which contradicts "never migrated". Remove it, or bump `SCHEMA_VERSION`. _(low)_
- [ ] **`let _handled = matches!(…)`** (`agent.rs:2793`); see §1 PromptDisposition. _(low)_

**Overcomplicated / duplicated**
- [ ] **The attach-lease refusal lists every `Cmd` variant to send one error** (`agent.rs:1652-1702`, ending in `unreachable!`), and `fail_control` (`:510`) does the same. Add `Cmd::refuse(e)` and `PendingControl::fail(e)`. _(med)_
- [ ] **`exited`, `lost` and `reconcile` duplicate the end-of-launch teardown** (`agent.rs:3309-3343,3363-3428`, `daemon.rs:805-836`). Extract `conclude_launch`, `read_exit(dir,n)` and `StopIntent::terminal_lifecycle()`. _(med)_
- [ ] **Two different definitions of "settled"** (`agent.rs:3030` vs a local one at `:3169`). _(low)_
- [ ] **`status = X; reg.set_status(X); publish_row` is repeated** with inconsistent error handling (`:847,903,911,1185,1416,3328`). Add `set_run_status()`. _(low)_
- [ ] **`send()` re-implements `relaunch()`** with a different "never launched" predicate (`:2060` vs `:926`). `resume_text` fills its template twice. _(low)_
- [ ] **`create_workspace` has a three-deep `if let` plus `expect("nested parent")`, and an eager `unwrap_or(source.clone())`** (`:955-1017`). _(low)_
- [ ] **Registry duplication.** `INSERT INTO admissions` ×3 (`:386,556,638`); `launches`/`latest_launch` repeat the row mapping and decode `exit` two ways (`:970-1006`); `now().0 as i64` ×10; the director query ×4 (`daemon.rs:431,451`, `registry.rs:434,481`). _(low)_
- [ ] **Flag parameters.** `emit(live, live)` takes two bools (`:3203`); `spawn_internal(allow_director)` guards a case that can't happen (`daemon.rs:580,605`). Throwaway `oneshot` reply channels (`:790,907,919,2127`) should become `Option` replies. _(low)_

**Magic values**
- [ ] **Unnamed timings and sizes.** 250 ms attach poll, 10 ms floor, 5 ms exit poll, 250 ms reconnect (`agent.rs:629,632,3321,3397`); `broadcast::channel(4096)`, a 3600 s retention sweep and a `16 << 10` stderr tail ×2 (`daemon.rs:1021,1056,965,968`). Name them next to the existing consts at `agent.rs:43-58`. _(low)_
- [ ] **Repeated error strings.** "attach lease owns the session" ×8, "Pi exited before replying" ×3, "the agent is not running" ×3, "the agent is stopping" ×3, "the shim connection failed" ×2. Also the default director name `"director"` ×2 (`daemon.rs:489,515`) and the `"@-"` revset (`agent.rs:981`). _(low)_

### demi-daemon: other modules

**Dead code**
- [ ] **`config::from_env` and `read_logs`** have no callers (`config.rs:244,331`); `read` (`:335`) is test-only. _(med)_
- [ ] **`call()`'s `"daemon.shutdown"` arm is unreachable,** because `connection()` handles it first (`server.rs:686` vs `:227`). _(low)_
- [ ] **`env.remove("DEMI_HEADLESS"/"DEMI_PARENT_ID")` is overwritten on the next lines** (`attach.rs:136`). _(low)_
- [ ] **`Jj::create`, `diff`, `is_stale` and `Created::colocated` are test-only** (`workspace.rs:269,308,340,674`). _(low)_
- [ ] **The `tui.presence` refusal can never fire:** `client_kind` and `tui_registration` are always in step (`server.rs:208-222`). `is_bridge = params["client"] == "bridge"` (`:164`) re-parses what `hello` already returned as `kind`. _(low)_

**Overcomplicated / duplicated**
- [ ] **`pump` duplicates its claim-and-push block for results and requests** (`delivery.rs:344-393` vs `:401-447`). Extract `push_batch`. _(med)_
- [ ] **The `deliveries.ack` and `requests.ack` handlers are copy-paste** (`server.rs:249-298`). Add `BridgeBatch::matches` and one `ack_batch`. _(med)_
- [ ] **The ancestor walk is written twice** (`server.rs:524` `is_in_subtree`, `delivery.rs:156` `covers`). _(med)_
- [ ] **"Load agent or refuse 'unknown agent'" appears about 8 times** in `server.rs` (`:576-944`), and `workspaces.diff`/`forget` repeat the agent→workspace resolution. Add `agent(d,id)` and `agent_workspace(d,id)` helpers. Unknown `agents.wait` ids are checked three times (`server.rs:568,603`, `delivery.rs:186`). _(med)_
- [ ] **Bridge connections are registered in two registries,** each with its own `BridgeRegistration` type (`notifications.rs:173,362`, `delivery.rs:27,139`). Keep the delivery one. _(med)_
- [ ] **History builds its log path and driver twice** (`history.rs:197` vs `:257`, also `agent.rs:1179,1218`); extract `launch_driver`. The JSONL reader is implemented three times (`history.rs:84`, `shim.rs:72`, `shim.rs:194`); add one `shim::records(path)` iterator. _(low)_
- [ ] **`capacity`'s slot test is an 11-line boolean chain with `?` calls inside** (`admission.rs:113`); extract `holds_slot()`. The queue lookup by id appears twice (`:139,233`). _(low)_
- [ ] **Repetition in `notifications.rs` and `config.rs`.** The "notifications unavailable" logging is duplicated (`notifications.rs:313,322`), and the `env_remove`/`env` pairs (`:72-91`) can be one table loop. `config.rs:257-266` wraps errors with `format!("config {}: {e}")` ×5, and `FileConfig` adds per-field `#[serde(default)]` on top of the struct-level one. _(low)_
- [ ] **`Jj::repo_root` copies `run`'s fixed args,** including the required `snapshot.auto-update-stale=false` (`workspace.rs:172,204`). Put them in one `FIXED_ARGS` const. The rule itself was verified to hold for every daemon jj call. _(low)_
- [ ] **`util.rs` hand-rolls ULID randomness from `/dev/urandom` with `expect`,** plus civil-date maths (`:26-63`). `now()` is re-implemented in `demi-shim/src/server.rs:45`. At least make `ulid` return a `Result`; adding a crate is the owner's call. The "canonicalize or keep" closure is duplicated (`cache.rs:62`, `config.rs:528`). _(low)_

**Magic values**
- [ ] **Unnamed timeouts.** zmx 5 s/10 s (`attach.rs:179,234`); wait poll 20 ms and pump tick 100 ms (`delivery.rs:244,321`); accept backoff 100 ms and shutdown flush 50 ms (`server.rs:56,232`). The transcript limit `1..=1000` (`server.rs:934`) is also hardcoded in the CLI (`demi/src/lib.rs:984`); add `MAX_LIMIT` next to `history::DEFAULT_LIMIT`. _(low)_

**Structure**
- [ ] **`daemon::private_dirs` is a generic helper but lives in `daemon`,** next to a stricter `demi_shim::private_dir`. Move it to `util`. `path_within` is a one-caller wrapper. _(low)_
- [ ] **`mcp.rs` and `pi_agent_dir.rs` spell out `Result<_, String>`** instead of `util::Result`. _(low)_

### demi-adapters
- [ ] **`PiCodec::record` is a 230-line match** (`pi/codec.rs:513-742`). Pull out `agent_settled`, the response bookkeeping and `queue_update`. `rate_limit_match` is computed three times per settle (`:541,550,566`). _(med)_
- [ ] **`encode_with_responses` re-parses its own output to collect ids** (`codec.rs:1309`). `Driver::send_id` (`driver.rs:161`, `harness.rs:166`) duplicates `response_ids`; delete it and use `response_ids` at `agent.rs:1913`. `PiCodec::encode` (`:1211`) is test-only. _(med)_
- [ ] **`clear_queue` is classified twice:** in the codec (`codec.rs:677-701`), then again by text in `harness.rs:193-213,257-276`. `[("steering",false),("followUp",true)]` ×3. `ClearedMessage` duplicates `QueuedMessage`. _(med)_
- [ ] **The bridge install's chmod repair is unreachable,** because the first `verify_contents` already requires 0600 (`pi/bridge.rs:110-117`). The bridge source list is written out four times (`:12-61`, and the tests skip `environment.ts`). _(med)_
- [ ] **Pi RPC command names are scattered literals:** `"prompt"` ×11, `"get_entries"` ×8, `"get_state"` ×7, `"extension_ui_response"` ×7, `"clear_queue"` ×6. Add a `PiCommand` enum or a `wire` consts module. _(med)_
- [ ] **Hydration serializes JSON only to decode it again** (`pi/hydrate.rs:109-135`), and keeps a divergent `text_of` (`:90` vs `codec.rs:152`). _(low)_
- [ ] **Small items.**
  - The 8 MiB cap is restated as prose (`codec.rs:407`, `harness.rs:299`).
  - `TurnStatus::` written out ×6.
  - The user message id is formatted twice (`codec.rs:768,779`).
  - `pi_dispatch_result_title` decodes a whole `AgentRow` for three fields (`tools.rs:105`).
  - These pub items have no outside users: `ANSWER`, `PiDriver`, `tools_with_bridge`, `session_dir`, `display_path`.
  - Two public types are named `AgentCommand` (`command.rs:9` and `demi-protocol/src/control.rs:43`), aliased as `CommandInfo` in three files.

  _(low)_

### demi-protocol
- [ ] **Unused or test-only items.** `RpcError::INVALID_REQUEST` (`daemon.rs:117`) is unused, and `UsageSnapshot::cache_hit_ratio` (`agent.rs:132`) is test-only. _(low)_
- [ ] **Stale comments.** The "not yet served" notes at `schema.rs:69` and `control.rs:1-4` describe methods that are served now. The `CloseOutcome::Expired` doc misses dialog timeouts. _(low)_
- [ ] **`schema.rs`/`ts.rs` (a 458-line generator) ship in every binary** but only tests use them. Gate them behind a `codegen` feature. `ts::typescript` round-trips the schema through a string (`ts.rs:37`). The `#[allow(dead_code)]` on the schema root is justified; switch it to `#[expect(dead_code, reason = …)]`. _(low)_
- [ ] **Three skip-default helper conventions:** `is_false`, `Not::not` and `is_zero`. `Transcript::apply` re-implements `key()` (`transcript.rs:33` vs `:143`). _(low)_

### demi-shim
- [ ] **The shim control ops are stringly typed** (`server.rs:385-483`); see §1 ShimRequest. The 64 KiB read chunk is allocated on every wake-up (`:343`). _(low)_
- [ ] **Stale record-format docs** (`log.rs:80` `<o|i|t>` is missing `x`; `server.rs:328`). `SUN_PATH_MAX` is pub but only used internally. The default runtime dir is duplicated with `demi-daemon/src/paths.rs:27`. _(low)_

### demi-fake
- [ ] **The model is hardcoded (see §0).** Other small items:
  - `retry_turn`'s unused `prompt` (`let _ = prompt;`, `lib.rs:534`) and `let _extension` (`:851`).
  - `State::messages` duplicates `entries`.
  - `respond` and `fail` duplicate the reply envelope (`:132-165`).
  - The `steer`, `follow_up` and `get_messages` commands are kept only for parity; say so in the doc.

  _(low)_

### demi (CLI)
- [ ] **`command()` is a ~480-line match that repeats the `TuiHost` RPC wrappers** (`lib.rs:629-1109` vs `:347-468`): compact, configure, models, interrupt and stop/resume are each done twice, with different error texts. Add typed `Client` methods shared by both, then one function per subcommand. _(high)_
- [ ] **Near-copies.** The `Model` and `Thinking` handlers are near-copies (`:822` vs `:850`). `resume` and `resume --all` duplicate each other and re-implement `each_agent`'s failure counting (`:898-942,1148`). _(med)_
- [ ] **Two "is demid.lock held" probes with different semantics:** `lib.rs:517` treats any error as held, while `client.rs:512` only counts `EWOULDBLOCK`. Pick one. _(med)_
- [ ] **Dead or over-public items.**
  - The `Cmd::Notify` arm in `command()` is unreachable (`:641`).
  - `Client::is_timeout` (`client.rs:177`) is test-only and shares its name with a private fn.
  - `pub use client::Client` has no outside users.
  - `exec::REFUSED` is pub but only used in its own module.
  - `connect_existing` lives in `lib.rs`, which forces `hello` to be `pub(crate)`.

  _(low)_
- [ ] **Magic numbers in `ls`, `show` and shutdown.** Column minimums and widths (`:685-692,759`); the shutdown wait repeats `START_WAIT`/`START_POLL` as bare numbers (`:507,512`). _(low)_
- [ ] **`each_agent`'s doc comment sits on `workspace_in_use`** (`:1111`). Internal subcommands are dispatched three different ways (`shim`/`attach-exec` before clap, `__notify` through clap). _(low)_

### demi-editor
- [ ] **Two constants for one tab width:** `TAB_WIDTH` (`lib.rs:38`) and `TAB_STOP` (`layout.rs:10`). _(med)_
- [ ] **Grapheme-to-cell rendering exists twice** (`widget.rs:86-100`, `layout.rs:261-274`). _(med)_
- [ ] **Duplicated helpers.** The smart-case regex builder ×2 (`lib.rs:1010,1055`) and the indent computation ×2 (`:750,878`). `label_alphabet()` allocates a `Vec` on every render (`:194`). _(low)_
- [ ] **Boolean flag parameters:** `move_by(vertical)`, `undo_redo(undo)`, `delete_selection(change)`, `open(below)`, `indent(indent)` and `search(forward)`. Use helix `Direction` or small enums. _(low)_
- [ ] **Dead or test-only items.** `PromptKind` has one variant and its only reader discards it (`widget.rs:47` hardcodes `" s/ "`). `Editor::cursor()` and `selection_text()` are test-only. `widget.rs:26,66` and `layout.rs:284` use border arithmetic as bare numbers. _(low)_

### bridge (TypeScript)
- [ ] **`registerDeliveryPush` and `registerRequestPush` are copies of one mechanism** (`delivery.ts:7-41`, `requests.ts:7-37`). Make one `registerAckedPush`. _(med)_
- [ ] **`BridgeNotification` (`client.ts:4-9`) hand-mirrors the generated `Notification` union,** which forces the casts at `delivery.ts:146` and `requests.ts:22`. Use the generated union. _(med)_
- [ ] **Untyped `call()` params** (`tools.ts:63,105,251,277,302`, `delivery.ts:141`, `requests.ts:17`, `index.ts:74`). At least add `satisfies <Type>`. _(med)_
- [ ] **Small duplicates.** `escape`, `describe`, `isObject`/`isRecord` and abort-to-Error each exist twice; move them to a `util.ts`. `BridgeRpcError` is built three times. There are two LF framers that differ (`trim()` vs strip `\r`). _(low)_
- [ ] **Inline backoff numbers:** `?? 250` ×3, `10_000`, `2_000`, `2000` ×2 (`client.ts:90,96,309,378`, `tools.ts:341,359`, `director-prompt.ts:233,260`). _(low)_
- [ ] **Agent name/prefix resolution differs between TS and Rust** (`tools.ts:395` rejects an ambiguous exact name; `demi/src/lib.rs:542` takes the first match). Align the two and document the rule in DESIGN, or resolve names in the daemon. _(low)_
- [ ] **Shape duplication.** The environment shape is declared three times (`index.ts:9`, `director-prompt.ts:231,258`). The `agents.get` lambda is passed twice (`index.ts:74-75`). The `result` tool output is one 300-character template (`tools.ts:172`). _(low)_

---

## 3. Tests

- [ ] **Nine near-identical `World` sandboxes, and they have already drifted.** `crates/demi-it/tests/{cli,workspace_api,tui,cli_attach,history,hydration,attach,daemon,bridge,client_timeouts}.rs` each re-define the env-clearing sandbox and helpers like `demi`, `ok`, `rows`, `until`, `idle`, `jj` and `kill_daemon`. The `DEMI_ZMX_COMMAND` "never reach a real zmx" guard is set only in `cli`, `cli_attach`, `attach` and `hydration`; `daemon`, `workspace_api`, `tui`, `history`, `bridge` and `client_timeouts` lack it. Move one `World` into `crates/demi-it/src/lib.rs` or `tests/common/mod.rs`, with the guard included. _(high)_
- [ ] **Four copies of the JSON-RPC test `Client`** (`attach.rs:154`, `daemon.rs:774`, `hydration.rs:156`, `history.rs:143`), plus four `wait`/`until` poll loops and two `fake(turn)` helpers. Share them through the same module. _(med)_
- [ ] **A byte-identical `sql` helper** in `delivery/mod.rs:3` and `integration/mod.rs:8`, with a third variant at `attach.rs:1275`. The unused `_w: &World` parameter on `delivery/mod.rs:13` `director()` is passed by eight callers. _(low)_
- [ ] **Director test-record boilerplate ×5** in `demi-daemon/src/integration_tests.rs`. Add `director_record(id)`. _(low)_

---

## Suggested order

1. Fix the four bugs in §0 (small and user-visible).
2. Delete the dead code, crate by crate (low risk, shrinks the rest of the list).
3. Share the test `World` (it closes the zmx-guard gap).
4. Make the CLI use protocol types (high: drift fails silently today).
5. Add the state enums (workspace first) and the protocol `as_str`/predicates.
6. Add the theme module, then split `app.rs` and `agent.rs` (the large, mechanical moves go last, once the logic is simpler).
