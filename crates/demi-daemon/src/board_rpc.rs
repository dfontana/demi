//! JSON-RPC boundary for the project message board. This module only decodes
//! and encodes the shared wire types; authorization and persistence stay in
//! the registry.

use demi_protocol::daemon::RpcError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::registry::BoardError;

const JSON_RPC_INTERNAL_ERROR: i64 = -32603;

/// The registry operation binds the parameter and result types. Only safe
/// board diagnostics may cross this boundary, never serde or storage errors.
pub(crate) fn call<P: DeserializeOwned, R: Serialize>(
    params: Value,
    operation: impl FnOnce(P) -> Result<R, BoardError>,
) -> Result<Value, RpcError> {
    let params = serde_json::from_value(params)
        .map_err(|_| RpcError::new(RpcError::INVALID_PARAMS, "invalid board parameters"))?;
    let result = operation(params).map_err(map_store_error)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_board_params_are_invalid_params() {
        let params = serde_json::json!({"parentId": "parent", "private board text": true});
        let error = call::<demi_protocol::board::BoardThreadsParams, ()>(params, |_| {
            panic!("malformed params reached the registry")
        })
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
