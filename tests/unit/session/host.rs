use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::time::Duration;

use honeycomb_core::{FileArea, HostChannel, Launch, SandboxPolicy, SandboxSession, StagedFile};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

use super::network::expect_blocked;
use super::restricted::{connect, endpoints};
use crate::{NetworkState, WindowsSandbox, WindowsSession, fixtures, process};

fn start(sandbox: &WindowsSandbox) -> io::Result<WindowsSession> {
    let image = std::env::current_exe()?;
    let executable = Path::new(process::probe::IMAGE);
    let helper = fixtures::helper()?;
    let name = fixtures::test_name()?;
    let file = StagedFile {
        source: &image,
        destination: executable,
        area: FileArea::Build,
    };
    Launch::default()
        .start(
            sandbox,
            &SandboxPolicy::Host {
                executable,
                arguments: &process::probe::arguments(&name),
                files: &[file],
                max_bytes: image.metadata()?.len() + helper.metadata()?.len(),
                helper: &helper,
                channels: &[
                    HostChannel::Stream,
                    HostChannel::Datagram,
                    HostChannel::Stream,
                ],
            },
        )
        .map_err(io::Error::other)
}

fn exchange() -> io::Result<()> {
    let local = endpoints(Path::new("."))?;
    let mut bootstrap = connect(local[0])?;
    bootstrap.set_read_timeout(Some(Duration::from_secs(20)))?;
    let mut setup = [0; 5];
    bootstrap.read_exact(&mut setup)?;
    let [id, a, b, c, d] = setup;
    let addr = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, u16::from_be_bytes(port)));
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    udp.set_read_timeout(Some(Duration::from_secs(5)))?;
    // Probe the other session before its listener has pinned a sender.
    if let Err(error) = udp.send_to(b"foreign", addr([c, d])) {
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }
    expect_blocked(addr([a, b]))?;
    bootstrap.write_all(&[id])?;
    bootstrap.read_exact(&mut [0])?;
    drop(bootstrap);

    udp.connect(local[1])?;
    udp.send(&[id])?;
    udp.send(&[id, id])?;
    let mut reply = [0; 3];
    assert_eq!(udp.recv(&mut reply)?, 3);
    assert_eq!(reply, [id; 3]);
    std::fs::write("../data/checked", [])
}

async fn verify(
    session: &mut WindowsSession,
    id: u8,
    other: [u16; 2],
    barrier: &tokio::sync::Barrier,
) -> io::Result<()> {
    assert_eq!(session.network_state()?, NetworkState::Offline);
    assert!(session.host_stream(1).is_err());
    assert!(session.host_datagram(3).is_err());
    let mut stream = session.host_stream(0)?;
    let udp = session.host_datagram(1)?;
    assert!(session.host_stream(0).is_err());
    assert!(session.host_datagram(1).is_err());
    let mut unused = session.host_stream(2)?;
    let [[a, b], [c, d]] = other.map(u16::to_be_bytes);
    stream.write_all(&[id, a, b, c, d]).await?;
    assert_eq!(stream.read_u8().await?, id);
    barrier.wait().await;
    stream.write_u8(id).await?;
    stream.shutdown().await?;
    assert_eq!(udp.recv().await?, [id]);
    assert_eq!(udp.recv().await?, [id, id]);
    udp.send(&[id; 3]).await?;
    assert!(udp.recv().await.is_err());
    assert!(udp.send(b"late").await.is_err());
    assert_eq!(unused.read(&mut [0]).await?, 0);
    Ok(())
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_HELPER"]
fn host_channels_are_local_to_each_session() -> io::Result<()> {
    if process::probe::is_child() {
        return exchange();
    }
    let sandbox = fixtures::isolated_sandbox()?;
    let mut first = start(&sandbox)?;
    let mut second = start(&sandbox)?;
    let ports = |session: &WindowsSession| -> io::Result<_> {
        let sockets = session.endpoints()?;
        Ok([sockets[2].port(), sockets[1].port()])
    };
    let ports_a = ports(&first)?;
    let ports_b = ports(&second)?;
    let barrier = tokio::sync::Barrier::new(2);
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(async {
            timeout(Duration::from_secs(20), async {
                tokio::try_join!(
                    verify(&mut first, 1, ports_b, &barrier),
                    verify(&mut second, 2, ports_a, &barrier)
                )
            })
            .await??;
            Ok::<_, io::Error>(())
        })?;
    super::finish_probe(first)?;
    super::finish_probe(second)?;
    fixtures::remove_empty_sandbox(sandbox)
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_HELPER"]
fn stopping_releases_blocked_host_writers() -> io::Result<()> {
    if process::probe::is_child() {
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    let sandbox = fixtures::isolated_sandbox()?;
    let mut session = start(&sandbox)?;
    let mut stream = session.host_stream(0)?;
    let udp = session.host_datagram(1)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(async {
            let fill = async {
                loop {
                    udp.send(b"queued").await?;
                }
            };
            let large = vec![0; 128 * 1024];
            let write = stream.write_all(&large);
            tokio::pin!(fill, write);
            tokio::select! {
                result = &mut write => panic!("unexpected stream completion: {result:?}"),
                result = &mut fill => panic!("unexpected datagram completion: {result:?}"),
                () = tokio::task::yield_now() => {}
            }
            session.stop()?;
            let (packets, bytes): (io::Result<()>, _) =
                timeout(Duration::from_secs(2), async { tokio::join!(fill, write) }).await?;
            assert!(packets.is_err() && bytes.is_err());
            Ok::<_, io::Error>(())
        })?;
    fixtures::remove_empty_sandbox(sandbox)
}
