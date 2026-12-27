use super::*;

use tokio::io::BufReader;
use tokio::net::{TcpListener, TcpStream};

async fn connected_pair() -> io::Result<(TcpStream, BufReader<TcpStream>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (client, (stream, _)) = tokio::try_join!(
        TcpStream::connect(listener.local_addr()?),
        listener.accept()
    )?;
    Ok((client, BufReader::new(stream)))
}

async fn expect_next(input: &mut tokio::io::DuplexStream) -> io::Result<()> {
    let mut buf = [0; 4];
    assert_eq!(timeout(STALL, receive(input, &mut buf)).await??, buf.len());
    assert_eq!(&buf, b"next");
    Ok(())
}

#[tokio::test]
async fn idle_tunnel_releases_its_slot_without_losing_the_session() -> io::Result<()> {
    let (_client, local) = connected_pair().await?;
    let (_server, remote) = connected_pair().await?;
    let (mut peer, mut broker) = tokio::io::duplex(128);
    tokio::time::pause();
    let network = Network::new();
    timeout(IDLE + STALL, async {
        tokio::try_join!(
            tunnel(&mut peer, local, None, false),
            tunnel(&mut broker, remote, Some(&network), false)
        )
    })
    .await??;
    send(&mut peer, b"next").await?;
    expect_next(&mut broker).await
}

#[tokio::test]
async fn idle_tunnel_rejects_an_unfinished_reset() -> io::Result<()> {
    let (_client, stream) = connected_pair().await?;
    let (mut local, mut remote) = tokio::io::duplex(128);
    tokio::time::pause();
    let result = timeout(IDLE + STALL * 2, tunnel(&mut local, stream, None, false)).await?;
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
    assert_eq!(timeout(STALL, remote.read_u16()).await??, RESET);
    Ok(())
}

#[tokio::test]
async fn reset_preserves_next_request() -> io::Result<()> {
    let (_client, stream) = connected_pair().await?;
    let (mut local, mut remote) = tokio::io::duplex(128);
    remote.write_u16(RESET).await?;
    send(&mut remote, b"next").await?;
    timeout(STALL, tunnel(&mut local, stream, None, false)).await??;
    assert_eq!(timeout(STALL, remote.read_u16()).await??, RESET);
    expect_next(&mut local).await
}

#[tokio::test]
async fn half_close_delivers_the_full_reply_before_reuse() -> io::Result<()> {
    let (mut client, local) = connected_pair().await?;
    let (mut server, remote) = connected_pair().await?;
    let (mut peer, mut broker) = tokio::io::duplex(1024);
    let network = Network::new();
    let exchange = async {
        client.write_all(b"request").await?;
        client.shutdown().await?;
        let mut data = Vec::new();
        server.read_to_end(&mut data).await?;
        assert_eq!(data, b"request");

        let reply = vec![0x5a; 32 * 1024 + 1];
        server.write_all(&reply).await?;
        server.shutdown().await?;
        data.clear();
        client.read_to_end(&mut data).await?;
        assert_eq!(data, reply);
        Ok(())
    };
    timeout(STALL, async {
        tokio::try_join!(
            tunnel(&mut peer, local, None, false),
            tunnel(&mut broker, remote, Some(&network), false),
            exchange
        )
    })
    .await??;

    send(&mut peer, b"next").await?;
    expect_next(&mut broker).await
}

#[tokio::test(start_paused = true)]
async fn incomplete_frames_time_out_after_the_first_byte() -> io::Result<()> {
    for prefix in [&[0][..], &[0, 2, 1]] {
        let (mut receiver, mut sender) = tokio::io::duplex(4);
        sender.write_all(prefix).await?;
        let result = receive(&mut receiver, &mut [0; 2]).await;
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
    }
    Ok(())
}

#[tokio::test]
async fn reset_cannot_open_a_channel() {
    let mut header = &b"\xff\xff"[..];
    let result = receive(&mut header, &mut [0; 16]).await;
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::InvalidData));
}

#[tokio::test]
async fn reject_oversized_and_truncated_frames() {
    let mut buf = [0; 8];
    let mut oversized = &b"\x00\x09x"[..];
    assert!(matches!(
        receive(&mut oversized, &mut buf).await,
        Err(e) if e.kind() == io::ErrorKind::InvalidData
    ));
    assert_eq!(oversized, b"x");
    let mut partial = &b"\x00\x02x"[..];
    assert!(matches!(
        receive(&mut partial, &mut buf).await,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof
    ));
}

#[tokio::test(start_paused = true)]
async fn stop_when_reader_is_stalled() -> io::Result<()> {
    let (mut stream, _silent) = tokio::io::duplex(4);
    let err = send(&mut stream, b"packet")
        .await
        .err()
        .ok_or(io::ErrorKind::InvalidData)?;
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    Ok(())
}

#[tokio::test]
async fn short_outage_preserves_both_directions_of_a_live_tunnel() -> io::Result<()> {
    let (mut client, local) = connected_pair().await?;
    let (mut server, remote) = connected_pair().await?;
    let (mut peer, mut broker) = tokio::io::duplex(128);
    let network = Network::new();
    let exchange = async {
        let mut buf = [0; 4];
        client.write_all(b"open").await?;
        server.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"open");

        network.refresh([Err(io::ErrorKind::NetworkDown.into())].into_iter())?;
        client.write_all(b"ping").await?;
        server.write_all(b"pong").await?;
        let mut reply = [0; 4];
        tokio::select! {
            result = server.read(&mut buf) => panic!("Forwarded while offline: {result:?}"),
            result = client.read(&mut reply) => panic!("Received while offline: {result:?}"),
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }

        network.refresh([Ok(())].into_iter())?;
        server.read_exact(&mut buf).await?;
        client.read_exact(&mut reply).await?;
        assert_eq!(&buf, b"ping");
        assert_eq!(&reply, b"pong");
        client.shutdown().await?;
        server.shutdown().await?;
        Ok(())
    };
    timeout(STALL * 2, async {
        tokio::try_join!(
            tunnel(&mut peer, local, None, false),
            tunnel(&mut broker, remote, Some(&network), false),
            exchange
        )
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn paused_remote_cannot_stall_a_full_pipe() -> io::Result<()> {
    let (_server, remote) = connected_pair().await?;
    let (mut peer, mut broker) = tokio::io::duplex(16);
    let network = Network::new();
    network.refresh([Err(io::ErrorKind::NetworkDown.into())].into_iter())?;
    tokio::time::pause();
    let drain = async {
        send(&mut peer, b"one").await?;
        send(&mut peer, &[0; 128]).await?;
        assert_eq!(peer.read_u16().await?, RESET);
        peer.write_u16(RESET).await?;
        send(&mut peer, b"next").await
    };
    timeout(STALL * 2, async {
        tokio::try_join!(biased; drain, tunnel(&mut broker, remote, Some(&network), false))
    })
    .await??;
    expect_next(&mut broker).await
}
