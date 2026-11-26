use super::types::Settings;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub defaults: Settings,
    #[serde(default)]
    pub retired_stage_ids: Vec<String>,
    pub stages: Vec<Stage>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Access {
    pub external_network: bool,
    pub command: bool,
    pub read_paths: Vec<String>,
    pub write_paths: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stage {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub access: Access,
    #[serde(default)]
    pub inputs: String,
    #[serde(default)]
    pub output: String,
    pub success_route: String,
    pub error_route: String,
    #[serde(flatten)]
    pub kind: StageKind,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum StageKind {
    Model {
        role: Option<String>,
        #[serde(rename = "requiredCapabilities", default)]
        required_capabilities: Vec<String>,
    },
    Tool {
        tool: String,
    },
    Manual {
        #[serde(default)]
        approval: bool,
    },
}

impl Workflow {
    fn positions(&self) -> Result<std::collections::HashMap<&str, usize>, String> {
        let mut positions = std::collections::HashMap::new();
        if self.stages.is_empty() {
            return Err("В процессе должен быть этап".into());
        }
        for (index, stage) in self.stages.iter().enumerate() {
            if stage.id.is_empty()
                || matches!(stage.id.as_str(), "finish" | "next" | "stop")
                || positions.insert(stage.id.as_str(), index).is_some()
            {
                return Err(format!("Недопустимый ID этапа: {}", stage.id));
            }
        }
        for stage in &self.stages {
            for route in [&stage.success_route, &stage.error_route] {
                if !matches!(route.as_str(), "next" | "stop" | "finish")
                    && !positions.contains_key(route.as_str())
                {
                    return Err(format!("{}: неизвестный переход {}", stage.id, route));
                }
            }
        }
        Ok(positions)
    }

    pub fn validate_routes(&self) -> Result<(), String> {
        self.positions().map(|_| ())
    }

    /// Traverse only paths on which no manual approval has succeeded yet.
    pub fn unapproved_finish(&self) -> Result<Option<&str>, String> {
        let positions = self.positions()?;
        let mut seen = vec![false; self.stages.len()];
        let mut pending = vec![0];
        while let Some(index) = pending.pop() {
            if std::mem::replace(&mut seen[index], true) {
                continue;
            }
            let stage = &self.stages[index];
            for (success, route) in [(true, &stage.success_route), (false, &stage.error_route)] {
                if success && matches!(stage.kind, StageKind::Manual { approval: true }) {
                    continue;
                }
                match route.as_str() {
                    "finish" => return Ok(Some(&stage.id)),
                    "next" if index + 1 == self.stages.len() => return Ok(Some(&stage.id)),
                    "next" => pending.push(index + 1),
                    "stop" => (),
                    target => pending.push(positions[target]),
                }
            }
        }
        Ok(None)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureCause {
    Specification,
    Implementation,
    Test,
    Environment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remediation {
    ReviseSpecification,
    ReviseCode,
    ReviseTest,
    Block,
}
impl FailureCause {
    pub fn remediation(self) -> Remediation {
        match self {
            Self::Specification => Remediation::ReviseSpecification,
            Self::Implementation => Remediation::ReviseCode,
            Self::Test => Remediation::ReviseTest,
            Self::Environment => Remediation::Block,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlannedItem {
    pub key: String,
    pub criteria: String,
    pub dependencies: Vec<String>,
}

pub fn validate_decomposition(
    existing: &[PlannedItem],
    plan: &[PlannedItem],
) -> Result<(), super::types::AppError> {
    use std::collections::HashSet;
    let invalid = || {
        super::types::AppError::new(
            "invalid_decomposition",
            "workItems",
            "Требуются устойчивые ключи, критерии и зависимости в порядке исполнения",
        )
    };
    if plan.is_empty() || plan.len() > 256 || (!existing.is_empty() && existing.len() != plan.len())
    {
        return Err(invalid());
    }
    let mut seen = HashSet::new();
    for (index, item) in plan.iter().enumerate() {
        let mut deps = HashSet::new();
        if item.key.is_empty()
            || item.key.len() > 100
            || item.key == "root"
            || !item
                .key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || item.criteria.trim().is_empty()
            || item.criteria.len() > 8192
            || item
                .dependencies
                .iter()
                .any(|v| !seen.contains(v.as_str()) || !deps.insert(v))
            || existing.get(index).is_some_and(|v| v.key != item.key)
            || !seen.insert(item.key.as_str())
        {
            return Err(invalid());
        }
    }
    Ok(())
}
