use super::*;

#[test]
fn response_must_be_one_complete_object() -> io::Result<()> {
    let mut source = &b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndata"[..];
    check_response(&mut source, Some(4))?;
    assert_eq!(source, b"data");
    for response in [
        "302 Found\r\nLocation: https://other.test/",
        "206 Partial Content",
        "200 OK\r\nTransfer-Encoding: chunked",
        "200 OK\r\nContent-Encoding: gzip",
        "200 OK\r\nContent-Range: bytes 0-41/80",
        "200 OK\r\nContent-Length: 42",
    ] {
        let text = format!("HTTP/1.1 {response}\r\nContent-Length: 42\r\n\r\n");
        assert!(check_response(&mut text.as_bytes(), Some(42)).is_err());
    }
    for raw in [
        "HTTP/1.1 200 OK\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 41\r\n\r\n",
        "HTTP/1.1 200 OK\nContent-Length: 42\r\n\r\n",
        "\r\nHTTP/1.1 200 OK\r\nContent-Length: 42\r\n\r\n",
    ] {
        assert!(check_response(&mut raw.as_bytes(), Some(42)).is_err());
    }
    Ok(())
}

#[test]
fn connect_response_is_bounded_and_bodyless() -> io::Result<()> {
    check_response(
        &mut &b"HTTP/1.1 200 Connection Established\r\n\r\n"[..],
        None,
    )?;
    for raw in [
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
        "HTTP/1.1 403 Forbidden\r\n\r\n",
        "HTTP/1.1 200 OK\r\n",
    ] {
        assert!(check_response(&mut raw.as_bytes(), None).is_err());
    }
    let bytes = vec![b'a'; MAX_HEADER + 1];
    let mut source = bytes.as_slice();
    assert!(check_response(&mut source, None).is_err());
    assert_eq!(source.len(), 1);
    Ok(())
}

#[test]
fn missing_or_invalid_private_root_never_uses_public_trust() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    assert!(roots("private", dir.path()).is_err());
    fs::write(dir.path().join("root.der"), b"invalid")?;
    assert!(roots("private", dir.path()).is_err());
    assert!(roots("unknown", dir.path()).is_err());
    assert!(!roots("public", dir.path())?.is_empty());
    Ok(())
}

#[test]
fn incomplete_transfer_removes_only_its_own_output() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("payload");
    let short = save_payload(&b"abc"[..], &path, 4);
    assert!(matches!(short, Err(e) if e.kind() == io::ErrorKind::UnexpectedEof));
    assert!(!path.try_exists()?);

    save_payload(&b"data"[..], &path, 4)?;
    let retry = save_payload(&b"abc"[..], &path, 4);
    assert!(matches!(retry, Err(e) if e.kind() == io::ErrorKind::AlreadyExists));
    assert_eq!(fs::read(path)?, b"data");
    Ok(())
}
