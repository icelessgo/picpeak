use std::fmt;

/// Pure-Rust error type used across the core image pipeline so modules stay
/// decoupled from N-API and `cargo test --lib` links without Node symbols.
#[derive(Debug, Clone)]
pub enum CoreError {
    InvalidArg(String),
    Failed(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::InvalidArg(msg) | CoreError::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for CoreError {}

pub type CoreResult<T> = std::result::Result<T, CoreError>;

impl From<CoreError> for napi::Error {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::InvalidArg(msg) => napi::Error::new(napi::Status::InvalidArg, msg),
            CoreError::Failed(msg) => napi::Error::new(napi::Status::GenericFailure, msg),
        }
    }
}
