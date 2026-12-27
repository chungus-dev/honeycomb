#![forbid(unsafe_code)]
mod archive;
mod download;
mod output;

use honeycomb_core::worker;
use std::io;
use std::path::Path;

fn main() -> io::Result<()> {
    let output = Path::new("../data");
    let input = Path::new("../input");
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().map_err(|_| io::ErrorKind::InvalidInput))
        .collect::<Result<Vec<_>, _>>()?;
    match args.as_slice() {
        [operation, count, bytes] if operation == worker::UNPACK => archive::unpack(
            &input.join(worker::PACKAGE),
            output,
            count.parse().map_err(io::Error::other)?,
            bytes.parse().map_err(io::Error::other)?,
        ),
        [operation, host, port, path, length, trust] if operation == worker::FETCH => {
            worker::validate_download(host, port, path)?;
            download::fetch(
                host,
                port,
                path,
                length.parse().map_err(io::Error::other)?,
                download::roots(trust, input)?,
                output,
            )
        }
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}
