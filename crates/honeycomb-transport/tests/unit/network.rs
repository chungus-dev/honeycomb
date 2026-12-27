use super::*;

#[test]
fn one_missing_route_pauses_every_slot_but_cannot_mask_a_policy_error() -> io::Result<()> {
    let network = Network::new();
    let slot = network.subscribe();
    let missing = || Err(io::ErrorKind::NetworkDown.into());
    network.refresh([Ok(()), missing()].into_iter())?;
    assert!(!*slot.borrow());
    network.refresh([missing(), Ok(())].into_iter())?;
    assert!(!*slot.borrow());
    network.refresh([Ok(()), Ok(())].into_iter())?;
    assert!(*slot.borrow());

    let denied = Err(io::ErrorKind::PermissionDenied.into());
    let result = network.refresh([missing(), denied].into_iter());
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
    assert!(!*slot.borrow());
    Ok(())
}

#[test]
fn only_connectivity_failures_are_recoverable() -> io::Result<()> {
    let network = Network::new();
    for kind in [
        io::ErrorKind::NetworkDown,
        io::ErrorKind::NetworkUnreachable,
        io::ErrorKind::HostUnreachable,
        io::ErrorKind::AddrNotAvailable,
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::TimedOut,
    ] {
        assert!(network.socket::<()>(Err(kind.into()))?.is_none());
        assert!(!network.online());
        network.refresh([Ok(())].into_iter())?;
        assert!(network.online());
    }
    for kind in [
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::InvalidData,
        io::ErrorKind::BrokenPipe,
    ] {
        assert!(matches!(network.socket::<()>(Err(kind.into())), Err(e) if e.kind() == kind));
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn paused_write_resumes_after_its_already_sent_prefix() -> io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::{Duration, timeout};

    let network = Network::new();
    let (mut writer, mut reader) = tokio::io::duplex(2);
    let transfer = transfer(Some(&network), writer.write_all(b"abcd"));
    let exchange = async {
        let mut bytes = [0; 2];
        reader.read_exact(&mut bytes).await?;
        assert_eq!(&bytes, b"ab");
        network.refresh([Err(io::ErrorKind::NetworkDown.into())].into_iter())?;
        assert!(
            timeout(Duration::from_secs(1), reader.read_exact(&mut bytes))
                .await
                .is_err()
        );
        network.refresh([Ok(())].into_iter())?;
        reader.read_exact(&mut bytes).await?;
        assert_eq!(&bytes, b"cd");
        Ok(())
    };
    timeout(Duration::from_secs(2), async {
        tokio::try_join!(transfer, exchange)
    })
    .await??;
    Ok(())
}
