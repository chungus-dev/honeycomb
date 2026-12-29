use std::io;
#[cfg(windows)]
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::wire::{self, DENIED, FAILED, HANDSHAKE, OPEN, STALL};

const READY: u8 = 1;
const CANCEL: u8 = 2;

// The helper sends exactly one acknowledgement, even if the client disconnects
// before the decision. A late cancellation cannot become part of the next frame.
pub(super) async fn reply(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    client: &TcpStream,
) -> io::Result<Option<u8>> {
    // Before the 200 response a dynamic client must wait. EOF or early
    // payload cancels the request instead of occupying a pending slot.
    let mut byte = [0];
    let limit = honeycomb_core::MAX_DECISION_TIMEOUT + HANDSHAKE + STALL;
    tokio::select! {
        biased;
        _ = client.peek(&mut byte) => {
            timeout(STALL, pipe.write_u8(CANCEL)).await??;
            if !matches!(timeout(STALL, pipe.read_u8()).await??, OPEN | FAILED | DENIED) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(None)
        }
        status = timeout(limit, pipe.read_u8()) => {
            let status = status??;
            timeout(STALL, pipe.write_u8(READY)).await??;
            Ok(Some(status))
        }
    }
}

async fn negotiate<T>(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    opening: impl Future<Output = Result<T, u8>>,
) -> io::Result<Option<T>> {
    let result = tokio::select! {
        biased;
        signal = pipe.read_u8() => {
            if signal? != CANCEL {
                return Err(io::ErrorKind::InvalidData.into());
            }
            timeout(STALL, pipe.write_u8(DENIED)).await??;
            return Ok(None);
        }
        result = opening => result,
    };
    let status = result.as_ref().map_or_else(|&code| code, |_| OPEN);
    timeout(STALL, pipe.write_u8(status)).await??;
    match timeout(STALL, pipe.read_u8()).await?? {
        READY => Ok(result.ok()),
        CANCEL => Ok(None),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

#[cfg(windows)]
use super::{ProxyControl, connect, network::Network, proxy::Permit, rules};

#[cfg(windows)]
async fn open(
    header: &[u8],
    network: &Network,
    control: &ProxyControl,
) -> Result<(Permit, TcpStream), u8> {
    let authority = connect::parse(header)
        .and_then(rules::normalize_authority)
        .ok_or(DENIED)?;
    let permit = control.authorize(&authority).await.ok_or(DENIED)?;
    let target = permit.target();
    let path = permit.path();
    let connect = async {
        let socket = path.tcp(target.ip())?;
        let stream = timeout(HANDSHAKE, socket.connect(target)).await??;
        path.verify(target.ip())?;
        stream.set_nodelay(true)?;
        Ok::<_, io::Error>(stream)
    };
    let stream = tokio::select! {
        biased;
        () = permit.revoked() => return Err(DENIED),
        result = network.while_online(connect) => result.ok_or(FAILED)?.map_err(|_| FAILED)?,
    };
    Ok((permit, stream))
}

#[cfg(windows)]
async fn invalid(permit: &Permit, network: &Network) {
    let route = async {
        loop {
            if permit.path().verify(permit.target().ip()).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::select! {
        () = permit.revoked() => {}
        _ = network.while_online(route) => {}
    }
}

#[cfg(windows)]
pub(super) async fn serve(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    network: &Network,
    control: &ProxyControl,
) -> io::Result<()> {
    let mut request = vec![0; connect::MAX];
    loop {
        let n = wire::receive(pipe, &mut request).await?;
        network.budget.charge(n, true)?;
        if let Some((permit, stream)) =
            negotiate(pipe, open(&request[..n], network, control)).await?
        {
            wire::proxy_tunnel(
                pipe,
                BufReader::new(stream),
                Some(network),
                invalid(&permit, network),
            )
            .await?;
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/dynamic.rs"]
mod tests;
