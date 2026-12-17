//! TURN for browsers on the same Belka router. Relays only talk to other
//! allocations on this router; a Belka account does not grant LAN access.
use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::net::UdpSocket;
use turn::{
    Error,
    auth::{AuthHandler, generate_auth_key},
    relay::{RelayAddressGenerator, relay_range::RelayAddressGeneratorRanges},
    server::{
        Server,
        config::{ConnConfig, ServerConfig},
    },
};
use webrtc_util::{Conn, vnet::net::Net};

const REALM: &str = "belka";
const PORTS: std::ops::RangeInclusive<u16> = 49160..=49223;

pub async fn start() -> (Option<Server>, Vec<SocketAddr>, bool) {
    let mut sockets = Vec::new();
    let mut addresses = Vec::new();
    let allocations = Arc::new(Mutex::new(HashSet::new()));
    let bind = std::env::var("BELKA_TURN_BIND").unwrap_or_default();
    let mut bind: Vec<SocketAddr> = bind
        .split_whitespace()
        .filter_map(|raw| raw.parse().ok())
        .collect();
    let tls_source = std::env::var("BELKA_TURN_TLS_SOURCE")
        .ok()
        .and_then(|value| value.parse::<Ipv4Addr>().ok())
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified());
    let tls_address = tls_source.map(|_| SocketAddr::from((Ipv4Addr::LOCALHOST, 13478)));
    if let Some(addr) = tls_address {
        bind.push(addr);
    }
    for addr in bind {
        if addr.ip().is_unspecified() || sockets.iter().any(|(bound, _)| *bound == addr) {
            continue;
        }
        match UdpSocket::bind(addr).await {
            Ok(socket) => sockets.push((addr, socket)),
            Err(error) => eprintln!("Belka TURN: {addr}: {error}"),
        }
    }
    if sockets.is_empty() {
        return (None, addresses, false);
    }
    // Firefox requests an IPv4 allocation even when its TURN connection
    // itself uses IPv6. Both allocations are local, so their IPv4 address
    // doesn't need to be reachable from the clients.
    let ipv4 = sockets
        .iter()
        .map(|(addr, _)| addr.ip())
        .find(|ip| ip.is_ipv4() && !ip.is_loopback())
        .or(tls_source.map(IpAddr::V4))
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let tls_available = sockets.iter().any(|(addr, _)| Some(*addr) == tls_address);
    let listeners = sockets
        .into_iter()
        .map(|(addr, socket)| {
            if Some(addr) != tls_address {
                addresses.push(addr);
            }
            ConnConfig {
                conn: Arc::new(socket),
                relay_addr_generator: Box::new(SafeRelay {
                    ipv4: generator(ipv4),
                    ipv6: addr.is_ipv6().then(|| generator(addr.ip())),
                    allocations: allocations.clone(),
                }),
            }
        })
        .collect();
    match Server::new(ServerConfig {
        conn_configs: listeners,
        realm: REALM.to_owned(),
        auth_handler: Arc::new(Credentials),
        channel_bind_timeout: Duration::ZERO,
        alloc_close_notify: None,
    })
    .await
    {
        Ok(server) => {
            eprintln!(
                "Belka TURN: UDP {addresses:?}, TLS {}",
                if tls_available { "enabled" } else { "disabled" }
            );
            (Some(server), addresses, tls_available)
        }
        Err(error) => {
            eprintln!("Belka TURN: {error}");
            (None, Vec::new(), false)
        }
    }
}

fn password(username: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(super::JWT_SECRET.get().unwrap()).unwrap();
    mac.update(b"belka-turn:");
    mac.update(username.as_bytes());
    data_encoding::BASE64URL_NOPAD.encode(&mac.finalize().into_bytes())
}

pub fn ice_server(addresses: &[SocketAddr], https_host: Option<&str>, user: i64) -> Option<Value> {
    let username = format!("{}:{user}", super::now_ts() + 6 * 3600);
    let mut urls: Vec<_> = addresses
        .iter()
        .map(|addr| format!("turn:{addr}?transport=udp"))
        .collect();
    if let Some(host) = https_host.and_then(|host| host.parse::<axum::http::uri::Authority>().ok())
    {
        let name = host.host();
        let port = host.port_u16().unwrap_or(443);
        // Firefox requires a DNS name for TURN/TLS even with an IP SAN.
        // TURN/TCP works with literal IPv6 and carries the same encrypted
        // WebRTC packets as TURN/UDP.
        if name
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok()
        {
            urls.push(format!("turn:{name}:{port}?transport=tcp"));
        } else if name.contains('.')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        {
            urls.push(format!("turns:{name}:{port}?transport=tcp"));
        }
    }
    if urls.is_empty() {
        return None;
    }
    Some(json!({ "urls": urls, "username": username, "credential": password(&username) }))
}

struct Credentials;
impl AuthHandler for Credentials {
    fn auth_handle(&self, user: &str, realm: &str, _: SocketAddr) -> Result<Vec<u8>, Error> {
        let expiry = user.split_once(':').and_then(|(expiry, id)| {
            id.parse::<i64>().ok()?;
            expiry.parse::<i64>().ok()
        });
        if realm != REALM
            || !expiry
                .is_some_and(|expiry| expiry > super::now_ts() && expiry <= super::now_ts() + 21600)
        {
            return Err(Error::ErrFakeErr);
        }
        Ok(generate_auth_key(user, realm, &password(user)))
    }
}

fn generator(ip: IpAddr) -> RelayAddressGeneratorRanges {
    let address = if ip.is_ipv6() {
        format!("[{ip}]")
    } else {
        ip.to_string()
    };
    RelayAddressGeneratorRanges {
        relay_address: ip,
        address,
        min_port: *PORTS.start(),
        max_port: *PORTS.end(),
        max_retries: 32,
        net: Arc::new(Net::new(None)),
    }
}

struct SafeRelay {
    ipv4: RelayAddressGeneratorRanges,
    ipv6: Option<RelayAddressGeneratorRanges>,
    allocations: Arc<Mutex<HashSet<SocketAddr>>>,
}

#[async_trait]
impl RelayAddressGenerator for SafeRelay {
    fn validate(&self) -> Result<(), Error> {
        self.ipv4.validate()?;
        if let Some(ipv6) = &self.ipv6 {
            ipv6.validate()?;
        }
        Ok(())
    }
    fn supports_family(&self, v4: bool) -> bool {
        v4 || self.ipv6.is_some()
    }
    async fn allocate_conn(
        &self,
        v4: bool,
        port: u16,
    ) -> Result<(Arc<dyn Conn + Send + Sync>, SocketAddr), Error> {
        let generator = if v4 {
            &self.ipv4
        } else {
            self.ipv6
                .as_ref()
                .ok_or(Error::ErrInvalidRequestedFamilyValue)?
        };
        let (conn, addr) = generator.allocate_conn(v4, port).await?;
        self.allocations.lock().unwrap_or_else(|e| e.into_inner()).insert(addr);
        Ok((
            Arc::new(LocalRelay {
                conn,
                addr,
                allocations: self.allocations.clone(),
            }),
            addr,
        ))
    }
}

struct LocalRelay {
    conn: Arc<dyn Conn + Send + Sync>,
    addr: SocketAddr,
    allocations: Arc<Mutex<HashSet<SocketAddr>>>,
}

impl Drop for LocalRelay {
    fn drop(&mut self) {
        self.allocations.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.addr);
    }
}

impl LocalRelay {
    fn check(&self, peer: SocketAddr) -> webrtc_util::Result<()> {
        if peer.ip() == self.addr.ip() && self.allocations.lock().unwrap_or_else(|e| e.into_inner()).contains(&peer) {
            return Ok(());
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "peer is not a Belka allocation",
        )
        .into())
    }
}

#[async_trait]
impl Conn for LocalRelay {
    async fn connect(&self, addr: SocketAddr) -> webrtc_util::Result<()> {
        self.check(addr)?;
        self.conn.connect(addr).await
    }
    async fn recv(&self, buf: &mut [u8]) -> webrtc_util::Result<usize> {
        self.conn.recv(buf).await
    }
    async fn recv_from(&self, buf: &mut [u8]) -> webrtc_util::Result<(usize, SocketAddr)> {
        loop {
            let (len, peer) = self.conn.recv_from(buf).await?;
            if self.check(peer).is_ok() {
                return Ok((len, peer));
            }
        }
    }
    async fn send(&self, buf: &[u8]) -> webrtc_util::Result<usize> {
        self.conn.send(buf).await
    }
    async fn send_to(&self, buf: &[u8], peer: SocketAddr) -> webrtc_util::Result<usize> {
        self.check(peer)?;
        self.conn.send_to(buf, peer).await
    }
    fn local_addr(&self) -> webrtc_util::Result<SocketAddr> {
        self.conn.local_addr()
    }
    fn remote_addr(&self) -> Option<SocketAddr> {
        self.conn.remote_addr()
    }
    async fn close(&self) -> webrtc_util::Result<()> {
        self.conn.close().await
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}
