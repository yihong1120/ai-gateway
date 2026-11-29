use super::*;
#[tokio::test]
#[ignore = "requires the isolated native_mcp_analysis.py PostgreSQL, EIP and model fixtures"]
async fn native_paid_mcp_fixture() -> Result<()> {
    let opts: PgConnectOptions = std::env::var("DATABASE_URL")?.parse()?;
    let eip = PgPoolOptions::new()
        .connect_with(opts.clone().options([("search_path", "eip")]))
        .await?;
    let opts = opts.options([("search_path", "company_agent")]);
    let engine = Engine::load(opts.clone())
        .await?
        .context("missing fixture engine")?;
    let mut worker = Worker::load(&engine)
        .await?
        .context("missing fixture worker")?;
    worker.accounts = company_netask::AccountStore::for_loopback_test(
        eip,
        company_netask::AccountStore::key_path()?,
        std::env::var("TEST_EIP_PORT")?.parse()?,
    );
    let id = std::env::var("TEST_MCP_JOB")?;
    use sqlx::Connection;
    use std::sync::Arc;
    let schema = "company_agent";
    let mut db = sqlx::PgConnection::connect_with(&opts).await?;
    let sweep = crate::snapshot_sweep::prepare(schema, engine.database(), true)?;
    let lease = company_agent::runtime::mcp_worker_key(schema, &worker.contract, true);
    let engine = Arc::new(engine);
    let worker = Arc::new(worker);
    timeout(
        Duration::from_secs(20),
        crate::run(
            &mut db,
            &mut None,
            Some(engine.clone()),
            Some(worker.clone()),
            None,
            schema,
            true,
            Some(sweep),
        ),
    )
    .await??;
    ensure!(
        company_agent::runtime::worker_ready(&mut db, lease).await?,
        "missing native worker lease"
    );
    ensure!(
        worker.process(&engine, "owner", &id).await.is_err(),
        "completed operation replayed"
    );
    Ok(())
}
