//! Typed private JSON requests shared by demid and the shim.
//!
//! Deserialization deliberately retains the old `Value`-based reader's
//! permissive field handling: malformed fields use the same defaults, while
//! malformed JSON remains a serde error for the caller to report as `bad json`.

use nix::sys::signal::Signal;
use serde::de::Deserializer;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

/// A parsed signal name. Valid names use nix's platform-aware signal enum;
/// unknown strings are retained so dispatch can return the legacy error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimSignal {
    Known(Signal),
    Unknown(String),
}

impl ShimSignal {
    pub fn signal(&self) -> Option<Signal> {
        match self {
            Self::Known(signal) => Some(*signal),
            Self::Unknown(_) => None,
        }
    }

    fn parse(name: &str) -> Self {
        name.parse()
            .map(Self::Known)
            .unwrap_or_else(|_| Self::Unknown(name.to_owned()))
    }
}

impl From<Signal> for ShimSignal {
    fn from(signal: Signal) -> Self {
        Self::Known(signal)
    }
}

impl Serialize for ShimSignal {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let name = match self {
            Self::Known(signal) => signal.as_str(),
            Self::Unknown(name) => name,
        };
        serializer.serialize_str(name)
    }
}

/// Requests on the shim's private LF-delimited JSON socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimRequest {
    Read {
        from: u64,
    },
    /// `None` represents the legacy missing or non-string `line` field.
    Write {
        line: Option<String>,
    },
    Signal {
        sig: ShimSignal,
        group: bool,
    },
    Status,
    Tick,
    CloseStdin,
    AckExit,
    /// Unknown, missing, and non-string `op` fields all retain the old
    /// `unknown op <name>` behavior (`name` is empty when it was not a string).
    Unknown {
        op: String,
    },
}

impl ShimRequest {
    pub fn op(&self) -> &str {
        match self {
            Self::Read { .. } => "read",
            Self::Write { .. } => "write",
            Self::Signal { .. } => "signal",
            Self::Status => "status",
            Self::Tick => "tick",
            Self::CloseStdin => "close_stdin",
            Self::AckExit => "ack_exit",
            Self::Unknown { op } => op,
        }
    }
}

impl Serialize for ShimRequest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let op = self.op();
        match self {
            Self::Read { from } => json!({"from": from, "op": op}),
            Self::Write { line: Some(line) } => json!({"line": line, "op": op}),
            Self::Signal { sig, group } => json!({"group": group, "op": op, "sig": sig}),
            _ => json!({"op": op}),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ShimRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let op = value["op"].as_str().unwrap_or("").to_owned();
        Ok(match op.as_str() {
            "read" => Self::Read {
                from: value["from"].as_u64().unwrap_or(1),
            },
            "write" => Self::Write {
                line: value["line"].as_str().map(str::to_owned),
            },
            "signal" => Self::Signal {
                sig: value["sig"]
                    .as_str()
                    .map(ShimSignal::parse)
                    .unwrap_or(ShimSignal::Known(Signal::SIGTERM)),
                group: value["group"].as_bool().unwrap_or(false),
            },
            "status" => Self::Status,
            "tick" => Self::Tick,
            "close_stdin" => Self::CloseStdin,
            "ack_exit" => Self::AckExit,
            _ => Self::Unknown { op },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deserialization_preserves_legacy_defaults_and_unknowns() {
        for from in [json!(-1), json!(1.5), json!("2"), Value::Null] {
            assert_eq!(
                serde_json::from_value::<ShimRequest>(json!({"op":"read", "from":from})).unwrap(),
                ShimRequest::Read { from: 1 }
            );
        }
        assert_eq!(
            serde_json::from_value::<ShimRequest>(json!({"op":"read", "from":0})).unwrap(),
            ShimRequest::Read { from: 0 }
        );
        for line in [Value::Null, json!(17), json!(["x"])] {
            assert_eq!(
                serde_json::from_value::<ShimRequest>(json!({"op":"write", "line":line})).unwrap(),
                ShimRequest::Write { line: None }
            );
        }
        assert_eq!(
            serde_json::from_value::<ShimRequest>(json!({"op":"signal"})).unwrap(),
            ShimRequest::Signal {
                sig: Signal::SIGTERM.into(),
                group: false,
            }
        );
        assert_eq!(
            serde_json::from_value::<ShimRequest>(
                json!({"op":"signal", "sig":false, "group":"true"})
            )
            .unwrap(),
            ShimRequest::Signal {
                sig: Signal::SIGTERM.into(),
                group: false,
            }
        );
        assert_eq!(
            serde_json::from_value::<ShimRequest>(json!({"op":"signal", "sig":"BOGUS"})).unwrap(),
            ShimRequest::Signal {
                sig: ShimSignal::Unknown("BOGUS".into()),
                group: false,
            }
        );
        assert_eq!(
            serde_json::from_value::<ShimRequest>(json!({"op":"future"})).unwrap(),
            ShimRequest::Unknown {
                op: "future".into()
            }
        );
        for value in [Value::Null, json!(17), json!([]), json!({"op":17})] {
            assert_eq!(
                serde_json::from_value::<ShimRequest>(value).unwrap(),
                ShimRequest::Unknown { op: String::new() }
            );
        }
        assert!(serde_json::from_str::<ShimRequest>("{not json").is_err());
    }
}
