//! Reading and writing frames on an async stream.
//!
//! One frame is a [`FrameHeader`] and a body the header sizes. The header is
//! decoded -- and its length bounded by the kind -- before a single body byte
//! is read, so a peer cannot make this process allocate more than the kind
//! allows. A frame is encoded whole before it is written, so it is written
//! completely or not at all: a half-written body would desynchronize the
//! stream for good.

use std::fmt;
use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::codec::{CodecError, FrameHeader, Kind};
use crate::message::Message;

/// Why a frame could not be read.
#[derive(Debug)]
pub enum ReadError {
    /// The stream ended cleanly between frames.
    Ended,
    /// The stream failed or ended inside a frame.
    Io(io::Error),
    /// The header or the body broke the protocol.
    Codec(CodecError),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Ended => f.write_str("stream ended"),
            ReadError::Io(e) => write!(f, "{e}"),
            ReadError::Codec(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// Why a frame could not be written.
#[derive(Debug)]
pub enum WriteError {
    /// The message breaks a bound: this side's bug, refused before the peer
    /// sees it.
    Encode(Kind, CodecError),
    /// The stream failed: the peer went away.
    Io(Kind, io::Error),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Encode(kind, e) => write!(f, "encode {kind:?}: {e}"),
            WriteError::Io(kind, e) => write!(f, "write {kind:?}: {e}"),
        }
    }
}

impl std::error::Error for WriteError {}

/// Reads one frame. `Ended` only when the stream finished exactly at a
/// frame boundary.
pub async fn read_frame<R: AsyncRead + Unpin + ?Sized>(
    from: &mut R,
) -> Result<(FrameHeader, Message), ReadError> {
    let mut header = [0u8; FrameHeader::LEN];
    match from.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Err(ReadError::Ended),
        Err(e) => return Err(ReadError::Io(e)),
    }
    let header = FrameHeader::decode(&header).map_err(ReadError::Codec)?;
    let mut body = vec![0u8; header.length as usize];
    from.read_exact(&mut body).await.map_err(ReadError::Io)?;
    let message = Message::decode(header.kind, &body).map_err(ReadError::Codec)?;
    Ok((header, message))
}

/// Writes one frame with `request_id` in its header.
pub async fn write_frame<W: AsyncWrite + Unpin + ?Sized>(
    to: &mut W,
    message: &Message,
    request_id: u64,
) -> Result<(), WriteError> {
    let kind = message.kind();
    let bytes = message
        .encode(request_id)
        .map_err(|e| WriteError::Encode(kind, e))?;
    to.write_all(&bytes)
        .await
        .map_err(|e| WriteError::Io(kind, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{ErrorCode, WireError};

    fn error() -> Message {
        Message::Error(WireError {
            code: ErrorCode::Limit,
            message: "too many".into(),
        })
    }

    /// The end of a stream is a clean end only between frames; inside one it
    /// is a failure, so a cut frame is never mistaken for a finished peer.
    #[tokio::test]
    async fn a_stream_ends_cleanly_only_between_frames() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &error(), 7).await.unwrap();

        let mut whole = &bytes[..];
        let (header, message) = read_frame(&mut whole).await.unwrap();
        assert_eq!((header.request_id, message), (7, error()));
        assert!(matches!(
            read_frame(&mut whole).await,
            Err(ReadError::Ended)
        ));

        let mut cut = &bytes[..bytes.len() - 1];
        assert!(matches!(read_frame(&mut cut).await, Err(ReadError::Io(_))));
    }
}
