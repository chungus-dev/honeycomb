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
    serve(&listener, &mut pipe, proxy).await
}

async fn serve(
    listener: &TcpListener,
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    proxy: bool,
) -> io::Result<()> {
    loop {
        let (stream, source) = listener.accept().await?;
        if !source.ip().is_loopback() {
            continue;
        }
        stream.set_nodelay(true)?;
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
        wire::send(pipe, &header).await?;
        let result = timeout(HANDSHAKE + Duration::from_secs(1), pipe.read_u8()).await??;
        let response: &[u8] = match (result, proxy) {
            (OPEN, _) => {
                wire::tunnel(pipe, stream, None, proxy).await?;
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
