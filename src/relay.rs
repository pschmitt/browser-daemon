//! A per-session SOCKS5 relay on 127.0.0.1. The browser always uses it as its
//! proxy; the relay connects directly or through the session's upstream proxy,
//! which can change at any time: open connections are dropped on a change, so
//! the browser reconnects through the new route.
//!
//! What a page in the session can reach is limited: never the machine the
//! browser runs on (loopback, and the daemon's ports on its other addresses),
//! never link-local addresses (cloud metadata), and never the daemons of the mesh
//! by name. Otherwise a page, or an agent
//! that was told to open a link, could read the daemon's dashboard through
//! its own browser and take over every session.
//!
//! The relay has no credentials (Chromium cannot do SOCKS5 authentication), so
//! it only serves the session's own browser: see `peerproc`. Until the browser
//! has been started (`set_owner`), every connection is refused.

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::peerproc::Owner;
use crate::proxies::{Proxy, Upstream};

/// Per address tried: an address that silently drops packets must not stall the rest.
const CONNECT_ATTEMPT: Duration = Duration::from_secs(4);
const HANDSHAKE: Duration = Duration::from_secs(15);
/// Before accepting again after an error that does not go away by itself at once.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);
/// The EC2 metadata service over IPv6 (its IPv4 address is link-local).
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254);

/// Host names of the mesh's daemons (this node's, its peers'): not reachable
/// through a relay.
fn denied_hosts() -> &'static RwLock<HashSet<String>> {
    static HOSTS: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
    HOSTS.get_or_init(Default::default)
}

fn normalize(host: &str) -> String {
    host.trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

pub fn deny_hosts(hosts: impl IntoIterator<Item = String>) {
    let mut set = denied_hosts().write().unwrap();
    set.extend(hosts.into_iter().map(|h| normalize(&h)));
}

/// Denies the host of a daemon's URL.
pub fn deny_url(url: &str) {
    if let Some(host) = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    {
        deny_hosts([host]);
    }
}

/// The ports this daemon listens on.
fn own_ports() -> &'static RwLock<HashSet<u16>> {
    static PORTS: OnceLock<RwLock<HashSet<u16>>> = OnceLock::new();
    PORTS.get_or_init(Default::default)
}

/// Denies ports of this daemon on every address of this machine. Its other ports
/// stay reachable: a site hosted on the node's machine is a site like any other.
pub fn deny_ports(ports: impl IntoIterator<Item = u16>) {
    own_ports().write().unwrap().extend(ports);
}

/// Whether an address is one of this machine's now (they come and go with VPNs and
/// DHCP): only such an address can be bound to.
fn is_own_address(ip: IpAddr) -> bool {
    std::net::UdpSocket::bind((ip.to_canonical(), 0)).is_ok()
}

fn own_daemon(ip: IpAddr, port: u16) -> bool {
    own_ports().read().unwrap().contains(&port) && is_own_address(ip)
}

/// Whether a URL can be a peer: http(s), and not an address of this machine.
pub fn peer_url_ok(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    matches!(u.scheme(), "http" | "https")
        && u.host_str().is_some_and(|h| {
            let h = normalize(h);
            h != "localhost"
                && !h.ends_with(".localhost")
                && !h.parse::<IpAddr>().is_ok_and(ip_denied)
        })
}

/// Loopback, unspecified, link-local and metadata addresses, however they are
/// written (v4-mapped included).
fn ip_denied(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback()
        || ip.is_unspecified()
        || match ip {
            IpAddr::V4(v4) => v4.is_link_local(),
            IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80 || v6 == METADATA_V6,
        }
}

/// Whether the relay may connect to a target by its name, before resolving it.
fn name_denied(name: &str, port: u16) -> bool {
    let n = normalize(name);
    if let Ok(ip) = n.parse::<IpAddr>() {
        return ip_denied(ip) || own_daemon(ip, port);
    }
    n == "localhost" || n.ends_with(".localhost") || denied_hosts().read().unwrap().contains(&n)
}

/// What a relay refuses to connect to.
#[derive(Clone, Copy)]
pub struct Policy {
    enforce: bool,
}

impl Policy {
    pub fn strict() -> Self {
        Self { enforce: true }
    }

    /// For tests, which talk to servers on loopback.
    #[cfg(test)]
    pub(crate) fn permissive() -> Self {
        Self { enforce: false }
    }

    fn denies(&self, target: &Target, port: u16) -> bool {
        self.enforce
            && match target {
                Target::Ip(ip) => ip_denied(*ip) || own_daemon(*ip, port),
                Target::Name(n) => name_denied(n, port),
            }
    }
}

pub struct Relay {
    port: u16,
    owner: Arc<Owner>,
    upstream: watch::Sender<Option<Proxy>>,
    accept: JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

impl Relay {
    pub async fn start(upstream: Option<Proxy>) -> io::Result<Arc<Self>> {
        Self::start_on(0, upstream).await
    }

    /// On a given port (0: any): a browser kept running across a daemon restart
    /// still points at the old one.
    pub async fn start_on(port: u16, upstream: Option<Proxy>) -> io::Result<Arc<Self>> {
        Self::start_with(port, upstream, Policy::strict()).await
    }

    pub(crate) async fn start_with(
        port: u16,
        upstream: Option<Proxy>,
        policy: Policy,
    ) -> io::Result<Arc<Self>> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let port = listener.local_addr()?.port();
        let (tx, rx) = watch::channel(upstream);
        let owner = Arc::new(Owner::default());
        let accept_owner = owner.clone();
        let accept = tokio::spawn(async move {
            loop {
                let (client, peer) = accept(&listener).await;
                let rx = rx.clone();
                let owner = accept_owner.clone();
                tokio::spawn(async move {
                    if policy.enforce && !from_owner(owner, peer, port).await {
                        debug!(peer = %peer, "Relay connection from outside the browser refused");
                        return;
                    }
                    if let Err(e) = serve(client, rx, policy).await {
                        debug!(error = %e, "Relay connection ended");
                    }
                });
            }
        });
        Ok(Arc::new(Self {
            port,
            owner,
            upstream: tx,
            accept,
        }))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The session's browser (pid and start time): only it and its descendants
    /// may use the relay.
    pub fn set_owner(&self, pid: u32, start: u64) {
        self.owner.set(pid, start);
    }

    /// Id of the upstream proxy, `None` for direct connections.
    pub fn current(&self) -> Option<String> {
        self.upstream.borrow().as_ref().map(|p| p.id.clone())
    }

    /// Switch the upstream; every open connection is closed.
    pub fn set(&self, upstream: Option<Proxy>) {
        info!(port = self.port, upstream = ?upstream.as_ref().map(|p| &p.id), "Switching session proxy");
        self.upstream.send_replace(upstream);
    }
}

/// The next connection of a listener. An error is not the end of it: one connection
/// was given up, or the process is out of file descriptors for a moment.
pub(crate) async fn accept(listener: &TcpListener) -> (TcpStream, SocketAddr) {
    accept_from(|| listener.accept()).await
}

async fn accept_from<T, F: std::future::Future<Output = io::Result<T>>>(
    mut next: impl FnMut() -> F,
) -> T {
    loop {
        match next().await {
            Ok(connection) => return connection,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionRefused
                ) => {}
            Err(e) => {
                warn!(error = %e, "Cannot accept a proxy connection; trying again");
                tokio::time::sleep(ACCEPT_RETRY).await;
            }
        }
    }
}

/// Whether the process on the other end of a connection belongs to the browser.
/// Any failure to tell counts as no.
async fn from_owner(owner: Arc<Owner>, peer: SocketAddr, port: u16) -> bool {
    if !peer.ip().is_loopback() {
        return false;
    }
    tokio::task::spawn_blocking(move || {
        owner.allows(std::path::Path::new("/proc"), peer.port(), port)
    })
    .await
    .unwrap_or(false)
}

/// Where the browser wants to go.
enum Target {
    Ip(IpAddr),
    Name(String),
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Ip(IpAddr::V6(ip)) => write!(f, "[{ip}]"),
            Target::Ip(ip) => write!(f, "{ip}"),
            Target::Name(n) => f.write_str(n),
        }
    }
}

async fn serve(
    client: TcpStream,
    rx: watch::Receiver<Option<Proxy>>,
    policy: Policy,
) -> io::Result<()> {
    serve_as(client, rx, policy, &[]).await
}

/// Serves one client; with `logins`, only one that logs in with one of them.
pub(crate) async fn serve_as(
    mut client: TcpStream,
    mut rx: watch::Receiver<Option<Proxy>>,
    policy: Policy,
    logins: &[(String, String)],
) -> io::Result<()> {
    let (target, port) = tokio::time::timeout(HANDSHAKE, socks5_accept(&mut client, logins))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "client handshake"))??;
    if policy.denies(&target, port) {
        // 0x02: not allowed by the ruleset.
        client.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(invalid("destination not allowed"));
    }
    let upstream = rx.borrow_and_update().clone();
    let connected =
        tokio::time::timeout(HANDSHAKE, open(upstream.as_ref(), &target, port, policy)).await;
    let mut remote = match connected {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            // 0x05: connection refused; the browser does not fall back to direct.
            client.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            return Err(e);
        }
        Err(_) => {
            client.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            return Err(io::Error::new(io::ErrorKind::TimedOut, "connect"));
        }
    };
    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    tokio::select! {
        res = tokio::io::copy_bidirectional(&mut client, &mut remote) => res.map(|_| ()),
        // The route changed: drop the connection so the browser opens a new one.
        _ = rx.changed() => Ok(()),
    }
}

/// Serves a SOCKS5 client that names its upstream in the login's user: `route`
/// gives the proxy for it (`Some(None)`: direct), `None` for one that does not
/// exist, which fails the connection. With a `password`, that is what the client
/// logs in with; without, there is no login and the user is empty.
pub(crate) async fn serve_routed<F>(
    mut client: TcpStream,
    policy: Policy,
    password: Option<&str>,
    route: F,
) -> io::Result<()>
where
    F: Fn(&str) -> Option<Option<Proxy>>,
{
    let (target, port, user) =
        tokio::time::timeout(HANDSHAKE, socks5_accept_as(&mut client, &[], password))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "client handshake"))??;
    if policy.denies(&target, port) {
        client.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(invalid("destination not allowed"));
    }
    let Some(upstream) = route(&user) else {
        client.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(invalid(&format!("unknown proxy {user:?}")));
    };
    let connected =
        tokio::time::timeout(HANDSHAKE, open(upstream.as_ref(), &target, port, policy)).await;
    let mut remote = match connected {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            client.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            return Err(e);
        }
        Err(_) => {
            client.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            return Err(io::Error::new(io::ErrorKind::TimedOut, "connect"));
        }
    };
    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    tokio::io::copy_bidirectional(&mut client, &mut remote)
        .await
        .map(|_| ())
}

/// SOCKS5 server side, CONNECT only: no authentication, or with `logins` the
/// username/password method (RFC 1929).
async fn socks5_accept(
    s: &mut TcpStream,
    logins: &[(String, String)],
) -> io::Result<(Target, u16)> {
    let (target, port, _) = socks5_accept_as(s, logins, None).await?;
    Ok((target, port))
}

/// As `socks5_accept`, and with a `password`: any user may log in with it, and
/// is returned (a client names what it wants in the user).
async fn socks5_accept_as(
    s: &mut TcpStream,
    logins: &[(String, String)],
    password: Option<&str>,
) -> io::Result<(Target, u16, String)> {
    let mut head = [0u8; 2];
    s.read_exact(&mut head).await?;
    if head[0] != 5 {
        return Err(invalid("not SOCKS5"));
    }
    let mut methods = vec![0u8; head[1] as usize];
    s.read_exact(&mut methods).await?;
    let open = logins.is_empty() && password.is_none();
    let method = if open { 0 } else { 2 };
    if !methods.contains(&method) {
        s.write_all(&[5, 0xff]).await?;
        return Err(invalid(if open {
            "client wants authentication"
        } else {
            "client does not offer a password login"
        }));
    }
    s.write_all(&[5, method]).await?;
    let mut who = String::new();
    if !open {
        let ver = s.read_u8().await?;
        let mut user = vec![0u8; s.read_u8().await? as usize];
        s.read_exact(&mut user).await?;
        let mut pass = vec![0u8; s.read_u8().await? as usize];
        s.read_exact(&mut pass).await?;
        // Every login is compared, so the time says nothing about which was close.
        let ok = ver == 1
            && match password {
                Some(password) => constant_time_eq(&pass, password.as_bytes()),
                None => logins.iter().fold(false, |any, (u, p)| {
                    any | (constant_time_eq(&user, u.as_bytes())
                        & constant_time_eq(&pass, p.as_bytes()))
                }),
            };
        s.write_all(&[1, if ok { 0 } else { 1 }]).await?;
        if !ok {
            return Err(invalid("wrong credentials"));
        }
        who = String::from_utf8_lossy(&user).into_owned();
    }

    let mut req = [0u8; 4];
    s.read_exact(&mut req).await?;
    if req[1] != 1 {
        // 0x07: command not supported (BIND, UDP ASSOCIATE).
        s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(invalid("only CONNECT is supported"));
    }
    let target = read_addr(s, req[3]).await?;
    let port = s.read_u16().await?;
    Ok((target, port, who))
}

/// Compares without stopping at the first difference.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (x, y) in a.iter().zip(b) {
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

async fn read_addr<R: AsyncReadExt + Unpin>(s: &mut R, atyp: u8) -> io::Result<Target> {
    Ok(match atyp {
        1 => {
            let mut b = [0u8; 4];
            s.read_exact(&mut b).await?;
            Target::Ip(IpAddr::from(b))
        }
        4 => {
            let mut b = [0u8; 16];
            s.read_exact(&mut b).await?;
            Target::Ip(IpAddr::from(b))
        }
        3 => {
            let len = s.read_u8().await? as usize;
            let mut b = vec![0u8; len];
            s.read_exact(&mut b).await?;
            Target::Name(String::from_utf8(b).map_err(|_| invalid("bad host name"))?)
        }
        _ => return Err(invalid("bad address type")),
    })
}

/// Connect to `host:port`, IPv4 addresses first, each attempt bounded.
async fn connect_any(host: &str, port: u16, policy: Option<Policy>) -> io::Result<TcpStream> {
    let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
    // A name that resolves to a forbidden address (DNS rebinding) is refused too.
    if let Some(policy) = policy {
        addrs.retain(|a| !policy.denies(&Target::Ip(a.ip()), port));
    }
    addrs.sort_by_key(SocketAddr::is_ipv6);
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{host}: no addresses"));
    for addr in addrs {
        match tokio::time::timeout(CONNECT_ATTEMPT, TcpStream::connect(addr)).await {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Ok(Err(e)) => last = e,
            Err(_) => last = io::Error::new(io::ErrorKind::TimedOut, format!("{addr}: timed out")),
        }
    }
    Err(last)
}

async fn open(
    upstream: Option<&Proxy>,
    target: &Target,
    port: u16,
    policy: Policy,
) -> io::Result<TcpStream> {
    let Some(proxy) = upstream else {
        return match target {
            Target::Ip(ip) => {
                tokio::time::timeout(CONNECT_ATTEMPT * 2, TcpStream::connect((*ip, port)))
                    .await
                    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect"))?
            }
            Target::Name(n) => connect_any(n, port, Some(policy)).await,
        };
    };
    let up = proxy.upstream();
    let mut s = connect_any(&up.host, up.port, None).await?;
    match up.kind {
        Upstream::Socks5 => socks5_connect(&mut s, target, port, up.auth.as_ref()).await?,
        Upstream::Socks4 => socks4_connect(&mut s, target, port).await?,
        Upstream::Http => http_connect(&mut s, target, port, up.auth.as_ref()).await?,
    }
    Ok(s)
}

/// A connection to `host:port` for a client that asked by name or address (the
/// HTTP proxy front-end): through `upstream`, or direct, unless the policy
/// refuses the destination.
pub(crate) async fn open_host(
    upstream: Option<&Proxy>,
    host: &str,
    port: u16,
    policy: Policy,
) -> io::Result<TcpStream> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let target = match host.parse::<IpAddr>() {
        Ok(ip) => Target::Ip(ip),
        Err(_) if !host.is_empty() && host.len() <= 255 => Target::Name(host.to_string()),
        Err(_) => return Err(invalid("bad host name")),
    };
    if policy.denies(&target, port) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "destination not allowed",
        ));
    }
    tokio::time::timeout(HANDSHAKE, open(upstream, &target, port, policy))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect"))?
}

async fn socks5_connect(
    s: &mut TcpStream,
    target: &Target,
    port: u16,
    auth: Option<&(String, String)>,
) -> io::Result<()> {
    match auth {
        None => s.write_all(&[5, 1, 0]).await?,
        Some(_) => s.write_all(&[5, 2, 0, 2]).await?,
    }
    let mut r = [0u8; 2];
    s.read_exact(&mut r).await?;
    match (r, auth) {
        ([5, 0], _) => {}
        ([5, 2], Some((user, pass))) => {
            // `parse` bounds both at 255 bytes.
            let mut login = vec![1, user.len() as u8];
            login.extend(user.as_bytes());
            login.push(pass.len() as u8);
            login.extend(pass.as_bytes());
            s.write_all(&login).await?;
            let mut ok = [0u8; 2];
            s.read_exact(&mut ok).await?;
            if ok[1] != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "upstream SOCKS5 refused the credentials",
                ));
            }
        }
        _ => return Err(invalid("upstream SOCKS5 wants authentication")),
    }
    let mut req = vec![5, 1, 0];
    match target {
        Target::Ip(IpAddr::V4(ip)) => {
            req.push(1);
            req.extend(ip.octets());
        }
        Target::Ip(IpAddr::V6(ip)) => {
            req.push(4);
            req.extend(ip.octets());
        }
        Target::Name(n) => {
            let len = u8::try_from(n.len()).map_err(|_| invalid("host name too long"))?;
            req.push(3);
            req.push(len);
            req.extend(n.as_bytes());
        }
    }
    req.extend(port.to_be_bytes());
    s.write_all(&req).await?;
    let mut rep = [0u8; 4];
    s.read_exact(&mut rep).await?;
    if rep[1] != 0 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("upstream SOCKS5 refused (code {})", rep[1]),
        ));
    }
    read_addr(s, rep[3]).await?;
    s.read_u16().await?;
    Ok(())
}

async fn socks4_connect(s: &mut TcpStream, target: &Target, port: u16) -> io::Result<()> {
    let mut req = vec![4, 1];
    req.extend(port.to_be_bytes());
    match target {
        Target::Ip(IpAddr::V4(ip)) => {
            req.extend(ip.octets());
            req.push(0);
        }
        Target::Ip(IpAddr::V6(_)) => return Err(invalid("SOCKS4 cannot reach IPv6")),
        // SOCKS4a: the proxy resolves the name.
        Target::Name(n) => {
            req.extend([0, 0, 0, 1, 0]);
            req.extend(n.as_bytes());
            req.push(0);
        }
    }
    s.write_all(&req).await?;
    let mut rep = [0u8; 8];
    s.read_exact(&mut rep).await?;
    if rep[1] != 0x5a {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "upstream SOCKS4 refused",
        ));
    }
    Ok(())
}

async fn http_connect(
    s: &mut TcpStream,
    target: &Target,
    port: u16,
    auth: Option<&(String, String)>,
) -> io::Result<()> {
    use base64::Engine;
    let authority = format!("{target}:{port}");
    let login = auth.map_or_else(String::new, |(user, pass)| {
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        format!("Proxy-Authorization: Basic {token}\r\n")
    });
    s.write_all(
        format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n{login}\r\n").as_bytes(),
    )
    .await?;
    // Read the response head byte-wise-buffered, without consuming tunnel data.
    let mut reader = BufReader::new(&mut *s);
    let mut status = String::new();
    reader.read_line(&mut status).await?;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }
    if !reader.buffer().is_empty() {
        return Err(invalid("upstream proxy sent data before the tunnel opened"));
    }
    match status.split_whitespace().nth(1) {
        Some(code) if code.starts_with('2') => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("upstream proxy: {}", status.trim()),
        )),
    }
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// A port for a test to listen on. Each is given out once, and from below the range
/// the system picks from: no other test gets it in the meantime. Never listened on
/// here, nor to be used again after a listener: a process that another test starts
/// just then holds a copy of the socket until its exec.
#[cfg(test)]
pub(crate) fn unused_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    loop {
        // Test runs at the same time start at different places.
        let n = (std::process::id() as u16).wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed));
        let port = 20_000 + n % 12_000;
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            return port;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-shot TCP echo server.
    async fn echo_server() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn serves_only_the_browsers_processes() {
        let relay = Relay::start_with(0, None, Policy::strict()).await.unwrap();
        let handshake = |port: u16| async move {
            let mut s = TcpStream::connect(("127.0.0.1", port)).await?;
            s.write_all(&[5, 1, 0]).await?;
            let mut reply = [0u8; 2];
            s.read_exact(&mut reply).await?;
            io::Result::Ok(reply)
        };
        // No browser yet.
        assert!(handshake(relay.port()).await.is_err());
        // Somebody else's process tree.
        relay.set_owner(1, 0);
        assert!(handshake(relay.port()).await.is_err());
        // This test process stands in for the browser.
        let me = std::process::id();
        relay.set_owner(me, crate::proc::start_ticks(me).unwrap());
        assert_eq!(handshake(relay.port()).await.unwrap(), [5, 0]);
    }

    async fn via_relay(relay: u16, host: &str, port: u16) -> io::Result<TcpStream> {
        let mut s = TcpStream::connect(("127.0.0.1", relay)).await?;
        socks5_connect(&mut s, &Target::Name(host.into()), port, None).await?;
        Ok(s)
    }

    #[tokio::test]
    async fn relays_directly_and_through_an_upstream_and_switches() {
        let echo = echo_server().await;
        // An upstream SOCKS5 proxy: another relay, direct.
        let upstream = Relay::start_with(0, None, Policy::permissive())
            .await
            .unwrap();
        let relay = Relay::start_with(0, None, Policy::permissive())
            .await
            .unwrap();

        let mut s = via_relay(relay.port(), "localhost", echo).await.unwrap();
        s.write_all(b"hi").await.unwrap();
        let mut buf = [0u8; 2];
        s.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hi");

        relay.set(Some(Proxy {
            id: "up".into(),
            name: "up".into(),
            url: format!("socks5://127.0.0.1:{}", upstream.port()),
        }));
        assert_eq!(relay.current().as_deref(), Some("up"));
        // The open connection is dropped on the switch.
        let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 0);

        let mut s = via_relay(relay.port(), "127.0.0.1", echo).await.unwrap();
        s.write_all(b"yo").await.unwrap();
        s.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"yo");
    }

    #[tokio::test]
    async fn unreachable_upstream_is_refused_not_bypassed() {
        let echo = echo_server().await;
        let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);
        let relay = Relay::start_with(
            0,
            Some(Proxy {
                id: "dead".into(),
                name: "dead".into(),
                url: format!("socks5://127.0.0.1:{dead_port}"),
            }),
            Policy::permissive(),
        )
        .await
        .unwrap();
        assert!(via_relay(relay.port(), "127.0.0.1", echo).await.is_err());
    }

    #[tokio::test]
    async fn an_accept_error_does_not_end_the_listener() {
        // Out of descriptors, a connection given up, then a good one.
        let mut results = vec![
            Ok(7),
            Err(io::ErrorKind::ConnectionAborted.into()),
            Err(io::Error::from_raw_os_error(libc::EMFILE)),
        ];
        let got = accept_from(|| std::future::ready(results.pop().unwrap())).await;
        assert_eq!(got, 7);
        assert!(results.is_empty());
    }

    #[test]
    fn lengths_count_in_full_when_comparing() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"", &[b'x'; 256]));
        assert!(!constant_time_eq(&[b'x'; 512], b""));
    }

    #[test]
    fn the_daemons_ports_are_denied_on_the_machines_own_addresses_only() {
        const PORT: u16 = 39_871;
        deny_ports([PORT]);
        let denied = |ip: IpAddr, port| {
            let p = Policy::strict();
            let as_name = p.denies(&Target::Name(ip.to_string()), port);
            assert_eq!(p.denies(&Target::Ip(ip), port), as_name);
            as_name
        };
        // Another machine may use the same port.
        assert!(!denied("192.0.2.1".parse().unwrap(), PORT));
        // An address of this machine, if it has one besides loopback (nothing is sent).
        let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        if s.connect("192.0.2.1:9").is_ok() {
            let own = s.local_addr().unwrap().ip();
            assert!(denied(own, PORT), "{own}");
            assert!(!denied(own, 443), "{own}: a site hosted here");
        }
    }

    #[test]
    fn loopback_and_link_local_are_never_reachable() {
        let denied = |t: Target| Policy::strict().denies(&t, 443);
        for ip in [
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "0.0.0.0",
            "::",
            "::ffff:127.0.0.1",
            "::ffff:0.0.0.0",
            "169.254.169.254",
            "fe80::1",
            "fd00:ec2::254",
        ] {
            assert!(denied(Target::Ip(ip.parse().unwrap())), "{ip}");
            assert!(denied(Target::Name(ip.into())), "{ip} as a name");
        }
        for ip in [
            "10.0.0.1",
            "192.168.1.1",
            "100.64.1.1",
            "8.8.8.8",
            "2606:4700::1111",
        ] {
            assert!(!denied(Target::Ip(ip.parse().unwrap())), "{ip}");
        }
        for n in ["localhost", "LOCALHOST.", "evil.localhost", "[::1]"] {
            assert!(denied(Target::Name(n.into())), "{n}");
        }
        assert!(!denied(Target::Name("example.com".into())));
        assert!(!Policy::permissive().denies(&Target::Name("localhost".into()), 443));
    }

    #[test]
    fn the_mesh_daemons_are_not_reachable_by_name() {
        deny_hosts(["Browser.Fnuc.Test".to_string()]);
        deny_url("https://browser.rofl-13.test:8443/");
        let denied = |n: &str| Policy::strict().denies(&Target::Name(n.into()), 443);
        assert!(denied("browser.fnuc.test"));
        assert!(denied("browser.fnuc.test."));
        assert!(denied("browser.rofl-13.test"));
        assert!(!denied("browser.other.test"));
        assert!(!denied("x.browser.fnuc.test"));
    }

    #[test]
    fn peers_must_be_web_addresses_off_this_machine() {
        assert!(peer_url_ok("https://browser.rofl-13.test"));
        assert!(peer_url_ok("http://10.1.2.3:3001"));
        for bad in [
            "ftp://x.test",
            "file:///etc/passwd",
            "http://127.0.0.1:3001",
            "http://localhost:3001",
            "http://[::1]:3001",
            "http://0.0.0.0",
            "http://[::ffff:127.0.0.1]",
            "nonsense",
        ] {
            assert!(!peer_url_ok(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_strict_relay_refuses_loopback_with_a_ruleset_reply() {
        let echo = echo_server().await;
        let relay = Relay::start(None).await.unwrap();
        let me = std::process::id();
        relay.set_owner(me, crate::proc::start_ticks(me).unwrap());
        for host in ["127.0.0.1", "localhost"] {
            let err = via_relay(relay.port(), host, echo).await.err().unwrap();
            assert!(
                err.to_string().contains("refused (code 2)"),
                "{host}: {err}"
            );
        }
    }
}
