use std::io;
use std::net::SocketAddr;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UdpSocket;
use tokio::time::timeout;

use super::{network::Network, wire};

pub(super) const MAX_V4: usize = 65_507;
pub(super) const MAX_V6: usize = 65_527;

/// Bind a single local sender to a single connected datagram socket.
///
/// # Errors
/// A framing, pipe or fatal socket error closes this association.
#[cfg(windows)]
pub async fn udp(
    socket: UdpSocket,
    pipe: tokio::net::windows::named_pipe::NamedPipeClient,
) -> io::Result<()> {
    relay(pipe, socket, None).await
}

fn local_packet<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    use io::ErrorKind::{ConnectionRefused, ConnectionReset};

    // A closed UDP port can report a previous send on the next send or receive.
    match result {
        Ok(packet) => Ok(Some(packet)),
        Err(e) if matches!(e.kind(), ConnectionReset | ConnectionRefused) => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) async fn relay(
    mut pipe: impl AsyncRead + AsyncWrite + Unpin,
    socket: UdpSocket,
    upstream: Option<(SocketAddr, &Network)>,
) -> io::Result<()> {
    let mut packet = vec![0; u16::MAX as usize];
    let (peer, network) = if let Some((target, network)) = upstream {
        (target, Some(network))
    } else {
        let (n, peer) = socket.recv_from(&mut packet).await?;
        if !peer.ip().is_loopback() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        socket.connect(peer).await?;
        wire::send(&mut pipe, &packet[..n]).await?;
        (peer, None)
    };
    let (mut input, mut output) = tokio::io::split(pipe);
    let outbound = async {
        loop {
            let received = socket.recv_from(&mut packet).await;
            let (n, source) = if let Some(net) = network {
                let Some(received) = net.socket(received)? else {
                    net.wait_online().await;
                    continue;
                };
                received
            } else if let Some(packet) = local_packet(received)? {
                packet
            } else {
                continue;
            };
            if source != peer {
                continue;
            }
            if let Some(net) = network {
                if !net.online() {
                    continue;
                }
                net.budget.charge(n, false)?;
            }
            wire::send(&mut output, &packet[..n]).await?;
        }
    };
    let inbound = async {
        let mut packet = vec![0; if peer.is_ipv4() { MAX_V4 } else { MAX_V6 }];
        loop {
            let n = wire::receive(&mut input, &mut packet).await?;
            let write = async { timeout(wire::SOCKET_STALL, socket.send(&packet[..n])).await? };
            let written = if let Some(net) = network {
                net.budget.charge(n, false)?;
                // Drain local frames during an outage instead of replaying them later.
                let Some(result) = net.while_online(write).await else {
                    continue;
                };
                net.socket(result)?
            } else {
                local_packet(write.await)?
            };
            if written.is_some_and(|size| size != n) {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
    };
    tokio::select! {
        result = outbound => result,
        result = inbound => result,
    }
}

#[cfg(test)]
#[path = "../tests/unit/datagram.rs"]
mod tests;
