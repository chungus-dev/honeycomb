use std::sync::Arc;

use super::*;

#[test]
fn closing_the_channel_cannot_hide_an_expired_deadline() -> io::Result<()> {
    for queued in [false, true] {
        let (tx, rx) = mpsc::sync_channel(1);
        let deadline = Instant::now();
        if queued {
            tx.send(deadline).map_err(io::Error::other)?;
        }
        drop(tx);
        assert!(matches!(monitor(&rx, deadline), Err(e) if e.kind() == io::ErrorKind::TimedOut));
    }
    Ok(())
}

#[test]
fn watchdog_releases_both_jobs_on_shutdown_and_expiry() -> io::Result<()> {
    let jobs = Arc::new(());
    let start = |deadline| Watchdog::spawn((jobs.clone(), jobs.clone()), deadline, || {});
    let active = start(Instant::now() + GRACE)?;
    active.verified()?;
    assert_eq!(Arc::strong_count(&jobs), 3);
    active.finish()?;
    assert_eq!(Arc::strong_count(&jobs), 1);

    let expired = start(Instant::now())?;
    assert!(matches!(expired.finish(), Err(e) if e.kind() == io::ErrorKind::TimedOut));
    assert_eq!(Arc::strong_count(&jobs), 1);
    Ok(())
}
