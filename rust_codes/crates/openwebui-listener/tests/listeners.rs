use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{Response, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use hyper_util::rt::TokioIo;
use openwebui_listener::{Ports, serve};
use serde_json::json;
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
};
use tokio_stream::wrappers::ReceiverStream;

async fn reserve() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
}

async fn websocket(mut request: Request) -> Response<Body> {
    let upgraded = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        let mut socket = TokioIo::new(upgraded.await.unwrap());
        let mut input = [0u8; 4];
        socket.read_exact(&mut input).await.unwrap();
        socket.write_all(&input).await.unwrap();
    });
    (
        StatusCode::SWITCHING_PROTOCOLS,
        [
            (header::CONNECTION, "upgrade"),
            (header::UPGRADE, "websocket"),
            (header::SEC_WEBSOCKET_ACCEPT, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        ],
    )
        .into_response()
}

#[tokio::test]
async fn both_loopback_sockets_forward_http_and_websocket_with_the_host_authority() {
    let (browser, private, host, private_host) = (
        reserve().await,
        reserve().await,
        reserve().await,
        reserve().await,
    );
    let ports = Ports {
        browser: browser.local_addr().unwrap().port(),
        private: Some(private.local_addr().unwrap().port()),
        host: host.local_addr().unwrap().port(),
        private_host: Some(private_host.local_addr().unwrap().port()),
        agent: Some(private_host.local_addr().unwrap().port()),
        mcp: Some(private_host.local_addr().unwrap().port()),
        workbench: Some(private_host.local_addr().unwrap().port()),
        identity: Some(private_host.local_addr().unwrap().port()),
    };
    let (send_chunk, chunks) = mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    let chunks = std::sync::Arc::new(tokio::sync::Mutex::new(Some(chunks)));
    let host_routes = Router::new()
        .route(
            "/api/v1/auths/",
            get(|request: Request| async move {
                match request
                    .headers()
                    .get(header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                {
                    Some("token=member") => {
                        Json(json!({"id":"owner","role":"user"})).into_response()
                    }
                    Some("token=pending") => {
                        Json(json!({"id":"owner","role":"pending"})).into_response()
                    }
                    _ => StatusCode::UNAUTHORIZED.into_response(),
                }
            }),
        )
        .route(
            "/events",
            get(move || {
                let chunks = chunks.clone();
                async move {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(ReceiverStream::new(
                            chunks.lock().await.take().unwrap(),
                        )))
                        .unwrap()
                }
            }),
        )
        .route(
            "/original-hook",
            post(|request: Request| async move {
                assert_eq!(request.headers()["x-eip-action"], "1");
                assert_eq!(request.headers()["origin"], "https://webui.example");
                assert_eq!(request.headers()[header::COOKIE], "token=member");
                assert_eq!(request.uri().query(), Some("test=1"));
                assert!(!request.headers().contains_key("x-connection-note"));
                let data = to_bytes(request.into_body(), 1024).await.unwrap();
                assert_eq!(data, r#"{"file_id":"sample"}"#);
                StatusCode::ACCEPTED
            }),
        )
        .route(
            "/static/loader.js",
            get(|| async { "window.hostLoaded = true;" }),
        )
        .fallback(|| async { "browser upstream" });
    let host_job = tokio::spawn(async move { axum::serve(host, host_routes).await.unwrap() });
    let private_routes = Router::new()
        .route("/api/visionnaire/chat/ws", get(websocket))
        .fallback(|| async { "private upstream" });
    let bff_job =
        tokio::spawn(async move { axum::serve(private_host, private_routes).await.unwrap() });
    drop((browser, private));
    let (stop, rx) = watch::channel(false);
    let edge = tokio::spawn(serve(ports, rx));
    let public = format!("http://127.0.0.1:{}", ports.browser);
    let bff = format!("http://127.0.0.1:{}", ports.private.unwrap());
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while TcpStream::connect((Ipv4Addr::LOCALHOST, ports.browser))
            .await
            .is_err()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let asset = client
        .get(format!("{public}/static/loader.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(asset.headers()["cache-control"], "no-store");
    let js = asset.bytes().await.unwrap();
    assert!(js.starts_with(b"window.hostLoaded = true;\n;\n"));
    assert!(js.ends_with(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../company_agent/ui/status_history.js"
    ))));

    for suffix in [
        "/api/visionnaire/chat",
        "/api/visionnaire/chat/v1/chats",
        "/api/visionnaire%2Fchat/v1/chats",
    ] {
        let reply = client
            .get(format!("{public}{suffix}"))
            .header("host", format!("127.0.0.1:{}", ports.private.unwrap()))
            .header("x-forwarded-port", ports.private.unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 404);
        assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            client
                .get(format!("{bff}{suffix}"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "private upstream"
        );
    }
    for path in [
        "/",
        "/api/visionnaire/chatty",
        "/eip",
        "/internal/company-mcp",
    ] {
        assert_eq!(
            client
                .get(format!("{bff}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    assert_eq!(
        client
            .get(format!("{public}/normal"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "browser upstream"
    );
    for (path, method, expected) in [
        ("/api/v1/eip/documents", "POST", "private upstream"),
        ("/api/v1/eip/attachments", "POST", "private upstream"),
        ("/api/v1/eip/process", "POST", "private upstream"),
        ("/api/v1/eip/jobs/id", "GET", "private upstream"),
        ("/api/v1/eip/status", "GET", "private upstream"),
        ("/api/v1/eip/confirm", "POST", "private upstream"),
        ("/connections/identity", "GET", "private upstream"),
        ("/connections/users", "GET", "private upstream"),
        ("/api/v1/auths/update/password", "POST", "private upstream"),
        ("/api/v1/auths/add", "POST", "private upstream"),
        ("/api/v1/users/id/update", "POST", "private upstream"),
        ("/api/v1/users/id", "DELETE", "private upstream"),
        ("/api/v1/users/id", "GET", "browser upstream"),
        ("/api/v1/users/id/view/update", "POST", "browser upstream"),
        ("/agents/mcp", "GET", "private upstream"),
        ("/agents/mcp/app.js", "GET", "private upstream"),
        ("/agents/mcp/status", "GET", "private upstream"),
        ("/agents/mcp/access", "POST", "private upstream"),
        ("/agents/mcp/operations/id", "GET", "private upstream"),
        (
            "/agents/mcp/operations/id/start",
            "POST",
            "private upstream",
        ),
        ("/agents/mcp/operations/id/start", "GET", "browser upstream"),
        ("/agents/mcp/anything", "POST", "browser upstream"),
        ("/agents/jobs", "GET", "private upstream"),
        ("/agents/jobs/id", "GET", "private upstream"),
        ("/agents/artifacts/id", "GET", "private upstream"),
        ("/agents/jobs/id/cancel", "POST", "private upstream"),
        ("/agents/jobs/id/followup", "POST", "private upstream"),
        ("/agents/jobs/id/web-sources", "GET", "private upstream"),
    ] {
        let request = client.request(method.parse().unwrap(), format!("{public}{path}"));
        assert_eq!(
            request.send().await.unwrap().text().await.unwrap(),
            expected
        );
    }
    assert_eq!(
        client
            .get(format!("{public}/internal/company-mcp/private"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let redirect = client
        .get(format!(
            "{public}/eip?csv=12345678-1234-4321-8765-123456789abc"
        ))
        .header("x-user-role", "admin")
        .send()
        .await
        .unwrap();
    assert_eq!(redirect.status(), 303);
    assert_eq!(
        redirect.headers()[header::LOCATION],
        "/auth?redirect=%2Feip%3Fcsv%3D12345678-1234-4321-8765-123456789abc"
    );
    assert_eq!(
        client
            .get(format!("{public}/eip/"))
            .header(header::COOKIE, "token=pending")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let dashboard = client
        .get(format!("{public}/eip/"))
        .header(header::COOKIE, "token=member")
        .send()
        .await
        .unwrap();
    assert_eq!(dashboard.status(), 200);
    assert!(
        dashboard
            .headers()
            .contains_key(header::CONTENT_SECURITY_POLICY)
    );
    assert!(dashboard.text().await.unwrap().contains("EIP 公文工作台"));
    let preview = client
        .post(format!("{public}/original-hook?test=1"))
        .header(header::COOKIE, "token=member")
        .header("x-eip-action", "1")
        .header("origin", "https://webui.example")
        .header("connection", "x-connection-note")
        .header("x-connection-note", "remove")
        .body(r#"{"file_id":"sample"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(preview.status(), 202);
    send_chunk
        .send(Ok(Bytes::from_static(b"data: 1\n\n")))
        .await
        .unwrap();
    let mut stream = client.get(format!("{public}/events")).send().await.unwrap();
    assert_eq!(
        stream.chunk().await.unwrap().unwrap().as_ref(),
        b"data: 1\n\n"
    );
    send_chunk
        .send(Ok(Bytes::from_static(b"data: 2\n\n")))
        .await
        .unwrap();
    drop(send_chunk);
    assert_eq!(
        stream.chunk().await.unwrap().unwrap().as_ref(),
        b"data: 2\n\n"
    );
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, ports.private.unwrap()))
        .await
        .unwrap();
    socket.write_all(b"GET /api/visionnaire/chat/ws HTTP/1.1\r\nHost: example\r\nConnection: upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").await.unwrap();
    let mut header_bytes = Vec::new();
    while !header_bytes.ends_with(b"\r\n\r\n") {
        header_bytes.push(socket.read_u8().await.unwrap());
    }
    assert!(header_bytes.starts_with(b"HTTP/1.1 101"));
    socket.write_all(b"test").await.unwrap();
    let mut echo = [0u8; 4];
    socket.read_exact(&mut echo).await.unwrap();
    assert_eq!(&echo, b"test");
    drop((socket, client, stream));
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), edge)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    host_job.abort();
    bff_job.abort();
}

#[tokio::test]
async fn failed_private_bind_releases_the_public_listener() {
    let private = reserve().await;
    let browser = reserve().await;
    let port = browser.local_addr().unwrap().port();
    drop(browser);
    let (_stop, rx) = watch::channel(false);
    assert!(
        serve(
            Ports {
                browser: port,
                private: Some(private.local_addr().unwrap().port()),
                host: 1,
                private_host: None,
                agent: None,
                mcp: None,
                workbench: None,
                identity: None,
            },
            rx
        )
        .await
        .is_err()
    );
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
}
