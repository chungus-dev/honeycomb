use std::pin::pin;
use std::task::{Context, Waker};
use std::time::Duration;

use super::*;

const SITE: &str = "example.org:443";
const OTHER: &str = "cdn.example.org:443";

fn poll_pending<F: Future>(mut future: std::pin::Pin<&mut F>) {
    assert!(
        future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
}

#[tokio::test(start_paused = true)]
async fn identical_requests_share_one_deadline_but_use_separate_slots() -> io::Result<()> {
    let policy = ConnectProxyPolicy {
        max_pending: 2,
        decision_timeout: Duration::from_secs(5),
        ..Default::default()
    };
    let (mut proxy, control) = pair(policy)?;
    let start = Instant::now();
    let mut first = pin!(control.authorize(SITE));
    poll_pending(first.as_mut());
    let request = proxy
        .next_request()
        .await
        .ok_or(io::ErrorKind::BrokenPipe)?;
    assert_eq!(request.authority(), SITE);
    tokio::time::advance(Duration::from_secs(4)).await;
    let mut late = pin!(control.authorize(SITE));
    poll_pending(late.as_mut());
    poll_pending(pin!(proxy.next_request()));
    assert!(control.authorize(OTHER).await.is_none());
    assert_eq!(start.elapsed(), Duration::from_secs(4));
    assert!(first.await.is_none());
    assert!(late.await.is_none());
    assert_eq!(start.elapsed(), policy.decision_timeout);
    assert!(request.deny().is_err());
    poll_pending(pin!(proxy.next_request()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancelled_waiters_cannot_fill_the_queue_or_reuse_a_decision() -> io::Result<()> {
    let (mut proxy, control) = pair(ConnectProxyPolicy {
        max_pending: 1,
        ..Default::default()
    })?;
    for _ in 0..32 {
        poll_pending(pin!(control.authorize(OTHER)));
    }
    assert!(control.authorize(OTHER).await.is_none());
    poll_pending(pin!(proxy.next_request()));
    let old = {
        let mut first = pin!(control.authorize(SITE));
        poll_pending(first.as_mut());
        proxy
            .next_request()
            .await
            .ok_or(io::ErrorKind::BrokenPipe)?
    };
    let mut current = pin!(control.authorize(SITE));
    poll_pending(current.as_mut());
    let fresh = proxy
        .next_request()
        .await
        .ok_or(io::ErrorKind::BrokenPipe)?;
    assert_eq!(old.authority(), SITE);
    assert!(old.deny().is_err());
    poll_pending(current.as_mut());
    drop(fresh);
    assert!(current.await.is_none());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn invalid_decisions_fail_closed_and_revocation_cancels_pending_groups() -> io::Result<()> {
    let (mut proxy, control) = pair(ConnectProxyPolicy::default())?;
    for target in [
        SocketAddr::from(([127, 0, 0, 1], 443)),
        SocketAddr::from(([192, 0, 2, 1], 80)),
    ] {
        let mut pending = pin!(control.authorize(SITE));
        poll_pending(pending.as_mut());
        let request = proxy
            .next_request()
            .await
            .ok_or(io::ErrorKind::BrokenPipe)?;
        assert_eq!(
            request.allow(target).err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidInput)
        );
        assert!(pending.await.is_none());
    }
    let mut first = pin!(control.authorize(SITE));
    let mut second = pin!(control.authorize(OTHER));
    poll_pending(first.as_mut());
    poll_pending(second.as_mut());
    let request = proxy
        .next_request()
        .await
        .ok_or(io::ErrorKind::BrokenPipe)?;
    assert!(proxy.revoke("EXAMPLE.ORG:443")?);
    assert!(!proxy.revoke(SITE)?);
    assert!(request.deny().is_err());
    assert!(first.await.is_none());
    poll_pending(second.as_mut());
    proxy.revoke_all()?;
    assert!(second.await.is_none());
    poll_pending(pin!(proxy.next_request()));
    Ok(())
}

#[tokio::test]
async fn closing_either_end_wakes_the_other() -> io::Result<()> {
    let (mut proxy, control) = pair(ConnectProxyPolicy::default())?;
    let task = tokio::spawn(async move { proxy.next_request().await });
    tokio::task::yield_now().await;
    control.close();
    control.close();
    assert!(
        tokio::time::timeout(Duration::from_secs(3), task)
            .await?
            .map_err(io::Error::other)?
            .is_none()
    );
    let (proxy, control) = pair(ConnectProxyPolicy::default())?;
    let mut waiting = pin!(control.authorize(SITE));
    poll_pending(waiting.as_mut());
    drop(proxy);
    assert!(waiting.await.is_none());
    assert!(control.authorize(SITE).await.is_none());
    Ok(())
}

#[cfg(not(windows))]
#[tokio::test(start_paused = true)]
async fn persistent_grants_are_pinned_and_revocation_never_reopens_a_tunnel() -> io::Result<()> {
    let (mut proxy, control) = pair(ConnectProxyPolicy {
        max_grants: 1,
        ..Default::default()
    })?;
    let target = SocketAddr::from(([192, 0, 2, 1], 443));
    let other = SocketAddr::from(([192, 0, 2, 2], 443));
    let mut a = pin!(control.authorize(SITE));
    let mut b = pin!(control.authorize(SITE));
    poll_pending(a.as_mut());
    poll_pending(b.as_mut());
    proxy
        .next_request()
        .await
        .ok_or(io::ErrorKind::BrokenPipe)?
        .allow(target)?;
    let a = a.await.ok_or(io::ErrorKind::PermissionDenied)?;
    let b = b.await.ok_or(io::ErrorKind::PermissionDenied)?;
    assert_eq!(a.target(), target);
    assert_eq!(b.target(), target);
    proxy.grant("Example.Org:443", target)?;
    assert_eq!(
        proxy.grant(SITE, other).err().map(|e| e.kind()),
        Some(io::ErrorKind::AlreadyExists)
    );
    assert_eq!(
        proxy.grant(OTHER, other).err().map(|e| e.kind()),
        Some(io::ErrorKind::WouldBlock)
    );
    let c = control
        .authorize(SITE)
        .await
        .ok_or(io::ErrorKind::PermissionDenied)?;
    poll_pending(pin!(a.revoked()));
    assert!(proxy.revoke(SITE)?);
    proxy.grant(SITE, other)?;
    tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(a.revoked(), b.revoked(), c.revoked());
    })
    .await?;
    let d = control
        .authorize(SITE)
        .await
        .ok_or(io::ErrorKind::PermissionDenied)?;
    assert_eq!(d.target(), other);
    poll_pending(pin!(d.revoked()));
    drop(proxy);
    tokio::time::timeout(Duration::from_secs(1), d.revoked()).await?;
    Ok(())
}

#[cfg(not(windows))]
#[tokio::test(start_paused = true)]
async fn a_delayed_allow_cannot_approve_a_replacement_or_survive_revoke() -> io::Result<()> {
    let (mut proxy, control) = pair(ConnectProxyPolicy::default())?;
    let target = SocketAddr::from(([192, 0, 2, 1], 443));
    let mut first = pin!(control.authorize(SITE));
    poll_pending(first.as_mut());
    let stale = proxy
        .next_request()
        .await
        .ok_or(io::ErrorKind::BrokenPipe)?;
    tokio::time::advance(ConnectProxyPolicy::default().decision_timeout).await;
    let mut new = pin!(control.authorize(SITE));
    poll_pending(new.as_mut());
    assert!(stale.allow(target).is_err());
    assert!(first.await.is_none());
    poll_pending(new.as_mut());
    let duplicate = proxy
        .next_request()
        .await
        .ok_or(io::ErrorKind::BrokenPipe)?;
    proxy.grant(SITE, target)?;
    assert!(duplicate.allow(target).is_err());
    proxy.revoke_all()?;
    assert!(new.await.is_none());
    Ok(())
}
