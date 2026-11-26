use super::types::AppError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Approve,
    Return,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactDecision {
    pub version_id: String,
    pub digest: String,
    pub kind: DecisionKind,
    pub comment: String,
}

pub fn check_decision(
    d: &ArtifactDecision,
    current_version: &str,
    current_digest: &str,
) -> Result<(), AppError> {
    if d.version_id != current_version || d.digest != current_digest {
        return Err(AppError::new(
            "stale_version",
            "versionId",
            "Версия материала изменилась",
        ));
    }
    if d.comment.len() > 65536 || (d.kind == DecisionKind::Return && d.comment.trim().is_empty()) {
        return Err(AppError::new(
            "invalid_comment",
            "comment",
            "Для возврата укажите причину",
        ));
    }
    Ok(())
}
