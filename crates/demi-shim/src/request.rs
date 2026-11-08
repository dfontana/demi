//! Typed private JSON requests shared by demid and the shim.
//!
//! Deserialization deliberately retains the old `Value`-based reader's
//! permissive field handling: malformed fields use the same defaults, while
//! malformed JSON remains a serde error for the caller to report as `bad json`.

use nix::sys::signal::Signal;
use serde::de::Deserializer;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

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
        let fields = match self {
            Self::Read { .. } => 2,
            Self::Write { line } => 1 + usize::from(line.is_some()),
            Self::Signal { .. } => 3,
            Self::Status | Self::Tick | Self::CloseStdin | Self::AckExit | Self::Unknown { .. } => {
                1
            }
        };
        let mut map = serializer.serialize_map(Some(fields))?;
        match self {
            Self::Read { from } => {
                map.serialize_entry("from", from)?;
                map.serialize_entry("op", self.op())?;
            }
            Self::Write { line: Some(line) } => {
                map.serialize_entry("line", line)?;
                map.serialize_entry("op", self.op())?;
            }
            Self::Signal { sig, group } => {
                map.serialize_entry("group", group)?;
                map.serialize_entry("op", self.op())?;
                map.serialize_entry("sig", sig)?;
            }
            Self::Write { line: None }
            | Self::Status
            | Self::Tick
            | Self::CloseStdin
            | Self::AckExit
            | Self::Unknown { .. } => map.serialize_entry("op", self.op())?,
        }
        map.end()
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
    fn valid_requests_round_trip_with_the_private_wire_shape() {
        let requests = [
            ShimRequest::Read { from: 17 },
            ShimRequest::Write {
                line: Some("{\"type\":\"prompt\"}".into()),
            },
            ShimRequest::Signal {
                sig: Signal::SIGTERM.into(),
                group: true,
            },
            ShimRequest::Signal {
                sig: ShimSignal::Unknown("SIGFUTURE".into()),
                group: false,
            },
            ShimRequest::Status,
            ShimRequest::Tick,
            ShimRequest::CloseStdin,
            ShimRequest::AckExit,
        ];
        let expected = [
            (
                json!({"op":"read", "from":17}),
                r#"{"from":17,"op":"read"}"#,
            ),
            (
                json!({"op":"write", "line":"{\"type\":\"prompt\"}"}),
                r#"{"line":"{\"type\":\"prompt\"}","op":"write"}"#,
            ),
            (
                json!({"op":"signal", "sig":"SIGTERM", "group":true}),
                r#"{"group":true,"op":"signal","sig":"SIGTERM"}"#,
            ),
            (
                json!({"op":"signal", "sig":"SIGFUTURE", "group":false}),
                r#"{"group":false,"op":"signal","sig":"SIGFUTURE"}"#,
            ),
            (json!({"op":"status"}), r#"{"op":"status"}"#),
            (json!({"op":"tick"}), r#"{"op":"tick"}"#),
            (json!({"op":"close_stdin"}), r#"{"op":"close_stdin"}"#),
            (json!({"op":"ack_exit"}), r#"{"op":"ack_exit"}"#),
        ];
        for (request, (expected, expected_wire)) in requests.into_iter().zip(expected) {
            let wire = serde_json::to_string(&request).unwrap();
            assert_eq!(wire, expected_wire);
            let value = serde_json::from_str(&wire).unwrap();
            assert_eq!(value, expected);
            assert_eq!(
                serde_json::from_value::<ShimRequest>(value).unwrap(),
                request
            );
        }
    }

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
