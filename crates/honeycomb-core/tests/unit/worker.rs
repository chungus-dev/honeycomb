use super::*;

#[test]
fn download_requires_a_canonical_destination_and_one_request_target() -> io::Result<()> {
    let host = "origin.test";
    validate_download(host, "443", "/build/a%20b.zip?rev=1")?;
    for (name, port, path) in [
        ("127.0.0.1", "443", "/"),
        ("user@origin.test", "443", "/"),
        (host, "0", "/"),
        (host, "0443", "/"),
        (host, "+443", "/"),
        (host, "65536", "/"),
        (host, "443", "https://other.test/"),
        (host, "443", "/a b"),
        (host, "443", "/a#b"),
        (host, "443", "/a\\b"),
        (host, "443", "/a\r\nX: b"),
    ] {
        let result = validate_download(name, port, path);
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidInput));
    }
    Ok(())
}
