//! Reconcile committed evidence-file cleanup jobs without holding database locks during I/O.
use sqlx::PgPool;
use std::{io::ErrorKind, path::Path, time::Duration};
use uuid::Uuid;

pub(crate) async fn worker(db: PgPool) {
    let mut failures = 0u32;
    loop {
        if run(&db).await.is_err() {
            failures = failures.saturating_add(1);
        } else {
            failures = 0;
        }
        let delay = if failures == 0 {
            30
        } else {
            (1u64 << failures.min(9)).min(300)
        };
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
}
async fn remove(path: &Path) -> std::io::Result<()> {
    match tokio::fs::metadata(path).await {
        Ok(stat) if stat.is_file() => match tokio::fs::remove_file(path).await {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            other => other,
        },
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
async fn run(db: &PgPool) -> Result<(), sqlx::Error> {
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('site_media_cleanup_jobs') IS NOT NULL")
            .fetch_one(db)
            .await?;
    if !exists {
        return Ok(());
    }
    let token = Uuid::new_v4().to_string();
    let rows:Vec<(i64,String)>=sqlx::query_as("WITH claim AS (SELECT id FROM site_media_cleanup_jobs WHERE completed_at IS NULL AND (lease_expires_at IS NULL OR lease_expires_at<=now()) ORDER BY id LIMIT 100 FOR UPDATE SKIP LOCKED)
       UPDATE site_media_cleanup_jobs j SET lease_token=$1,lease_expires_at=now()+interval '300 seconds',attempt_count=j.attempt_count+1 FROM claim WHERE j.id=claim.id RETURNING j.id,j.path").bind(&token).fetch_all(db).await?;
    for (id, path) in rows {
        let failure = remove(Path::new(&path))
            .await
            .err()
            .map(|e| e.to_string().chars().take(500).collect::<String>());
        sqlx::query("UPDATE site_media_cleanup_jobs SET last_error=$3,lease_token=NULL,completed_at=CASE WHEN $3::text IS NULL THEN now() ELSE NULL END,
            lease_expires_at=CASE WHEN $3::text IS NULL THEN NULL ELSE now()+LEAST(3600,(1<<LEAST(12,attempt_count))) * interval '1 second' END WHERE id=$1 AND lease_token=$2")
            .bind(id).bind(&token).bind(failure).execute(db).await?;
    }
    Ok(())
}
