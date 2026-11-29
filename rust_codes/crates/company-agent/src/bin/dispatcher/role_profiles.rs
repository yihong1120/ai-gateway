//! Preserve the configured profile order used in the original model prompt and checkpoint policy.
use anyhow::{ensure, Context, Result};
use company_agent::{Config, Route};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt};

#[derive(Default)]
struct Profiles(Vec<(String, Value)>);
impl<'de> Deserialize<'de> for Profiles {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Ordered;
        impl<'de> Visitor<'de> for Ordered {
            type Value = Profiles;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("named model profiles")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Profiles, A::Error> {
                let mut profiles = Vec::new();
                while let Some(pair) = map.next_entry()? {
                    profiles.push(pair);
                }
                Ok(Profiles(profiles))
            }
        }
        deserializer.deserialize_map(Ordered)
    }
}
#[derive(Deserialize)]
struct Routing {
    #[serde(default)]
    model_profiles: Profiles,
    #[serde(default)]
    purpose_models: BTreeMap<String, Route>,
}

#[derive(Default)]
pub struct Catalog {
    pub routes: Value,
    pub profiles: Value,
    pub order: Vec<String>,
    pub prompt: String,
}
impl Catalog {
    pub fn load(raw: &[u8], cfg: &Config) -> Result<Self> {
        let routing: Routing = serde_json::from_slice(raw)?;
        let mut routes = json!(cfg.role_models);
        for (purpose, route) in routing.purpose_models {
            ensure!(
                matches!(
                    purpose.as_str(),
                    "summary" | "vision" | "attachment" | "attachment_plan"
                ),
                "invalid model purpose"
            );
            route.validate()?;
            routes[purpose] = json!(route);
        }
        ensure!(
            routing.model_profiles.0.len() <= 12,
            "too many named model profiles"
        );
        let mut profiles = json!({});
        let mut order = Vec::new();
        let mut items = Vec::new();
        for (name, mut raw) in routing.model_profiles.0 {
            ensure!(
                !name.is_empty()
                    && name.len() <= 40
                    && name.as_bytes()[0].is_ascii_lowercase()
                    && name.bytes().all(|c| c.is_ascii_lowercase()
                        || c.is_ascii_digit()
                        || matches!(c, b'_' | b'-'))
                    && profiles.get(&name).is_none(),
                "invalid model profile name"
            );
            let values = raw.as_object_mut().context("invalid model profile")?;
            let description = values
                .remove("description")
                .context("missing profile description")?;
            ensure!(
                description
                    .as_str()
                    .is_some_and(|s| (1..=1000).contains(&s.chars().count())),
                "invalid profile description"
            );
            let images = values.remove("supports_images").unwrap_or(json!(false));
            ensure!(images.is_boolean(), "invalid profile image flag");
            let route: Route = serde_json::from_value(raw)?;
            route.validate()?;
            let mut profile = json!(route);
            profile["description"] = description.clone();
            profile["supports_images"] = images.clone();
            items.push(super::assignments::object(&[
                ("name", json!(name)),
                ("model", json!(route.model)),
                ("reasoning_effort", json!(route.reasoning_effort)),
                ("max_tokens", json!(route.max_tokens)),
                (
                    "request_timeout_seconds",
                    json!(route.request_timeout_seconds),
                ),
                ("description", description),
                ("supports_images", images),
            ]));
            profiles[&name] = profile;
            order.push(name);
        }
        let prompt = if order.is_empty() {
            String::new()
        } else {
            format!("輔助分析工具可選用的模型設定：[{}]\n輔助分析工具可依輸入種類、難度及成本選擇 model_profile；不要用固定用途名稱決定模型。簡單明確的工作優先採足夠能力且較便宜的模型，複雜交叉判讀才選較強模型；不一律選最貴者。具有 model_profile 參數的工具可各自指定模型設定，與角色模型無須相同；圖片只選 supports_images=true 的設定。名稱必須來自本清單，不得自行編造模型。省略時沿用已設定預設。選模不增加工具權限，也不代表可以重做已完成工作或自動重試失敗操作。",items.join(", "))
        };
        Ok(Self {
            routes,
            profiles,
            order,
            prompt,
        })
    }
}
