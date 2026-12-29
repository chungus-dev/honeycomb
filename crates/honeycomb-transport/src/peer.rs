use honeycomb_transport::bootstrap::{self, Listener};
use std::os::windows::io::RawHandle;
use std::sync::Arc;
use std::{fs, io};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::net::{TcpListener, UdpSocket};
use tokio::task::JoinSet;
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};

pub(super) async fn run() -> io::Result<()> {
    let path = std::env::current_exe()?.with_file_name(bootstrap::FILE_NAME);
    let (control, listeners) = bootstrap::read(fs::File::open(path)?)?;
    let mut control = take_pipe(control)?;
    let mut tasks = JoinSet::new();
    let mut ports = Vec::with_capacity(listeners.len());
    for listener in listeners {
        let addr = match listener {
            Listener::Udp { ip, pipe } => {
                let socket = UdpSocket::bind((ip, 0)).await?;
                let addr = socket.local_addr()?;
                tasks.spawn(honeycomb_transport::udp(socket, take_pipe(pipe)?));
                addr
            }
            Listener::Proxy { pipes } => {
                let socket = tokio::net::TcpSocket::new_v4()?;
                socket.bind((std::net::Ipv4Addr::LOCALHOST, 0).into())?;
                let backlog = u32::try_from(pipes.len()).map_err(|_| io::ErrorKind::InvalidData)?;
                let listener = Arc::new(socket.listen(backlog)?);
                for pipe in pipes {
                    tasks.spawn(honeycomb_transport::proxy_tcp(
                        listener.clone(),
                        take_pipe(pipe)?,
                    ));
                }
                listener.local_addr()?
            }
            Listener::Tcp { ip, proxy, pipes } => {
                let listener = Arc::new(TcpListener::bind((ip, 0)).await?);
                for pipe in pipes {
                    tasks.spawn(honeycomb_transport::tcp(
                        listener.clone(),
                        take_pipe(pipe)?,
                        proxy,
                    ));
                }
                listener.local_addr()?
            }
        };
        ports.push(addr.port());
    }
    control.write_all(&bootstrap::encode_ports(&ports)?).await?;
    tokio::select! {
        signal = control.read_u8() => { signal?; }
        ended = tasks.join_next() => {
            ended.ok_or(io::ErrorKind::UnexpectedEof)?.map_err(io::Error::other)??;
        }
    }
    Err(io::Error::other("Local transport stopped"))
}

fn take_pipe(value: usize) -> io::Result<NamedPipeClient> {
    let handle = value as RawHandle;
    // SAFETY: Invalid handles fail the type check. The trusted launcher exclusively
    // transfers these fresh overlapped pipe ends before resume, once per record.
    unsafe {
        if GetFileType(handle) != FILE_TYPE_PIPE {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        NamedPipeClient::from_raw_handle(handle)
    }
}
