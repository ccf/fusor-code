//! Harness-owned HTTP CONNECT proxy with a hostname allowlist.
//!
//! The proxy runs in the harness process, outside the sandbox. It accepts only
//! `CONNECT host:port`, checks the host against the allowlist, resolves the
//! name itself and refuses addresses on loopback, private or link-local
//! networks, so an allowed name that resolves inward cannot reach the host's
//! own services. Plain-HTTP forwarding is out of scope for the spike.

use std::io::{self, Read, Write};
#[cfg(target_os = "macos")]
use std::net::TcpListener;
use std::net::{IpAddr, Shutdown, TcpStream, ToSocketAddrs};
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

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

fn is_inward(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64 // 100.64/10
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10
                || v6.to_ipv4_mapped().is_some_and(|v4| is_inward(IpAddr::V4(v4)))
        }
    }
}

/// A byte stream the proxy can serve: TCP on macOS, a Unix socket on Linux.
trait Duplex: Read + Write + Send {
    fn clone_box(&self) -> io::Result<Box<dyn Duplex>>;
    fn close_write(&self);
}

impl Duplex for TcpStream {
    fn clone_box(&self) -> io::Result<Box<dyn Duplex>> {
        Ok(Box::new(self.try_clone()?))
    }
    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

impl Duplex for UnixStream {
    fn clone_box(&self) -> io::Result<Box<dyn Duplex>> {
        Ok(Box::new(self.try_clone()?))
    }
    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

#[cfg(target_os = "macos")]
/// Serve on a TCP listener (macOS: Seatbelt allows only this localhost port).
pub fn serve_tcp(listener: TcpListener, allow: Allowlist) {
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let allow = allow.clone();
            thread::spawn(move || handle(Box::new(conn), &allow));
        }
    });
}

#[cfg(target_os = "linux")]
/// Serve on a Unix socket (Linux: the socket is bind-mounted into bwrap).
pub fn serve_unix(listener: UnixListener, allow: Allowlist) {
    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let allow = allow.clone();
            thread::spawn(move || handle(Box::new(conn), &allow));
        }
    });
}

fn read_head(conn: &mut dyn Duplex) -> io::Result<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if buf.len() > 8192 || conn.read(&mut byte)? == 0 {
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

fn handle(mut conn: Box<dyn Duplex>, allow: &Allowlist) {
    let Ok(head) = read_head(conn.as_mut()) else {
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
        Ok(a) => a.filter(|a| !is_inward(a.ip())).collect(),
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
    pipe(conn, Box::new(upstream));
}

fn pipe(a: Box<dyn Duplex>, b: Box<dyn Duplex>) {
    let (Ok(mut a2), Ok(mut b2)) = (a.clone_box(), b.clone_box()) else {
        return;
    };
    let (mut a, mut b) = (a, b);
    let t = thread::spawn(move || {
        let _ = io::copy(&mut a2, &mut b2);
        b2.close_write();
    });
    let _ = io::copy(&mut b, &mut a);
    a.close_write();
    let _ = t.join();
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
    fn inward_addresses_are_refused() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "::1",
            "fd00::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(is_inward(ip.parse().unwrap()), "{ip}");
        }
        assert!(!is_inward("93.184.215.14".parse().unwrap()));
    }
}
