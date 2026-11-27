//! Small, versioned, bounded JSON framing for private Limen IPC channels.
//!
//! This crate deliberately transports only ordinary bytes. Mach capabilities,
//! file descriptors, and other OS handles stay in the owning bridge rather
//! than being smuggled through JSON.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const HEADER_BYTES: usize = 12;

/// Fixed identity and limits for one protocol family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Framing {
    magic: [u8; 4],
    version: u16,
    max_payload_bytes: usize,
}

impl Framing {
    #[must_use]
    pub const fn new(magic: [u8; 4], version: u16, max_payload_bytes: usize) -> Self {
        Self {
            magic,
            version,
            max_payload_bytes,
        }
    }

    /// Serialize and write one complete bounded frame.
    ///
    /// # Errors
    ///
    /// Returns an error when serialization, a size check, or the destination
    /// write fails.
    pub fn write<T: Serialize>(
        self,
        writer: &mut impl Write,
        value: &T,
    ) -> Result<(), FramingError> {
        let payload = serde_json::to_vec(value)?;
        if payload.len() > self.max_payload_bytes {
            return Err(FramingError::Oversized {
                declared: payload.len(),
                maximum: self.max_payload_bytes,
            });
        }
        let length = u32::try_from(payload.len()).map_err(|_| FramingError::Oversized {
            declared: payload.len(),
            maximum: self.max_payload_bytes,
        })?;
        let mut header = [0_u8; HEADER_BYTES];
        header[0..4].copy_from_slice(&self.magic);
        header[4..6].copy_from_slice(&self.version.to_be_bytes());
        header[8..12].copy_from_slice(&length.to_be_bytes());
        writer.write_all(&header)?;
        writer.write_all(&payload)?;
        writer.flush()?;
        Ok(())
    }

    /// Read one complete bounded frame. A clean EOF before any header byte is
    /// `None`; a truncated header/payload is an error.
    ///
    /// # Errors
    ///
    /// Returns an error when the header, version, declared size, payload, or
    /// JSON representation is invalid.
    pub fn read<T: for<'de> Deserialize<'de>>(
        self,
        reader: &mut impl Read,
    ) -> Result<Option<T>, FramingError> {
        let mut header = [0_u8; HEADER_BYTES];
        match reader.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => reader.read_exact(&mut header[1..])?,
            Err(error) => return Err(error.into()),
        }
        if header[0..4] != self.magic || header[6..8] != [0, 0] {
            return Err(FramingError::InvalidHeader);
        }
        let version = u16::from_be_bytes([header[4], header[5]]);
        if version != self.version {
            return Err(FramingError::UnsupportedVersion {
                received: version,
                expected: self.version,
            });
        }
        let declared = u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize;
        if declared > self.max_payload_bytes {
            return Err(FramingError::Oversized {
                declared,
                maximum: self.max_payload_bytes,
            });
        }
        let mut payload = vec![0_u8; declared];
        reader.read_exact(&mut payload)?;
        Ok(Some(serde_json::from_slice(&payload)?))
    }
}

#[derive(Debug, Error)]
pub enum FramingError {
    #[error("IPC transport I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("invalid IPC frame header")]
    InvalidHeader,
    #[error("IPC protocol version {received} is unsupported; expected {expected}")]
    UnsupportedVersion { received: u16, expected: u16 },
    #[error("IPC frame declares {declared} payload bytes; maximum is {maximum}")]
    Oversized { declared: usize, maximum: usize },
    #[error("IPC frame payload is invalid JSON: {0}")]
    InvalidPayload(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const FRAMING: Framing = Framing::new(*b"TEST", 7, 16);

    #[test]
    fn round_trips_one_value() {
        let mut bytes = Vec::new();
        FRAMING.write(&mut bytes, &"ready").unwrap();
        assert_eq!(
            FRAMING.read::<String>(&mut Cursor::new(bytes)).unwrap(),
            Some("ready".into())
        );
    }

    #[test]
    fn rejects_a_oversized_declaration_before_allocating() {
        let mut header = [0_u8; HEADER_BYTES];
        header[0..4].copy_from_slice(b"TEST");
        header[4..6].copy_from_slice(&7_u16.to_be_bytes());
        header[8..12].copy_from_slice(&17_u32.to_be_bytes());
        assert!(matches!(
            FRAMING.read::<String>(&mut Cursor::new(header)),
            Err(FramingError::Oversized {
                declared: 17,
                maximum: 16
            })
        ));
    }
}
