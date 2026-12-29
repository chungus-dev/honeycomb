use std::net::Ipv6Addr;
use tokio::net::UdpSocket as Server;

use super::*;
use crate::{ExitReason, NetworkLimits, RouteScope};

fn peer(target: SocketAddr) -> HostChannel {
    HostChannel::DatagramWithPeer {
        target,
        scope: RouteScope::Loopback,
    }
}

fn client() -> io::Result<()> {
    let address = endpoints(Path::new("."))?[1];
    let socket = UdpSocket::bind((address.ip(), 0))?;
    socket.connect(address)?;
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    socket.send(b"client")?;
    let mut packet = [0; 32];
    let n = socket.recv(&mut packet)?;
    assert_eq!(&packet[..n], b"reply");
    std::fs::write("../data/checked", [])
}

#[tokio::test]
#[ignore = "requires HONEYCOMB_TEST_HELPER"]
async fn only_the_host_bridges_the_client_and_the_fixed_peer() -> io::Result<()> {
    if process::probe::is_child() {
        return client();
    }
    let sandbox = fixtures::isolated_sandbox()?;
    let server = Server::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let other = Server::bind((Ipv6Addr::LOCALHOST, 0)).await?;
    let mut session = with_channels(
        &sandbox,
        &[
            HostChannel::Datagram,
            peer(server.local_addr()?),
            peer(other.local_addr()?),
        ],
    )?;
    assert_eq!(session.network_state()?, NetworkState::Online);
    assert!(session.host_udp(0).is_err());
    let channel = session.host_datagram(1)?;
    let socket = session.host_udp(1)?;
    assert!(session.host_udp(1).is_err());
    let ipv6 = session.host_udp(2)?;
    timeout(Duration::from_secs(10), async {
        assert_eq!(channel.recv().await?, b"client");
        let mut buf = [0; 32];
        ipv6.send(&[]).await?;
        assert_eq!(other.recv(&mut buf).await?, 0);
        socket.send(b"host").await?;
        let (n, from) = server.recv_from(&mut buf).await?;
        assert_eq!(&buf[..n], b"host");
        server.send_to(b"reply", from).await?;
        let n = socket.recv(&mut buf).await?;
        channel.send(&buf[..n]).await
    })
    .await??;
    super::super::finish_probe(session)?;
    assert!(socket.send(b"late").await.is_err());
    assert!(ipv6.recv(&mut [0]).await.is_err());
    fixtures::remove_empty_sandbox(sandbox)
}

#[tokio::test]
#[ignore = "requires HONEYCOMB_TEST_HELPER"]
async fn protected_peers_share_the_session_budget_and_stop_together() -> io::Result<()> {
    if process::probe::is_child() {
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    let sandbox = fixtures::isolated_sandbox()?.with_network_limits(NetworkLimits {
        frames_per_second: 1,
        ..NetworkLimits::default()
    })?;
    let a = Server::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let b = Server::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let mut session = with_channels(&sandbox, &[peer(a.local_addr()?), peer(b.local_addr()?)])?;
    let first = session.host_udp(0)?;
    let second = session.host_udp(1)?;
    first.send(b"first").await?;
    assert!(second.send(b"excess").await.is_err());
    assert_eq!(session.network_state()?, NetworkState::Stopped);
    assert!(first.send(b"revoked").await.is_err());
    assert_eq!(
        session.wait_for_exit(Duration::from_secs(5))?,
        Some(ExitReason::NetworkLimit)
    );
    assert!(session.stop().is_err());
    fixtures::remove_empty_sandbox(sandbox)
}

#[tokio::test]
#[ignore = "requires HONEYCOMB_TEST_HELPER"]
async fn request_stop_revokes_a_pending_receive_before_cleanup() -> io::Result<()> {
    if process::probe::is_child() {
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    let sandbox = fixtures::isolated_sandbox()?;
    let server = Server::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let mut session = with_channels(&sandbox, &[peer(server.local_addr()?)])?;
    let socket = session.host_udp(0)?;
    let mut buffer = [0];
    let pending = socket.recv(&mut buffer);
    tokio::pin!(pending);
    tokio::select! {
        biased;
        result = &mut pending => panic!("unexpected receive: {result:?}"),
        () = tokio::task::yield_now() => {}
    }
    session.control()?.request_stop()?;
    assert!(matches!(timeout(Duration::from_secs(2), pending).await?,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe));
    assert!(socket.send(b"late").await.is_err());
    session.stop()?;
    fixtures::remove_empty_sandbox(sandbox)
}
