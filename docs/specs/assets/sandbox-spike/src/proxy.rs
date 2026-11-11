//! Harness-owned HTTP CONNECT proxy with a hostname allowlist.
//!
//! The proxy runs in the harness process, outside the sandbox. It accepts only
//! `CONNECT host:port`, checks the host against the allowlist, resolves the
//! name itself and dials only global unicast addresses, so an allowed name
//! that resolves inward cannot reach the host's own services. It bounds every
//! connection: a total deadline for the request head, one idle timeout shared by both directions of the tunnel
//! and a cap on concurrent connections (two threads each). Plain-HTTP
//! forwarding is out of scope for the spike.

use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpStream, ToSocketAddrs};
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Bounds on what one sandbox can make the proxy hold open.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_conns: usize,
    pub head_timeout: Duration,
    pub idle_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_conns: 64,
            head_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(300),
        }
    }
}

/// One allowlist entry: `example.com` matches that name only, and
/// `*.example.com` matches its subdomains but not the apex.
#[derive(Clone, Debug)]
pub struct Allowlist {
    entries: Vec<String>,
    ports: Vec<u16>,
}

impl Allowlist {
    pub fn new(entries: &[String]) -> Self {
        Allowlist {
            entries: entries.iter().map(|e| normalize(e)).collect(),
            ports: vec![443],
        }
    }

    pub fn allows(&self, host: &str, port: u16) -> Result<(), &'static str> {
        if !self.ports.contains(&port) {
            return Err("port not allowed");
        }
        let host = normalize(host);
        if host.parse::<IpAddr>().is_ok() {
            return Err("IP literal");
        }
        let hit = self.entries.iter().any(|e| match e.strip_prefix("*.") {
            Some(suffix) => host.len() > suffix.len() && host.ends_with(&format!(".{suffix}")),
            None => *e == host,
        });
        if hit {
            Ok(())
        } else {
            Err("host not in allowlist")
        }
    }
}

fn normalize(h: &str) -> String {
    h.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// True only for addresses a public service can have. This is an allow test:
/// anything not known to be global unicast is refused.
fn is_global(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_global_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_global_v4(v4),
            None => is_global_v6(v6),
        },
    }
}

fn is_global_v4(ip: Ipv4Addr) -> bool {
    let n = u32::from(ip);
    // (network, prefix length) blocks that are not global unicast.
    const NOT_GLOBAL: &[(u32, u32)] = &[
        (0x0000_0000, 8),  // 0/8 "this network"
        (0x0a00_0000, 8),  // 10/8 private
        (0x6440_0000, 10), // 100.64/10 shared address space (CGNAT)
        (0x7f00_0000, 8),  // 127/8 loopback
        (0xa9fe_0000, 16), // 169.254/16 link-local
        (0xac10_0000, 12), // 172.16/12 private
        (0xc000_0000, 24), // 192.0.0/24 IETF protocol assignments
        (0xc000_0200, 24), // 192.0.2/24 documentation
        (0xc058_6300, 24), // 192.88.99/24 6to4 relay anycast
        (0xc0a8_0000, 16), // 192.168/16 private
        (0xc612_0000, 15), // 198.18/15 benchmarking
        (0xc633_6400, 24), // 198.51.100/24 documentation
        (0xcb00_7100, 24), // 203.0.113/24 documentation
        (0xe000_0000, 4),  // 224/4 multicast
        (0xf000_0000, 4),  // 240/4 reserved, broadcast included
    ];
    !NOT_GLOBAL
        .iter()
        .any(|&(net, len)| n >> (32 - len) == net >> (32 - len))
}

fn is_global_v6(ip: Ipv6Addr) -> bool {
    let n = u128::from(ip);
    let in_block = |net: u128, len: u32| n >> (128 - len) == net >> (128 - len);
    // Global unicast is 2000::/3. That excludes ::/96 (IPv4-compatible),
    // 64:ff9b::/96 and 64:ff9b:1::/48 (NAT64), fc00::/7, fe80::/10,
    // fec0::/10 and ff00::/8 by construction. Inside 2000::/3, drop the blocks
    // that embed or reach other addresses, or are for documentation.
    in_block(0x2000 << 112, 3)
        && !in_block(0x2001_0000 << 96, 32) // Teredo
        && !in_block(0x2001_0db8 << 96, 32) // documentation
        && !in_block(0x2002 << 112, 16) // 6to4
}

/// A byte stream the proxy can serve: TCP on macOS, a Unix socket on Linux.
trait Duplex: Read + Write + Send {
    fn clone_box(&self) -> io::Result<Box<dyn Duplex>>;
    fn close_write(&self);
    fn set_deadline(&self, t: Duration);
    fn close_both(&self);
}

impl Duplex for TcpStream {
    fn close_both(&self) {
        let _ = self.shutdown(Shutdown::Both);
    }
    fn clone_box(&self) -> io::Result<Box<dyn Duplex>> {
        Ok(Box::new(self.try_clone()?))
    }
    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
    fn set_deadline(&self, t: Duration) {
        let _ = self.set_read_timeout(Some(t));
    }
}

impl Duplex for UnixStream {
    fn close_both(&self) {
        let _ = self.shutdown(Shutdown::Both);
    }
    fn clone_box(&self) -> io::Result<Box<dyn Duplex>> {
        Ok(Box::new(self.try_clone()?))
    }
    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
    fn set_deadline(&self, t: Duration) {
        let _ = self.set_read_timeout(Some(t));
    }
}

/// Serve on a TCP listener (macOS: Seatbelt allows only this localhost port).
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn serve_tcp(listener: TcpListener, allow: Allowlist, limits: Limits) {
    let live = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            admit(Box::new(conn), &allow, limits, &live);
        }
    });
}

/// Serve on a Unix socket (Linux: the socket is bind-mounted into bwrap).
#[cfg(target_os = "linux")]
pub fn serve_unix(listener: UnixListener, allow: Allowlist, limits: Limits) {
    let live = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            admit(Box::new(conn), &allow, limits, &live);
        }
    });
}

/// Start a handler thread for the connection, or refuse it when the cap is
/// reached. The accept loop itself never blocks on a client.
fn admit(mut conn: Box<dyn Duplex>, allow: &Allowlist, limits: Limits, live: &Arc<AtomicUsize>) {
    if live.fetch_add(1, Ordering::SeqCst) >= limits.max_conns {
        live.fetch_sub(1, Ordering::SeqCst);
        eprintln!(
            "proxy: refuse connection (cap of {} reached)",
            limits.max_conns
        );
        reply(
            conn.as_mut(),
            "503 Service Unavailable",
            "connection cap reached",
        );
        return;
    }
    let (allow, live) = (allow.clone(), live.clone());
    thread::spawn(move || {
        handle(conn, &allow, limits);
        live.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Read the request head by a total deadline. Each read waits only for the
/// time left, so a client that trickles bytes cannot hold the connection.
fn read_head(conn: &mut dyn Duplex, limit: Duration) -> io::Result<String> {
    let deadline = Instant::now() + limit;
    let mut buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || buf.len() > 8192 {
            return Err(io::Error::other("request head too slow or too long"));
        }
        conn.set_deadline(left);
        if conn.read(&mut byte)? == 0 {
            return Err(io::Error::other("bad request head"));
        }
        buf.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn reply(conn: &mut dyn Duplex, status: &str, reason: &str) {
    let _ = write!(
        conn,
        "HTTP/1.1 {status}\r\nX-Fusor-Proxy: {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
}

fn handle(mut conn: Box<dyn Duplex>, allow: &Allowlist, limits: Limits) {
    let Ok(head) = read_head(conn.as_mut(), limits.head_timeout) else {
        return;
    };
    let mut parts = head.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if method != "CONNECT" {
        eprintln!("proxy: deny {method} {target} (only CONNECT)");
        reply(conn.as_mut(), "405 Method Not Allowed", "only CONNECT");
        return;
    }
    let Some((host, port)) = target.rsplit_once(':') else {
        reply(conn.as_mut(), "400 Bad Request", "target is not host:port");
        return;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port: u16 = port.parse().unwrap_or(0);
    if let Err(why) = allow.allows(host, port) {
        eprintln!("proxy: deny {host}:{port} ({why})");
        reply(conn.as_mut(), "403 Forbidden", why);
        return;
    }
    let addrs: Vec<_> = match (host, port).to_socket_addrs() {
        Ok(a) => a.filter(|a| is_global(a.ip())).collect(),
        Err(_) => Vec::new(),
    };
    let upstream = addrs
        .iter()
        .find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(10)).ok());
    let Some(upstream) = upstream else {
        eprintln!("proxy: fail {host}:{port} (no public address reachable)");
        reply(
            conn.as_mut(),
            "502 Bad Gateway",
            "no public address reachable",
        );
        return;
    };
    eprintln!("proxy: allow {host}:{port}");
    reply(conn.as_mut(), "200 Connection Established", "allowed");
    pipe(conn, Box::new(upstream), limits.idle_timeout);
}

/// Relay both directions until each side has finished, or until neither side
/// has sent anything for `idle`. Activity in either direction resets the one
/// shared idle clock, so a long download with a silent client stays open.
fn pipe(a: Box<dyn Duplex>, b: Box<dyn Duplex>, idle: Duration) {
    // Reads wake up this often to look at the shared clock.
    let poll = (idle / 4).max(Duration::from_millis(10));
    a.set_deadline(poll);
    b.set_deadline(poll);
    let (Ok(a2), Ok(b2)) = (a.clone_box(), b.clone_box()) else {
        return;
    };
    let clock = Arc::new(IdleClock::new(idle));
    let c2 = clock.clone();
    let t = thread::spawn(move || copy_half(a2, b2, &c2));
    copy_half(b, a, &clock);
    let _ = t.join();
}

/// When anything last moved through the tunnel, and whether it has expired.
struct IdleClock {
    start: Instant,
    idle: Duration,
    last_ms: AtomicU64,
    expired: AtomicBool,
}

impl IdleClock {
    fn new(idle: Duration) -> Self {
        IdleClock {
            start: Instant::now(),
            idle,
            last_ms: AtomicU64::new(0),
            expired: AtomicBool::new(false),
        }
    }
    fn touch(&self) {
        self.last_ms
            .store(self.start.elapsed().as_millis() as u64, Ordering::SeqCst);
    }
    /// True once the tunnel has been idle too long, as seen by either side.
    fn expired(&self) -> bool {
        if self.expired.load(Ordering::SeqCst) {
            return true;
        }
        let last = Duration::from_millis(self.last_ms.load(Ordering::SeqCst));
        let idle_for = self.start.elapsed().saturating_sub(last);
        if idle_for >= self.idle {
            self.expired.store(true, Ordering::SeqCst);
        }
        self.expired.load(Ordering::SeqCst)
    }
}

/// Copy one direction. On EOF, pass the half-close on and return. On idle
/// expiry, close both ends of both streams so the other direction stops too.
fn copy_half(mut from: Box<dyn Duplex>, mut to: Box<dyn Duplex>, clock: &IdleClock) {
    let mut buf = [0u8; 16 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => {
                to.close_write();
                return;
            }
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
                clock.touch();
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if clock.expired() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    from.close_both();
    to.close_both();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_matches_exact_and_wildcard() {
        let a = Allowlist::new(&["example.com".into(), "*.crates.io".into()]);
        assert!(a.allows("example.com", 443).is_ok());
        assert!(a.allows("EXAMPLE.com.", 443).is_ok());
        assert!(a.allows("static.crates.io", 443).is_ok());
        assert!(a.allows("crates.io", 443).is_err());
        assert!(a.allows("evilexample.com", 443).is_err());
        assert!(a.allows("example.com.evil.net", 443).is_err());
        assert!(a.allows("example.com", 22).is_err());
        assert!(a.allows("93.184.215.14", 443).is_err());
    }

    #[test]
    fn only_global_unicast_addresses_are_dialled() {
        for ip in [
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.8",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::10.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b:1::1",
            "2001::1",
            "2001:db8::1",
            "2002:a00:1::1",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(!is_global(ip.parse().unwrap()), "{ip} should be refused");
        }
        for ip in [
            "93.184.215.14",
            "1.1.1.1",
            "2606:4700:4700::1111",
            "::ffff:1.1.1.1",
        ] {
            assert!(is_global(ip.parse().unwrap()), "{ip} should be allowed");
        }
    }

    #[test]
    fn silent_client_is_dropped_after_head_timeout() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let limits = Limits {
            max_conns: 4,
            head_timeout: Duration::from_millis(200),
            idle_timeout: Duration::from_secs(1),
        };
        serve_tcp(l, Allowlist::new(&[]), limits);
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let t = std::time::Instant::now();
        let mut buf = [0u8; 1];
        // The proxy closes the connection: read returns EOF, not a timeout.
        assert_eq!(c.read(&mut buf).unwrap(), 0);
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn trickling_client_is_dropped_at_the_head_deadline() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let limits = Limits {
            max_conns: 4,
            head_timeout: Duration::from_millis(400),
            idle_timeout: Duration::from_secs(5),
        };
        serve_tcp(l, Allowlist::new(&[]), limits);
        let mut c = TcpStream::connect(addr).unwrap();
        let t = std::time::Instant::now();
        // One byte every 150 ms: each read is quick, the head never ends.
        let mut dropped = false;
        while t.elapsed() < Duration::from_secs(3) {
            if c.write_all(b"C").is_err() {
                dropped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        assert!(dropped, "proxy kept a trickling client for 3 s");
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }

    /// A connected pair of TCP streams on loopback.
    fn tcp_pair() -> (TcpStream, TcpStream) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (a, l.accept().unwrap().0)
    }

    /// Tunnel between a client pair and an upstream pair, as `handle` does.
    fn tunnel(idle: Duration) -> (TcpStream, TcpStream) {
        let (client, proxy_client_side) = tcp_pair();
        let (proxy_upstream_side, server) = tcp_pair();
        thread::spawn(move || {
            pipe(
                Box::new(proxy_client_side),
                Box::new(proxy_upstream_side),
                idle,
            )
        });
        (client, server)
    }

    #[test]
    fn one_way_stream_outlives_the_idle_timeout() {
        // The server streams for 4 idle periods; the client sends nothing.
        let (mut client, mut server) = tunnel(Duration::from_millis(300));
        let mut server_reader = server.try_clone().unwrap();
        let eof_seen = thread::spawn(move || {
            let t = std::time::Instant::now();
            let mut b = [0u8; 1];
            let _ = server_reader.read(&mut b); // EOF when the proxy gives up
            t.elapsed()
        });
        for _ in 0..12 {
            server.write_all(b"x").unwrap();
            thread::sleep(Duration::from_millis(100));
        }
        server.shutdown(Shutdown::Write).unwrap();
        let mut got = Vec::new();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), 12, "client got {} of 12 bytes", got.len());
        drop(client);
        let elapsed = eof_seen.join().unwrap();
        assert!(
            elapsed >= Duration::from_millis(1100),
            "upstream half-closed after {elapsed:?}"
        );
    }

    #[test]
    fn fully_idle_tunnel_closes_after_the_idle_timeout() {
        let (mut client, _server) = tunnel(Duration::from_millis(300));
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let t = std::time::Instant::now();
        let mut b = [0u8; 1];
        assert_eq!(client.read(&mut b).unwrap(), 0);
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn connections_over_the_cap_get_503() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let limits = Limits {
            max_conns: 2,
            head_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(5),
        };
        serve_tcp(l, Allowlist::new(&[]), limits);
        let _held: Vec<_> = (0..2).map(|_| TcpStream::connect(addr).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(200));
        let mut c = TcpStream::connect(addr).unwrap();
        let mut s = String::new();
        c.read_to_string(&mut s).unwrap();
        assert!(s.starts_with("HTTP/1.1 503"), "{s}");
    }
}
