use super::*;

#[test]
fn cancelled_launch_skips_preparation() {
    let launch = Launch::default();
    assert!(launch.cancel_handle().cancel());
    let mut prepared = false;
    let result = launch.start_with(|| {
        prepared = true;
        Ok(|| Ok(()))
    });
    assert!(matches!(result, Err(SandboxError::Cancelled)));
    assert!(!prepared);
}

#[test]
fn cancelled_launch_releases_resources_without_running_the_client() {
    let launch = Launch::default();
    let cancel = launch.cancel_handle();
    let resource = Arc::new(());
    let result = launch.start_with(|| {
        let pending = Arc::clone(&resource);
        assert!(cancel.cancel());
        Ok(move || -> Result<(), SandboxError> {
            drop(pending);
            panic!("cancelled client started");
        })
    });
    assert!(matches!(result, Err(SandboxError::Cancelled)));
    assert_eq!(Arc::strong_count(&resource), 1);
}

#[test]
fn cancellation_is_too_late_once_start_begins() {
    let launch = Launch::default();
    let cancel = launch.cancel_handle();
    let start = || {
        assert!(!cancel.cancel());
        Ok(())
    };
    assert!(launch.start_with(|| Ok(start)).is_ok());
}

#[test]
fn only_one_handle_can_cancel_a_pending_launch() {
    let launch = Launch::default();
    let cancel = launch.cancel_handle();
    let other = cancel.clone();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| cancel.cancel());
        let second = other.cancel();
        assert!(matches!(first.join(), Ok(won) if won != second));
    });
    assert!(!launch.cancel_handle().cancel());
}

#[test]
fn dropping_launch_invalidates_outstanding_handles() {
    let launch = Launch::default();
    let cancel = launch.cancel_handle();
    drop(launch);
    assert!(!cancel.cancel());
}

#[test]
fn start_and_cancellation_have_exactly_one_winner() {
    let launch = Launch::default();
    let cancel = launch.cancel_handle();
    std::thread::scope(|scope| {
        let pending = scope.spawn(move || launch.start_with(|| Ok(|| Ok(()))));
        let cancelled = cancel.cancel();
        assert!(matches!(
            (cancelled, pending.join()),
            (true, Ok(Err(SandboxError::Cancelled))) | (false, Ok(Ok(())))
        ));
    });
}
