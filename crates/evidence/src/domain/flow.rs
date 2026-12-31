use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    pub title: String,
    pub steps: Vec<Step>,
}

impl Flow {
    pub fn risk(&self) -> Risk {
        self.steps.iter().map(Step::effective_risk).max().unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub risk: Risk,
    pub action: Action,
}

impl Step {
    pub fn effective_risk(&self) -> Risk {
        self.risk.max(self.action.derived_risk())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    #[default]
    ReadOnly,
    Writes,
    Dangerous,
}

impl Risk {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Writes => "writes",
            Self::Dangerous => "dangerous",
        }
    }
}

impl fmt::Display for Risk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl HttpMethod {
    pub fn risk(self) -> Risk {
        match self {
            Self::Get => Risk::ReadOnly,
            Self::Post | Self::Put | Self::Patch => Risk::Writes,
            Self::Delete => Risk::Dangerous,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiRequest {
    pub method: HttpMethod,
    pub path: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    Role { role: String, name: String },
    Label { text: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Expected {
    Literal {
        value: Value,
    },
    Remembered {
        name: String,
        #[serde(default)]
        plus: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    ApiCall { request: ApiRequest },
    OpenPage { path: String },
    Fill { target: Target, value: String },
    Click { target: Target },
    Remember { name: String, step: String, pointer: String },
    Check { check: Check },
    WaitUntil { request: ApiRequest, pointer: String, expected: Expected, timeout_secs: u32 },
}

impl Action {
    fn derived_risk(&self) -> Risk {
        match self {
            Self::ApiCall { request } | Self::WaitUntil { request, .. } => request.method.risk(),
            // What a click triggers is unknown, so it never counts as read-only, whatever the flow declares.
            Self::Click { .. } => Risk::Writes,
            Self::OpenPage { .. } | Self::Fill { .. } | Self::Remember { .. } | Self::Check { .. } => Risk::ReadOnly,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Check {
    TextVisible { text: String },
    TextAbsent { text: String },
    StatusIs { step: String, status: u16 },
    ValueIs { step: String, pointer: String, expected: Expected },
}

#[cfg(test)]
#[path = "flow_tests.rs"]
mod tests;
