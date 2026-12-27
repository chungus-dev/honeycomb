use super::*;

#[test]
fn cleanup_requires_confirmed_exit_even_when_the_broker_fails() {
    let stop = || Err(io::Error::new(io::ErrorKind::BrokenPipe, "Broker stopped"));
    for wait in [Ok(false), Err(io::ErrorKind::PermissionDenied.into())] {
        let Err(error) = after_exit(stop(), wait, || panic!("Removed a live workspace")) else {
            panic!("Ignored a failed stop");
        };
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(error.source().is_some());
    }

    let mut cleaned = false;
    let result = after_exit(stop(), Ok(true), || {
        cleaned = true;
        Ok(())
    });
    assert!(cleaned);
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::BrokenPipe));
}

#[test]
fn nested_cleanup_keeps_the_primary_error_and_both_failures() -> io::Result<()> {
    let primary = io::Error::from_raw_os_error(5);
    let kind = primary.kind();
    let cleanup = finish(
        Err(io::Error::other("helper")),
        Err(io::Error::other("watchdog")),
    );
    let Err(error) = finish(Err::<(), _>(primary), cleanup) else {
        panic!("Lost the primary failure");
    };
    assert_eq!(error.kind(), kind);
    let cause = error
        .source()
        .and_then(|e| e.downcast_ref::<io::Error>())
        .ok_or(io::ErrorKind::InvalidData)?;
    assert_eq!(cause.raw_os_error(), Some(5));
    let message = error.to_string();
    assert!(message.contains("helper") && message.contains("watchdog"));
    Ok(())
}
