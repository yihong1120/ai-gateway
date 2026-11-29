use super::*;
use company_agent::public_sources::{public_host, URI};
use std::collections::HashMap;
fn compact(s: &str, limit: usize) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}
pub(super) async fn list(
    State(s): State<App>,
    Path(key): Path<String>,
    h: HeaderMap,
) -> Api<Json<Value>> {
    let owner = s.owner(&h).await?;
    let (job, metadata):(Option<String>,Option<Value>)=sqlx::query_as("SELECT j.id,j.result::jsonb->'web_sources' FROM web_jobs w LEFT JOIN jobs j ON j.id=w.engine_job AND j.owner=w.owner WHERE w.id=$1 AND w.owner=$2 AND w.kind='company'").bind(key).bind(&owner).fetch_optional(&s.db).await.map_err(|_|DB)?.ok_or(MISSING)?;
    let mut urls = Vec::new();
    let mut kinds = Vec::new();
    let mut times = Vec::new();
    let mut sources = Vec::new();
    let mut indices = HashMap::new();
    for item in metadata
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(url) = item["url"].as_str() else {
            continue;
        };
        let Some(host) = public_host(url) else {
            continue;
        };
        if indices.contains_key(url) {
            continue;
        }
        let kind = item["kind"].as_str().unwrap_or("");
        let (kind, receipt) = match kind {
            "search_snippet" => (kind, "search_web"),
            "page_extract" => (kind, "fetch_url"),
            _ => ("", ""),
        };
        let title = compact(
            item["title"].as_str().filter(|t| *t != url).unwrap_or(""),
            300,
        );
        let time = compact(item["retrieved_at"].as_str().unwrap_or(""), 64);
        indices.insert(url.to_owned(), sources.len());
        urls.push(url.to_owned());
        kinds.push(receipt);
        times.push(time.clone());
        sources.push(json!({"url":utf8_percent_encode(url, URI).to_string(),"title":if title.is_empty(){host}else{title},"kind":kind,"retrieved_at":time,"preview":""}));
        if sources.len() == 128 {
            break;
        }
    }
    if !sources.is_empty() {
        let rows: Vec<(String, String)> = sqlx::query_as(include_str!("source-previews.sql"))
            .bind(urls)
            .bind(kinds)
            .bind(times)
            .bind(owner)
            .bind(job)
            .fetch_all(&s.db)
            .await
            .map_err(|_| DB)?;
        for (url, content) in rows {
            if let Some(index) = indices.get(&url) {
                sources[*index]["preview"] = json!(compact(&content, 360));
            }
        }
    }
    Ok(Json(json!({"sources":sources})))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hides_private_and_credentialed_urls() {
        for url in [
            "http://127.1/x",
            "http://metadata.internal/x",
            "https://example.com/x?access%5ftoken=a",
            "http://@example.com",
            "https://example.com:444",
            "http://198.18.0.1",
        ] {
            assert!(public_host(url).is_none(), "{url}");
        }
        assert_eq!(
            public_host("https://Example.com/公文"),
            Some("example.com".into())
        );
    }
}
