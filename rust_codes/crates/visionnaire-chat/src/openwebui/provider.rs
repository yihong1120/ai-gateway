//! Stock Open WebUI OpenAI connection. Only the configured backend can supply user
//! and message identifiers. The prompt and attachments come from the owned saved branch.
use super::budget::BilledModels;
use crate::{auth, usage_functions, webui_pipe, *};
use axum::{
    extract::State,
    http::{HeaderMap, header::AUTHORIZATION},
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use std::convert::Infallible;
use subtle::ConstantTimeEq;

const DAILY: &str = "my_daily_usage";
const UNAUTHORIZED: Error = Error(401, "Invalid WebUI provider credential");
const METADATA: Error = Error(422, "請在已儲存的聊天室使用公司工作助理。");

pub(crate) struct Provider {
    digest: [u8; 32],
    models: Option<BilledModels>,
}
impl Provider {
    pub(crate) fn load() -> Result<Option<Arc<Self>>> {
        let Some(key) = env::var_os("RUST_WEBUI_PROVIDER_KEY") else {
            return Ok(None);
        };
        let key = key.to_str().context("invalid WebUI provider key")?;
        ensure!(
            key.len() >= 32 && key.bytes().all(|v| v.is_ascii_graphic()),
            "invalid WebUI provider key"
        );
        Ok(Some(Arc::new(Self {
            digest: Sha256::digest(key.as_bytes()).into(),
            models: BilledModels::load()?,
        })))
    }
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(first)
}
async fn authenticate(State(provider): State<Arc<Provider>>, req: Request, next: Next) -> Response {
    let accepted = single(req.headers(), AUTHORIZATION.as_str())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|key| {
            bool::from(
                provider
                    .digest
                    .as_slice()
                    .ct_eq(Sha256::digest(key).as_ref()),
            )
        });
    if !accepted {
        return UNAUTHORIZED.into_response();
    }
    next.run(req).await
}

pub(crate) fn routes(app: &App) -> Router<App> {
    let Some(provider) = app.provider.clone() else {
        return Router::new();
    };
    Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(completion))
        .route_layer(middleware::from_fn_with_state(provider, authenticate))
}

async fn models(State(app): State<App>) -> Json<Value> {
    let mut ids = vec![MODEL];
    if app.scope.native_worker.is_some() && app.scope.native_models {
        ids.push(super::DOCUMENT);
    }
    if app.usage_functions.is_some() {
        ids.push(DAILY);
    }
    let provider = app.provider.as_ref().expect("provider route is enabled");
    if let Some(billed) = &provider.models {
        ids.extend(billed.ids.iter().map(String::as_str));
    }
    Json(json!({"object":"list", "data":ids.into_iter().map(|id|
        json!({"id":id,"object":"model","created":0,"owned_by":"company"})).collect::<Vec<_>>() }))
}

#[derive(Deserialize)]
struct Payload {
    model: String,
    #[serde(default)]
    stream: bool,
}
enum Answer {
    Text(String),
    Job(webui_pipe::Observe, &'static str),
}
enum Update {
    Progress(String),
    Complete {
        description: Option<String>,
        content: String,
    },
}

impl Answer {
    fn updates(self, app: App) -> impl futures_util::Stream<Item = Api<Update>> {
        stream::try_unfold(Some((self, None::<String>)), move |state| {
            let app = app.clone();
            async move {
                let Some((answer, previous)) = state else {
                    return Ok(None);
                };
                let (query, model) = match answer {
                    Self::Text(content) => {
                        return Ok(Some((
                            Update::Complete {
                                description: None,
                                content,
                            },
                            None,
                        )));
                    }
                    Self::Job(query, model) => (query, model),
                };
                let document = model == super::DOCUMENT;
                loop {
                    if previous.is_some() {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    let result = webui_pipe::observe_turn(&app, &query, document).await?;
                    if !result.done
                        && let Some(worker) = &app.scope.native_worker
                    {
                        if document {
                            super::documents::ready(&app).await?;
                        } else {
                            worker
                                .ready(&mut *app.agent.acquire().await.map_err(|_| DB)?)
                                .await?;
                        }
                    }
                    if !result.done && previous.as_ref() == Some(&result.description) {
                        continue;
                    }
                    auth::granted_model(&app, auth::saved_user(&app, &query.owner).await?, model)
                        .await?;
                    if document {
                        super::documents::policy(&app, &query.owner).await?;
                    }
                    if result.done {
                        return Ok(Some((
                            Update::Complete {
                                description: Some(result.description),
                                content: result.body,
                            },
                            None,
                        )));
                    }
                    let next = (Self::Job(query, model), Some(result.description.clone()));
                    return Ok(Some((Update::Progress(result.description), Some(next))));
                }
            }
        })
    }
}
fn status(description: String, done: bool) -> Event {
    Event::default().data(
        json!({"event":{"type":"status","data":{"description":description,"done":done}}})
            .to_string(),
    )
}
async fn completion(
    State(app): State<App>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Api<Response> {
    let id = single(&headers, "x-company-webui-user")
        .filter(|s| !s.is_empty() && s.len() <= 255)
        .ok_or(UNAUTHORIZED)?;
    let input: Payload = Payload::deserialize(&body).map_err(|_| INVALID)?;
    let provider = app.provider.as_ref().expect("provider route is enabled");
    if let Some(billed) = &provider.models
        && billed.ids.contains(&input.model)
    {
        return billed.forward(&app, id, &input.model, body).await;
    }
    let document = input.model == super::DOCUMENT
        && app.scope.native_worker.is_some()
        && app.scope.native_models;
    if !document && input.model != MODEL && (input.model != DAILY || app.usage_functions.is_none())
    {
        return Err(Error(404, "Unknown WebUI provider model"));
    }
    // The header is present (and empty) for an ordinary turn. A missing task
    // template could otherwise turn a background title request into billable work.
    let task = single(&headers, "x-company-webui-task")
        .ok_or(Error(422, "WebUI 模型連線缺少明確的工作類型標頭。"))?;
    let answer = if !task.is_empty() {
        let owner = auth::saved_user(&app, id).await?;
        auth::granted_model(&app, owner, &input.model).await?;
        if document {
            super::documents::policy(&app, id).await?;
        }
        Answer::Text(
            if document {
                "公文處理"
            } else if input.model == DAILY {
                "個人額度查詢"
            } else {
                "公司工作助理"
            }
            .into(),
        )
    } else if input.model == DAILY {
        Answer::Text(usage_functions::report(&app, id).await?)
    } else {
        let chat = single(&headers, "x-company-webui-chat")
            .ok_or(METADATA)?
            .to_owned();
        let message = single(&headers, "x-company-webui-message")
            .ok_or(METADATA)?
            .to_owned();
        let user_message = single(&headers, "x-company-webui-user-message")
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let turn = webui_pipe::Turn {
            owner: id.into(),
            chat: chat.clone(),
            message,
            user_message,
        };
        if document {
            match super::documents::submit(&app, &turn).await? {
                Some(job) => Answer::Job(
                    webui_pipe::Observe {
                        owner: id.into(),
                        chat,
                        job,
                    },
                    super::DOCUMENT,
                ),
                None => Answer::Text("目前沒有可續接的期限選擇，請重新附加公文。".into()),
            }
        } else {
            let job = webui_pipe::submit_turn(&app, turn).await?;
            Answer::Job(
                webui_pipe::Observe {
                    owner: id.into(),
                    chat,
                    job,
                },
                MODEL,
            )
        }
    };
    let created = now();
    let completion_id = format!("chatcmpl-{}", Uuid::new_v4().simple());
    let model = input.model;
    let updates = answer.updates(app);
    if !input.stream {
        futures_util::pin_mut!(updates);
        while let Some(update) = updates.next().await {
            if let Update::Complete { content, .. } = update? {
                return Ok(Json(json!({"id":completion_id, "object":"chat.completion", "created":created,"model":model,
                    "choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}]})).into_response());
            }
        }
        return Err(DB);
    }
    let frame = move |delta: Value, reason: Option<&str>| {
        Event::default().data(json!({"id":completion_id,"object":"chat.completion.chunk","created":created,"model":model,
            "choices":[{"index":0,"delta":delta,"finish_reason":reason}]}).to_string())
    };
    let first = frame(json!({"role":"assistant"}), None);
    let body = stream::iter([first])
        .chain(updates.flat_map(move |update| {
            let mut events = Vec::new();
            match update {
                Ok(Update::Progress(description)) => events.push(status(description, false)),
                Ok(Update::Complete {
                    description,
                    content,
                }) => {
                    if let Some(description) = description {
                        events.push(status(description, true));
                    }
                    events.push(frame(json!({"content":content}), None));
                    events.push(frame(json!({}), Some("stop")));
                }
                Err(e) => events.push(
                    Event::default().data(json!({"error":{"message":e.1,"code":e.0}}).to_string()),
                ),
            }
            stream::iter(events)
        }))
        .chain(stream::iter([Event::default().data("[DONE]")]))
        .map(Ok::<_, Infallible>);
    Ok(Sse::new(body)
        .keep_alive(KeepAlive::default())
        .into_response())
}
