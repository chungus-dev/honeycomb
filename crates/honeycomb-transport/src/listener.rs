use std::io;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::timeout;

use super::{
    connect,
    wire::{self, DENIED, FAILED, HANDSHAKE, OPEN},
};

/// Reserve one independent connection slot on a shared loopback listener.
///
/// # Errors
/// Stops on terminal socket or channel errors.
#[cfg(windows)]
pub async fn tcp(
    listener: std::sync::Arc<TcpListener>,
    mut pipe: tokio::net::windows::named_pipe::NamedPipeClient,
    proxy: bool,
) -> io::Result<()> {
    serve(
        &listener,
        &mut pipe,
        if proxy { Mode::Fixed } else { Mode::Tcp },
    )
    .await
}

/// Serve a reusable dynamic CONNECT slot in the isolated helper.
///
/// # Errors
/// Stops on terminal listener or pipe errors.
#[cfg(windows)]
pub async fn proxy_tcp(
    listener: std::sync::Arc<TcpListener>,
    mut pipe: tokio::net::windows::named_pipe::NamedPipeClient,
) -> io::Result<()> {
    serve(&listener, &mut pipe, Mode::Dynamic).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Tcp,
    Fixed,
    Dynamic,
}

async fn serve(
    listener: &TcpListener,
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    mode: Mode,
) -> io::Result<()> {
    let proxy = mode != Mode::Tcp;
    loop {
        let (stream, source) = match listener.accept().await {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset
                ) =>
            {
                continue;
            }
            result => result?,
        };
        if !source.ip().is_loopback() {
            continue;
        }
        if stream.set_nodelay(true).is_err() {
            continue;
        }
        let mut stream = BufReader::new(stream);

        let header = if proxy {
            if let Ok(Ok(h)) = timeout(HANDSHAKE, connect::header(&mut stream)).await {
                h
            } else {
                let response = b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n";
                let _ = timeout(wire::STALL, stream.write_all(response)).await;
                continue;
            }
        } else {
            Vec::new()
        };
        if mode == Mode::Dynamic && !stream.buffer().is_empty() {
            continue;
        }
        wire::send(pipe, &header).await?;
        let result = if mode == Mode::Dynamic {
            let Some(status) = super::dynamic::reply(pipe, stream.get_ref()).await? else {
                continue;
            };
            status
        } else {
            timeout(HANDSHAKE + Duration::from_secs(1), pipe.read_u8()).await??
        };
        let response: &[u8] = match (result, proxy) {
            (OPEN, _) => {
                if mode == Mode::Dynamic {
                    wire::proxy_tunnel(pipe, stream, None, std::future::pending()).await?;
                } else {
                    wire::tunnel(pipe, stream, None, proxy).await?;
                }
                continue;
            }
            (FAILED, false) => continue,
            (FAILED, true) => b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n",
            (DENIED, true) => b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n",
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        let _ = timeout(wire::STALL, stream.write_all(response)).await;
    }
}

#[cfg(test)]
#[path = "../tests/unit/listener.rs"]
mod tests;
