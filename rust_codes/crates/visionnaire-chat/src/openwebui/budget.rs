//! Stock WebUI model calls carry the billing subject from the current server-side OIDC link.
use crate::{auth, *};
use axum::{body::Body, http::header};
use company_agent::ClientModel;
use std::collections::BTreeSet;

pub(super) struct BilledModels {
    pub ids: BTreeSet<String>,
    upstream: ClientModel,
    oidc_provider: String,
}

impl BilledModels {
    pub(super) fn load() -> Result<Option<Self>> {
        let configured = opt("RUST_WEBUI_BILLED_MODELS", "");
        if configured.is_empty() {
            return Ok(None);
        }
        let ids: BTreeSet<_> = configured
            .split(',')
            .map(|id| id.trim().to_string())
            .collect();
        ensure!(
            ids.iter().all(|id| !id.is_empty()
                && id.len() <= 255
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
                && !matches!(id.as_str(), MODEL | super::DOCUMENT | "my_daily_usage")),
            "invalid billed WebUI model ID"
        );
        ensure!(
            flag("RUST_WEBUI_NATIVE_MODELS", false) && crate::queue::billing_ready(),
            "billed WebUI models require native grants and one LiteLLM connection"
        );
        let upstream = ClientModel::new(
            &env::var("OPENAI_API_BASE_URLS")?,
            env::var("OPENAI_API_KEYS")?,
        )?;
        let oidc_provider = opt("RUST_WEBUI_BILLING_PROVIDER", "oidc");
        ensure!(
            !oidc_provider.is_empty()
                && oidc_provider.len() <= 255
                && oidc_provider.trim() == oidc_provider,
            "invalid WebUI billing provider"
        );
        Ok(Some(Self {
            ids,
            upstream,
            oidc_provider,
        }))
    }
    pub(super) async fn forward(
        &self,
        app: &App,
        user: &str,
        model: &str,
        mut body: Value,
    ) -> Api<Response> {
        let owner = auth::billing_owner(app, user, &self.oidc_provider, false).await?;
        let owner = auth::granted_billed_model(app, owner, model).await?;
        if body
            .get("user")
            .is_some_and(|v| !v.is_null() && v != "" && v.as_str() != Some(&owner.subject))
        {
            return Err(Error(
                422,
                "The request user does not match the authenticated Keycloak subject",
            ));
        }
        // WebUI also exposes these sampling parameters on ordinary OpenAI-compatible connections.
        let fields = body.as_object_mut().ok_or(INVALID)?;
        let sampling: serde_json::Map<_, _> =
            ["logit_bias", "logprobs", "top_logprobs", "n", "verbosity"]
                .into_iter()
                .filter_map(|key| fields.remove(key).map(|v| (key.to_owned(), v)))
                .collect();
        let mut request = company_ai_protocol::chat_envelope(body).map_err(|_| INVALID)?;
        let fields = request.as_object_mut().ok_or(INVALID)?;
        fields.extend(sampling);
        fields.insert("user".into(), owner.subject.into());
        let upstream = self
            .upstream
            .request(&request, Duration::from_secs(3600))
            .await
            .map_err(|_| Error(503, "模型服務暫時無法連線。"))?;
        let status = upstream.status();
        if !status.is_success() {
            let mut error = (
                status,
                Json(json!({"error":{"message":"模型服務未完成這次請求。"}})),
            )
                .into_response();
            for name in ["retry-after", "retry-after-ms"] {
                if let Some(v) = upstream.headers().get(name) {
                    error.headers_mut().insert(name, v.clone());
                }
            }
            return Ok(error);
        }
        let media = upstream
            .headers()
            .get(header::CONTENT_TYPE)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("application/json"));
        let mut response = Body::from_stream(upstream.bytes_stream()).into_response();
        *response.status_mut() = status;
        response.headers_mut().insert(header::CONTENT_TYPE, media);
        response
            .headers_mut()
            .insert("x-accel-buffering", HeaderValue::from_static("no"));
        Ok(response)
    }
}
