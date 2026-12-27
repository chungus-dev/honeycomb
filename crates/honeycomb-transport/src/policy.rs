use std::io;
use std::net::SocketAddr;

use honeycomb_core::{Protocol, Route};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::UdpSocket;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::time::timeout;

use super::{
    NetworkLimits,
    budget::Budget,
    connect, datagram,
    egress::Egress,
    network::Network,
    rules,
    wire::{self, DENIED, FAILED, HANDSHAKE, OPEN},
};

pub struct Policy {
    routes: Vec<Route>,
    paths: Vec<Egress>,
    network: Network,
}

enum Channel {
    Tcp,
    Connect(String),
    Udp(UdpSocket),
}

pub struct Slot {
    target: SocketAddr,
    channel: Channel,
    path: Egress,
    network: Network,
}

impl Slot {
    /// Serve one channel. Its peer cannot choose the network destination.
    ///
    /// # Errors
    /// Fails on protocol, quota, timeout, network or pipe errors.
    pub async fn serve(self, mut pipe: NamedPipeServer) -> io::Result<()> {
        let Slot {
            target,
            channel,
            network,
            path,
        } = self;
        let authority = match channel {
            Channel::Udp(socket) => {
                return datagram::relay(pipe, socket, Some((target, &network))).await;
            }
            Channel::Tcp => None,
            Channel::Connect(name) => Some(name),
        };
        let mut request = vec![0; connect::MAX];
        loop {
            let n = wire::receive(&mut pipe, &mut request).await?;
            network.budget.charge(n, true)?;
            let valid = match &authority {
                None if n == 0 => true,
                None => return Err(io::ErrorKind::InvalidData.into()),
                Some(name) => connect::allowed(&request[..n], name),
            };
            if !valid {
                timeout(wire::STALL, pipe.write_u8(DENIED)).await??;
                continue;
            }
            let Some(stream) = open(&network, path, target).await? else {
                timeout(wire::STALL, pipe.write_u8(FAILED)).await??;
                continue;
            };
            stream.set_nodelay(true)?;
            timeout(wire::STALL, pipe.write_u8(OPEN)).await??;
            wire::tunnel(&mut pipe, BufReader::new(stream), Some(&network), false).await?;
        }
    }
}

async fn open(
    network: &Network,
    path: Egress,
    target: SocketAddr,
) -> io::Result<Option<tokio::net::TcpStream>> {
    if !network.online() {
        return Ok(None);
    }
    let Some(socket) = network.socket(path.tcp(target.ip()))? else {
        return Ok(None);
    };
    let connect = timeout(HANDSHAKE, socket.connect(target));
    let Some(Ok(Ok(stream))) = network.while_online(connect).await else {
        return Ok(None);
    };
    Ok(network.socket(path.verify(target.ip()))?.map(|()| stream))
}

impl Policy {
    /// # Errors
    /// Requires valid limits and reachable, distinct routes.
    pub fn with_limits(routes: &[Route], limits: NetworkLimits) -> io::Result<Self> {
        Self::prepare(routes, limits, false)
    }

    /// Pace one HTTPS worker without weakening the rate limits of other sessions.
    ///
    /// # Errors
    /// Requires one valid CONNECT slot and a reachable route.
    pub fn download(route: &Route, limits: NetworkLimits) -> io::Result<Self> {
        if route.slots != 1 || !matches!(route.protocol, Protocol::Connect(_)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::prepare(std::slice::from_ref(route), limits, true)
    }

    fn prepare(routes: &[Route], limits: NetworkLimits, pace: bool) -> io::Result<Self> {
        limits.validate()?;
        rules::validate(routes)?;
        Ok(Self {
            routes: routes.to_vec(),
            network: Network::with_budget(Budget::new(limits, pace)),
            paths: routes
                .iter()
                .map(|r| Egress::resolve(r.target.ip()))
                .collect::<io::Result<_>>()?,
        })
    }

    /// # Errors
    /// Fails if a destination changes interface, source address or gateway.
    pub fn check_routes(&self) -> io::Result<()> {
        self.route_checks().collect()
    }

    /// Pause forwarding until all original routes are available again.
    ///
    /// # Errors
    /// Fails if a route check reports an error other than lost connectivity.
    pub fn refresh_routes(&self) -> io::Result<()> {
        self.network.refresh(self.route_checks())
    }

    fn route_checks(&self) -> impl Iterator<Item = io::Result<()>> {
        self.routes
            .iter()
            .zip(&self.paths)
            .map(|(route, path)| path.verify(route.target.ip()))
    }

    #[must_use]
    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    /// True while the broker permits forwarding. This is not a reachability probe.
    #[must_use]
    pub fn connectivity(&self) -> tokio::sync::watch::Receiver<bool> {
        self.network.subscribe()
    }

    /// Prepare all UDP sockets before allowing the client to run.
    ///
    /// # Errors
    /// Fails on routing, bind or connect errors.
    pub async fn channels(&self) -> io::Result<Vec<Slot>> {
        self.check_routes()?;

        let mut channels = Vec::new();
        for (route, &path) in self.routes.iter().zip(&self.paths) {
            let target = route.target;
            for _ in 0..route.slots {
                let channel = match &route.protocol {
                    Protocol::Tcp => Channel::Tcp,
                    Protocol::Connect(name) => Channel::Connect(name.clone()),
                    Protocol::Udp => {
                        let socket = path.udp(target).await?;
                        Channel::Udp(socket)
                    }
                };
                channels.push(Slot {
                    path,
                    target,
                    channel,
                    network: self.network.clone(),
                });
            }
        }
        Ok(channels)
    }
}
