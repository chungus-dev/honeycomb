use super::*;

#[tokio::test(start_paused = true)]
async fn channels_share_one_budget() -> io::Result<()> {
    let rates = NetworkLimits {
        opens_per_second: 1,
        frames_per_second: 2,
        bytes_per_second: 65_536,
    };
    let budget = Budget::new(rates, false);
    let other = budget.clone();
    budget.charge(0, true)?;
    let err = other
        .charge(1, true)
        .err()
        .ok_or(io::ErrorKind::InvalidData)?;
    assert!(err.downcast::<RateLimitExceeded>().is_ok());
    other.stream(100).await?;
    assert!(budget.charge(0, false).is_err());
    tokio::time::advance(Duration::from_millis(500)).await;
    budget.charge(0, false)?;
    assert!(budget.charge(0, true).is_err());
    tokio::time::advance(Duration::from_millis(500)).await;
    budget.charge(0, true)
}

#[tokio::test(start_paused = true)]
async fn downloads_wait_for_credit_without_blocking_the_runtime() -> io::Result<()> {
    let rates = NetworkLimits {
        bytes_per_second: 65_536,
        ..NetworkLimits::default()
    };
    let budget = Budget::new(rates, true);
    for _ in 0..4 {
        budget.stream(16_384).await?;
    }
    let start = Instant::now();
    budget.stream(16_384).await?;
    assert_eq!(start.elapsed(), Duration::from_millis(250));
    let hard = Budget::new(rates, false);
    hard.charge(65_535, false)?;
    assert!(hard.stream(2).await.is_err());
    Ok(())
}

#[test]
fn validate_rates_and_bound_refill() -> io::Result<()> {
    let rates = NetworkLimits::default();
    for invalid in [
        NetworkLimits {
            opens_per_second: 0,
            ..rates
        },
        NetworkLimits {
            frames_per_second: 0,
            ..rates
        },
        NetworkLimits {
            bytes_per_second: 65_535,
            ..rates
        },
    ] {
        assert!(invalid.validate().is_err());
    }
    let mut b = Bucket::new(u32::MAX);
    let t = b.last;
    b.debit(1);
    assert!(b.delay(1, t + Duration::from_secs(60)).is_zero());
    assert_eq!(b.credit, b.capacity * Bucket::SCALE);
    let mut b = Bucket::new(10);
    let t = b.last;
    b.debit(10);
    assert_eq!(
        b.delay(1, t + Duration::from_millis(99)),
        Duration::from_millis(1)
    );
    assert!(b.delay(1, t + Duration::from_millis(100)).is_zero());
    b.debit(1);
    assert_eq!(b.delay(1, t), Duration::from_millis(100));
    rates.validate()
}
