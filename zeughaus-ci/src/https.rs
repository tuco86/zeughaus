//! The CI's HTTPS listener: the channel releases for clients that speak
//! HTTP rather than weida (`deploy/bootstrap.sh`, curl), under the CI's own
//! weida identity, whose key they pin as they would pin the weida listener.
//! Caddy may proxy it, but is not needed.
//!
//! ```text
//! GET /releases/<repo>/<channel>/latest        200 "<n>\n"
//! GET /releases/<repo>/<channel>/<n>/<path>    200 the file
//! ```
//!
//! Anything else is a 404 with one line naming what is missing (405 for a
//! method other than GET). Every answer closes the connection.

use std::io::Read;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use weida::Identity;
use zeughaus_blobs::{Root, Store};
use zeughaus_link::enlist::SetEntry;

use crate::config::Shared;
use crate::releases::Releases;
use crate::shelf::Shelf;

/// The largest request head read.
const MAX_HEAD: usize = 8 << 10;

/// How long a client may take to send its request head.
const HEAD_WAIT: Duration = Duration::from_secs(10);

/// The size of the pieces a file is sent in.
const CHUNK: usize = 64 << 10;

/// Binds `addr` and serves the releases there from then on.
pub fn start(
    rt: &tokio::runtime::Runtime,
    addr: SocketAddr,
    state_dir: &Path,
    config: Arc<Shared>,
    identity: Identity,
) -> Result<(), String> {
    let acceptor = acceptor(&identity)?;
    let shelf = Shelf::release(state_dir);
    let store = Store::open(&shelf.blobs, true)
        .map_err(|e| format!("cannot open {}: {e}", shelf.blobs.display()))?;
    let releases = Arc::new(Releases {
        shelf,
        config,
        store: Arc::new(store),
    });
    let listener = rt
        .block_on(TcpListener::bind(addr))
        .map_err(|e| format!("cannot bind the https listener to {addr}: {e}"))?;
    eprintln!("[ci] https {addr}");
    rt.spawn(async move {
        loop {
            let (tcp, peer) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    // Out of descriptors, mostly: wait instead of spinning.
                    eprintln!("[ci] https: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            let acceptor = acceptor.clone();
            let releases = Arc::clone(&releases);
            tokio::spawn(async move {
                match acceptor.accept(tcp).await {
                    Ok(tls) => serve_one(tls, &releases).await,
                    Err(e) => eprintln!("[ci] https: refused a handshake from {peer}: {e}"),
                }
            });
        }
    });
    Ok(())
}

/// TLS with the CI's identity. Both rustls providers are in the tree, so the
/// provider is named.
fn acceptor(identity: &Identity) -> Result<TlsAcceptor, String> {
    let pem = identity
        .to_pem()
        .map_err(|e| format!("the CI's identity: {e}"))?;
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("the CI's certificate: {e}"))?;
    let key =
        PrivateKeyDer::from_pem_slice(pem.as_bytes()).map_err(|e| format!("the CI's key: {e}"))?;
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("https: {e}"))?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|e| format!("https: {e}"))?;
    Ok(TlsAcceptor::from(Arc::new(tls)))
}

/// What a request is answered with.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Text {
        status: u16,
        body: String,
    },
    /// The newest build: like a text, but never cached.
    Latest(u64),
    File {
        size: u64,
        root: Root,
    },
}

/// One request on one connection, then the connection closes.
async fn serve_one<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, releases: &Releases) {
    let Ok(Ok(head)) = tokio::time::timeout(HEAD_WAIT, read_head(&mut stream)).await else {
        return;
    };
    let answer = match parse(&head) {
        Some((method, path)) => answer(releases, &method, &path),
        None => Answer::Text {
            status: 400,
            body: "unreadable request\n".to_owned(),
        },
    };
    let _ = send(&mut stream, releases, answer).await;
    let _ = stream.shutdown().await;
}

/// The bytes up to and including the blank line that ends the head.
async fn read_head(stream: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        if head.len() > MAX_HEAD {
            return Err(std::io::Error::other("request head too large"));
        }
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        head.extend_from_slice(&buf[..n]);
    }
    Ok(head)
}

/// The method and the path without its query of a request head.
fn parse(head: &[u8]) -> Option<(String, String)> {
    let mut headers = [httparse::EMPTY_HEADER; 16];
    let mut request = httparse::Request::new(&mut headers);
    request.parse(head).ok()?;
    let path = request.path?;
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    Some((request.method?.to_owned(), path.to_owned()))
}

fn answer(releases: &Releases, method: &str, path: &str) -> Answer {
    let missing = |body: String| Answer::Text {
        status: 404,
        body: format!("{body}\n"),
    };
    if method != "GET" {
        return Answer::Text {
            status: 405,
            body: "only GET\n".to_owned(),
        };
    }
    let Some(rest) = path.strip_prefix("/releases/") else {
        return missing(format!("no {path}"));
    };
    let config = releases.config.get();
    let parts: Vec<&str> = rest.splitn(4, '/').collect();
    match parts[..] {
        [repo, channel, "latest"] => match releases.latest(&config, repo, channel) {
            Ok(Some(build)) => Answer::Latest(build),
            Ok(None) => missing(format!("no build on {channel} of {repo}")),
            Err(e) => missing(e),
        },
        [repo, channel, build, file] if !file.is_empty() => {
            let Ok(build) = build.parse::<u64>() else {
                return missing(format!("no {path}"));
            };
            let manifest = match releases.build(&config, repo, channel, build) {
                Ok(manifest) => manifest,
                Err(e) => return missing(e),
            };
            manifest
                .entries
                .iter()
                .find_map(|entry| match entry {
                    SetEntry::File {
                        path, size, root, ..
                    } if path == file => Some(Answer::File {
                        size: *size,
                        root: *root,
                    }),
                    _ => None,
                })
                .unwrap_or_else(|| missing(format!("no {file} in build {build}")))
        }
        _ => missing(format!("no {path}")),
    }
}

async fn send(
    stream: &mut (impl AsyncWrite + Unpin),
    releases: &Releases,
    answer: Answer,
) -> std::io::Result<()> {
    let (status, body) = match answer {
        Answer::Text { status, body } => (status, body),
        Answer::Latest(build) => {
            let body = format!("{build}\n");
            let head = head(200, body.len() as u64, "text/plain; charset=utf-8", true);
            stream.write_all(head.as_bytes()).await?;
            return stream.write_all(body.as_bytes()).await;
        }
        Answer::File { size, root } => return send_file(stream, releases, size, root).await,
    };
    let head = head(
        status,
        body.len() as u64,
        "text/plain; charset=utf-8",
        false,
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await
}

/// The blob is opened before the head goes out, so a store that lost it
/// answers 404 rather than a short 200.
async fn send_file(
    stream: &mut (impl AsyncWrite + Unpin),
    releases: &Releases,
    size: u64,
    root: Root,
) -> std::io::Result<()> {
    if size == 0 {
        let head = head(200, 0, "application/octet-stream", false);
        return stream.write_all(head.as_bytes()).await;
    }
    let store = Arc::clone(&releases.store);
    let opened = tokio::task::spawn_blocking(move || store.read_blob(&root))
        .await
        .map_err(std::io::Error::other)?;
    let mut blob = match opened {
        Ok(blob) => blob,
        Err(e) => {
            eprintln!("[ci] https: blob {}: {e}", hex::encode(root));
            let body = "the file is missing from the store\n";
            let head = head(404, body.len() as u64, "text/plain; charset=utf-8", false);
            stream.write_all(head.as_bytes()).await?;
            return stream.write_all(body.as_bytes()).await;
        }
    };
    let head = head(200, size, "application/octet-stream", false);
    stream.write_all(head.as_bytes()).await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<std::io::Result<Vec<u8>>>(4);
    tokio::task::spawn_blocking(move || {
        loop {
            let mut buf = vec![0u8; CHUNK];
            let piece = match blob.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    buf.truncate(n);
                    Ok(buf)
                }
                Err(e) => Err(e),
            };
            let failed = piece.is_err();
            if tx.blocking_send(piece).is_err() || failed {
                return;
            }
        }
    });
    while let Some(piece) = rx.recv().await {
        stream.write_all(&piece?).await?;
    }
    stream.flush().await
}

fn head(status: u16, length: u64, content_type: &str, no_cache: bool) -> String {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "",
    };
    let cache = if no_cache {
        "Cache-Control: no-cache\r\n"
    } else {
        ""
    };
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {length}\r\n{cache}Connection: close\r\n\r\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_head_gives_its_method_and_path_without_the_query() {
        let head = b"GET /releases/zeughaus/dev/latest?x=1 HTTP/1.1\r\nHost: ci\r\n\r\n";
        assert_eq!(
            parse(head),
            Some(("GET".to_owned(), "/releases/zeughaus/dev/latest".to_owned()))
        );
        assert_eq!(parse(b"nonsense\r\n\r\n"), None);
    }

    #[test]
    fn the_newest_build_is_never_cached_and_every_answer_closes() {
        let latest = head(200, 4, "text/plain; charset=utf-8", true);
        assert!(latest.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(latest.contains("Cache-Control: no-cache\r\n"));
        assert!(latest.contains("Content-Length: 4\r\n"));
        assert!(latest.ends_with("Connection: close\r\n\r\n"));
        assert!(!head(404, 1, "text/plain", false).contains("Cache-Control"));
    }
}
