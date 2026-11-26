//! Model counters cross IPC as decimal strings. Missing components stay unknown.
use super::budget::UsageDelta;
use serde::{Deserialize, Serialize};

pub fn normalized(u: UsageDelta) -> UsageDelta {
    let valid = |x: Option<u64>| x.filter(|n| *n <= 9_007_199_254_740_991);
    let input = valid(u.input);
    UsageDelta {
        input,
        output: valid(u.output),
        cache: valid(u.cache).filter(|&n| input.is_none_or(|i| n <= i)),
    }
}
#[derive(Default)]
pub struct Counts {
    sessions: u64,
    incomplete: u64,
    unknown_cache: u64,
    input: Option<u128>,
    output: Option<u128>,
    cache: Option<u128>,
}
fn add_component(sum: &mut Option<u128>, value: Option<u64>) {
    if let Some(v) = value {
        *sum = Some(sum.unwrap_or(0) + u128::from(v));
    }
}
impl Counts {
    pub fn add(&mut self, u: UsageDelta) {
        self.sessions += 1;
        self.incomplete += u64::from(u.input.is_none() || u.output.is_none());
        self.unknown_cache += u64::from(u.cache.is_none());
        add_component(&mut self.input, u.input);
        add_component(&mut self.output, u.output);
        add_component(&mut self.cache, u.cache);
    }
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub sessions: u64,
    pub incomplete: u64,
    pub unknown_cache: u64,
    pub input: Option<String>,
    pub output: Option<String>,
    pub cache: Option<String>,
    pub total: Option<String>,
}
impl From<&Counts> for Totals {
    fn from(c: &Counts) -> Self {
        let decimal = |v: Option<u128>| v.map(|n| n.to_string());
        let total = c
            .input
            .or(c.output)
            .map(|_| c.input.unwrap_or(0) + c.output.unwrap_or(0));
        Self {
            sessions: c.sessions,
            incomplete: c.incomplete,
            unknown_cache: c.unknown_cache,
            input: decimal(c.input),
            output: decimal(c.output),
            cache: decimal(c.cache),
            total: decimal(total),
        }
    }
}
#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Filters {
    pub model: Option<String>,
    pub chat: Option<String>,
    pub workflow: Option<String>,
    pub stage: Option<String>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupBy {
    Model,
    Chat,
    Workflow,
    Stage,
}
impl GroupBy {
    pub fn fields(self) -> (&'static str, &'static str) {
        match self {
            Self::Model => ("model", "modelName"),
            Self::Chat => ("chat", "chatName"),
            Self::Workflow => ("workflow", "workflowName"),
            Self::Stage => ("stage", "stageName"),
        }
    }
}
#[derive(Debug, Serialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub totals: Totals,
}
#[derive(Debug, Serialize)]
pub struct Detail {
    pub id: String,
    pub ordinal: i64,
    pub status: String,
    pub parent: Option<String>,
    pub snapshot: serde_json::Value,
    pub totals: Totals,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub summary: Totals,
    pub groups: Vec<Group>,
    pub details: Vec<Detail>,
    pub more_groups: bool,
    pub more_details: bool,
}
