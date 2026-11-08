//! Pi RPC command names shared by encoding, logged input and response routing.
//! These are not an exhaustive vocabulary: unknown commands stay strings.

pub(super) const PROMPT: &str = "prompt";
pub(super) const EXTENSION_UI_RESPONSE: &str = "extension_ui_response";
pub(super) const CLEAR_QUEUE: &str = "clear_queue";
/// Queue fields in delivery order, paired with whether they are follow-ups.
pub(super) const QUEUE_KEYS: [(&str, bool); 2] = [("steering", false), ("followUp", true)];
pub(super) const ABORT: &str = "abort";
pub(super) const COMPACT: &str = "compact";
pub(super) const SET_SESSION_NAME: &str = "set_session_name";
pub(super) const EXPORT_HTML: &str = "export_html";
pub(super) const GET_LAST_ASSISTANT_TEXT: &str = "get_last_assistant_text";
pub(super) const GET_AVAILABLE_MODELS: &str = "get_available_models";
pub(super) const GET_AVAILABLE_THINKING_LEVELS: &str = "get_available_thinking_levels";
pub(super) const SET_MODEL: &str = "set_model";
pub(super) const SET_THINKING_LEVEL: &str = "set_thinking_level";
pub(super) const GET_STATE: &str = "get_state";
pub(super) const GET_SESSION_STATS: &str = "get_session_stats";
pub(super) const GET_COMMANDS: &str = "get_commands";
pub(super) const GET_ENTRIES: &str = "get_entries";
