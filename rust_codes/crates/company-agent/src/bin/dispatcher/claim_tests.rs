use super::*;

async fn take(
    db: &mut PgConnection,
    active: &mut HashMap<String, Job>,
    query: &str,
) -> Result<Option<(String, bool)>> {
    let next = claim(db, 1, &["company"], active, query).await?;
    Ok(next.map(|(id, job)| {
        let read = job.concurrent_read;
        assert!(active.insert(id.clone(), job).is_none());
        (id, read)
    }))
}

#[tokio::test]
#[ignore = "uses the private PostgreSQL instance in postgres-contract.sh"]
async fn postgres_owner_read_claims() -> Result<()> {
    let opts = std::env::var("COMPANY_AGENT_TEST_DSN")?
        .parse::<PgConnectOptions>()?
        .options([("search_path", "company_agent_test")]);
    let mut db = PgConnection::connect_with(&opts).await?;
    sqlx::raw_sql(
        "CREATE TEMP TABLE web_jobs (LIKE company_agent_test.web_jobs INCLUDING ALL);
         CREATE TEMP TABLE rust_agent_chat_v1(owner text,job text);
         CREATE TEMP TABLE rust_agent_handoffs_v1(owner text,job text);",
    )
    .execute(&mut db)
    .await?;
    let classification = format!(
        "SELECT ({}) IS TRUE FROM (SELECT 'company'::text AS kind, NULL::text AS engine_job,
         jsonb_build_object('operation','run','nas_binding_revision','fixture','instruction',$1::text) AS payload) w",
        company_agent::runtime::concurrent_file_read()
    );
    for (question, expected) in [
        ("1150813-P7節塊鋼筋進料單.pdf內容是啥", true),
        (
            "「古坑_簡報 260717/A+B+C+D完整版_工程簡報.pptx」的內容是什麼？",
            true,
        ),
        ("請讀取 圖說資料夾/bridge plan 3.pdf。", true),
        ("What's in \"Project files/Bridge 01.pdf\"?", true),
        ("Please summarise project notes.docx.", true),
        ("請將甲.pdf 摘要為乙.docx", false),
        ("摘要甲.pdf 並研究最新規定", false),
        ("請讀取甲.pdf後上網查證", false),
        ("請上網搜尋甲.pdf內容是啥", false),
        ("What's in the attached image and survey.pdf?", false),
        ("先請 EIP 寄送甲.pdf內容是啥", false),
        ("摘要舊檔.pdf到新檔.docx", false),
    ] {
        let read: bool = sqlx::query_scalar(&classification)
            .bind(question)
            .fetch_one(&mut db)
            .await?;
        assert_eq!(read, expected, "{question}");
    }
    for (i, (id, owner, instruction)) in [
        ("deck", "alice", "簡報.pptx內容是啥"),
        ("pdf", "alice", "報表.pdf內容是啥"),
        ("table", "alice", "請讀取報表.xlsx"),
        ("publish", "alice", "請讀取報表.pdf 並寄出"),
        ("doc", "alice", "請讀取來源.docx"),
        ("other", "bob", "摘要彙整.pdf"),
    ]
    .into_iter()
    .enumerate()
    {
        let payload = json!({"operation":"run","instruction":instruction,"manifest":[],
            "nas_binding_revision":"0123456789abcdef0123456789abcdef"});
        sqlx::query("INSERT INTO web_jobs(id,owner,subject,chat,request_id,request_hash,status,payload,progress,created)
            VALUES ($1,$2,'subject','room',$1,'fixture','queued',$3,'',$4)")
            .bind(id).bind(owner).bind(payload.to_string()).bind(i as f64)
            .execute(&mut db).await?;
    }
    let native = company_agent::runtime::worker_predicate(true, true);
    let parallel = claim_query(&native, true, true);
    let mut active = HashMap::new();
    for id in ["deck", "other", "pdf"] {
        // A newly arrived owner gets a turn before Alice takes her second slot.
        assert_eq!(
            take(&mut db, &mut active, &parallel).await?,
            Some((id.into(), true))
        );
    }
    assert!(take(&mut db, &mut active, &parallel).await?.is_none());

    sqlx::query("UPDATE web_jobs SET status='cancelled' WHERE id='deck'")
        .execute(&mut db)
        .await?;
    assert!(take(&mut db, &mut active, &parallel).await?.is_none());
    active.remove("deck");
    assert_eq!(
        take(&mut db, &mut active, &parallel).await?,
        Some(("table".into(), true))
    );
    sqlx::query("UPDATE web_jobs SET status='done' WHERE id='table'")
        .execute(&mut db)
        .await?;
    active.remove("table");
    // The earlier send request is an exclusive barrier to another independent read.
    assert!(take(&mut db, &mut active, &parallel).await?.is_none());
    active.remove("pdf");
    // The dispatcher never assumes that an unrecognised running row is read-only.
    assert!(take(&mut db, &mut active, &parallel).await?.is_none());
    sqlx::query("UPDATE web_jobs SET status='done' WHERE id='pdf'")
        .execute(&mut db)
        .await?;
    assert_eq!(
        take(&mut db, &mut active, &parallel).await?,
        Some(("publish".into(), false))
    );
    assert!(take(&mut db, &mut active, &parallel).await?.is_none());

    for (native_only, parallel_reads) in [(false, true), (true, false)] {
        active.clear();
        sqlx::query("UPDATE web_jobs SET status='queued',started=NULL")
            .execute(&mut db)
            .await?;
        let serial = claim_query(&native, native_only, parallel_reads);
        assert_eq!(
            take(&mut db, &mut active, &serial).await?,
            Some(("deck".into(), false))
        );
        assert_eq!(
            take(&mut db, &mut active, &serial).await?,
            Some(("other".into(), false))
        );
        assert!(take(&mut db, &mut active, &serial).await?.is_none());
    }
    Ok(())
}
