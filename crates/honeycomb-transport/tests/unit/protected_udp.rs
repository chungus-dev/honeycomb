use std::net::Ipv4Addr;
use std::pin::pin;
use std::task::Waker;
use std::time::Duration;

use tokio::time::timeout;

use super::*;
use crate::NetworkLimits;

const TIMEOUT: Duration = Duration::from_secs(3);

async fn connect(
    control: &UdpControl,
    index: usize,
    budget: Budget,
) -> io::Result<(ProtectedUdp, UdpSocket)> {
    let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    socket.connect(peer.local_addr()?).await?;
    peer.connect(socket.local_addr()?).await?;
    let endpoint = control.register(index, socket, peer.local_addr()?, budget)?;
    Ok((endpoint, peer))
}

#[tokio::test]
async fn cancelled_sends_never_reach_the_peer_and_replies_remain_whole() -> io::Result<()> {
    let control = UdpControl::new(1);
    let budget = Budget::new(NetworkLimits::default(), false);
    let (client, peer) = connect(&control, 0, budget).await?;
    {
        let _held = client.send.lock().await;
        let mut pending = pin!(client.send(b"cancelled"));
        assert!(
            pending
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert!(matches!(client.send(&vec![0; datagram::MAX_V4 + 1]).await,
        Err(e) if e.kind() == io::ErrorKind::InvalidInput));

    let mut buffer = [42; 4];
    let exchange = async {
        let mut request = [0; 16];
        assert_eq!(peer.recv(&mut request).await?, 4);
        assert_eq!(&request[..4], b"ping");
        peer.send(b"oversized").await?;
        Ok::<_, io::Error>(())
    };
    let work = async {
        let incoming = async {
            assert!(
                matches!(client.recv(&mut buffer).await, Err(e) if e.kind()==io::ErrorKind::InvalidInput)
            );
            assert_eq!(buffer, [42; 4]);
            Ok(())
        };
        tokio::try_join!(incoming, exchange, client.send(b"ping"))?;
        peer.send(&[]).await?;
        assert_eq!(client.recv(&mut []).await?, 0);
        peer.send(b"pong").await?;
        assert_eq!(client.recv(&mut buffer).await?, 4);
        assert_eq!(&buffer, b"pong");
        Ok(())
    };
    timeout(TIMEOUT, work).await?
}

#[tokio::test]
async fn revoke_closes_all_sockets_even_with_parked_readers() -> io::Result<()> {
    let control = UdpControl::new(2);
    let budget = Budget::new(NetworkLimits::default(), false);
    let (one, a) = connect(&control, 0, budget.clone()).await?;
    let (two, b) = connect(&control, 1, budget.clone()).await?;
    let mut buf = [0];
    let mut parked = pin!(one.recv(&mut buf));
    assert!(
        parked
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let mut other = [0];
    let mut queued = pin!(one.recv(&mut other));
    assert!(
        queued
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );

    control.clone().revoke();
    control.revoke();
    assert!(
        matches!(timeout(TIMEOUT, queued).await?, Err(e) if e.kind() == io::ErrorKind::BrokenPipe)
    );
    assert!(
        matches!(timeout(TIMEOUT, parked).await?, Err(e) if e.kind() == io::ErrorKind::BrokenPipe)
    );
    assert!(matches!(two.send(&[]).await, Err(e) if e.kind() == io::ErrorKind::BrokenPipe));
    assert!(connect(&control, 1, budget).await.is_err());
    assert!(
        pin!(control.failed())
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    for peer in [a, b] {
        UdpSocket::bind(peer.peer_addr()?).await?;
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn quota_failure_revokes_every_peer_and_reaches_the_broker() -> io::Result<()> {
    let control = UdpControl::new(2);
    let budget = Budget::new(
        NetworkLimits {
            frames_per_second: 2,
            ..NetworkLimits::default()
        },
        false,
    );
    let (one, peer) = connect(&control, 0, budget.clone()).await?;
    let (two, _other) = connect(&control, 1, budget.clone()).await?;
    budget.charge(0, false)?;
    one.send(b"last").await?;
    peer.send(b"excess").await?;
    let mut buf = [0; 8];
    let Err(err) = one.recv(&mut buf).await else {
        panic!("excess packet accepted");
    };
    assert!(matches!(err.get_ref(), Some(e) if e.is::<RateLimitExceeded>()));
    assert_eq!(buf, [0; 8]);
    assert!(!control.is_open());
    control.revoke();
    let stored = control.failure().ok_or(io::ErrorKind::NotFound)?;
    assert!(matches!(stored.get_ref(), Some(e) if e.is::<RateLimitExceeded>()));
    let failure = timeout(TIMEOUT, control.failed()).await?;
    assert!(matches!(failure.get_ref(), Some(e) if e.is::<RateLimitExceeded>()));
    assert!(matches!(two.send(b"after").await, Err(e) if e.kind() == io::ErrorKind::BrokenPipe));
    Ok(())
}
