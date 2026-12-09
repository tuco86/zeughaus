//! Frames on a stream: a 4-byte little-endian length, then the body. Every
//! exchange that carries several messages on one stream (enlisting,
//! artifacts, routed exchanges, the daemon's local API) frames them this
//! way, each with its own bound on a body. The body is postcard, or JSON
//! where a field added later must read as its default on older peers
//! (activity, runtime events).

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Writes one frame of raw bytes. A body above `max` bytes is refused.
pub async fn write_bytes_frame<W>(w: &mut W, body: &[u8], max: usize) -> Result<(), String>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;

    if body.len() > max {
        return Err(format!("frame of {} bytes exceeds {max}", body.len()));
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body);
    w.write_all(&frame)
        .await
        .map_err(|e| format!("write frame: {e}"))?;
    w.flush().await.map_err(|e| format!("write frame: {e}"))
}

/// Reads one frame of raw bytes. `None` is a clean end at a frame boundary;
/// a length above `max` is an error raised before the body is read.
pub async fn read_bytes_frame<R>(r: &mut R, max: usize) -> Result<Option<Vec<u8>>, String>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::{AsyncReadExt, ErrorKind};

    let mut len = [0u8; 4];
    let mut got = 0;
    while got < len.len() {
        match r.read(&mut len[got..]).await {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err("stream ended inside a frame length".to_owned()),
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("read frame: {e}")),
        }
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(format!("frame of {len} bytes exceeds {max}"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .await
        .map_err(|e| format!("read frame: {e}"))?;
    Ok(Some(body))
}

/// Writes one postcard frame. A body above `max` bytes is refused.
pub async fn write_frame_max<W, T>(w: &mut W, msg: &T, max: usize) -> Result<(), String>
where
    W: tokio::io::AsyncWrite + Unpin,
    T: Serialize,
{
    let body = postcard::to_stdvec(msg).map_err(|e| format!("encode frame: {e}"))?;
    write_bytes_frame(w, &body, max).await
}

/// Reads one postcard frame. `None` is a clean end at a frame boundary; a
/// length above `max` is an error raised before the body is read.
pub async fn read_frame_max<R, T>(r: &mut R, max: usize) -> Result<Option<T>, String>
where
    R: tokio::io::AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let Some(body) = read_bytes_frame(r, max).await? else {
        return Ok(None);
    };
    postcard::from_bytes(&body)
        .map(Some)
        .map_err(|e| format!("decode frame: {e}"))
}

/// Writes one JSON frame. A body above `max` bytes is refused.
pub async fn write_json_frame<W, T>(w: &mut W, msg: &T, max: usize) -> Result<(), String>
where
    W: tokio::io::AsyncWrite + Unpin,
    T: Serialize,
{
    let body = serde_json::to_vec(msg).map_err(|e| format!("encode frame: {e}"))?;
    write_bytes_frame(w, &body, max).await
}

/// Reads one JSON frame. `None` is a clean end at a frame boundary.
pub async fn read_json_frame<R, T>(r: &mut R, max: usize) -> Result<Option<T>, String>
where
    R: tokio::io::AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let Some(body) = read_bytes_frame(r, max).await? else {
        return Ok(None);
    };
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| format!("decode frame: {e}"))
}

/// Writes one frame of an enlist or artifact exchange. A body above
/// [`MAX_ENLIST_FRAME_BYTES`](crate::enlist::MAX_ENLIST_FRAME_BYTES) is
/// refused.
pub async fn write_frame<W, T>(w: &mut W, msg: &T) -> Result<(), String>
where
    W: tokio::io::AsyncWrite + Unpin,
    T: Serialize,
{
    write_frame_max(w, msg, crate::enlist::MAX_ENLIST_FRAME_BYTES).await
}

/// Reads one frame of an enlist or artifact exchange. `None` is a clean end
/// at a frame boundary; a length above
/// [`MAX_ENLIST_FRAME_BYTES`](crate::enlist::MAX_ENLIST_FRAME_BYTES) is an
/// error raised before the body is read.
pub async fn read_frame<R, T>(r: &mut R) -> Result<Option<T>, String>
where
    R: tokio::io::AsyncRead + Unpin,
    T: DeserializeOwned,
{
    read_frame_max(r, crate::enlist::MAX_ENLIST_FRAME_BYTES).await
}
