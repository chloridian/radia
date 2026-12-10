use std::{
    io,
    net::{self, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        Arc, OnceLock,
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
#[cfg(target_os = "windows")]
use std::{
    os::windows::io::{FromRawSocket, OwnedSocket, RawSocket},
    ptr,
};

use axum::{
    Router,
    body::{self, Body},
    extract::State,
    http::{Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use thiserror::Error;
use tokio::{
    net::{TcpListener, TcpStream},
    runtime,
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
    time,
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error};
#[cfg(target_os = "windows")]
use windows_sys::Win32::Networking::WinSock::{
    self, AF_INET, AF_INET6, IN_ADDR, IN_ADDR_0, IN6_ADDR, IN6_ADDR_0, INVALID_SOCKET, IPPROTO_TCP,
    SO_EXCLUSIVEADDRUSE, SOCK_STREAM, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_IN6_0, SOCKET,
    SOCKET_ERROR, SOL_SOCKET, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSADATA,
};

use crate::{
    queue::{Pending, QUEUE_LIMIT, Queue},
    request::ToolError,
    tools::Tools,
};

const PORT: u16 = 47100;
const LISTEN_ADDRESS: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, PORT));
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 32;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);
const CLOSE_POLL: Duration = Duration::from_millis(5);
#[cfg(target_os = "windows")]
const LISTEN_BACKLOG: i32 = 128;
#[cfg(target_os = "windows")]
const WINSOCK_VERSION_2_2: u16 = 0x0202;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Error)]
pub enum StartError {
    #[error("MCP couldn't listen at {LISTEN_ADDRESS}: {0}")]
    Listen(io::Error),
    #[error("the MCP thread couldn't start: {0}")]
    Thread(io::Error),
}

pub struct McpServer {
    requests: Receiver<Pending>,
    shutdown: CancellationToken,
    exit: Arc<OnceLock<String>>,
    thread: Option<JoinHandle<()>>,
}

impl McpServer {
    pub fn start(wake: Wake) -> Result<Self, StartError> {
        let listener = bind_listener(LISTEN_ADDRESS).map_err(StartError::Listen)?;
        let (sender, requests) = mpsc::sync_channel(QUEUE_LIMIT);
        let shutdown = CancellationToken::new();
        let exit = Arc::new(OnceLock::new());
        let guard = ExitGuard { exit: Arc::clone(&exit), wake: Arc::clone(&wake) };
        let queue = Queue::new(sender, wake);
        let token = shutdown.clone();
        let thread = thread::Builder::new()
            .name("mcp".to_owned())
            .spawn(move || {
                let reason = match serve(listener, queue, token) {
                    Ok(()) => "MCP stopped".to_owned(),
                    Err(error) => format!("MCP stopped: {error}"),
                };
                guard.finish(reason);
            })
            .map_err(StartError::Thread)?;
        Ok(Self { requests, shutdown, exit, thread: Some(thread) })
    }

    pub fn close(&mut self, limit: Duration) {
        self.shutdown.cancel();
        let deadline = Instant::now() + limit;
        while let Some(thread) = &self.thread {
            while let Ok(pending) = self.requests.try_recv() {
                pending.reply(Err(ToolError::Closed));
            }
            if thread.is_finished() {
                break;
            }
            if Instant::now() >= deadline {
                error!("the MCP thread didn't stop in time");
                return;
            }
            thread::sleep(CLOSE_POLL);
        }
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            error!("the MCP thread panicked");
        }
    }

    #[must_use]
    pub fn address(&self) -> SocketAddr {
        LISTEN_ADDRESS
    }

    #[must_use]
    pub fn next(&self) -> Option<Pending> {
        self.requests.try_recv().ok()
    }

    pub fn exited(&self) -> Option<&str> {
        self.exit.get().map(String::as_str)
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

struct ExitGuard {
    exit: Arc<OnceLock<String>>,
    wake: Wake,
}

impl ExitGuard {
    fn finish(self, reason: String) {
        if self.exit.set(reason).is_err() {
            error!("the MCP thread finished twice");
        }
    }
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if thread::panicking() && self.exit.set("the MCP thread panicked".to_owned()).is_err() {
            error!("the MCP thread finished twice");
        }
        (self.wake)();
    }
}

#[cfg(target_os = "windows")]
fn ensure_winsock() -> io::Result<()> {
    static INIT: OnceLock<Result<(), i32>> = OnceLock::new();
    let result = *INIT.get_or_init(|| {
        let mut data = WSADATA::default();
        // SAFETY: `data` is a valid writable `WSADATA` struct for the duration of the call.
        let code = unsafe { WinSock::WSAStartup(WINSOCK_VERSION_2_2, &mut data) };
        if code == 0 { Ok(()) } else { Err(code) }
    });
    result.map_err(io::Error::from_raw_os_error)
}

#[cfg(target_os = "windows")]
fn last_wsa_error() -> io::Error {
    // SAFETY: `WSAGetLastError` reads thread-local Winsock state with no pointer arguments.
    io::Error::from_raw_os_error(unsafe { WinSock::WSAGetLastError() })
}

#[cfg(target_os = "windows")]
fn create_tcp_socket(family: u16) -> io::Result<(SOCKET, OwnedSocket)> {
    // SAFETY: Winsock is initialized by `ensure_winsock`, and all pointer arguments are null.
    let raw = unsafe {
        WinSock::WSASocketW(
            i32::from(family),
            SOCK_STREAM,
            IPPROTO_TCP,
            ptr::null(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    };
    if raw == INVALID_SOCKET {
        return Err(last_wsa_error());
    }
    // SAFETY: `raw` is a newly created, valid, unowned socket handle from `WSASocketW`.
    let socket = unsafe { OwnedSocket::from_raw_socket(raw as RawSocket) };
    Ok((raw, socket))
}

#[cfg(target_os = "windows")]
fn enable_socket_option(raw: SOCKET, option: i32) -> io::Result<()> {
    let enabled: i32 = 1;
    // SAFETY: `enabled` is valid for `size_of::<i32>()` bytes and outlives the `setsockopt` call.
    let result = unsafe {
        WinSock::setsockopt(
            raw,
            SOL_SOCKET,
            option,
            (&raw const enabled).cast::<u8>(),
            size_of::<i32>() as i32,
        )
    };
    if result == SOCKET_ERROR { Err(last_wsa_error()) } else { Ok(()) }
}

#[cfg(target_os = "windows")]
fn bind_raw(raw: SOCKET, address: SocketAddr) -> io::Result<()> {
    let result = match address {
        SocketAddr::V4(v4) => {
            let addr = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: v4.port().to_be(),
                sin_addr: IN_ADDR {
                    S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes(v4.ip().octets()) },
                },
                sin_zero: [0; 8],
            };
            // SAFETY: `addr` is an initialized `SOCKADDR_IN` matching the byte length.
            unsafe {
                WinSock::bind(
                    raw,
                    (&raw const addr).cast::<SOCKADDR>(),
                    size_of::<SOCKADDR_IN>() as i32,
                )
            }
        }
        SocketAddr::V6(v6) => {
            let addr = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: v6.port().to_be(),
                sin6_flowinfo: v6.flowinfo(),
                sin6_addr: IN6_ADDR { u: IN6_ADDR_0 { Byte: v6.ip().octets() } },
                Anonymous: SOCKADDR_IN6_0 { sin6_scope_id: v6.scope_id() },
            };
            // SAFETY: `addr` is an initialized `SOCKADDR_IN6` matching the byte length.
            unsafe {
                WinSock::bind(
                    raw,
                    (&raw const addr).cast::<SOCKADDR>(),
                    size_of::<SOCKADDR_IN6>() as i32,
                )
            }
        }
    };
    if result == SOCKET_ERROR { Err(last_wsa_error()) } else { Ok(()) }
}

#[cfg(target_os = "windows")]
fn bind_listener(address: SocketAddr) -> io::Result<net::TcpListener> {
    ensure_winsock()?;
    let family = match address {
        SocketAddr::V4(_) => AF_INET,
        SocketAddr::V6(_) => AF_INET6,
    };
    let (raw, socket) = create_tcp_socket(family)?;
    enable_socket_option(raw, SO_EXCLUSIVEADDRUSE)?;
    bind_raw(raw, address)?;
    // SAFETY: `raw` is a valid bound socket owned by `socket` for the duration of this call.
    if unsafe { WinSock::listen(raw, LISTEN_BACKLOG) } == SOCKET_ERROR {
        return Err(last_wsa_error());
    }
    let listener = net::TcpListener::from(socket);
    listener.set_nonblocking(true)?;
    Ok(listener)
}

#[cfg(not(target_os = "windows"))]
fn bind_listener(address: SocketAddr) -> io::Result<net::TcpListener> {
    let listener = net::TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn allowed_hosts_for_port(port: u16) -> Arc<[String]> {
    Arc::from([format!("127.0.0.1:{port}"), format!("localhost:{port}")])
}

fn build_router(queue: Queue, allowed_hosts: Arc<[String]>, shutdown: CancellationToken) -> Router {
    let tools = Tools::new(queue);
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(allowed_hosts.iter().cloned())
        .enforce_origin_validation()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_REQUEST_BYTES)
        .with_cancellation_token(shutdown);
    let service = StreamableHttpService::new(
        move || Ok(tools.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    Router::new()
        .route_service("/mcp", service)
        .layer(middleware::from_fn_with_state(allowed_hosts, validate_request))
}

async fn validate_request(
    State(allowed_hosts): State<Arc<[String]>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if request.uri().authority().is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(host) = host.to_str() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if host.contains('@') || !allowed_hosts.iter().any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (parts, body) = request.into_parts();
    let bytes =
        match time::timeout(BODY_READ_TIMEOUT, body::to_bytes(body, MAX_REQUEST_BYTES)).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        };
    next.run(Request::from_parts(parts, Body::from(bytes))).await
}

fn serve(listener: net::TcpListener, queue: Queue, shutdown: CancellationToken) -> io::Result<()> {
    let runtime = runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async move {
        let listener = TcpListener::from_std(listener)?;
        serve_listener(listener, queue, shutdown).await
    })
}

async fn serve_listener(
    listener: TcpListener,
    queue: Queue,
    shutdown: CancellationToken,
) -> io::Result<()> {
    let port = listener.local_addr()?.port();
    let allowed_hosts = allowed_hosts_for_port(port);
    let calls = CancellationToken::new();
    let router = build_router(queue, allowed_hosts, calls.clone());
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        let permit = tokio::select! {
            () = shutdown.cancelled() => break,
            permit = Arc::clone(&permits).acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => break,
            },
        };
        let stream = tokio::select! {
            () = shutdown.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    debug!(%error, "MCP accept failed");
                    continue;
                }
            },
        };
        while connections.try_join_next().is_some() {}
        let service = TowerToHyperService::new(router.clone());
        let conn_shutdown = shutdown.child_token();
        connections.spawn(serve_connection(stream, service, conn_shutdown, permit));
    }
    drain_connections(&mut connections).await;
    calls.cancel();
    Ok(())
}

async fn serve_connection(
    stream: TcpStream,
    service: TowerToHyperService<Router>,
    shutdown: CancellationToken,
    _permit: OwnedSemaphorePermit,
) {
    let io = TokioIo::new(stream);
    let mut builder = http1::Builder::new();
    builder.timer(TokioTimer::new()).header_read_timeout(HEADER_READ_TIMEOUT);
    let connection = builder.serve_connection(io, service);
    tokio::pin!(connection);
    tokio::select! {
        result = connection.as_mut() => {
            if let Err(error) = result {
                debug!(%error, "MCP connection closed");
            }
        }
        () = shutdown.cancelled() => {
            connection.as_mut().graceful_shutdown();
            if let Ok(Err(error)) = time::timeout(SHUTDOWN_TIMEOUT, connection).await {
                debug!(%error, "MCP connection closed during shutdown");
            }
        }
    }
}

async fn drain_connections(connections: &mut JoinSet<()>) {
    let join_all = async { while connections.join_next().await.is_some() {} };
    if time::timeout(SHUTDOWN_TIMEOUT, join_all).await.is_err() {
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::Notify,
        task::JoinHandle as TaskHandle,
    };
    #[cfg(target_os = "windows")]
    use windows_sys::Win32::Networking::WinSock::SO_REUSEADDR;

    use super::*;
    use crate::{
        request::{Read, Request as McpRequest},
        tools::CALLS_AT_ONCE,
    };

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);
    const GET_STATE_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_state","arguments":{}}}"#;

    struct TestServer {
        address: SocketAddr,
        requests: Receiver<Pending>,
        woken: Arc<Notify>,
        shutdown: CancellationToken,
        task: TaskHandle<io::Result<()>>,
    }

    impl TestServer {
        async fn start() -> Self {
            let std_listener =
                bind_listener(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)))
                    .expect("ephemeral listener failed");
            let address = std_listener.local_addr().expect("local_addr failed");
            let listener = TcpListener::from_std(std_listener).expect("tokio listener failed");
            let (sender, requests) = mpsc::sync_channel(QUEUE_LIMIT);
            let woken = Arc::new(Notify::new());
            let notify = Arc::clone(&woken);
            let queue = Queue::new(sender, Arc::new(move || notify.notify_one()));
            let shutdown = CancellationToken::new();
            let token = shutdown.clone();
            let task = tokio::spawn(serve_listener(listener, queue, token));
            Self { address, requests, woken, shutdown, task }
        }

        async fn next_pending(&self) -> Pending {
            time::timeout(TEST_TIMEOUT, async {
                loop {
                    let notified = self.woken.notified();
                    if let Ok(pending) = self.requests.try_recv() {
                        return pending;
                    }
                    notified.await;
                }
            })
            .await
            .expect("timed out waiting for pending request")
        }

        async fn stop(self) {
            self.shutdown.cancel();
            let result =
                time::timeout(TEST_TIMEOUT, self.task).await.expect("test server didn't stop");
            result.expect("test server task panicked").expect("test server returned error");
        }
    }

    fn http_request(target: &str, headers: &str, body: &str, close: bool) -> String {
        let connection = if close { "Connection: close\r\n" } else { "" };
        let len = body.len();
        format!(
            "POST {target} HTTP/1.1\r\n\
             {headers}\
             Accept: application/json, text/event-stream\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {len}\r\n\
             {connection}\
             \r\n\
             {body}"
        )
    }

    async fn send_request(address: SocketAddr, request: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(address).await.expect("connect failed");
        stream.write_all(request.as_bytes()).await.expect("write failed");
        let mut response = Vec::new();
        time::timeout(TEST_TIMEOUT, stream.read_to_end(&mut response))
            .await
            .expect("timed out reading response")
            .expect("read failed");
        let text = String::from_utf8(response).expect("response wasn't UTF-8");
        let status = text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .expect("missing HTTP status line");
        (status, text)
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn exclusive_listener_rejects_reuseaddr_bind() {
        let listener = bind_listener(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)))
            .expect("exclusive listener failed");
        let address = listener.local_addr().expect("local_addr failed");
        let (raw, _socket) = create_tcp_socket(AF_INET).expect("socket creation failed");
        enable_socket_option(raw, SO_REUSEADDR).expect("setsockopt failed");
        assert!(bind_raw(raw, address).is_err());
    }

    #[tokio::test]
    async fn disallowed_host_is_rejected() {
        let server = TestServer::start().await;
        let port = server.address.port();
        let cases = [
            ("/mcp", "Host: evil.example\r\n".to_owned(), StatusCode::FORBIDDEN.as_u16()),
            ("/mcp", "Host: 127.0.0.1:9999\r\n".to_owned(), StatusCode::FORBIDDEN.as_u16()),
            ("/mcp", format!("Host: user@127.0.0.1:{port}\r\n"), StatusCode::FORBIDDEN.as_u16()),
            (
                &format!("http://127.0.0.1:{port}/mcp"),
                format!("Host: 127.0.0.1:{port}\r\n"),
                StatusCode::BAD_REQUEST.as_u16(),
            ),
        ];
        for (target, host, expected) in cases {
            let request = http_request(target, &host, GET_STATE_BODY, true);
            let (status, _) = send_request(server.address, &request).await;
            assert_eq!(status, expected, "target={target} host={host:?}");
        }
        server.stop().await;
    }

    #[tokio::test]
    async fn duplicate_host_is_rejected() {
        let server = TestServer::start().await;
        let host = server.address;
        let headers = format!("Host: {host}\r\nHost: {host}\r\n");
        let request = http_request("/mcp", &headers, GET_STATE_BODY, true);
        let (status, _) = send_request(server.address, &request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST.as_u16());
        server.stop().await;
    }

    #[tokio::test]
    async fn origin_header_is_rejected() {
        let server = TestServer::start().await;
        let host = server.address;
        let headers = format!("Host: {host}\r\nOrigin: http://{host}\r\n");
        let request = http_request("/mcp", &headers, GET_STATE_BODY, true);
        let (status, _) = send_request(server.address, &request).await;
        assert_eq!(status, StatusCode::FORBIDDEN.as_u16());
        server.stop().await;
    }

    #[tokio::test]
    async fn oversized_body_is_rejected() {
        let server = TestServer::start().await;
        let headers = format!("Host: {}\r\n", server.address);
        let body = " ".repeat(MAX_REQUEST_BYTES + 1);
        let request = http_request("/mcp", &headers, &body, true);
        let (status, _) = send_request(server.address, &request).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE.as_u16());
        server.stop().await;
    }

    #[tokio::test]
    async fn client_disconnect_abandons_pending_request() {
        let server = TestServer::start().await;
        let headers = format!("Host: {}\r\n", server.address);
        let request = http_request("/mcp", &headers, GET_STATE_BODY, false);
        let mut stream = TcpStream::connect(server.address).await.expect("connect failed");
        stream.write_all(request.as_bytes()).await.expect("write failed");
        let pending = server.next_pending().await;
        assert!(!pending.is_abandoned());
        drop(stream);
        time::timeout(TEST_TIMEOUT, async {
            while !pending.is_abandoned() {
                time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("pending request wasn't abandoned after disconnect");
        server.stop().await;
    }

    #[tokio::test]
    async fn ninth_concurrent_tool_call_returns_busy() {
        let server = TestServer::start().await;
        let headers = format!("Host: {}\r\n", server.address);
        let open_request = http_request("/mcp", &headers, GET_STATE_BODY, false);
        let mut streams = Vec::with_capacity(CALLS_AT_ONCE);
        let mut pending = Vec::with_capacity(CALLS_AT_ONCE);
        for _ in 0..CALLS_AT_ONCE {
            let mut stream = TcpStream::connect(server.address).await.expect("connect failed");
            stream.write_all(open_request.as_bytes()).await.expect("write failed");
            streams.push(stream);
            pending.push(server.next_pending().await);
        }
        let ninth = http_request("/mcp", &headers, GET_STATE_BODY, true);
        let (status, response) = send_request(server.address, &ninth).await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(response.contains("\"isError\":true"), "{response}");
        assert!(response.contains("busy:"), "{response}");
        drop(streams);
        drop(pending);
        server.stop().await;
    }

    #[tokio::test]
    async fn get_state_forwards_check_shaders_argument() {
        let server = TestServer::start().await;
        let headers = format!("Host: {}\r\n", server.address);
        let bodies = [
            (GET_STATE_BODY, false),
            (
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_state","arguments":{"check_shaders":true}}}"#,
                true,
            ),
        ];
        for (body, expected) in bodies {
            let request = http_request("/mcp", &headers, body, false);
            let mut stream = TcpStream::connect(server.address).await.expect("connect failed");
            stream.write_all(request.as_bytes()).await.expect("write failed");
            let pending = server.next_pending().await;
            assert_eq!(
                pending.request(),
                &McpRequest::Read(Read::State { check_shaders: expected })
            );
            drop(pending);
            drop(stream);
        }
        let capture_cases = [
            (
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"capture","arguments":{}}}"#,
                None,
            ),
            (
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"capture","arguments":{"check_shaders":false}}}"#,
                Some(false),
            ),
        ];
        for (body, expected) in capture_cases {
            let request = http_request("/mcp", &headers, body, false);
            let mut stream = TcpStream::connect(server.address).await.expect("connect failed");
            stream.write_all(request.as_bytes()).await.expect("write failed");
            let pending = server.next_pending().await;
            assert_matches!(pending.request(), McpRequest::Capture(args) if args.check_shaders == expected);
            drop(pending);
            drop(stream);
        }
        server.stop().await;
    }
}
