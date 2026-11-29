use super::{Error, Session};
use axum::{
    body::{Body, Bytes},
    extract::{Form, Query},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use futures::stream;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, convert::Infallible};
use tokio::fs::File;

async fn dsm(headers: HeaderMap, Form(fields): Form<HashMap<String, String>>) -> Response {
    if fields["api"] == "SYNO.API.Auth" && fields["method"] == "login" {
        return (
            [(header::SET_COOKIE, "id=fixture; Path=/")],
            Json(json!({"success": true, "data": {"sid": "fixture"}})),
        )
            .into_response();
    }
    assert_eq!(fields["api"], "SYNO.FileStation.Download");
    assert_eq!(fields["method"], "download");
    assert_eq!(headers[header::COOKIE], "id=fixture");
    assert_eq!(headers[header::ACCEPT_ENCODING], "identity");
    match fields["path"].as_str() {
        r#"["/share/good"]"# => {
            let chunks = [vec![b'x'; 300_000], b"end".to_vec()]
                .into_iter()
                .map(|c| Ok::<_, Infallible>(Bytes::from(c)));
            Response::new(Body::from_stream(stream::iter(chunks)))
        }
        r#"["/share/hinted"]"# => (StatusCode::OK, "abc").into_response(),
        r#"["/share/short"]"# | r#"["/share/extra"]"# => Response::new(Body::from_stream(
            stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"abc"))]),
        )),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn probe(headers: HeaderMap, Query(fields): Query<HashMap<String, String>>) -> Response {
    assert_eq!(headers[header::COOKIE], "id=fixture");
    assert_eq!(headers[header::RANGE], "bytes=0-3");
    assert_eq!(fields["api"], "SYNO.FileStation.Download");
    let signature = Bytes::from_static(b"PK\x03\x04");
    match fields["path"].as_str() {
        r#"["/share/full"]"# => (StatusCode::OK, b"PK\x03\x04data".to_vec()).into_response(),
        r#"["/share/partial"]"# => (
            StatusCode::PARTIAL_CONTENT,
            [(header::CONTENT_RANGE, "bytes 0-3/8")],
            signature,
        )
            .into_response(),
        r#"["/share/wrong-range"]"# => (
            StatusCode::PARTIAL_CONTENT,
            [(header::CONTENT_RANGE, "bytes 4-7/8")],
            signature,
        )
            .into_response(),
        r#"["/share/json"]"# => Json(json!({"success":false})).into_response(),
        r#"["/share/html"]"# => (StatusCode::OK, "denied!!").into_response(),
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

#[tokio::test]
async fn streams_the_authenticated_file_and_checks_both_declared_and_actual_size() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let server = tokio::spawn(async move {
        let router = Router::new().route("/webapi/entry.cgi", post(dsm).get(probe));
        axum::serve(listener, router).await.unwrap();
    });
    let session = Session::connect(&origin).unwrap();
    session.login("owner", "fixture").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("complete");
    let mut output = File::create_new(&path).await.unwrap();
    let mut received = Vec::new();
    let sha = session
        .download_with_progress("/share/good", 300_003, 300_003, &mut output, |n| {
            received.push(n)
        })
        .await
        .unwrap();
    assert_eq!(received.last(), Some(&300_003));
    assert!(received.windows(2).all(|pair| pair[0] < pair[1]));
    let mut expected = vec![b'x'; 300_000];
    expected.extend_from_slice(b"end");
    assert_eq!(sha, format!("{:x}", Sha256::digest(&expected)));
    assert_eq!(tokio::fs::read(&path).await.unwrap(), expected);

    for (case, allowed) in [
        ("partial", true),
        ("full", true),
        ("wrong-range", false),
        ("json", false),
        ("html", false),
        ("denied", false),
    ] {
        let result = session
            .verify_presentation_access(&format!("/share/{case}"), 8)
            .await;
        assert_eq!(result.is_ok(), allowed, "{case}");
    }
    for (case, size, limit, over_limit) in [
        ("hinted", 4, 4, false),
        ("short", 4, 4, false),
        ("extra", 2, 4, true),
        ("never-requested", 5, 4, true),
    ] {
        let mut output = File::from_std(tempfile::tempfile().unwrap());
        let error = session
            .download_to(&format!("/share/{case}"), size, limit, &mut output)
            .await
            .unwrap_err();
        assert!(
            matches!(
                (over_limit, error),
                (true, Error::TooLarge) | (false, Error::Remote)
            ),
            "{case}"
        );
    }
    server.abort();
}
