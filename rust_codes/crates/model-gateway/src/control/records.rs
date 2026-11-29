use crate::{ApiResult, Service, now, unavailable};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};

pub async fn transaction(state: &Service) -> ApiResult<Transaction<'_, Postgres>> {
    state.db.pool.begin().await.map_err(|_| unavailable())
}
pub async fn get(db: &mut PgConnection, kind: &str, id: &str) -> ApiResult<Option<Value>> {
    sqlx::query_scalar("SELECT data FROM records WHERE kind=$1 AND id=$2 FOR UPDATE")
        .bind(kind)
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(|_| unavailable())
}
pub async fn read(state: &Service, kind: &str, id: &str) -> ApiResult<Option<Value>> {
    sqlx::query_scalar("SELECT data FROM records WHERE kind=$1 AND id=$2")
        .bind(kind)
        .bind(id)
        .fetch_optional(&state.db.pool)
        .await
        .map_err(|_| unavailable())
}
pub async fn put(db: &mut PgConnection, kind: &str, row: &Value) -> ApiResult<()> {
    sqlx::query("INSERT INTO records(kind,id,subject,data) VALUES ($1,$2,$3,$4) ON CONFLICT(kind,id) DO UPDATE SET subject=excluded.subject,data=excluded.data").bind(kind).bind(s(row,"id")?).bind(s(row,"subject")?).bind(row).execute(db).await.map_err(|_|unavailable())?;
    Ok(())
}
pub async fn audit(db: &mut PgConnection, row: &Value, event: &str) -> ApiResult<()> {
    sqlx::query("INSERT INTO audit(at,event,subject,device) VALUES ($1,$2,$3,$4)")
        .bind(now())
        .bind(event)
        .bind(s(row, "subject")?)
        .bind(s(row, "id")?)
        .execute(db)
        .await
        .map_err(|_| unavailable())?;
    Ok(())
}
pub fn s<'a>(row: &'a Value, key: &str) -> ApiResult<&'a str> {
    row[key].as_str().ok_or_else(unavailable)
}
pub fn t(row: &Value, key: &str) -> ApiResult<i64> {
    row[key].as_i64().ok_or_else(unavailable)
}
