use super::migrations::sql;
use crate::domain::{
    types::{AppError, EffectivePlan},
    workflow::{PlannedItem, StageKind, validate_decomposition},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VersionRef {
    pub id: String,
    pub digest: String,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HarnessFindings {
    pub rules: Vec<Finding>,
    pub checks: Vec<Finding>,
}
impl HarnessFindings {
    pub(crate) fn validate(&self) -> Result<(), AppError> {
        if self.rules.len() + self.checks.len() > 256
            || self.rules.iter().chain(&self.checks).any(|f| {
                f.source.is_empty()
                    || f.source.len() > 4096
                    || f.text.trim().is_empty()
                    || f.text.len() > 8192
                    || f.argv.as_ref().is_some_and(|a| {
                        a.is_empty()
                            || a.len() > 128
                            || a.iter().any(|s| s.len() > 8192 || s.contains('\0'))
                            || !std::path::Path::new(&a[0]).is_absolute()
                    })
                    || std::path::Path::new(&f.source)
                        .components()
                        .any(|c| !matches!(c, std::path::Component::Normal(_)))
            })
        {
            return Err(AppError::new(
                "invalid_harness",
                "harness",
                "Некорректный источник правила или проверки",
            ));
        }
        Ok(())
    }
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub source: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Diagnosis {
    pub failure: VersionRef,
    pub cause: crate::domain::workflow::FailureCause,
}
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DevelopmentResult {
    #[serde(default)]
    pub reviewed: Option<VersionRef>,
    pub harness: Option<HarnessFindings>,
    pub diagnosis: Option<Diagnosis>,
    /// Additional test commands proposed by the tester. They cannot replace
    /// mandatory commands captured from the approved repository findings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<Vec<String>>,
    #[serde(default)]
    pub items: Vec<PlannedItem>,
}

pub(super) fn role(kind: &StageKind) -> Option<&str> {
    match kind {
        StageKind::Model { role, .. } => role.as_deref(),
        _ => None,
    }
}

pub(super) fn current_spec(db: &Connection, task: &str) -> Result<Option<VersionRef>, AppError> {
    db.query_row("SELECT v.id,v.digest FROM specification_state s JOIN artifact_versions v ON v.id=s.version_id JOIN schedule q ON q.task_id=s.task_id WHERE s.task_id=?1 AND s.requirements_epoch=q.requirements_epoch",[task],|r|Ok(VersionRef{id:r.get(0)?,digest:r.get(1)?})).optional().map_err(sql)
}
pub(super) fn approved(db: &Connection, task: &str) -> Result<bool, AppError> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM specification_state s JOIN schedule q ON q.task_id=s.task_id AND q.requirements_epoch=s.requirements_epoch WHERE s.task_id=?1 AND s.approved_review=s.review_id)",[task],|r|r.get(0)).map_err(sql)
}
pub(super) fn has_spec_process(plan: &EffectivePlan) -> bool {
    plan.stages.iter().any(|s| {
        matches!(
            role(&s.stage.kind),
            Some("specAuthor" | "specReviewer" | "decomposer" | "smallExecutor" | "largeExecutor")
        )
    })
}
pub(super) fn reviewed_spec(db: &Connection, task: &str) -> Result<Option<VersionRef>, AppError> {
    db.query_row("SELECT v.id,v.digest FROM specification_state s JOIN artifact_versions v ON v.id=s.version_id JOIN schedule q ON q.task_id=s.task_id JOIN tasks t ON t.id=q.task_id WHERE s.task_id=?1 AND t.status='awaiting_decision' AND s.review_id IS NOT NULL AND s.requirements_epoch=q.requirements_epoch",[task],|r|Ok(VersionRef{id:r.get(0)?,digest:r.get(1)?})).optional().map_err(sql)
}

pub(super) fn record(
    tx: &Transaction,
    task: &str,
    version: &str,
    epoch: i64,
    role: Option<&str>,
    evidence: DevelopmentResult,
    met: bool,
) -> Result<(), AppError> {
    match role {
        Some("analyst") if met => {
            let h = evidence.harness.ok_or_else(|| {
                AppError::new(
                    "missing_harness",
                    "harness",
                    "Анализ должен вернуть найденные правила и проверки",
                )
            })?;
            h.validate()?;
            tx.execute("INSERT INTO repository_findings VALUES(?1,?2,?3) ON CONFLICT(task_id) DO UPDATE SET version_id=excluded.version_id,findings=excluded.findings",params![task,version,serde_json::to_string(&h).unwrap()]).map_err(sql)?;
        }
        Some("specAuthor") => {
            tx.execute("INSERT INTO specification_state(task_id,version_id,requirements_epoch,harness_version) VALUES(?1,?2,?3,(SELECT version_id FROM repository_findings WHERE task_id=?1)) ON CONFLICT(task_id) DO UPDATE SET version_id=excluded.version_id,requirements_epoch=excluded.requirements_epoch,harness_version=excluded.harness_version,review_id=NULL,approved_review=NULL",params![task,version,epoch]).map_err(sql)?;
        }
        Some("specReviewer") => {
            let spec = current_spec(tx, task)?;
            if spec.is_none() || spec != evidence.reviewed {
                return Err(AppError::new(
                    "stale_review",
                    "reviewed",
                    "Рецензия относится к другой версии спецификации",
                ));
            }
            tx.execute(
                "UPDATE specification_state SET review_id=?2,approved_review=NULL WHERE task_id=?1",
                params![task, met.then_some(version)],
            )
            .map_err(sql)?;
        }
        Some("decomposer") if met => {
            let previous: Option<String> = tx
                .query_row(
                    "SELECT plan FROM decompositions WHERE task_id=?1",
                    [task],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sql)?;
            let existing: Vec<PlannedItem> = previous
                .map(|s| serde_json::from_str(&s))
                .transpose()
                .map_err(|_| AppError::new("corrupt", "workItems", "Повреждён план подзадач"))?
                .unwrap_or_default();
            validate_decomposition(&existing, &evidence.items)?;
            let id = |key: &str| format!("{task}:item:{key}");
            for (index, item) in evidence.items.iter().enumerate() {
                let deps: Value = item
                    .dependencies
                    .iter()
                    .map(|key| Value::String(id(key)))
                    .collect();
                tx.execute("INSERT INTO work_items VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET criteria=excluded.criteria,dependencies=excluded.dependencies",params![id(&item.key),task,(index+1) as i64,item.criteria,deps.to_string()]).map_err(sql)?;
            }
            tx.execute("INSERT INTO decompositions VALUES(?1,?2) ON CONFLICT(task_id) DO UPDATE SET plan=excluded.plan",params![task,serde_json::to_string(&evidence.items).unwrap()]).map_err(sql)?;
            tx.execute(
                "UPDATE schedule SET work_item_id=?2 WHERE task_id=?1",
                params![task, id(&evidence.items[0].key)],
            )
            .map_err(sql)?;
        }
        _ => {}
    }
    Ok(())
}
pub(super) fn next_item(
    tx: &Transaction,
    task: &str,
    plan: &EffectivePlan,
) -> Result<bool, AppError> {
    let next:Option<String>=tx.query_row("SELECT w.id FROM schedule s JOIN work_items current ON current.id=s.work_item_id JOIN work_items w ON w.task_id=s.task_id AND w.ordinal=current.ordinal+1 WHERE s.task_id=?1 AND current.ordinal>0",[task],|r|r.get(0)).optional().map_err(sql)?;
    let Some(next) = next else {
        return Ok(false);
    };
    let stage = plan
        .stages
        .iter()
        .find(|s| matches!(role(&s.stage.kind), Some("smallExecutor" | "largeExecutor")))
        .ok_or_else(|| {
            AppError::new(
                "missing_development",
                "stage",
                "В процессе отсутствует этап разработки",
            )
        })?;
    tx.execute(
        "UPDATE schedule SET work_item_id=?2,stage_id=?3 WHERE task_id=?1",
        params![task, next, stage.stage.id],
    )
    .map_err(sql)?;
    tx.execute("INSERT INTO execution_events(task_id,kind,payload) VALUES(?1,'transition',json_object('reason','next_work_item','workItemId',?2,'to',?3))",params![task,next,stage.stage.id]).map_err(sql)?;
    Ok(true)
}

pub(super) fn failed_test(db: &Connection, task: &str) -> Result<Option<VersionRef>, AppError> {
    db.query_row("SELECT v.id,v.digest FROM test_diagnostics d JOIN artifact_versions v ON v.id=d.failed_version WHERE d.task_id=?1",[task],|r|Ok(VersionRef{id:r.get(0)?,digest:r.get(1)?})).optional().map_err(sql)
}
pub(super) fn harness(db: &Connection, task: &str) -> Result<Option<Value>, AppError> {
    let row:Option<String>=db.query_row("SELECT json_object('versionId',h.version_id,'digest',v.digest,'findings',json(h.findings)) FROM repository_findings h JOIN artifact_versions v ON v.id=h.version_id WHERE h.task_id=?1",[task],|r|r.get(0)).optional().map_err(sql)?;
    row.map(|raw| {
        serde_json::from_str(&raw)
            .map_err(|_| AppError::new("corrupt", "harness", "Повреждены результаты анализа"))
    })
    .transpose()
}

/// Captured by the local executor. This type has no adapter/IPC deserializer.
#[derive(Debug)]
pub struct CodeWitness {
    pub(crate) tree: String,
    pub(crate) checks: Vec<CheckReceipt>,
    pub(crate) snapshot: Option<crate::domain::types::ArtifactRef>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReceipt {
    pub(crate) argv: Vec<String>,
    pub(crate) exit_code: Option<i32>,
    pub(crate) stdout_bytes: u64,
    pub(crate) stderr_bytes: u64,
}
pub(super) fn code_input(db: &Connection, task: &str) -> Result<Option<Value>, AppError> {
    let raw:Option<String>=db.query_row("SELECT json_object('version',json_object('id',v.id,'digest',v.digest),'tree',c.tree_digest,'reviewId',c.review_id)
        FROM schedule q JOIN code_acceptance c ON c.work_item_id=q.work_item_id
        JOIN artifact_versions v ON v.id=c.code_id JOIN specification_state s ON s.task_id=q.task_id AND s.version_id=c.spec_id AND s.requirements_epoch=q.requirements_epoch
        WHERE q.task_id=?1 AND s.approved_review=s.review_id AND s.harness_version IS (SELECT version_id FROM repository_findings WHERE task_id=q.task_id)",[task],|r|r.get(0)).optional().map_err(sql)?;
    raw.map(|v| {
        serde_json::from_str(&v)
            .map_err(|_| AppError::new("corrupt", "code", "Повреждена версия кода"))
    })
    .transpose()
}
pub(super) fn record_code(
    tx: &Transaction,
    task: &str,
    role: Option<&str>,
    version: &str,
    evidence: &DevelopmentResult,
    witness: Option<&CodeWitness>,
) -> Result<(), AppError> {
    let required = || {
        AppError::new(
            "verification_required",
            "code",
            "Требуются рецензия и проверки текущей версии кода",
        )
    };
    if !matches!(
        role,
        Some("smallExecutor" | "largeExecutor" | "codeReviewer" | "tester")
    ) {
        return Ok(());
    }
    let Some(witness) = witness else {
        return Ok(());
    };
    if !approved(tx, task)? {
        return Err(required());
    }
    if matches!(role, Some("smallExecutor" | "largeExecutor")) {
        if let Some(snapshot) = &witness.snapshot {
            super::scheduling::record_object(tx, "worktree_snapshot", version, snapshot)?;
        }
        tx.execute("INSERT INTO code_acceptance(work_item_id,spec_id,code_id,tree_digest) SELECT q.work_item_id,s.version_id,?2,?3 FROM schedule q JOIN specification_state s ON s.task_id=q.task_id WHERE q.task_id=?1
          ON CONFLICT(work_item_id) DO UPDATE SET spec_id=excluded.spec_id,code_id=excluded.code_id,tree_digest=excluded.tree_digest,review_id=NULL,test_id=NULL,check_results=NULL",
          params![task,version,witness.tree]).map_err(sql)?;
        return Ok(());
    }
    let input = code_input(tx, task)?.ok_or_else(required)?;
    let reviewed = evidence.reviewed.as_ref().ok_or_else(required)?;
    if input["tree"] != witness.tree
        || input["version"]["id"] != reviewed.id
        || input["version"]["digest"] != reviewed.digest
    {
        return Err(required());
    }
    if role == Some("codeReviewer") {
        tx.execute("UPDATE code_acceptance SET review_id=?2,test_id=NULL,check_results=NULL WHERE work_item_id=(SELECT work_item_id FROM schedule WHERE task_id=?1)",params![task,version]).map_err(sql)?;
    } else {
        if input["reviewId"].is_null()
            || witness.checks.is_empty()
            || witness.checks.iter().any(|r| r.exit_code != Some(0))
        {
            return Err(required());
        }
        let same_harness:bool=tx.query_row("SELECT harness_version IS (SELECT version_id FROM repository_findings WHERE task_id=?1) FROM specification_state WHERE task_id=?1",[task],|r|r.get(0)).map_err(sql)?;
        if !same_harness {
            return Err(required());
        }
        tx.execute("UPDATE code_acceptance SET test_id=?2,check_results=?3 WHERE work_item_id=(SELECT work_item_id FROM schedule WHERE task_id=?1)",params![task,version,serde_json::to_string(&witness.checks).unwrap()]).map_err(sql)?;
    }
    Ok(())
}
pub(super) fn verified_items(db: &Connection, task: &str) -> Result<bool, AppError> {
    db.query_row("SELECT NOT EXISTS(SELECT 1 FROM work_items w WHERE w.task_id=?1 AND (w.ordinal>0 OR NOT EXISTS(SELECT 1 FROM work_items child WHERE child.task_id=w.task_id AND child.ordinal>0))
       AND NOT EXISTS(SELECT 1 FROM code_acceptance c JOIN specification_state s ON s.version_id=c.spec_id AND s.task_id=w.task_id JOIN schedule q ON q.task_id=s.task_id AND q.requirements_epoch=s.requirements_epoch
       WHERE c.work_item_id=w.id AND s.approved_review=s.review_id AND c.test_id IS NOT NULL AND c.review_id IS NOT NULL))",[task],|r|r.get(0)).map_err(sql)
}
