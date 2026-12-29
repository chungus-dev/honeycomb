use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

pub(super) const MAX: usize = 8192;

// Leave any buffered tunnel bytes for the first relay frame.
pub(super) async fn header(input: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Vec<u8>> {
    let mut input = input.take(MAX as u64);
    let mut bytes = Vec::new();
    while input.limit() > 0 {
        if input.read_until(b'\n', &mut bytes).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if !bytes.ends_with(b"\r\n") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if bytes.ends_with(b"\r\n\r\n") {
            return Ok(bytes);
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

pub(super) fn allowed(data: &[u8], authority: &str) -> bool {
    parse(data).is_some_and(|target| target.eq_ignore_ascii_case(authority))
}

pub(super) fn parse(data: &[u8]) -> Option<&str> {
    if !data.starts_with(b"CONNECT ")
        || !data.ends_with(b"\r\n\r\n")
        || data.len() > MAX
        || data
            .split_inclusive(|&b| b == b'\n')
            .any(|line| !line.ends_with(b"\r\n"))
    {
        return None;
    }
    let mut fields = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut fields);
    if !matches!(req.parse(data), Ok(httparse::Status::Complete(n)) if n == data.len())
        || req.method != Some("CONNECT")
        || req.version != Some(1)
    {
        return None;
    }
    let authority = req.path?;
    let mut host = false;
    for field in req.headers.iter() {
        if field.name.eq_ignore_ascii_case("Host") {
            if host || !field.value.eq_ignore_ascii_case(authority.as_bytes()) {
                return None;
            }
            host = true;
        } else if ["Transfer-Encoding", "Content-Length", "Upgrade", "Expect"]
            .iter()
            .any(|key| field.name.eq_ignore_ascii_case(key))
        {
            return None;
        }
    }
    host.then_some(authority)
}

#[cfg(test)]
#[path = "../tests/unit/connect.rs"]
mod tests;
