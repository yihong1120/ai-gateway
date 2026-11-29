//! Runs against the independent cluster initialized by tests/mcp_model_contract.py.
use super::*;
use axum::{routing::post, Router};
use std::sync::atomic::{AtomicUsize, Ordering};

async fn exchange(relay: &Transport, mut header: Value, body: Option<&Value>) -> Result<Value> {
    header["token"] = json!(relay.token);
    let mut socket = UnixStream::connect(&relay.path).await?;
    let meta = serde_json::to_vec(&header)?;
    socket.write_u32(meta.len() as u32).await?;
    socket.write_all(&meta).await?;
    if let Some(body) = body {
        let body = serde_json::to_vec(body)?;
        socket.write_u32(body.len() as u32).await?;
        socket.write_all(&body).await?;
    }
    let meta = frame(&mut socket, META_CAP).await?;
    let _response = frame(&mut socket, BODY_CAP).await?;
    Ok(serde_json::from_slice(&meta)?)
}

#[tokio::test]
#[ignore = "requires the disposable MCP model-transport database"]
async fn paid_mcp_operation_rechecks_current_confirmation_and_grant() -> Result<()> {
    let opts: PgConnectOptions = std::env::var("DATABASE_URL")?.parse()?;
    let opts = opts.options([("search_path", "company_agent")]);
    let db = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts.clone())
        .await?;
    let mut fixture = db.begin().await?;
    sqlx::raw_sql(include_str!("mcp_model_scope_test.sql"))
        .execute(&mut *fixture)
        .await?;
    fixture.commit().await?;

    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let peer = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let base = format!("http://{}/v1", peer.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(
            peer,
            Router::new().route(
                "/v1/chat/completions",
                post(move || async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    "{}"
                }),
            ),
        )
        .await
        .unwrap()
    });
    let transport = Transport::bind(opts, None).await?;
    let configured = exchange(
        &transport,
        json!({"op":"configure","key":"fixture-key","base":base}),
        None,
    )
    .await?;
    assert_eq!(configured["configured"], true);
    let request = json!({"op":"request","owner":"owner","subject":"subject","job":"6d295979-16fd-48b1-8483-78c42726e2c2",
        "url":format!("{base}/chat/completions"),"headers":[["authorization","Bearer fixture-key"]],"read_ms":2000,"connect_ms":2000});
    let body = json!({"user":"subject","model":"fixture","messages":[],"stream":false,"num_retries":0,"max_fallbacks":0,
       "fallbacks":[],"metadata":{"spend_logs_metadata":{"ai_usage_source":"company_agent"}}});
    assert_eq!(
        exchange(&transport, request.clone(), Some(&body)).await?["status"],
        200
    );
    for (changed, restore) in [
        (
            "UPDATE mcp_grants SET enabled=false",
            "UPDATE mcp_grants SET enabled=true",
        ),
        (
            "UPDATE mcp_grants SET revision='new'",
            "UPDATE mcp_grants SET revision='r'",
        ),
        (
            "UPDATE mcp_grants SET updated=0",
            "UPDATE mcp_grants SET updated=extract(epoch FROM clock_timestamp())",
        ),
        (
            "UPDATE mcp_operations SET web_job=NULL",
            "UPDATE mcp_operations SET web_job='6d295979-16fd-48b1-8483-78c42726e2c2'",
        ),
        (
            "UPDATE web_jobs SET cancel_requested=true",
            "UPDATE web_jobs SET cancel_requested=false",
        ),
        (
            "UPDATE eip.accounts SET generation='other'",
            "UPDATE eip.accounts SET generation='saved'",
        ),
        (
            "UPDATE public.\"user\" SET role='pending'",
            "UPDATE public.\"user\" SET role='user'",
        ),
        (
            "UPDATE model_attempts SET attempts=0",
            "UPDATE model_attempts SET attempts=1",
        ),
        (
            "UPDATE mcp_operations SET payload='{\"instruction\":\"different\"}'",
            "UPDATE mcp_operations SET payload='{\"instruction\":\"review\"}'",
        ),
    ] {
        sqlx::query(changed).execute(&db).await?;
        assert_eq!(
            exchange(&transport, request.clone(), Some(&body)).await?["error"],
            "invalid_request",
            "{changed}"
        );
        sqlx::query(restore).execute(&db).await?;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
    Ok(())
}
