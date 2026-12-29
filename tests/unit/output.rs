use super::*;

#[test]
fn files_share_one_byte_limit_and_keep_request_order() -> io::Result<()> {
    let names = [Path::new("settings/video"), Path::new("keys")];
    let open = |path: &Path| {
        let bytes: &[u8] = if path == names[0] { b"high" } else { b"abc" };
        Ok((bytes, bytes.len() as u64))
    };
    assert_eq!(
        collect(&names, 7, open)?,
        [b"high".to_vec(), b"abc".to_vec()]
    );
    assert!(matches!(collect(&names, 6, open), Err(e) if e.kind() == io::ErrorKind::FileTooLarge));
    Ok(())
}

#[test]
fn inconsistent_sizes_reject_the_batch() {
    let file = Path::new("settings");
    for size in [2, 4, u64::MAX] {
        assert!(collect(&[file], 4, |_| Ok((&b"abc"[..], size))).is_err());
    }
}

#[test]
fn rules_require_distinct_roots_and_exact_extensions() -> io::Result<()> {
    let images = OutputRule::directory("images", &["png"]).on_failure();
    assert!(images.diagnostics);
    assert!(images.matches(Path::new("images/настройки.PnG")));
    assert!(!images.matches(Path::new("images/shot.png.exe")));
    let exact = OutputRule::file("video/preferences");
    assert!(!exact.diagnostics);
    let validate = |rules: &[OutputRule<'_>]| {
        OutputPolicy {
            rules,
            max_files: 4,
            max_file_bytes: 4096,
            max_total_bytes: 8192,
            max_depth: 1,
        }
        .validate()
    };
    validate(&[images, exact])?;
    let deep = format!("{}log", "a/".repeat(crate::local_path::MAX_DEPTH));
    validate(&[OutputRule::file(&deep)])?;
    assert!(validate(&[images, OutputRule::directory(&deep, &["log"])]).is_err());
    for rule in [
        OutputRule::file("../image"),
        OutputRule::file("data:hidden"),
        OutputRule::file("images/x"),
        OutputRule::file(r"images\x"),
        OutputRule::directory("logs", &[]),
        OutputRule::directory("logs", &["*"]),
        OutputRule::directory("logs", &[".log"]),
        images,
    ] {
        assert!(validate(&[images, rule]).is_err());
    }
    Ok(())
}

#[test]
fn streaming_rejects_short_reads_growth_and_cancellation() -> io::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let cancel = AtomicBool::new(false);
    let deadline = Deadline {
        end: Instant::now() + Duration::from_secs(5),
        cancel: &cancel,
    };
    let copy = |reader: &mut dyn Read| io::copy(reader, &mut io::sink()).map(drop);
    deadline.stream(&mut &b"abc"[..], 3, copy)?;
    assert!(deadline.stream(&mut &b"abc"[..], 4, copy).is_err());
    assert!(deadline.stream(&mut &b"abc"[..], 2, copy).is_err());
    assert!(deadline.stream(&mut &b"abc"[..], 3, |_| Ok(())).is_err());
    let cancelled = deadline.stream(&mut io::repeat(0), 1024 * 1024, |reader| {
        let n = reader.read(&mut vec![0; 128 * 1024])?;
        assert_eq!(n, 64 * 1024);
        cancel.store(true, Ordering::Relaxed);
        copy(reader)
    });
    assert!(cancelled.is_err());
    Ok(())
}
