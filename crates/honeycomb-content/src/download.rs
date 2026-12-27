use honeycomb_core::{ENDPOINTS_FILE, worker};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned, pki_types::ServerName};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

const MAX_HEADER: usize = 16 * 1024;

fn header(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut reader = reader.take(MAX_HEADER as u64);
    let mut buf = Vec::new();
    while reader.limit() > 0 {
        if reader.read_until(b'\n', &mut buf)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if !buf.ends_with(b"\r\n") {
            return Err(invalid());
        }
        if buf.ends_with(b"\r\n\r\n") {
            return Ok(buf);
        }
    }
    Err(invalid())
}

// CONNECT has no body. A download must declare exactly the manifest length.
fn check_response(reader: &mut impl BufRead, mut length: Option<u64>) -> io::Result<()> {
    let raw = header(reader)?;
    if !raw.starts_with(b"HTTP/") {
        return Err(invalid());
    }
    let mut fields = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut fields);
    if response.parse(&raw) != Ok(httparse::Status::Complete(raw.len()))
        || response.code != Some(200)
        || (length.is_none() && response.version != Some(1))
    {
        return Err(invalid());
    }
    for field in response.headers {
        if field.name.eq_ignore_ascii_case("Content-Length") {
            let expected = length.take().ok_or_else(invalid)?;
            if field.value != expected.to_string().as_bytes() {
                return Err(invalid());
            }
        }
        if ["Transfer-Encoding", "Content-Encoding", "Content-Range"]
            .iter()
            .any(|name| field.name.eq_ignore_ascii_case(name))
        {
            return Err(invalid());
        }
    }
    if length.is_some() {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn roots(trust: &str, input: &Path) -> io::Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    match trust {
        worker::PUBLIC => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
        worker::PRIVATE => {
            let der = fs::read(input.join(worker::ROOT_CERT))?;
            roots.add(der.into()).map_err(io::Error::other)?;
        }
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    }
    Ok(roots)
}

pub(super) fn fetch(
    host: &str,
    port: &str,
    path: &str,
    length: u64,
    roots: RootCertStore,
    output: &Path,
) -> io::Result<()> {
    let addr: SocketAddr = fs::read_to_string(ENDPOINTS_FILE)?
        .trim()
        .parse()
        .map_err(io::Error::other)?;
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return Err(invalid());
    }
    let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(io::Error::other)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let client = ClientConnection::new(Arc::new(config), name).map_err(io::Error::other)?;
    let timeout = Duration::from_secs(15);
    let mut socket = TcpStream::connect_timeout(&addr, timeout)?;
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    write!(
        socket,
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n"
    )?;
    let mut proxy = BufReader::new(&socket);
    check_response(&mut proxy, None)?;
    if !proxy.buffer().is_empty() {
        return Err(invalid());
    }
    let mut tls = StreamOwned::new(client, socket);
    write!(
        tls,
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n"
    )?;
    tls.flush()?;
    check_response(&mut tls, Some(length))?;
    save_payload(tls, &output.join(worker::PAYLOAD), length)
}

fn save_payload(input: impl Read, path: &Path, length: u64) -> io::Result<()> {
    crate::output::write_new(path, |mut file| {
        if io::copy(&mut input.take(length), &mut file)? != length {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    })
}

#[cfg(test)]
#[path = "../tests/unit/download.rs"]
mod tests;
