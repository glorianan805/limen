//! Versioned, bounded protocol for Limen's isolated renderer process.

use std::io::{Read, Write};

use limen_ipc_framing::{Framing, FramingError};
use serde::{Deserialize, Serialize};

pub mod image;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
pub const MAX_RESOURCE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_SESSION_RESOURCE_BYTES: u64 = 1024 * 1024 * 1024;

const FRAMING: Framing = Framing::new(*b"ASRP", PROTOCOL_VERSION, MAX_PAYLOAD_BYTES);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: u64,
    pub body: RequestBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "kebab-case")]
pub enum RequestBody {
    Hello {
        host_version: String,
        minimum_protocol: u16,
        maximum_protocol: u16,
        session_id: String,
        host_timestamp_ns: u64,
    },
    CreateResource {
        context_id: u64,
        resource_id: u64,
        size_bytes: u64,
    },
    Submit {
        context_id: u64,
        fence_id: u64,
        resource_ids: Vec<u64>,
    },
    ReleaseResource {
        context_id: u64,
        resource_id: u64,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub id: u64,
    pub body: ResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ResponseBody {
    Success { payload: ResponsePayload },
    Error { error: RemoteError },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "kebab-case")]
pub enum ResponsePayload {
    Hello {
        renderer_version: String,
        protocol_version: u16,
        process_id: u32,
        renderer_timestamp_ns: u64,
    },
    ResourceCreated {
        resource_id: u64,
        total_resource_bytes: u64,
    },
    FenceComplete {
        fence_id: u64,
        started_ns: u64,
        completed_ns: u64,
    },
    ResourceReleased {
        resource_id: u64,
        total_resource_bytes: u64,
    },
    ShutdownAccepted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteError {
    pub code: String,
    pub message: String,
    pub fatal: bool,
}

pub type ProtocolError = FramingError;

/// Writes a request as one bounded renderer-protocol frame.
///
/// # Errors
///
/// Returns an error for serialization, size-limit, or transport failures.
pub fn write_request(writer: &mut impl Write, request: &Request) -> Result<(), ProtocolError> {
    FRAMING.write(writer, request)
}

/// Reads one renderer request. Clean EOF between frames returns `None`.
///
/// # Errors
///
/// Returns an error for truncated or malformed frames and transport failures.
pub fn read_request(reader: &mut impl Read) -> Result<Option<Request>, ProtocolError> {
    FRAMING.read(reader)
}

/// Writes a response as one bounded renderer-protocol frame.
///
/// # Errors
///
/// Returns an error for serialization, size-limit, or transport failures.
pub fn write_response(writer: &mut impl Write, response: &Response) -> Result<(), ProtocolError> {
    FRAMING.write(writer, response)
}

/// Reads one renderer response. Clean EOF between frames returns `None`.
///
/// # Errors
///
/// Returns an error for truncated or malformed frames and transport failures.
pub fn read_response(reader: &mut impl Read) -> Result<Option<Response>, ProtocolError> {
    FRAMING.read(reader)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn hello() -> Request {
        Request {
            id: 1,
            body: RequestBody::Hello {
                host_version: "0.1.0".to_owned(),
                minimum_protocol: 1,
                maximum_protocol: 1,
                session_id: "test-session".to_owned(),
                host_timestamp_ns: 42,
            },
        }
    }

    #[test]
    fn request_round_trips() {
        let mut bytes = Vec::new();
        write_request(&mut bytes, &hello()).unwrap();
        assert_eq!(
            read_request(&mut Cursor::new(bytes)).unwrap(),
            Some(hello())
        );
    }

    #[test]
    fn rejects_oversized_length_before_allocating() {
        let mut header = [0_u8; limen_ipc_framing::HEADER_BYTES];
        header[0..4].copy_from_slice(b"ASRP");
        header[4..6].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
        header[8..12].copy_from_slice(&u32::try_from(MAX_PAYLOAD_BYTES + 1).unwrap().to_be_bytes());
        let error = read_request(&mut Cursor::new(header)).unwrap_err();
        assert!(matches!(error, ProtocolError::Oversized { .. }));
    }
}
