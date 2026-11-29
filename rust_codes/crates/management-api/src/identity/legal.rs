use crate::{App, Error, err, internal};
use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize)]
pub struct Locale {
    locale: Option<String>,
}
pub async fn documents(
    State(app): State<App>,
    Query(query): Query<Locale>,
) -> Result<Json<Value>, Error> {
    let locale = query
        .locale
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("zh-TW");
    let mut db = app.db.acquire().await.map_err(|_| internal())?;
    Ok(Json(lookup(&mut db, locale).await?))
}
pub(crate) async fn lookup(db: &mut sqlx::PgConnection, locale: &str) -> Result<Value, Error> {
    let rows:Vec<(String,String,String,String)>=sqlx::query_as("SELECT DISTINCT ON (type) type,version,title,content FROM legal_documents WHERE locale IN ($1,'zh-TW') AND type IN ('terms','privacy','ai_terms') AND is_active AND effective_at<=now() ORDER BY type,(locale=$1) DESC,effective_at DESC,created_at DESC,id DESC")
        .bind(locale).fetch_all(db).await.map_err(|_|internal())?;
    let mut docs = json!({});
    for (kind, version, title, content) in rows {
        docs[kind] = json!({"version":version,"title":title,"content":content})
    }
    let missing: Vec<_> = ["terms", "privacy", "ai_terms"]
        .into_iter()
        .filter(|k| docs.get(k).is_none())
        .collect();
    if !missing.is_empty() {
        return Err(err(
            404,
            json!({"code":"legal_documents_not_found","missing":missing}),
        ));
    }
    Ok(docs)
}
