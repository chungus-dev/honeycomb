use super::*;
use crate::{NetworkLimits, RateLimitExceeded, bootstrap::Layout, budget::Budget};
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn stream_allows_half_close_and_rejects_reuse() -> io::Result<()> {
    let (HostEndpoint::Stream(mut host), bridge) = pair(HostChannel::Stream, None) else {
        unreachable!()
    };
    let (mut helper, broker) = duplex(128);
    let network = Network::new();
    let exchange = async {
        wire::send(&mut helper, &[]).await?;
        assert_eq!(helper.read_u8().await?, wire::OPEN);
        wire::send(&mut helper, b"request").await?;
        wire::send(&mut helper, &[]).await?;
        let mut bytes = Vec::new();
        host.read_to_end(&mut bytes).await?;
        assert_eq!(bytes, b"request");
        host.write_all(b"reply").await?;
        host.shutdown().await?;
        let mut reply = [0; 5];
        assert_eq!(wire::receive(&mut helper, &mut reply).await?, 5);
        assert_eq!(&reply, b"reply");
        assert_eq!(wire::receive(&mut helper, &mut []).await?, 0);
        wire::send(&mut helper, &[]).await?;
        assert_eq!(helper.read_u8().await?, wire::FAILED);
        Ok(())
    };
    tokio::select! {
        result = bridge.serve(broker, &network) => panic!("early exit: {result:?}"),
        result = timeout(wire::STALL, exchange) => result?,
    }
}

#[tokio::test]
async fn datagrams_keep_boundaries_and_close_with_the_bridge() -> io::Result<()> {
    let (
        HostEndpoint::Datagram {
            channel: Some(host),
            ..
        },
        bridge,
    ) = pair(HostChannel::Datagram, None)
    else {
        unreachable!()
    };
    let (mut helper, broker) = duplex(128);
    let network = Network::new();
    let exchange = async {
        assert!(host.send(&vec![0; MAX_V4 + 1]).await.is_err());
        let payload = vec![0x5a; MAX_V4];
        for packet in [&[][..], b"a", &payload] {
            wire::send(&mut helper, packet).await?;
            assert_eq!(host.recv().await?, packet);
            host.send(packet).await?;
            let mut reply = vec![0; packet.len()];
            assert_eq!(wire::receive(&mut helper, &mut reply).await?, packet.len());
            assert_eq!(reply, packet);
        }
        Ok::<_, io::Error>(())
    };
    tokio::select! {
        result = bridge.serve(broker, &network) => panic!("early exit: {result:?}"),
        result = timeout(wire::STALL, exchange) => result??,
    }
    assert!(host.send(b"late").await.is_err());
    assert!(host.recv().await.is_err());
    Ok(())
}

#[tokio::test]
async fn dropped_datagrams_still_consume_the_session_budget() -> io::Result<()> {
    let (_host, bridge) = pair(HostChannel::Datagram, None);
    let (mut helper, broker) = duplex(128);
    let limits = NetworkLimits {
        frames_per_second: u32::try_from(QUEUE + 1).map_err(io::Error::other)?,
        ..NetworkLimits::default()
    };
    let network = Network::with_budget(Budget::new(limits, false));
    tokio::time::pause();
    for _ in 0..QUEUE + 2 {
        wire::send(&mut helper, &[]).await?;
    }
    let Err(failure) = timeout(wire::STALL, bridge.serve(broker, &network)).await? else {
        panic!("bridge accepted frames beyond its budget");
    };
    assert!(matches!(failure.get_ref(), Some(err) if err.is::<RateLimitExceeded>()));
    Ok(())
}

#[test]
fn host_listeners_share_the_session_slot_limit() {
    assert!(Layout::host(&[]).is_err());
    assert!(Layout::host(&[HostChannel::Stream; crate::MAX_SLOTS + 1]).is_err());
    assert!(Layout::host(&[HostChannel::Datagram; crate::MAX_SLOTS]).is_ok());
}
