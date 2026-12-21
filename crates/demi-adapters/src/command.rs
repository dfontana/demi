//! Commands the daemon sends to an agent, independent of harness.

use demi_protocol::interaction::InteractionResponse;
use demi_protocol::meta::{CoordinationNotice, Origin, ProjectResultProvenance};

pub use demi_protocol::daemon::SendMode;

#[derive(Debug, Clone, PartialEq)]
pub enum HarnessCommand {
    Send {
        text: String,
        mode: SendMode,
        origin: Origin,
    },
    /// Start from idle only; never enqueue if the native writer became busy.
    SendIdle {
        text: String,
        origin: Origin,
        /// The owner's original words only, separate from the recipient's
        /// rendered attachment references. A blank draft uses a generic label.
        attachment_prompt_excerpt: String,
    },
    /// Same follow-up prompt as `Send`; the adapter may journal display-only
    /// provenance if it can also prove which transcript message consumed it.
    DeliverProjectResult {
        text: String,
        provenance: ProjectResultProvenance,
    },
    /// The existing daemon return-note follow-up, with display-only evidence.
    DeliverCoordinationNotice {
        text: String,
        notice: CoordinationNotice,
    },
    /// Owner topic prompt in the current director session (not a new context).
    SendTopic {
        text: String,
        link: demi_protocol::topics::TopicLinkV2,
    },
    /// Cancel open dialogs, clear queued messages and abort the turn;
    Interrupt,
    /// Clear queued messages without aborting the turn; their texts come
    /// back like an interrupt's (Pi's alt+up "edit queued messages").
    Dequeue,
    Compact {
        instructions: Option<String>,
    },
    SetSessionName {
        name: String,
    },
    ExportHtml {
        output_path: Option<String>,
    },
    LastAssistantText,
    GetModels,
    GetThinkingLevels,
    SetModel {
        provider: String,
        model: String,
    },
    SetThinking(String),
    /// Answer an open request by its harness-native id.
    Respond {
        native_id: String,
        response: InteractionResponse,
    },
    GetState,
    GetStats,
    GetCommands,
    /// Display history after an attach, answered as `Output::Hydrated`:
    /// entries after `since` are appended; with no `since`, a full read resets.
    Hydrate {
        since: Option<String>,
    },
}
