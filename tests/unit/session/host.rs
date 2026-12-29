use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::time::Duration;

use honeycomb_core::{FileArea, HostChannel, Launch, SandboxPolicy, SandboxSession, StagedFile};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

mod protected;

use super::network::expect_blocked;
use super::restricted::{connect, endpoints};
use super::tree;
use crate::{NetworkState, ProcessPolicy, WindowsSandbox, WindowsSession, fixtures, process};

fn start(sandbox: &WindowsSandbox) -> io::Result<WindowsSession> {
    with_channels(
        sandbox,
        &[
            HostChannel::Stream,
            HostChannel::Datagram,
            HostChannel::Stream,
        ],
    )
}

fn with_channels(sandbox: &WindowsSandbox, channels: &[HostChannel]) -> io::Result<WindowsSession> {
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
                channels,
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
    let broker = session.broker.as_ref().ok_or(io::ErrorKind::NotFound)?;
    process::probe::verify_helper(&broker.peer)?;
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
        if std::env::var_os(tree::ROLE).is_none() {
            assert!(tree::spawn("network")?.wait()?.success());
            return Ok(());
        }
        return exchange();
    }
    let sandbox = fixtures::isolated_sandbox()?
        .with_process_policy(ProcessPolicy::Tree { max_processes: 2 })?;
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

#[tokio::test]
#[ignore = "requires HONEYCOMB_TEST_HELPER"]
async fn late_datagram_keeps_the_session_and_original_peer() -> io::Result<()> {
    if process::probe::is_child() {
        let local = endpoints(Path::new("."))?;
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        udp.set_read_timeout(Some(Duration::from_secs(5)))?;
        udp.connect(local[1])?;
        udp.send(b"open")?;
        let mut reply = [0; 2];
        assert_eq!(udp.recv(&mut reply)?, reply.len());
        assert_eq!(&reply, b"ok");
        drop(udp);

        let mut control = connect(local[0])?;
        control.write_all(&[1])?;
        control.read_exact(&mut [0])?;
        other.send_to(b"replacement", local[1])?;
        control.write_all(&[2])?;
        control.read_exact(&mut [0])?;
        return Ok(());
    }

    let sandbox = fixtures::isolated_sandbox()?;
    let mut session = start(&sandbox)?;
    let udp = session.host_datagram(1)?;
    let mut control = session.host_stream(0)?;
    timeout(Duration::from_secs(10), async {
        assert_eq!(udp.recv().await?, b"open");
        udp.send(b"ok").await?;
        assert_eq!(control.read_u8().await?, 1);
        udp.send(b"late").await?;

        // Keep the client alive while the helper receives the port-unreachable error.
        let silence = Duration::from_millis(250);
        assert!(timeout(silence, udp.recv()).await.is_err());
        control.write_u8(1).await?;
        assert_eq!(control.read_u8().await?, 2);
        assert!(timeout(silence, udp.recv()).await.is_err());
        control.write_u8(2).await
    })
    .await??;
    let reason = session.wait_for_exit(Duration::from_secs(5))?;
    assert!(
        matches!(reason, Some(crate::ExitReason::Exited(s)) if s.success()),
        "{reason:?}"
    );
    session.stop()?;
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
