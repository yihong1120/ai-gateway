use super::*;
pub(crate) async fn accounts(db: &PgPool) {
    sqlx::query(r#"CREATE TABLE "user"(id text PRIMARY KEY,role text,oauth jsonb)"#)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(r#"INSERT INTO "user" VALUES('alice','user','{"oidc":{"sub":"a"}}'),('bob','user','{"oidc":{"sub":"b"}}')"#).execute(db).await.unwrap();
}
pub(crate) async fn exercise(
    client: &Client,
    base: &str,
    db: &PgPool,
    detail: &str,
    engine: &str,
    files: &std::path::Path,
) {
    let get = |path: &str, user: &str| {
        client
            .get(format!("{base}{path}"))
            .header("cookie", format!("token={user}"))
    };
    let post = |action: &str, user: &str, body: Value| {
        client
            .post(format!("{detail}/{action}"))
            .header("cookie", format!("token={user}"))
            .header("origin", "https://web.example")
            .header("x-company-action", "1")
            .json(&body)
    };
    assert_eq!(
        get("/connections", "other").send().await.unwrap().status(),
        401
    );
    let html = get("/agents", "alice").send().await.unwrap();
    assert_eq!(html.status(), 200);
    assert_eq!(html.headers()["content-security-policy"], CSP);
    assert!(html.text().await.unwrap().contains("/agents/app.js"));
    let key = detail.rsplit('/').next().unwrap();
    let result = json!({"graph_version":31,"web_sources":[{"url":"https://example.org/doc","title":"Company   news","kind":"page_extract","retrieved_at":"now"},{"url":"https://example.org/doc"},{"url":"http://router.local/a"}],"proposals":[{"proposal_id":"p0"}],"resumable":true});
    sqlx::query("UPDATE jobs SET result=$2 WHERE id=$1")
        .bind(engine)
        .bind(result.to_string())
        .execute(db)
        .await
        .unwrap();
    for (id, owner, url, excerpt) in [
        (
            "1",
            "alice",
            "https://example.org/doc",
            " authorised   words ",
        ),
        ("2", "bob", "https://example.org/doc", "another owner"),
    ] {
        sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) VALUES ($1,$2,$3,'fetch_url','test',$4)").bind(owner).bind(engine).bind(id).bind(json!({"results":[{"url":url,"content":excerpt,"retrieved_at":"now"}]}).to_string()).execute(db).await.unwrap();
    }
    let uri = format!("/agents/jobs/{key}/web-sources");
    assert_eq!(get(&uri, "bob").send().await.unwrap().status(), 404);
    let found: Value = get(&uri, "alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(found["sources"].as_array().unwrap().len(), 1);
    assert_eq!(found["sources"][0]["preview"], "authorised words");
    let follow =
        json!({"instruction":"修改「文件」","request_id":uuid::Uuid::new_v4().to_string()});
    assert_eq!(
        post("followup", "bob", follow.clone())
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let (left, right) = tokio::join!(
        post("followup", "alice", follow.clone()).send(),
        post("followup", "alice", follow.clone()).send()
    );
    let left: Value = left.unwrap().json().await.unwrap();
    let right: Value = right.unwrap().json().await.unwrap();
    assert_eq!(left["status"], "queued", "{left}");
    assert_eq!(left["id"], right["id"]);
    let mut alias = follow.clone();
    alias["request_id"] = json!(uuid::Uuid::new_v4().to_string());
    let again: Value = post("followup", "alice", alias)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(left["id"], again["id"]);
    let id = left["id"].as_str().unwrap();
    assert!(files.join(id).is_dir());
    let (payload, aliases): (Value, i32) = sqlx::query_as(
        "SELECT payload::jsonb,cardinality(request_aliases) FROM web_jobs WHERE id=$1",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(payload["references"], json!([key]));
    assert_eq!(payload["manifest"], json!([]));
    assert_eq!(aliases, 1);
    let mut changed = follow.clone();
    changed["instruction"] = json!("different");
    assert_eq!(
        post("followup", "alice", changed)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    sqlx::query("UPDATE web_jobs SET status='awaiting_approval' WHERE id=$1")
        .bind(key)
        .execute(db)
        .await
        .unwrap();
    for decision in [
        Value::Null,
        json!({"bogus":1,"decision":"approve"}),
        json!({"proposal_id":"previous","decision":"approve"}),
    ] {
        assert_eq!(
            post("resume", "alice", json!({"decision":decision}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    let resumed: Value = post(
        "resume",
        "alice",
        json!({"decision":{"proposal_id":"p0","decision":"reject"}}),
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(resumed["status"], "queued", "{resumed}");
    sqlx::query(r#"UPDATE "user" SET oauth='{"oidc":{"sub":"relinked"}}' WHERE id='alice'"#)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(
        post("resume", "alice", json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    sqlx::query(r#"UPDATE "user" SET oauth='{"oidc":{"sub":"a"}}' WHERE id='alice'"#)
        .execute(db)
        .await
        .unwrap();
}
