//! JSON-RPC boundary for the project message board. This module only decodes
//! and encodes the shared wire types; authorization and persistence stay in
//! the registry.

use demi_protocol::board::{BoardPostParams, BoardThreadParams, BoardThreadsParams};
use demi_protocol::daemon::{RpcError, method as rpc_method};
use demi_protocol::ids::AgentId;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::registry::{BoardError, Registry};

const JSON_RPC_INTERNAL_ERROR: i64 = -32603;

fn decode<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|_| RpcError::new(RpcError::INVALID_PARAMS, "invalid board parameters"))
}

fn encode<T: Serialize>(result: T) -> Result<Value, RpcError> {
    serde_json::to_value(result).map_err(|_| internal_error())
}

fn internal_error() -> RpcError {
    RpcError::new(JSON_RPC_INTERNAL_ERROR, "internal error")
}

fn map_store_error(error: BoardError) -> RpcError {
    match error {
        BoardError::InvalidParams(message) => RpcError::new(RpcError::INVALID_PARAMS, message),
        BoardError::Refused(message) => RpcError::new(RpcError::REFUSED, message),
        BoardError::Internal => internal_error(),
    }
}

/// Dispatch one of the board methods from an already-greeted connection.
/// The only identity passed here is the connection's immutable hello identity.
pub(crate) fn call(
    registry: &Registry,
    method: &str,
    params: Value,
    caller: Option<&AgentId>,
) -> Result<Value, RpcError> {
    match method {
        rpc_method::BOARDS_THREADS => {
            let params: BoardThreadsParams = decode(params)?;
            encode(
                registry
                    .boards_threads(caller, params)
                    .map_err(map_store_error)?,
            )
        }
        rpc_method::BOARDS_THREAD => {
            let params: BoardThreadParams = decode(params)?;
            encode(
                registry
                    .boards_thread(caller, params)
                    .map_err(map_store_error)?,
            )
        }
        rpc_method::BOARDS_POST => {
            let params: BoardPostParams = decode(params)?;
            encode(
                registry
                    .boards_post(caller, params)
                    .map_err(map_store_error)?,
            )
        }
        rpc_method::BOARDS_REPOS => {
            let _: demi_protocol::daemon::Empty = decode(params)?;
            encode(registry.board_repos(caller).map_err(map_store_error)?)
        }
        rpc_method::BOARDS_REPO_THREADS => encode(
            registry
                .repo_threads(caller, decode(params)?)
                .map_err(map_store_error)?,
        ),
        rpc_method::BOARDS_REPO_THREAD => encode(
            registry
                .repo_thread(caller, decode(params)?)
                .map_err(map_store_error)?,
        ),
        rpc_method::BOARDS_REPO_POST => encode(
            registry
                .repo_post(caller, decode(params)?)
                .map_err(map_store_error)?,
        ),
        _ => Err(RpcError::new(
            RpcError::METHOD_NOT_FOUND,
            format!("unknown board method {method}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_board_params_are_invalid_params() {
        let error = decode::<BoardThreadsParams>(serde_json::json!({
            "parentId": "parent", "private board text": true
        }))
        .unwrap_err();
        assert_eq!(error.code, RpcError::INVALID_PARAMS);
        assert_eq!(error.message, "invalid board parameters");
    }

    #[test]
    fn internal_store_errors_are_sanitized_json_rpc_internal_errors() {
        let error = map_store_error(BoardError::Internal);
        assert_eq!(error.code, JSON_RPC_INTERNAL_ERROR);
        assert_eq!(error.message, "internal error");
    }
}
