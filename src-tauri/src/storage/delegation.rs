//! Commands on the single SQLite writer, scoped to one running parent attempt.
use super::{actions::fresh, budgets, migrations::sql, scheduling::record_object};
use crate::{
    domain::{
        budget::UsageDelta,
        types::{AppError, ArtifactRef, EffectivePlan},
    },
    execution::{
        adapter::AdapterCapabilities,
        admission::{ProfileLimits, admit_profile},
        protocol::error,
        sandbox::SandboxSpec,
    },
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

pub(crate) enum Operation {
    Reserve(String),
    Spawn {
        id: String,
        pid: u32,
        identity: String,
    },
    Usage {
        id: String,
        usage: UsageDelta,
    },
    Finish {
        id: String,
        result: Option<ArtifactRef>,
        reason: String,
    },
    Cancel(String),
    Status(String),
    Result(String),
}

pub(crate) fn execute(
    tx: &Transaction,
    objects: &super::objects::ObjectStore,
    parent: &str,
    op: Operation,
) -> Result<Value, AppError> {
    let closed = || {
        error(
            "delegate_owner",
            "Родительская попытка или вложенная попытка недоступна",
        )
    };
    let (task,current):(String,bool)=tx.query_row(
        "SELECT r.task_id,s.requirements_epoch=p.requirements_epoch FROM attempts p JOIN runs r ON r.id=p.run_id
         JOIN schedule s ON s.run_id=p.run_id JOIN tasks t ON t.id=r.task_id
         WHERE p.id=?1 AND p.parent_id IS NULL AND p.status='running' AND t.status='running'",
         [parent],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)?.ok_or_else(closed)?;
    if !current
        && !matches!(
            &op,
            Operation::Finish { .. } | Operation::Usage { .. } | Operation::Cancel(_)
        )
    {
        return Err(error(
            "inputs_changed",
            "Требования родительской попытки изменились",
        ));
    }
    let id = match &op {
        Operation::Reserve(input) => return reserve(tx, objects, &task, parent, input),
        Operation::Spawn { id, .. }
        | Operation::Usage { id, .. }
        | Operation::Finish { id, .. }
        | Operation::Cancel(id)
        | Operation::Status(id)
        | Operation::Result(id) => id.clone(),
    };
    let status: String = tx
        .query_row(
            "SELECT status FROM attempts WHERE id=?1 AND parent_id=?2",
            params![id, parent],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or_else(closed)?;
    let cancelled:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM execution_events WHERE attempt_id=?1 AND kind='delegateCancelRequested')",[&id],|r|r.get(0)).map_err(sql)?;
    let state = match op {
        Operation::Spawn { pid, identity, .. } if status == "prepared" && !cancelled => {
            tx.execute(
                "UPDATE attempts SET status='running',pid=?2,supervisor_identity=?3 WHERE id=?1",
                params![id, pid, identity],
            )
            .map_err(sql)?;
            "running"
        }
        Operation::Usage { usage, .. } if status == "running" => {
            tx.execute("UPDATE attempt_reservations SET reported_usage=?2 WHERE attempt_id=?1 AND usage IS NULL",params![id,json!(usage).to_string()]).map_err(sql)?;
            return Ok(Value::Null);
        }
        Operation::Finish { result, reason, .. }
            if matches!(status.as_str(), "running" | "prepared") =>
        {
            let state = if !current || cancelled {
                "cancelled"
            } else if let Some(artifact) = result {
                if status != "running" {
                    return Err(closed());
                }
                record_object(tx, "delegate_result", &id, &artifact)?;
                let version = fresh(tx)?;
                tx.execute(
                    "INSERT INTO artifacts VALUES(?1,?2,'delegate_result')",
                    params![id, task],
                )
                .map_err(sql)?;
                tx.execute(
                    "INSERT INTO artifact_versions VALUES(?1,?2,?3,1)",
                    params![version, id, artifact.digest],
                )
                .map_err(sql)?;
                "succeeded"
            } else if reason == "cancelled" {
                "cancelled"
            } else {
                "failed"
            };
            budgets::finish(tx, &id, None)?;
            tx.execute(
                "UPDATE attempts SET status=?2 WHERE id=?1",
                params![id, state],
            )
            .map_err(sql)?;
            event(tx, &task, parent, &id, state, Some(&reason))?;
            return Ok(json!({"status":state}));
        }
        Operation::Cancel(_) => {
            if matches!(status.as_str(), "prepared" | "running") {
                if !cancelled {
                    tx.execute("INSERT INTO execution_events(task_id,attempt_id,kind,payload) VALUES(?1,?2,'delegateCancelRequested',?3)",params![task,id,json!({"parentId":parent}).to_string()]).map_err(sql)?;
                }
                return Ok(json!({"status":"stopping"}));
            }
            return Ok(json!({"status":status}));
        }
        Operation::Status(_) => {
            return Ok(
                json!({"status":if cancelled && matches!(status.as_str(),"running"|"prepared") {"stopping"}else{&status}}),
            );
        }
        Operation::Result(_) if status == "succeeded" => {
            let (version,digest,size):(String,String,i64)=tx.query_row("SELECT v.id,v.digest,o.size_bytes FROM artifact_versions v JOIN objects o ON o.digest=v.digest WHERE v.artifact_id=?1",[&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(sql)?;
            return Ok(json!({"versionId":version,"digest":digest,"sizeBytes":size}));
        }
        Operation::Result(_) => return Err(error("not_ready", "Результат ещё недоступен")),
        _ => return Err(closed()),
    };
    event(tx, &task, parent, &id, state, None)?;
    Ok(json!({"status":state}))
}
fn event(
    tx: &Transaction,
    task: &str,
    parent: &str,
    id: &str,
    status: &str,
    reason: Option<&str>,
) -> Result<(), AppError> {
    tx.execute("INSERT INTO execution_events(task_id,attempt_id,kind,payload) VALUES(?1,?2,'delegateUpdated',?3)",params![task,id,json!({"parentId":parent,"status":status,"reason":reason}).to_string()]).map_err(sql)?;
    Ok(())
}
fn reserve(
    tx: &Transaction,
    objects: &super::objects::ObjectStore,
    task: &str,
    parent: &str,
    input: &str,
) -> Result<Value, AppError> {
    let row=tx.query_row("SELECT p.plan,si.stage_id,r.source,r.profile_index,r.sandbox FROM attempts p
        JOIN stage_instances si ON si.id=p.instance_id JOIN attempt_reservations r ON r.attempt_id=p.id AND r.usage IS NULL WHERE p.id=?1",
        [parent],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,u32>(3)?,r.get::<_,String>(4)?))).map_err(sql)?;
    let invalid = || error("invalid_plan", "Некорректный снимок родительского этапа");
    let plan: EffectivePlan = serde_json::from_str(&row.0).map_err(|_| invalid())?;
    let stage = plan
        .stages
        .iter()
        .find(|s| s.stage.id == row.1)
        .ok_or_else(invalid)?;
    let frozen: SandboxSpec = serde_json::from_str(&row.4).map_err(|_| invalid())?;
    let profile = stage.connections.get(row.3 as usize).ok_or_else(invalid)?;
    let cap = match row.2.as_str() {
        "fixture" if cfg!(feature = "test-fixtures") => AdapterCapabilities {
            fresh_session: true,
            native_delegation_off: true,
            strict_budget: true,
            broker: true,
            tool_policy: true,
            ..Default::default()
        },
        "codex" => crate::execution::adapters::codex::capabilities(),
        _ => {
            return Err(error(
                "broker",
                "Адаптер не поддерживает канал делегирования",
            ));
        }
    };
    if !cap.broker
        || (frozen.accepts_changes()
            && !matches!(
                super::development::role(&stage.stage.kind),
                Some("smallExecutor" | "largeExecutor")
            ))
    {
        return Err(error(
            "broker",
            "Для этого этапа недоступно изолированное делегирование",
        ));
    }
    let active: u32 = tx
        .query_row(
            "SELECT count(*) FROM attempts WHERE parent_id=?1 AND status IN ('prepared','running')",
            [parent],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if u64::from(active) >= stage.settings.max_subagents.unwrap_or(0) {
        return Err(error("delegate_limit", "Все места делегирования заняты"));
    }
    let mut ledger = budgets::load(tx, task)?;
    let admitted = admit_profile(
        &plan,
        stage,
        profile,
        &frozen.directory,
        ProfileLimits {
            cap: &cap,
            upper_bound: (row.2 == "fixture").then_some(0),
        },
        frozen.accepts_changes(),
        &mut ledger,
    )?;
    if serde_json::to_value(&admitted.sandbox).map_err(|_| invalid())?
        != serde_json::to_value(&frozen).map_err(|_| invalid())?
    {
        return Err(error("repository_changed", "Рабочая папка изменилась"));
    }
    if input.len() > crate::execution::protocol::FRAME_BYTES {
        return Err(error(
            "delegate_input",
            "Слишком большой вход делегирования",
        ));
    }
    let input = objects.put(&mut input.as_bytes())?;
    let id = fresh(tx)?;
    let instance:String=tx.query_row("INSERT INTO stage_instances SELECT ?2,s.task_id,s.workflow_id,'delegate/'||p.id,s.work_item_id
        FROM attempts p JOIN stage_instances s ON s.id=p.instance_id WHERE p.id=?1
        ON CONFLICT(task_id,workflow_id,stage_id,work_item_id) DO UPDATE SET stage_id=excluded.stage_id RETURNING id",params![parent,fresh(tx)?],|r|r.get(0)).map_err(sql)?;
    record_object(tx, "attempt_input", &id, &input)?;
    tx.execute("INSERT INTO attempts(id,run_id,instance_id,ordinal,status,plan,input_digest,parent_id,requirements_epoch)
        SELECT ?2,p.run_id,?3,(SELECT coalesce(max(ordinal),0)+1 FROM attempts WHERE instance_id=?3),'prepared',p.plan,?4,p.id,p.requirements_epoch
        FROM attempts p WHERE p.id=?1",params![parent,id,instance,input.digest]).map_err(sql)?;
    budgets::bind(tx, task, &id, &ledger, &admitted, &row.2)?;
    tx.execute("UPDATE attempt_reservations SET profile_index=?3,usage_snapshot=(SELECT usage_snapshot FROM attempt_reservations WHERE attempt_id=?1) WHERE attempt_id=?2",params![parent,id,row.3]).map_err(sql)?;
    event(tx, task, parent, &id, "prepared", None)?;
    Ok(json!({"attemptId":id}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Store;

    #[test]
    fn cancellation_and_result_queries_are_scoped_to_the_running_parent() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let db = rusqlite::Connection::open(
            root.path()
                .join("workspaces")
                .join(store.generation())
                .join("workspace.sqlite"),
        )
        .unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
            INSERT INTO workflows VALUES('w',1,'{}');
            INSERT INTO tasks(id,revision,title,config,status,created_ms,updated_ms)
                VALUES('task',1,'Test','null','running',1,1);
            INSERT INTO runs VALUES('run','task',1,'running');
            INSERT INTO work_items VALUES('item','task',0,'criteria','[]');
            INSERT INTO stage_instances VALUES('stage','task','w','model','item');
            INSERT INTO schedule(task_id,workflow_id,stage_id,work_item_id,reason,run_id)
                VALUES('task','w','model','item','running','run');
            INSERT INTO attempts(id,run_id,instance_id,ordinal,status,plan,parent_id) VALUES
                ('parent','run','stage',1,'running','{}',NULL),
                ('other','run','stage',2,'running','{}',NULL),
                ('child','run','stage',3,'prepared','{}','parent');",
        )
        .unwrap();

        let status = || Operation::Status("child".into());
        assert_eq!(
            store.delegate("other", status()).unwrap_err().code,
            "delegate_owner"
        );
        assert_eq!(
            store
                .delegate("parent", Operation::Result("child".into()))
                .unwrap_err()
                .code,
            "not_ready"
        );
        for _ in 0..2 {
            assert_eq!(
                store
                    .delegate("parent", Operation::Cancel("child".into()))
                    .unwrap()["status"],
                "stopping"
            );
        }
        assert_eq!(
            store.delegate("parent", status()).unwrap()["status"],
            "stopping"
        );
        assert!(
            store
                .delegate(
                    "parent",
                    Operation::Spawn {
                        id: "child".into(),
                        pid: 42,
                        identity: "fixture".into()
                    }
                )
                .is_err()
        );
        assert_eq!(
            store
                .delegate(
                    "parent",
                    Operation::Finish {
                        id: "child".into(),
                        result: None,
                        reason: "cancelled".into(),
                    }
                )
                .unwrap()["status"],
            "cancelled"
        );
        assert_eq!(
            store.delegate("parent", status()).unwrap()["status"],
            "cancelled"
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM execution_events WHERE kind='delegateCancelRequested'",
                [],
                |r| r.get::<_, u32>(0)
            )
            .unwrap(),
            1
        );
    }
}
