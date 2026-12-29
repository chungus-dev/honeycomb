use std::io;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Notify;
use tokio::time::timeout;

use super::network::{Network, transfer};

pub(super) const HANDSHAKE: Duration = Duration::from_secs(5);
pub(super) const OPEN: u8 = 1;
pub(super) const DENIED: u8 = 2;
pub(super) const FAILED: u8 = 3;

// Leave time to drain the next pipe frame when a socket write times out.
pub(super) const SOCKET_STALL: Duration = Duration::from_millis(2500);
pub(super) const STALL: Duration = SOCKET_STALL.saturating_add(Duration::from_millis(500));
const IDLE: Duration = Duration::from_secs(60);
const RESET: u16 = u16::MAX;

pub(super) async fn send(writer: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> io::Result<()> {
    let size = u16::try_from(data.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    if size == RESET {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    timeout(STALL, async {
        writer.write_u16(size).await?;
        writer.write_all(data).await
    })
    .await?
}

pub(super) async fn receive(
    reader: &mut (impl AsyncRead + Unpin),
    buf: &mut [u8],
) -> io::Result<usize> {
    frame(reader, buf)
        .await?
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

async fn frame(reader: &mut (impl AsyncRead + Unpin), buf: &mut [u8]) -> io::Result<Option<usize>> {
    // An unused channel can stay open. The first byte starts a single absolute deadline.
    let first = reader.read_u8().await?;
    timeout(STALL, async {
        let length = u16::from_be_bytes([first, reader.read_u8().await?]);
        if length == RESET {
            return Ok(None);
        }
        let n = usize::from(length);
        let frame = buf.get_mut(..n).ok_or(io::ErrorKind::InvalidData)?;
        reader.read_exact(frame).await?;
        Ok(Some(n))
    })
    .await?
}

async fn deliver(
    network: Option<&Network>,
    socket: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
) -> io::Result<()> {
    let write = async {
        if bytes.is_empty() {
            socket.shutdown().await
        } else {
            socket.write_all(bytes).await
        }
    };
    timeout(SOCKET_STALL, transfer(network, write)).await?
}

// Each TCP direction ends with exactly one FIN (0) or RESET (65535).
// Never cancel a partial pipe frame and reuse its remaining bytes as a new request.
pub(super) async fn tunnel(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    mut socket: tokio::io::BufReader<tokio::net::TcpStream>,
    network: Option<&Network>,
    connected_reply: bool,
) -> io::Result<()> {
    if pump(pipe, &mut socket, network, connected_reply).await? {
        socket.get_ref().set_zero_linger()?;
    }
    Ok(())
}

pub(super) async fn pump(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    socket: &mut (impl AsyncRead + AsyncWrite + Unpin),
    network: Option<&Network>,
    connected_reply: bool,
) -> io::Result<bool> {
    relay(
        pipe,
        socket,
        network,
        connected_reply,
        None::<std::future::Pending<()>>,
    )
    .await
}

pub(super) async fn proxy_tunnel(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    mut socket: tokio::io::BufReader<tokio::net::TcpStream>,
    network: Option<&Network>,
    stop: impl Future<Output = ()>,
) -> io::Result<()> {
    if relay(pipe, &mut socket, network, network.is_none(), Some(stop)).await? {
        socket.get_ref().set_zero_linger()?;
    }
    Ok(())
}

async fn relay(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    socket: &mut (impl AsyncRead + AsyncWrite + Unpin),
    network: Option<&Network>,
    connected_reply: bool,
    stop: Option<impl Future<Output = ()>>,
) -> io::Result<bool> {
    use std::sync::atomic::{AtomicBool, Ordering};
    const CHUNK: usize = 16 * 1024;
    let dynamic = stop.is_some();
    let (mut input, mut output) = tokio::io::split(pipe);
    let reset = AtomicBool::new(false);
    let stop_reading = Notify::new();
    let draining = Notify::new();
    let stop_writing = Notify::new();
    let activity = Notify::new();
    let abort = || {
        if !reset.swap(true, Ordering::SeqCst) {
            stop_reading.notify_one();
            stop_writing.notify_one();
            draining.notify_one();
        }
    };
    if connected_reply {
        let reply = socket.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
        if !matches!(timeout(SOCKET_STALL, reply).await, Ok(Ok(()))) {
            abort();
        }
    }
    let (mut rx, mut tx) = tokio::io::split(socket);
    let outbound = async {
        let mut buf = vec![0; CHUNK];
        loop {
            let read = tokio::select! {
                biased;
                () = stop_reading.notified() => (!reset.load(Ordering::SeqCst)).then_some(0),
                result = transfer(network, rx.read(&mut buf)) => result.ok(),
            };
            let Some(n) = read else {
                abort();
                return timeout(STALL, output.write_u16(RESET)).await?;
            };
            if let Some(net) = network {
                net.budget.stream(n).await?;
            }
            send(&mut output, &buf[..n]).await?;
            activity.notify_one();
            if n == 0 {
                return Ok(());
            }
        }
    };
    let inbound = async {
        let mut buf = vec![0; CHUNK];
        loop {
            let Some(n) = frame(&mut input, &mut buf).await? else {
                abort();
                return Ok::<_, io::Error>(());
            };
            if let Some(net) = network {
                net.budget.stream(n).await?;
            }
            if !reset.load(Ordering::SeqCst) {
                tokio::select! {
                    biased;
                    () = stop_writing.notified() => {}
                    result = deliver(network, &mut tx, &buf[..n]) => {
                        if result.is_err() { abort(); }
                    }
                }
            }
            if n == 0 {
                if dynamic {
                    stop_reading.notify_one();
                }
                return Ok(());
            }
            activity.notify_one();
        }
    };
    let pump = async {
        tokio::try_join!(inbound, outbound)?;
        Ok::<_, io::Error>(())
    };
    supervise(pump, stop, &activity, &draining, abort).await?;
    Ok(reset.load(Ordering::SeqCst))
}

async fn supervise(
    pump: impl Future<Output = io::Result<()>>,
    stop: Option<impl Future<Output = ()>>,
    activity: &Notify,
    draining: &Notify,
    abort: impl Fn(),
) -> io::Result<()> {
    let revoked = async {
        match stop {
            Some(stop) => stop.await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(pump, revoked);
    loop {
        tokio::select! {
            biased;
            () = &mut revoked => abort(),
            () = draining.notified() => {}
            result = &mut pump => return result,
            () = activity.notified() => continue,
            () = tokio::time::sleep(IDLE) => abort(),
        }
        // Reuse the slot only after both directions have finished their frames.
        return timeout(STALL, &mut pump).await?;
    }
}

#[cfg(test)]
#[path = "../tests/unit/wire.rs"]
mod tests;
