//! Commands the daemon sends to an agent, independent of harness.

use demi_protocol::interaction::InteractionResponse;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendMode {
    /// Steer when busy, start a turn when idle.
    Auto,
    Steer,
    FollowUp,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentCommand {
    Send {
        text: String,
        mode: SendMode,
    },
    /// Cancel open dialogs, clear queued messages and abort the turn.
    Interrupt,
    Compact {
        instructions: Option<String>,
    },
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
    GetMessages,
}
