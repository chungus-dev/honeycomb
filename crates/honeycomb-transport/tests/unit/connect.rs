use super::*;

#[test]
fn validate_authority_and_framing() {
    let target = "service.test:443";
    let good = "CONNECT service.test:443 HTTP/1.1\r\nHost: SERVICE.test:443\r\n\r\n";
    assert!(allowed(good.as_bytes(), target));
    for malformed in [
        good.replace("443", "8443"),
        good.replace("SERVICE", "different"),
        good.replace("Host:", "Host: service.test:443\r\nHost:"),
        good.replace("Host:", "Content-Length: 1\r\nHost:"),
        good.replace("Host:", "Transfer-Encoding: chunked\r\nHost:"),
        good.replace("service.test", "other@service.test"),
        good.replace("CONNECT", "GET"),
        good.replace("\r\n", "\n"),
        format!("{good}x"),
        format!("\r\n{good}"),
    ] {
        assert!(!allowed(malformed.as_bytes(), target));
    }
}

#[tokio::test]
async fn preserve_early_bytes_and_bound_headers() -> io::Result<()> {
    use tokio::io::AsyncReadExt;
    let mut source =
        &b"CONNECT service.test:443 HTTP/1.1\r\nHost: service.test:443\r\n\r\nhello"[..];
    assert!(allowed(&header(&mut source).await?, "service.test:443"));
    let mut rest = Vec::new();
    source.read_to_end(&mut rest).await?;
    assert_eq!(rest, b"hello");
    let mut malformed = &b"CONNECT service.test:443 HTTP/1.1\nHost: service.test:443\r\n\r\n"[..];
    assert!(
        matches!(header(&mut malformed).await, Err(e) if e.kind() == io::ErrorKind::InvalidData)
    );
    assert_eq!(malformed, b"Host: service.test:443\r\n\r\n");

    let oversized = vec![b'a'; MAX + 1];
    let mut source = oversized.as_slice();
    assert!(matches!(header(&mut source).await, Err(e) if e.kind() == io::ErrorKind::InvalidData));
    assert_eq!(source.len(), 1);
    Ok(())
}

#[test]
fn dynamic_authorities_require_a_canonical_port_and_an_ascii_name() {
    use crate::rules::normalize_authority;
    for target in [
        "site.test",
        "site.test:0443",
        "site.test:+443",
        "site.test:53",
        "site.test:0",
        "site.test:65536",
        "127.0.0.1:443",
        "[::1]:443",
        "a@site.test:443",
        "site.test.:443",
        "site.test:443/path",
        "example..org:443",
        "a.0x1:443",
    ] {
        assert!(normalize_authority(target).is_none(), "{target}");
    }
    let valid = b"CONNECT Site.Test:443 HTTP/1.1\r\nHost: site.test:443\r\n\r\n";
    assert_eq!(
        parse(valid).and_then(normalize_authority).as_deref(),
        Some("site.test:443")
    );
}
