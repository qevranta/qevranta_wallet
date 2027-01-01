// qevranta-lightwalletd/src/error.rs
//! A plain error enum. Nothing about the wallet's types crosses this boundary.

use std::fmt;

/// Everything that can go wrong talking to a lightwalletd indexer.
#[derive(Debug, Clone)]
pub enum Error {
    /// The URL or SOCKS proxy string could not be parsed.
    InvalidUrl(String),
    /// The gRPC connection could not be established.
    Transport(String),
    /// The server returned a gRPC status (including `UNIMPLEMENTED`).
    Rpc(String),
    /// The caller's block sink rejected a block.
    Sink(String),
    /// The internal tokio runtime could not be created.
    Runtime(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidUrl(m) => write!(f, "invalid lightwalletd url: {m}"),
            Error::Transport(m) => write!(f, "lightwalletd transport: {m}"),
            Error::Rpc(m) => write!(f, "lightwalletd rpc: {m}"),
            Error::Sink(m) => write!(f, "block sink: {m}"),
            Error::Runtime(m) => write!(f, "tokio runtime: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<tonic::transport::Error> for Error {
    fn from(e: tonic::transport::Error) -> Self {
        Error::Transport(e.to_string())
    }
}

impl From<tonic::Status> for Error {
    fn from(e: tonic::Status) -> Self {
        Error::Rpc(e.to_string())
    }
}

/// Convenience alias.
pub type Result<T> = std::result::Result<T, Error>;
