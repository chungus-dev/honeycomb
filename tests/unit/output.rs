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
