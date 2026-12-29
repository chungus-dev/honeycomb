use std::io;

use honeycomb_core::HostChannel;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::{Mutex, mpsc};
use tokio::time::timeout;

use super::{ProtectedUdp, datagram::MAX_V4, network::Network, wire};

const STREAM_BUFFER: usize = 32 * 1024;
const QUEUE: usize = 16;

/// A bounded session-local UDP channel. The first client packet selects the peer.
pub struct HostDatagram {
    incoming: Mutex<mpsc::Receiver<Vec<u8>>>,
    outgoing: mpsc::Sender<Vec<u8>>,
}

impl HostDatagram {
    /// Receive one complete packet. A zero-length packet is valid.
    ///
    /// # Errors
    /// Returns `BrokenPipe` once the session ends and queued packets are drained.
    pub async fn recv(&self) -> io::Result<Vec<u8>> {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .ok_or(io::ErrorKind::BrokenPipe.into())
    }

    /// Queue a reply. Delivery requires a client packet to establish the UDP peer.
    ///
    /// # Errors
    /// Fails for payloads above 65,507 bytes or a closed channel.
    pub async fn send(&self, packet: &[u8]) -> io::Result<()> {
        if packet.len() > MAX_V4 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let slot = self
            .outgoing
            .reserve()
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        slot.send(packet.to_vec());
        Ok(())
    }
}

pub enum HostEndpoint {
    Stream(DuplexStream),
    Datagram {
        channel: Option<HostDatagram>,
        peer: Option<ProtectedUdp>,
    },
}

pub(super) enum Bridge {
    Stream(DuplexStream),
    Datagram {
        incoming: mpsc::Sender<Vec<u8>>,
        outgoing: mpsc::Receiver<Vec<u8>>,
    },
}

pub(super) fn pair(kind: HostChannel, peer: Option<ProtectedUdp>) -> (HostEndpoint, Bridge) {
    match kind {
        HostChannel::Stream => {
            let (host, peer) = duplex(STREAM_BUFFER);
            (HostEndpoint::Stream(host), Bridge::Stream(peer))
        }
        HostChannel::Datagram | HostChannel::DatagramWithPeer { .. } => {
            let (incoming, rx) = mpsc::channel(QUEUE);
            let (tx, outgoing) = mpsc::channel(QUEUE);
            let host = HostDatagram {
                incoming: Mutex::new(rx),
                outgoing: tx,
            };
            (
                HostEndpoint::Datagram {
                    channel: Some(host),
                    peer,
                },
                Bridge::Datagram { incoming, outgoing },
            )
        }
    }
}

impl Bridge {
    pub(super) async fn serve(
        self,
        mut pipe: impl AsyncRead + AsyncWrite + Unpin,
        network: &Network,
    ) -> io::Result<()> {
        match self {
            Self::Stream(stream) => {
                let mut available = Some(stream);
                loop {
                    wire::receive(&mut pipe, &mut []).await?;
                    network.budget.charge(0, true)?;
                    let Some(mut stream) = available.take() else {
                        timeout(wire::STALL, pipe.write_u8(wire::FAILED)).await??;
                        continue;
                    };
                    timeout(wire::STALL, pipe.write_u8(wire::OPEN)).await??;
                    wire::pump(&mut pipe, &mut stream, Some(network), false).await?;
                }
            }
            Self::Datagram {
                incoming,
                mut outgoing,
            } => {
                let (mut reader, mut writer) = tokio::io::split(pipe);
                let mut packet = vec![0; MAX_V4];
                // Do not fill the pipe with replies before the helper binds its UDP peer.
                forward(&mut reader, &mut packet, &incoming, network).await?;
                let receive = drain(&mut reader, &mut packet, &incoming, network);
                let send = async {
                    while let Some(bytes) = outgoing.recv().await {
                        network.budget.charge(bytes.len(), false)?;
                        wire::send(&mut writer, &bytes).await?;
                    }
                    Ok::<_, io::Error>(())
                };
                tokio::try_join!(receive, send)?;
                Ok(())
            }
        }
    }
}

async fn drain(
    reader: &mut (impl AsyncRead + Unpin),
    packet: &mut [u8],
    incoming: &mpsc::Sender<Vec<u8>>,
    network: &Network,
) -> io::Result<()> {
    loop {
        forward(reader, packet, incoming, network).await?;
    }
}

async fn forward(
    reader: &mut (impl AsyncRead + Unpin),
    packet: &mut [u8],
    incoming: &mpsc::Sender<Vec<u8>>,
    network: &Network,
) -> io::Result<()> {
    let n = wire::receive(reader, packet).await?;
    network.budget.charge(n, false)?;
    // A slow reader loses packets without blocking replies.
    if let Ok(slot) = incoming.try_reserve() {
        slot.send(packet[..n].to_vec());
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/host.rs"]
mod tests;
