//! Administrator-configured, owner-authorised read-only MCP tools for the knowledge specialist.
use super::{Engine, Input};
use anyhow::{bail, ensure, Context, Result};
use reqwest::{header::HeaderMap, Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, time::Duration};
use zeroize::Zeroizing;

const MAX: usize = 1_048_576;
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Server {
    name: String,
    url: String,
    allowed_tools: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Spec {
    server: Server,
    name: String,
    alias: String,
    description: String,
    schema: Value,
    fingerprint: String,
}
impl Spec {
    pub(super) fn alias(&self) -> &str {
        &self.alias
    }
    pub(super) fn function(&self) -> Value {
        json!({"type":"function","function":{"name":self.alias,"description":self.description,"parameters":self.schema}})
    }
}
pub(super) struct Federation {
    servers: Vec<Server>,
    sessions: webui_identity::host::BackgroundSessions,
    client: Client,
}
fn valid_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let Some((_, rest)) = raw.split_once("://") else {
        return false;
    };
    let path = rest.split_once('/').map(|p| p.1).unwrap_or("");
    raw.len() <= 2000
        && !raw.contains(['\\', '?', '#'])
        && !raw.chars().any(|c| c.is_control() || c.is_whitespace())
        && !path.contains('%')
        && !path.contains("//")
        && !path.split('/').any(|p| matches!(p, "." | ".."))
        && !rest
            .split('/')
            .next()
            .is_some_and(|authority| authority.contains('@'))
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some()
        && (url.scheme() == "https"
            || url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}
fn configuration(v: &Value) -> Result<Vec<Server>> {
    if v.is_null() {
        return Ok(vec![]);
    }
    let mut servers: Vec<Server> = serde_json::from_value(v.clone())?;
    let mut names = HashSet::new();
    ensure!(servers.len() <= 8, "too many MCP endpoints");
    for s in &mut servers {
        ensure!(
            (1..=16).contains(&s.name.len())
                && s.name.starts_with(|c: char| c.is_ascii_lowercase())
                && s.name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                && names.insert(s.name.clone()),
            "invalid MCP server name"
        );
        ensure!(valid_url(&s.url), "invalid fixed MCP endpoint");
        s.url = Url::parse(&s.url)?.as_str().trim_end_matches('/').into();
        let mut tools = HashSet::new();
        ensure!(
            (1..=100).contains(&s.allowed_tools.len())
                && s.allowed_tools.iter().all(|n| (1..=128).contains(&n.len())
                    && n.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                    && n.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
                    && tools.insert(n)),
            "invalid tool allowlist"
        );
    }
    Ok(servers)
}
fn runtime_name(server: &str, name: &str) -> String {
    let prefix = format!("external_{server}_");
    let mut normalized = name.replace('.', "_");
    let hash = format!("{:x}", Sha256::digest(name.as_bytes()));
    if normalized != name || prefix.len() + normalized.len() > 64 {
        normalized.truncate(64 - prefix.len() - 9);
        format!("{prefix}{normalized}_{}", &hash[..8])
    } else {
        format!("{prefix}{normalized}")
    }
}
fn local_schema(v: &Value) -> bool {
    match v {
        Value::Object(items) => items.iter().all(|(key, child)| {
            key != "$id"
                && (!matches!(key.as_str(), "$ref" | "$dynamicRef" | "$recursiveRef")
                    || child.as_str().is_some_and(|s| s.starts_with('#')))
                && local_schema(child)
        }),
        Value::Array(items) => items.iter().all(local_schema),
        _ => true,
    }
}
fn spec(server: &Server, tool: &Value) -> Result<Spec> {
    let name = tool["name"].as_str().context("invalid tool")?;
    let annotations = &tool["annotations"];
    ensure!(
        annotations["readOnlyHint"] == true && annotations["destructiveHint"] == false,
        "MCP tool must be explicitly read-only"
    );
    let schema = &tool["inputSchema"];
    let props = schema.get("properties");
    ensure!(
        schema["type"] == "object"
            && props.is_none_or(Value::is_object)
            && props.is_none_or(|p| p.get("runtime").is_none() && p.get("specification").is_none())
            && schema.to_string().len() <= 65_536
            && local_schema(schema),
        "invalid MCP schema"
    );
    jsonschema::validator_for(schema).map_err(|_| anyhow::anyhow!("invalid MCP schema"))?;
    let desc = tool["description"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    ensure!(desc.chars().count() <= 8000, "oversized tool description");
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(
            &json!({"server":server,"name":name,"description":desc,"inputSchema":schema,"outputSchema":tool["outputSchema"],"annotations":annotations})
        )?)
    );
    Ok(Spec {
        server: server.clone(),
        name: name.to_owned(),
        alias: runtime_name(&server.name, name),
        description: desc.to_owned(),
        schema: schema.clone(),
        fingerprint,
    })
}
/// Parse an MCP POST response, including the SSE framing used by stateful servers.
fn envelope(bytes: &[u8], kind: &str, id: i32) -> Result<Value> {
    let matches = |v: &Value| v["jsonrpc"] == "2.0" && v["id"] == id;
    let body = match kind {
        "application/json" => serde_json::from_slice(bytes)?,
        "text/event-stream" => {
            let text = std::str::from_utf8(bytes)?.replace("\r\n", "\n");
            let mut reply = None;
            for event in text.split("\n\n") {
                let data = event
                    .lines()
                    .filter_map(|l| {
                        l.strip_prefix("data:")
                            .map(|d| d.strip_prefix(' ').unwrap_or(d))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() {
                    continue;
                }
                let v: Value = serde_json::from_str(&data)?;
                if matches(&v) {
                    ensure!(reply.replace(v).is_none(), "duplicate MCP reply")
                }
            }
            reply.context("missing MCP reply")?
        }
        _ => bail!("unexpected MCP content type"),
    };
    ensure!(
        matches(&body) && body.get("error").is_none(),
        "MCP request failed"
    );
    body.get("result")
        .filter(|v| v.is_object())
        .cloned()
        .context("missing MCP result")
}
struct Session<'a> {
    client: &'a Client,
    server: &'a Server,
    token: &'a str,
    version: String,
    id: Option<String>,
}
impl Session<'_> {
    async fn request(&mut self, method: &str, params: Value, id: Option<i32>) -> Result<Value> {
        let mut body = json!({"jsonrpc":"2.0","method":method,"params":params});
        if let Some(n) = id {
            body["id"] = json!(n)
        }
        let mut req = self
            .client
            .post(&self.server.url)
            .bearer_auth(self.token)
            .header("Accept", "application/json, text/event-stream")
            .header("Accept-Encoding", "identity");
        if !self.version.is_empty() {
            req = req.header("MCP-Protocol-Version", &self.version)
        }
        if let Some(sid) = &self.id {
            req = req.header("Mcp-Session-Id", sid)
        }
        let mut reply = req
            .json(&body)
            .send()
            .await
            .context("MCP peer unavailable")?;
        ensure!(
            reply.status().is_success()
                && reply
                    .headers()
                    .get("Content-Encoding")
                    .is_none_or(|v| v == "identity"),
            "MCP request refused"
        );
        if method == "initialize" {
            self.id = reply
                .headers()
                .get("mcp-session-id")
                .map(|v| v.to_str())
                .transpose()?
                .map(str::to_string);
            ensure!(
                self.id.as_ref().is_none_or(|s| !s.is_empty()
                    && s.len() <= 2048
                    && s.bytes().all(|b| (33..127).contains(&b))),
                "invalid MCP session"
            );
        }
        if id.is_none() {
            return Ok(Value::Null);
        }
        let get_type = |h: &HeaderMap| {
            h.get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        };
        let kind = get_type(reply.headers());
        let mut bytes = vec![];
        ensure!(
            reply.content_length().is_none_or(|n| n <= MAX as u64),
            "MCP response too large"
        );
        while let Some(chunk) = reply.chunk().await? {
            ensure!(bytes.len() + chunk.len() <= MAX, "MCP response too large");
            bytes.extend_from_slice(&chunk);
            // Servers may keep their stream open after delivering a complete RPC response.
            if kind == "text/event-stream"
                && (bytes.ends_with(b"\n\n") || bytes.ends_with(b"\r\n\r\n"))
                && envelope(&bytes, &kind, id.unwrap()).is_ok()
            {
                break;
            }
        }
        let result = envelope(&bytes, &kind, id.unwrap())?;
        ensure!(
            !result.to_string().contains(self.token),
            "invalid MCP result"
        );
        Ok(result)
    }
    async fn list(&mut self) -> Result<Vec<Spec>> {
        let hello=self.request("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"company-agent","version":"1"}}),Some(1)).await?;
        let version = hello["protocolVersion"]
            .as_str()
            .filter(|v| {
                matches!(
                    *v,
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
                )
            })
            .context("unsupported MCP version")?;
        ensure!(
            hello["capabilities"]["tools"].is_object(),
            "missing tools capability"
        );
        self.version = version.to_owned();
        self.request("notifications/initialized", json!({}), None)
            .await?;
        let mut params = json!({});
        let mut cursors = HashSet::new();
        let mut size = 0;
        let mut all = std::collections::BTreeMap::new();
        for page in 0..10 {
            let v = self.request("tools/list", params, Some(page + 2)).await?;
            size += v.to_string().len();
            ensure!(size <= MAX, "MCP catalog too large");
            for t in v["tools"].as_array().context("invalid MCP catalog")? {
                let n = t["name"].as_str().context("missing MCP tool name")?;
                ensure!(
                    all.len() < 100 && all.insert(n.to_owned(), t.clone()).is_none(),
                    "invalid MCP catalog"
                );
            }
            match v.get("nextCursor").filter(|v| !v.is_null()) {
                Some(cursor) => {
                    let s = cursor.as_str().context("invalid MCP cursor")?;
                    ensure!(
                        !s.is_empty()
                            && s.len() <= 2000
                            && cursors.insert(s.to_owned())
                            && page != 9,
                        "invalid MCP pagination"
                    );
                    params = json!({"cursor":s})
                }
                None => break,
            }
        }
        self.server
            .allowed_tools
            .iter()
            .map(|n| spec(self.server, all.get(n).context("missing approved tool")?))
            .collect()
    }
}
impl Federation {
    pub(super) fn load(v: &Value) -> Result<Option<Self>> {
        let servers = configuration(v)?;
        if servers.is_empty() {
            return Ok(None);
        }
        let sessions = webui_identity::host::BackgroundSessions::load()?;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .build()?;
        Ok(Some(Self {
            servers,
            sessions,
            client,
        }))
    }
    async fn token(&self, row: &Input) -> Result<Zeroizing<String>> {
        let token = Zeroizing::new(self.sessions.current(&row.owner, &row.subject).await?);
        ensure!(
            !token.is_empty() && token.bytes().all(|b| (33..127).contains(&b)),
            "invalid access token"
        );
        Ok(token)
    }
    fn connect<'a>(&'a self, server: &'a Server, token: &'a str) -> Session<'a> {
        Session {
            client: &self.client,
            server,
            token,
            version: String::new(),
            id: None,
        }
    }
    pub(super) async fn discover(&self, row: &Input) -> Result<Vec<Spec>> {
        let token = self.token(row).await?;
        let mut all = Vec::new();
        for server in &self.servers {
            all.extend(self.connect(server, &token).list().await?);
        }
        let mut names = HashSet::new();
        ensure!(
            all.len() <= 100
                && all.iter().all(|s| names.insert(s.alias.as_str()))
                && serde_json::to_vec(&all)?.len() <= MAX,
            "invalid aggregate MCP catalog"
        );
        Ok(all)
    }
}
impl Engine {
    pub(super) async fn external_read(
        &self,
        row: &Input,
        id: &str,
        s: &Spec,
        args: &Value,
    ) -> Result<Value> {
        let federation = self.external.as_ref().context("MCP disabled")?;
        ensure!(
            federation.servers.contains(&s.server)
                && args.is_object()
                && args.get("runtime").is_none()
                && args.get("specification").is_none(),
            "invalid MCP scope"
        );
        ensure!(
            jsonschema::options()
                .should_validate_formats(true)
                .build(&s.schema)
                .map_err(|_| anyhow::anyhow!("invalid MCP contract"))?
                .is_valid(args),
            "invalid MCP arguments"
        );
        let token = federation.token(row).await?;
        let mut session = federation.connect(&s.server, &token);
        let catalog = session.list().await?;
        ensure!(catalog.iter().any(|tool| tool == s), "MCP contract changed");
        let hash = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&json!([s.fingerprint, args]))?)
        );
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let old:Option<(String,String,Option<String>)>=sqlx::query_as("SELECT name,args_hash,result FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3").bind(&row.owner).bind(&row.job).bind(id).fetch_optional(&mut *tx).await?;
        if let Some((name, digest, result)) = old {
            ensure!(name == s.alias && digest == hash, "MCP receipt changed");
            return Ok(serde_json::from_str(
                &result.context("incomplete MCP read")?,
            )?);
        }
        sqlx::query(
            "INSERT INTO tool_receipts(owner,job,call_id,name,args_hash) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(&row.owner)
        .bind(&row.job)
        .bind(id)
        .bind(&s.alias)
        .bind(&hash)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let value = session
            .request(
                "tools/call",
                json!({"name":s.name,"arguments":args}),
                Some(12),
            )
            .await?;
        ensure!(
            value.get("isError").is_none_or(|v| v == false)
                && value.get("resultType").is_none_or(|v| v == "complete"),
            "external read failed"
        );
        let result = if let Some(data) = value.get("structuredContent").filter(|v| !v.is_null()) {
            data.clone()
        } else {
            let content = value["content"]
                .as_array()
                .filter(|v| !v.is_empty())
                .context("missing MCP content")?;
            let items = content
                .iter()
                .map(|i| {
                    ensure!(i["type"] == "text", "unsupported MCP content");
                    i["text"].as_str().context("missing MCP text")
                })
                .collect::<Result<Vec<_>>>()?;
            json!(items.join("\n"))
        };
        let receipt = json!({"server":s.server.name,"tool":s.name,"queried_at":chrono::Utc::now().to_rfc3339(),"source":s.server.url,"result":result});
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let n=sqlx::query("UPDATE tool_receipts SET result=$4 WHERE owner=$1 AND job=$2 AND call_id=$3 AND result IS NULL").bind(&row.owner).bind(&row.job).bind(id).bind(receipt.to_string()).execute(&mut *tx).await?;
        ensure!(n.rows_affected() == 1, "MCP receipt changed");
        sqlx::query("INSERT INTO audit(job,owner,action,status,created) VALUES($1,$2,$3,'done',extract(epoch FROM now()))").bind(&row.job).bind(&row.owner).bind(&s.alias).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fixed_urls_and_explicit_loopback_http_are_allowed() {
        for ok in [
            "https://mcp.example.org/tools",
            "http://127.0.0.1:8080/mcp",
            "http://[::1]/mcp",
        ] {
            assert!(valid_url(ok), "{ok}");
        }
        for invalid in [
            "http://mcp.example.org/tools",
            "https://example.org?q=1",
            "https://name@example.org/tools",
            "https://@example.org/",
            "https://example.org/a/../tools",
            "https://example.org/mcp%2ftools",
            "https://example.org/a//tools",
            "https://example.org/#other",
        ] {
            assert!(!valid_url(invalid), "{invalid}");
        }
    }

    #[test]
    fn accepts_dynamic_properties_but_requires_read_only_tools_and_local_references() {
        let server = Server {
            name: "docs".into(),
            url: "https://docs.example.org/mcp".into(),
            allowed_tools: vec!["case.search".into()],
        };
        let mut tool = json!({"name":"case.search","description":"Read one register",
            "inputSchema":{"type":"object","patternProperties":{"^case":{"type":"string"}},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"destructiveHint":false}});
        let original = spec(&server, &tool).unwrap();
        assert_ne!(original.alias(), runtime_name("docs", "case_search"));
        tool["description"] = json!("Read a different register");
        assert_ne!(
            original.fingerprint,
            spec(&server, &tool).unwrap().fingerprint
        );
        tool["inputSchema"]["properties"] =
            json!({"project":{"$ref":"https://docs.example.org/schema"}});
        assert!(spec(&server, &tool).is_err());
        tool["inputSchema"] = json!({"type":"object","properties":{"runtime":{"type":"object"}}});
        assert!(spec(&server, &tool).is_err());
        tool["inputSchema"] = json!({"type":"object"});
        tool["annotations"]["destructiveHint"] = json!(true);
        assert!(spec(&server, &tool).is_err());
    }

    #[test]
    fn event_stream_selects_only_the_requested_reply() {
        let response=b": heartbeat\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notice\"}\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":12,\"result\":{\"page\":3}}\r\n\r\n";
        assert_eq!(
            envelope(response, "text/event-stream", 12).unwrap(),
            json!({"page":3})
        );
        assert!(envelope(response, "text/event-stream", 11).is_err());
    }
}
