//! Loopback callback for one ChatGPT sign-in attempt.

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;
use url::form_urlencoded;

use super::random;

pub(crate) const PORT: u16 = 1455;
pub(crate) const PATH: &str = "/auth/callback";

const RECEIVED: &str = "Fusor received the sign-in. Return to your terminal.";
const DENIED: &str = "The sign-in was not completed. Return to your terminal.";
const BAD_REQUEST: &str = "Invalid sign-in callback.";
const NOT_FOUND: &str = "Not found.";

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) wait: Duration,
    pub(crate) read: Duration,
    pub(crate) cap: usize,
    pub(crate) connections: usize,
}

impl Limits {
    pub(crate) const SPEC: Self = Self {
        wait: Duration::from_secs(300),
        read: Duration::from_secs(5),
        cap: 8192,
        connections: 8,
    };
}

pub(crate) enum Port {
    Default { may_fall_back: bool },
    Given(u16),
}

#[derive(Debug)]
pub(crate) enum ListenError {
    PortBusy { port: u16 },
    Io(io::ErrorKind),
    TimedOut,
}

impl fmt::Display for ListenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PortBusy { port } => write!(f, "sign-in port {port} is already in use"),
            Self::Io(kind) => write!(f, "sign-in listener failed: {kind}"),
            Self::TimedOut => f.write_str("timed out waiting for sign-in"),
        }
    }
}

pub(crate) enum ClientId {
    Absent,
    Given(String),
    Unusable,
}

pub(crate) enum Callback {
    Code {
        code: SecretString,
        client_id: ClientId,
    },
    Denied {
        error: String,
    },
}

pub(crate) struct Listener {
    socket: TcpListener,
    addr: SocketAddr,
}

impl Listener {
    pub(crate) async fn bind(port: Port) -> Result<Self, ListenError> {
        match port {
            Port::Default { may_fall_back } => Self::bind_from(PORT, may_fall_back).await,
            Port::Given(port) => Self::bind_from(port, false).await,
        }
    }

    async fn bind_from(first: u16, may_fall_back: bool) -> Result<Self, ListenError> {
        let socket = match TcpListener::bind((Ipv4Addr::LOCALHOST, first)).await {
            Ok(socket) => socket,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                if !may_fall_back {
                    return Err(ListenError::PortBusy { port: first });
                }
                TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                    .await
                    .map_err(|e| ListenError::Io(e.kind()))?
            }
            Err(e) => return Err(ListenError::Io(e.kind())),
        };
        let addr = socket.local_addr().map_err(|e| ListenError::Io(e.kind()))?;
        Ok(Self { socket, addr })
    }

    pub(crate) fn redirect_uri(&self) -> String {
        format!("http://{}{PATH}", self.addr)
    }

    pub(super) async fn wait_within(
        self,
        state: &str,
        limits: &Limits,
    ) -> Result<Callback, ListenError> {
        timeout(limits.wait, self.serve(state, *limits))
            .await
            .map_err(|_| ListenError::TimedOut)?
    }

    async fn serve(self, state: &str, limits: Limits) -> Result<Callback, ListenError> {
        let mut tasks = JoinSet::new();
        loop {
            // Only this loop accepts. A free task slot is the permit to poll accept.
            tokio::select! {
                biased;
                Some(result) = tasks.join_next() => {
                    if let Ok(Some((stream, callback))) = result {
                        // Only the winner gets a 200, even with simultaneous callbacks.
                        let body = match callback {
                            Callback::Code { .. } => RECEIVED,
                            Callback::Denied { .. } => DENIED,
                        };
                        answer(stream, "200 OK", body).await;
                        return Ok(callback);
                    }
                }
                accepted = self.socket.accept(), if tasks.len() < limits.connections => {
                    match accepted {
                        Ok((stream, _)) => {
                            let host = self.addr.to_string();
                            tasks.spawn(connection(stream, host, state.to_owned(), limits));
                        }
                        Err(e) if ends_one_connection(e.kind()) => {}
                        Err(e) => return Err(ListenError::Io(e.kind())),
                    }
                }
            }
        }
    }
}

// These accept errors are about the connection that failed, not the listener.
fn ends_one_connection(kind: io::ErrorKind) -> bool {
    use io::ErrorKind::*;
    matches!(kind, ConnectionAborted | ConnectionReset | Interrupted)
}

async fn read_head(stream: &mut TcpStream, cap: usize) -> Option<Vec<u8>> {
    let mut reader = BufReader::new(stream.take(cap as u64));
    let mut bytes = Vec::new();
    while reader.read_until(b'\n', &mut bytes).await.ok()? != 0 {
        if bytes.ends_with(b"\r\n\r\n") {
            return Some(bytes);
        }
    }
    None
}

async fn connection(
    mut stream: TcpStream,
    host: String,
    state: String,
    limits: Limits,
) -> Option<(TcpStream, Callback)> {
    let bytes = timeout(limits.read, read_head(&mut stream, limits.cap))
        .await
        .ok()??;
    let mut lines = std::str::from_utf8(&bytes).ok()?.split("\r\n");
    let mut words = lines.next()?.split(' ');
    let (method, target, version) = (words.next()?, words.next()?, words.next()?);
    if !is_token(method)
        || target.is_empty()
        || !target.bytes().all(|b| b.is_ascii_graphic() && b != b'#')
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        || words.next().is_some()
    {
        return None;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method != "GET" || path != PATH || !right_host(lines, &host) {
        answer(stream, "404 Not Found", NOT_FOUND).await;
        return None;
    }
    match callback(query, &state) {
        Some(callback) => Some((stream, callback)),
        None => {
            answer(stream, "400 Bad Request", BAD_REQUEST).await;
            None
        }
    }
}

// HTTP method and header names share the same token alphabet.
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(&b))
}

fn right_host<'a>(lines: impl Iterator<Item = &'a str>, expected: &str) -> bool {
    let mut seen = false;
    for line in lines.take_while(|line| !line.is_empty()) {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        if !is_token(name) || value.contains(['\r', '\n']) {
            return false;
        }
        if name.eq_ignore_ascii_case("host") {
            if seen || value.trim_matches([' ', '\t']) != expected {
                return false;
            }
            seen = true;
        }
    }
    seen
}

fn callback(query: &str, expected: &str) -> Option<Callback> {
    let pairs = form_urlencoded::parse(query.as_bytes());
    let mut states = pairs.filter(|(k, _)| k == "state");
    let (_, state) = states.next()?;
    if states.next().is_some() || !random::same(state.as_bytes(), expected.as_bytes()) {
        return None;
    }

    let mut results = pairs.filter(|(k, _)| k == "code" || k == "error");
    let (name, value) = results.next()?;
    if results.next().is_some() {
        return None;
    }
    if name == "error" {
        let error = if (1..=64).contains(&value.len())
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            value.into_owned()
        } else {
            "unknown".to_owned()
        };
        return Some(Callback::Denied { error });
    }
    if value.is_empty() {
        return None;
    }
    let mut ids = pairs.filter(|(k, _)| k == "client_id");
    let client_id = match (ids.next(), ids.next()) {
        (None, _) => ClientId::Absent,
        (Some((_, id)), None)
            if (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic()) =>
        {
            ClientId::Given(id.into_owned())
        }
        _ => ClientId::Unusable,
    };
    Some(Callback::Code {
        code: SecretString::from(value.into_owned()),
        client_id,
    })
}

async fn answer(mut stream: TcpStream, status: &'static str, body: &'static str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    // A disconnected browser cannot undo a callback we have already accepted.
    let _ = stream.write_all(response.as_bytes()).await;
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::ErrorKind;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::time::Duration;

    use secrecy::ExposeSecret;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    use super::{
        Callback, ClientId, Limits, ListenError, Listener, PORT, Port, ends_one_connection,
    };

    const GOOD: &str = "state=fake-state&code=fake-code-1&client_id=fake-client";
    const SHORT: Duration = Duration::from_millis(200);

    // Another test can claim the port as soon as it is released. Observe the
    // listener dropped by this future instead of probing the address afterward.
    tokio::task_local! {
        static DROPPED: Cell<Option<SocketAddr>>;
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = DROPPED.try_with(|slot| slot.set(Some(self.addr)));
        }
    }

    impl Listener {
        pub(crate) async fn observe_drop<T>(
            future: impl Future<Output = T>,
        ) -> (T, Option<SocketAddr>) {
            DROPPED
                .scope(Cell::new(None), async {
                    (future.await, DROPPED.with(Cell::get))
                })
                .await
        }
    }

    async fn start(limits: Limits) -> (SocketAddr, JoinHandle<Callback>) {
        let listener = Listener::bind(Port::Given(0)).await.unwrap();
        let addr = listener.socket.local_addr().unwrap();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        let uri = listener.redirect_uri();
        assert_eq!(
            uri,
            format!("http://127.0.0.1:{}/auth/callback", addr.port())
        );
        assert!(!uri.contains("localhost"));
        let task = tokio::spawn(async move {
            let wait = listener.wait_within("fake-state", &limits);
            let (result, dropped) = Listener::observe_drop(wait).await;
            assert_eq!(dropped, Some(addr));
            result.unwrap()
        });
        (addr, task)
    }

    fn request(addr: SocketAddr, query: &str) -> String {
        format!("GET /auth/callback?{query} HTTP/1.1\r\nHost: {addr}\r\n\r\n")
    }

    async fn send(addr: SocketAddr, request: &str) -> TcpStream {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        stream
    }

    async fn answer(mut stream: TcpStream, status: &str) {
        let mut text = String::new();
        timeout(Duration::from_secs(2), stream.read_to_string(&mut text))
            .await
            .unwrap()
            .unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let number = if status == "denied" { "200" } else { status };
        assert!(head.starts_with(&format!("HTTP/1.1 {number} ")));
        for header in [
            "Connection: close",
            "Cache-Control: no-store",
            "Referrer-Policy: no-referrer",
            "Content-Type: text/plain; charset=utf-8",
        ] {
            assert!(head.lines().any(|line| line == header));
        }
        assert!(!text.contains("fake-") && !text.contains("access_denied"));
        let expected = match status {
            "400" => "Invalid sign-in callback.",
            "404" => "Not found.",
            "200" => "Fusor received the sign-in. Return to your terminal.",
            "denied" => "The sign-in was not completed. Return to your terminal.",
            _ => unreachable!(),
        };
        assert_eq!(body, expected);
    }

    #[tokio::test]
    async fn a_callback_with_the_wrong_state_gets_400_and_the_wait_continues() {
        let (addr, task) = start(Limits::SPEC).await;
        for query in [
            "state=fake-wrong&code=fake-code-1",
            "code=fake-code-1",
            "state=fake-state&state=fake-state&code=fake-code-1",
            "state=fake-state",
            "state=fake-state&code=",
            "state=fake-state&code=fake-code-1&code=fake-code-2",
            "state=fake-state&error=access_denied&error=access_denied",
            "state=fake-state&code=fake-code-1&error=access_denied",
        ] {
            answer(send(addr, &request(addr, query)).await, "400").await;
        }
        answer(send(addr, &request(addr, GOOD)).await, "200").await;
        let Callback::Code { code, client_id } = task.await.unwrap() else {
            panic!()
        };
        assert!(code.expose_secret() == "fake-code-1");
        assert!(matches!(client_id, ClientId::Given(id) if id == "fake-client"));

        for (raw, expected) in [
            ("access_denied", "access_denied"),
            ("fake+error%22", "unknown"),
        ] {
            let (addr, task) = start(Limits::SPEC).await;
            let query = format!("state=fake-state&error={raw}");
            let stream = send(addr, &request(addr, &query)).await;
            answer(stream, "denied").await;
            assert!(matches!(task.await.unwrap(), Callback::Denied { error } if error == expected));
        }
        let (addr, task) = start(Limits::SPEC).await;
        let query = "state=fake-state&code=fake-code-1";
        answer(send(addr, &request(addr, query)).await, "200").await;
        assert!(matches!(
            task.await.unwrap(),
            Callback::Code {
                client_id: ClientId::Absent,
                ..
            }
        ));
        for invalid in [
            "",
            "fake-client&client_id=fake-other",
            "fake+client",
            "fake%7Fclient",
            &"x".repeat(129),
        ] {
            let (addr, task) = start(Limits::SPEC).await;
            let query = format!("state=fake-state&code=fake-code-1&client_id={invalid}");
            answer(send(addr, &request(addr, &query)).await, "200").await;
            assert!(matches!(
                task.await.unwrap(),
                Callback::Code {
                    client_id: ClientId::Unusable,
                    ..
                }
            ));
        }
    }

    #[tokio::test]
    async fn the_listener_binds_loopback_only_and_refuses_another_host_header() {
        let (addr, task) = start(Limits::SPEC).await;
        for host in [
            format!("Host: localhost:{}\r\n", addr.port()),
            format!("Host: 127.0.0.1:{}\r\n", addr.port() - 1),
            "Host: 127.0.0.1\r\n".into(),
            String::new(),
            format!("Host: {addr}\r\nhOsT: {addr}\r\n"),
        ] {
            let req = format!("GET /auth/callback?{GOOD} HTTP/1.1\r\n{host}\r\n");
            answer(send(addr, &req).await, "404").await;
        }
        for target in ["POST /auth/callback", "GET /auth/callback/", "GET /"] {
            let req = format!("{target}?{GOOD} HTTP/1.1\r\nHost: {addr}\r\n\r\n");
            answer(send(addr, &req).await, "404").await;
        }
        answer(send(addr, &request(addr, GOOD)).await, "200").await;
        assert!(matches!(task.await.unwrap(), Callback::Code { .. }));
    }

    async fn dropped(mut stream: TcpStream) {
        // Closing with unread excess bytes can reset the connection.
        let mut byte = [0];
        match timeout(Duration::from_secs(1), stream.read(&mut byte))
            .await
            .unwrap()
        {
            Ok(n) => assert_eq!(n, 0),
            Err(e) => assert_eq!(e.kind(), ErrorKind::ConnectionReset),
        }
    }

    #[tokio::test]
    async fn a_slow_or_oversized_request_is_dropped_and_a_ninth_connection_waits() {
        let (addr, task) = start(Limits {
            read: SHORT,
            ..Limits::SPEC
        })
        .await;
        dropped(send(addr, "GET /auth/call").await).await;
        dropped(send(addr, &"x".repeat(9 * 1024)).await).await;
        dropped(send(addr, "broken request line\r\n\r\n").await).await;
        // A fragment cannot appear in the request target.
        dropped(send(addr, &request(addr, &format!("{GOOD}#fake-fragment"))).await).await;
        let raw = request(addr, GOOD).replace("Host:", "X-Pad: \r\nHost:");
        let padded = |size: usize| {
            raw.replacen(
                "X-Pad: ",
                &format!("X-Pad: {}", "x".repeat(size - raw.len())),
                1,
            )
        };
        dropped(send(addr, &padded(8193)).await).await;
        answer(send(addr, &padded(8192)).await, "200").await;
        task.await.unwrap();

        let (addr, task) = start(Limits::SPEC).await;
        let mut idle = Vec::new();
        for _ in 0..8 {
            idle.push(TcpStream::connect(addr).await.unwrap());
        }
        let mut ninth = send(addr, &request(addr, GOOD)).await;
        assert!(timeout(SHORT, ninth.read_u8()).await.is_err());
        drop(idle.pop());
        answer(ninth, "200").await;
        assert!(matches!(task.await.unwrap(), Callback::Code { .. }));
    }

    #[test]
    fn an_accept_error_for_one_connection_does_not_end_the_wait() {
        use ErrorKind::*;
        for kind in [ConnectionAborted, ConnectionReset, Interrupted] {
            assert!(ends_one_connection(kind), "{kind}");
        }
        for kind in [PermissionDenied, InvalidInput, OutOfMemory, Other] {
            assert!(!ends_one_connection(kind), "{kind}");
        }
    }

    #[tokio::test]
    async fn the_wait_ends_after_its_limit() {
        let listener = Listener::bind(Port::Given(0)).await.unwrap();
        let limits = Limits {
            wait: Duration::from_millis(100),
            ..Limits::SPEC
        };
        let result = listener.wait_within("fake-state", &limits).await;
        assert!(matches!(result, Err(ListenError::TimedOut)));
    }

    #[tokio::test]
    async fn a_busy_first_port_stops_or_falls_back_as_told() {
        let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = busy.local_addr().unwrap().port();
        let error = Listener::bind_from(port, false).await.err().unwrap();
        assert!(matches!(error, ListenError::PortBusy { port: p } if p == port));
        assert!(error.to_string().contains(&port.to_string()));
        assert!(matches!(
            Listener::bind(Port::Given(port)).await,
            Err(ListenError::PortBusy { .. })
        ));
        let other = Listener::bind_from(port, true).await.unwrap();
        assert_ne!(other.socket.local_addr().unwrap().port(), port);
        assert_eq!(PORT, 1455);
        assert_eq!(Limits::SPEC.wait, Duration::from_secs(300));
        assert_eq!(Limits::SPEC.read, Duration::from_secs(5));
        assert_eq!(Limits::SPEC.cap, 8192);
        assert_eq!(Limits::SPEC.connections, 8);
    }
}
