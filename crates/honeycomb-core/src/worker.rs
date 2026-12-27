use std::io;

pub const UNPACK: &str = "unpack";
pub const FETCH: &str = "fetch";
pub const PUBLIC: &str = "public";
pub const PRIVATE: &str = "private";

pub const PACKAGE: &str = "package";
pub const ROOT_CERT: &str = "root.der";
pub const PAYLOAD: &str = "payload";

/// # Errors
/// Rejects invalid CONNECT destinations and malformed HTTP request targets.
pub fn validate_download(host: &str, port: &str, path: &str) -> io::Result<()> {
    if !crate::valid_connect_host(host)
        || port.starts_with(['+', '0'])
        || port.parse::<u16>().is_err()
        || !path.starts_with('/')
        || !path.bytes().all(|b| b.is_ascii_graphic())
        || path.contains(['#', '\\'])
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/worker.rs"]
mod tests;
