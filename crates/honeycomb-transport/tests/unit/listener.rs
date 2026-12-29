use super::*;
use tokio::net::TcpStream;

const REQUEST: &[u8] = b"CONNECT service.test:443 HTTP/1.1\r\nHost: service.test:443\r\n\r\n";

#[tokio::test]
async fn invalid_broker_reply_stops_the_listener() -> io::Result<()> {
    for (proxy, reply) in [(false, DENIED), (false, 0xff), (true, 0xff)] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut client = TcpStream::connect(listener.local_addr()?).await?;
        let (mut local, mut broker) = tokio::io::duplex(128);
        if proxy {
            client.write_all(REQUEST).await?;
        }
        broker.write_u8(reply).await?;
        let result = timeout(
            wire::STALL,
            serve(
                &listener,
                &mut local,
                if proxy { Mode::Fixed } else { Mode::Tcp },
            ),
        )
        .await?;
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidData));
    }
    Ok(())
}

#[tokio::test]
async fn refused_tunnels_leave_the_slot_ready_for_the_next_client() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (mut local, mut broker) = tokio::io::duplex(128);
    let exchange = async {
        let mut frame = [0; 128];
        for (reply, status) in [(DENIED, 403), (FAILED, 502), (OPEN, 200)] {
            let client = TcpStream::connect(listener.local_addr()?).await?;
            let mut client = BufReader::new(client);
            client.write_all(REQUEST).await?;
            let n = wire::receive(&mut broker, &mut frame).await?;
            assert_eq!(&frame[..n], REQUEST);
            broker.write_u8(reply).await?;
            let header = connect::header(&mut client).await?;
            assert!(header.starts_with(format!("HTTP/1.1 {status} ").as_bytes()));
            if reply == OPEN {
                client.write_all(b"hello").await?;
                let n = wire::receive(&mut broker, &mut frame).await?;
                assert_eq!(&frame[..n], b"hello");
            }
        }
        Ok(())
    };
    tokio::select! {
        result = serve(&listener, &mut local, Mode::Fixed) => result,
        result = timeout(HANDSHAKE, exchange) => result?,
    }
}
