use anyhow::{ensure, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Copy, Clone, Serialize, Deserialize, ValueEnum, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Coordinator,
    Knowledge,
    Document,
    Data,
    Reviewer,
    Research,
    Engineering,
    Eip,
}

impl Role {
    pub const SPECIALISTS: [Role; 7] = [
        Self::Knowledge,
        Self::Document,
        Self::Data,
        Self::Reviewer,
        Self::Research,
        Self::Engineering,
        Self::Eip,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Knowledge => "knowledge",
            Self::Document => "document",
            Self::Data => "data",
            Self::Reviewer => "reviewer",
            Self::Research => "research",
            Self::Engineering => "engineering",
            Self::Eip => "eip",
        }
    }

    pub fn prompt(self) -> &'static str {
        match self {
            Self::Coordinator => include_str!("../prompts/coordinator.md"),
            Self::Knowledge => include_str!("../prompts/knowledge.md"),
            Self::Document => include_str!("../prompts/document.md"),
            Self::Data => include_str!("../prompts/data.md"),
            Self::Reviewer => include_str!("../prompts/reviewer.md"),
            Self::Research => include_str!("../prompts/research.md"),
            Self::Engineering => include_str!("../prompts/engineering.md"),
            Self::Eip => include_str!("../prompts/eip.md"),
        }
    }

    pub fn can_read(self) -> bool {
        matches!(self, Self::Knowledge | Self::Document | Self::Reviewer)
    }
    pub fn can_search(self) -> bool {
        matches!(self, Self::Knowledge | Self::Engineering)
    }
}

fn steps() -> usize {
    40
}
fn timeout() -> u64 {
    60
}
fn tokens() -> u32 {
    4096
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub model: String,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default = "tokens")]
    pub max_tokens: u32,
    #[serde(default)]
    pub request_timeout_seconds: Option<u64>,
}

impl Route {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.model.trim().is_empty() && self.model.chars().count() <= 100,
            "invalid model name"
        );
        ensure!(
            (256..=16384).contains(&self.max_tokens),
            "max_tokens must be 256..16384"
        );
        ensure!(
            self.reasoning_effort
                .as_deref()
                .is_none_or(|v| matches!(v, "minimal" | "low" | "medium" | "high")),
            "unsupported reasoning_effort"
        );
        ensure!(
            self.request_timeout_seconds
                .is_none_or(|v| (10..=300).contains(&v)),
            "request_timeout_seconds must be 10..300"
        );
        Ok(())
    }
}

/// Model-routing settings. Host policies belong to the service invoking this runner.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub model_name: String,
    #[serde(default)]
    pub role_models: BTreeMap<Role, Route>,
    #[serde(default = "steps")]
    pub max_steps: usize,
    #[serde(default = "timeout")]
    pub model_timeout_seconds: u64,
}

impl Config {
    pub fn for_model(name: String) -> Self {
        Self {
            model_name: name,
            role_models: BTreeMap::new(),
            max_steps: steps(),
            model_timeout_seconds: timeout(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=80).contains(&self.max_steps),
            "max_steps must be 1..80"
        );
        ensure!(
            (10..=300).contains(&self.model_timeout_seconds),
            "model_timeout_seconds must be 10..300"
        );
        for role in Role::SPECIALISTS.into_iter().chain([Role::Coordinator]) {
            let route = self.route(role);
            route.validate()?;
        }
        Ok(())
    }

    pub fn route(&self, role: Role) -> Route {
        self.role_models
            .get(&role)
            .cloned()
            .unwrap_or_else(|| Route {
                model: self.model_name.clone(),
                reasoning_effort: None,
                max_tokens: tokens(),
                request_timeout_seconds: None,
            })
    }
}
