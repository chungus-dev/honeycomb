use super::*;
use std::net::Ipv4Addr;
use tokio::io::AsyncReadExt;

async fn local_socket() -> io::Result<UdpSocket> {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await
}

#[tokio::test]
async fn datagrams_keep_the_first_sender_and_preserve_packet_boundaries() -> io::Result<()> {
    let client = local_socket().await?;
    let other = local_socket().await?;
    let local = local_socket().await?;
    let remote = local_socket().await?;
    let server = local_socket().await?;
    let addr = local.local_addr()?;
    let target = server.local_addr()?;
    client.connect(addr).await?;
    remote.connect(target).await?;
    server.connect(remote.local_addr()?).await?;
    let (left, right) = tokio::io::duplex(128);
    let network = Network::new();
    let exchange = async {
        let mut buf = [0; 32];
        client.send(b"first").await?;
        let n = server.recv(&mut buf).await?;
        assert_eq!(&buf[..n], b"first");

        other.send_to(b"other", addr).await?;
        client.send(b"second").await?;
        let n = server.recv(&mut buf).await?;
        assert_eq!(&buf[..n], b"second");
        server.send(b"reply").await?;
        let n = client.recv(&mut buf).await?;
        assert_eq!(&buf[..n], b"reply");
        Ok(())
    };
    tokio::select! {
        result = relay(left, local, None) => result,
        result = relay(right, remote, Some((target, &network))) => result,
        result = timeout(wire::STALL, exchange) => result?,
    }
}

#[tokio::test]
async fn late_replies_do_not_mask_pipe_failure() -> io::Result<()> {
    let local = local_socket().await?;
    let client = local_socket().await?;
    client.send_to(b"open", local.local_addr()?).await?;
    let (mut host, pipe) = tokio::io::duplex(1);
    let exchange = async {
        let mut buf = [0; 4];
        assert_eq!(wire::receive(&mut host, &mut buf).await?, buf.len());
        drop(client);

        // A one-byte pipe forces the relay to process each preceding frame.
        for _ in 0..3 {
            wire::send(&mut host, b"late").await?;
        }
        drop(host);
        Ok::<_, io::Error>(())
    };
    let (sent, result) = timeout(wire::STALL, async {
        tokio::join!(exchange, relay(pipe, local, None))
    })
    .await?;
    let Err(error) = result else {
        panic!("relay accepted a closed pipe");
    };
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    sent?;
    Ok(())
}

#[tokio::test]
async fn outage_drops_datagrams_and_keeps_the_same_socket() -> io::Result<()> {
    let remote = local_socket().await?;
    let server = local_socket().await?;
    let target = server.local_addr()?;
    remote.connect(target).await?;
    server.connect(remote.local_addr()?).await?;
    let (mut client, pipe) = tokio::io::duplex(32);
    let network = Network::new();
    let exchange = async {
        let mut buf = [0; 32];
        wire::send(&mut client, b"before").await?;
        let n = server.recv(&mut buf).await?;
        assert_eq!(&buf[..n], b"before");

        network.refresh([Err(io::ErrorKind::NetworkDown.into())].into_iter())?;
        wire::send(&mut client, b"stale").await?;
        server.send(b"stale reply").await?;
        let pause = std::time::Duration::from_secs(1);
        tokio::select! {
            result = server.recv(&mut buf) => panic!("Forwarded while offline: {result:?}"),
            result = client.read_u16() => panic!("Received while offline: {result:?}"),
            () = tokio::time::sleep(pause) => {}
        }

        network.refresh([Ok(())].into_iter())?;
        wire::send(&mut client, b"after").await?;
        let n = server.recv(&mut buf).await?;
        assert_eq!(&buf[..n], b"after");
        server.send(b"reply").await?;
        let n = wire::receive(&mut client, &mut buf).await?;
        assert_eq!(&buf[..n], b"reply");
        Ok(())
    };
    tokio::select! {
        result = relay(pipe, remote, Some((target, &network))) => result,
        result = timeout(wire::STALL, exchange) => result?,
    }
}
