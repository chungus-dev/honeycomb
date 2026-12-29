use super::*;
use crate::{connect, network::Network};
use tokio::net::TcpListener;

#[tokio::test]
async fn cancelled_client_does_not_consume_the_next_reply() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (mut helper, mut broker) = tokio::io::duplex(16);
    for status in [None, Some(DENIED), Some(FAILED), Some(OPEN)] {
        let client = TcpStream::connect(listener.local_addr()?).await?;
        let (socket, _) = listener.accept().await?;
        let decision = async {
            match status {
                None => std::future::pending().await,
                Some(OPEN) => Ok(()),
                Some(code) => Err(code),
            }
        };
        let _keep = status.map(|_| client);
        let (result, opened) = timeout(STALL, async {
            tokio::try_join!(
                reply(&mut helper, &socket),
                negotiate(&mut broker, decision)
            )
        })
        .await??;
        assert_eq!(result, status);
        assert_eq!(opened.is_some(), status == Some(OPEN));
    }
    Ok(())
}

#[tokio::test]
async fn revoke_resets_both_sockets_and_preserves_pipe_framing() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (mut helper, mut broker) = tokio::io::duplex(128);
    let mut client = TcpStream::connect(listener.local_addr()?).await?;
    let (local, _) = listener.accept().await?;
    let mut server = TcpStream::connect(listener.local_addr()?).await?;
    let (remote, _) = listener.accept().await?;
    let (cancel, revoke) = tokio::sync::oneshot::channel();
    let network = Network::new();
    let exchange = async {
        let mut response = BufReader::new(&mut client);
        let reply = connect::header(&mut response).await?;
        assert!(reply.starts_with(b"HTTP/1.1 200"));
        response.write_all(b"first").await?;
        let mut data = [0; 5];
        server.read_exact(&mut data).await?;
        assert_eq!(&data, b"first");
        assert!(cancel.send(()).is_ok());
        Ok(())
    };
    timeout(STALL, async {
        tokio::try_join!(
            wire::proxy_tunnel(
                &mut helper,
                BufReader::new(local),
                None,
                std::future::pending()
            ),
            wire::proxy_tunnel(&mut broker, BufReader::new(remote), Some(&network), async {
                let _ = revoke.await;
            }),
            exchange
        )
    })
    .await??;
    for stream in [&mut client, &mut server] {
        assert!(!matches!(
            timeout(STALL, stream.read(&mut [0])).await?,
            Ok(1)
        ));
    }
    wire::send(&mut helper, b"next").await?;
    let mut next = [0; 4];
    assert_eq!(wire::receive(&mut broker, &mut next).await?, 4);
    assert_eq!(&next, b"next");
    Ok(())
}
