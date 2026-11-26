//! All transitions below run on the single writer, inside the caller's transaction.
use super::{actions::fresh, catalog, migrations::sql};
use crate::{
    application::scheduler::repository_keys,
    domain::{
        approvals::{ArtifactDecision, DecisionKind, check_decision},
        plan::resolve_plan,
        types::{AppError, ArtifactRef, EffectivePlan, TaskConfig},
        workflow::StageKind,
    },
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;
use std::path::PathBuf;

fn error(code: &str, msg: &str) -> AppError {
    AppError::new(code, "execution", msg)
}
fn set_state(tx: &Transaction, task: &str, status: &str, reason: &str) -> Result<(), AppError> {
    tx.execute(
        "UPDATE tasks SET status=?2 WHERE id=?1",
        params![task, status],
    )
    .map_err(sql)?;
    tx.execute(
        "UPDATE schedule SET reason=?2 WHERE task_id=?1",
        params![task, reason],
    )
    .map_err(sql)?;
    tx.execute(
        "UPDATE runs SET status=?2 WHERE id=(SELECT run_id FROM schedule WHERE task_id=?1)",
        params![task, status],
    )
    .map_err(sql)?;
    Ok(())
}
fn release(tx: &Transaction, task: &str) -> Result<(), AppError> {
    tx.execute(
        "DELETE FROM repository_reservations WHERE task_id=?1",
        [task],
    )
    .map_err(sql)?;
    Ok(())
}

struct Context {
    plan: EffectivePlan,
    config: TaskConfig,
    folder: Option<PathBuf>,
    slots: u64,
}
fn context(tx: &rusqlite::Connection, task: &str) -> Result<Context, AppError> {
    let raw: String = tx
        .query_row("SELECT config FROM tasks WHERE id=?1", [task], |r| r.get(0))
        .map_err(sql)?;
    let config: TaskConfig = serde_json::from_str(&raw).map_err(|_| {
        error(
            "configuration_required",
            "Назначьте проект, процесс и режим",
        )
    })?;
    let cat = catalog::read(tx)?;
    let plan = resolve_plan(&cat, &config)?;
    let folder = cat
        .projects
        .iter()
        .find(|p| p.id == config.project_id)
        .and_then(|p| p.folder.as_deref())
        .map(PathBuf::from);
    let slots = cat.global.parallelism.map_or(1, |n| n.get());
    Ok(Context {
        config,
        plan,
        folder,
        slots,
    })
}

fn acquire(tx: &Transaction, task: &str, c: &Context) -> Result<(), AppError> {
    let keys = match &c.folder {
        Some(path) => repository_keys(path)?,
        None => vec![format!("project:{}", c.config.project_id)],
    };
    let identities = serde_json::to_string(&keys).unwrap();
    let saved: Option<String> = tx
        .query_row(
            "SELECT identities FROM workspace_identities WHERE task_id=?1",
            [task],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    if saved.as_ref().is_some_and(|v| v != &identities) {
        return Err(error(
            "repository_changed",
            "Рабочая копия проекта изменилась. Для другой копии создайте задачу.",
        ));
    }
    tx.execute(
        "INSERT INTO workspace_identities VALUES(?1,?2) ON CONFLICT DO NOTHING",
        params![task, identities],
    )
    .map_err(sql)?;
    for key in &keys {
        let owner: Option<String> = tx
            .query_row(
                "SELECT task_id FROM repository_reservations WHERE identity=?1",
                [key],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        if owner.is_some_and(|id| id != task) {
            return Err(error(
                "repository_busy",
                "Рабочая копия закреплена за другой задачей",
            ));
        }
    }
    for key in keys {
        tx.execute(
            "INSERT INTO repository_reservations VALUES(?1,?2) ON CONFLICT DO NOTHING",
            params![key, task],
        )
        .map_err(sql)?;
    }
    Ok(())
}
fn guard_paths(db: &rusqlite::Connection, task: &str) -> Result<Vec<PathBuf>, AppError> {
    use sha2::{Digest, Sha256};
    let root = db
        .path()
        .and_then(|p| std::path::Path::new(p).ancestors().nth(3))
        .ok_or_else(repository_error)?
        .join("locks");
    let mut st = db
        .prepare("SELECT identity FROM repository_reservations WHERE task_id=?1 ORDER BY identity")
        .map_err(sql)?;
    let keys = st
        .query_map([task], |r| r.get::<_, String>(0))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    Ok(keys
        .iter()
        .map(|key| {
            root.join(
                Sha256::digest(key.as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
            )
        })
        .collect())
}
fn check_drained(db: &rusqlite::Connection, task: &str) -> Result<(), AppError> {
    crate::execution::locks::hold(&guard_paths(db, task)?)
        .map(|_| ())
        .map_err(|_| {
            error(
                "supervisor_active",
                "Прежнее дерево процессов ещё не освободило рабочую папку",
            )
        })
}
pub(super) fn active_snapshots(tx: &Transaction) -> Result<Vec<(String, String)>, AppError> {
    let mut stmt = tx
        .prepare("SELECT id FROM tasks WHERE status='running'")
        .map_err(sql)?;
    let tasks = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    tasks
        .into_iter()
        .map(|id| {
            let c = context(tx, &id)?;
            Ok((id, json!([c.plan, c.folder, c.config]).to_string()))
        })
        .collect()
}
pub(super) fn affected_tasks(
    tx: &Transaction,
    previous: &[(String, String)],
) -> Result<Vec<String>, AppError> {
    let mut changed = Vec::new();
    for (id, old) in previous {
        let c = context(tx, id)?;
        if &json!([c.plan, c.folder, c.config]).to_string() != old {
            changed.push(id.clone());
        }
    }
    Ok(changed)
}
pub(super) fn start(tx: &Transaction, task: &str, resume: bool, now: i64) -> Result<(), AppError> {
    let (status, archived): (String, bool) = tx
        .query_row(
            "SELECT status,archived FROM tasks WHERE id=?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(sql)?;
    if archived
        || !(if resume {
            matches!(status.as_str(), "stopped" | "interrupted" | "blocked")
        } else {
            status == "queued"
        })
    {
        return Err(error(
            "invalid_state",
            "Запуск недоступен в текущем состоянии",
        ));
    }
    let c = context(tx, task)?;
    if let Some(e) = c.plan.errors.first() {
        return Err(e.clone());
    }
    let root = format!("root:{task}");
    tx.execute("INSERT INTO work_items VALUES(?1,?2,0,(SELECT title FROM tasks WHERE id=?2),'[]') ON CONFLICT(id) DO NOTHING",params![root,task]).map_err(sql)?;
    let workflow = &c.config.workflow_id;
    tx.execute("INSERT INTO schedule(task_id,workflow_id,stage_id,work_item_id,reason) VALUES(?1,?2,?3,?4,'requested') ON CONFLICT DO NOTHING",params![task,workflow,c.plan.stages[0].stage.id,root]).map_err(sql)?;
    let old: String = tx
        .query_row(
            "SELECT workflow_id FROM schedule WHERE task_id=?1",
            [task],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if old != *workflow {
        return Err(error(
            "workflow_changed",
            "Для изменённого процесса нужна новая задача",
        ));
    }
    check_drained(tx, task)?;
    tx.execute_batch("SAVEPOINT scheduler_admission")
        .map_err(sql)?;
    let result = begin_run(tx, task, &c, now);
    match result {
        Err(e) if matches!(e.code.as_str(), "repository_busy" | "slots_busy") => {
            tx.execute_batch("ROLLBACK TO scheduler_admission; RELEASE scheduler_admission")
                .map_err(sql)?;
            tx.execute("INSERT INTO scheduler_queue VALUES(?1,?2,?3) ON CONFLICT(task_id) DO UPDATE SET reason=excluded.reason",params![task,now,e.code]).map_err(sql)?;
            tx.execute("UPDATE tasks SET status='queued' WHERE id=?1", [task])
                .map_err(sql)?;
            tx.execute(
                "UPDATE schedule SET reason=?2 WHERE task_id=?1",
                params![task, e.code],
            )
            .map_err(sql)?;
            Ok(())
        }
        Ok(()) => {
            tx.execute_batch("RELEASE scheduler_admission")
                .map_err(sql)?;
            tx.execute("DELETE FROM scheduler_queue WHERE task_id=?1", [task])
                .map_err(sql)?;
            Ok(())
        }
        Err(e) => {
            tx.execute_batch("ROLLBACK TO scheduler_admission; RELEASE scheduler_admission")
                .map_err(sql)?;
            Err(e)
        }
    }
}

fn begin_run(tx: &Transaction, task: &str, c: &Context, now: i64) -> Result<(), AppError> {
    acquire(tx, task, c)?;
    let pending: Option<String> = tx
        .query_row(
            "SELECT pending_correction FROM schedule WHERE task_id=?1",
            [task],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if let Some(target) = pending {
        let next=tx.execute("UPDATE schedule SET cycles=cycles+1,stage_id=?2,pending_correction=NULL WHERE task_id=?1 AND cycles<?3",params![task,target,i64::try_from(c.plan.settings.max_cycles.unwrap_or(3)).unwrap_or(i64::MAX)]).map_err(sql)?;
        if next == 0 {
            return set_state(tx, task, "blocked", "cycle_limit");
        }
        tx.execute("INSERT INTO execution_events(task_id,kind,payload) VALUES(?1,'transition',json_object('reason','correction','to',?2))",params![task,target]).map_err(sql)?;
    }
    let run = fresh(tx)?;
    tx.execute(
        "INSERT INTO runs VALUES(?1,?2,?3,'running')",
        params![run, task, now],
    )
    .map_err(sql)?;
    tx.execute(
        "UPDATE schedule SET run_id=?2 WHERE task_id=?1",
        params![task, run],
    )
    .map_err(sql)?;
    prepare(tx, task, c)
}

pub(super) fn promote(tx: &Transaction) -> Result<Vec<String>, AppError> {
    let mut cursor = None;
    let mut prepared = Vec::new();
    loop {
        let page = {
            let mut st=tx.prepare("SELECT rowid,task_id,requested_ms FROM scheduler_queue WHERE rowid>?1 ORDER BY rowid LIMIT 64").map_err(sql)?;
            st.query_map([cursor.unwrap_or(0)], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?
        };
        if page.is_empty() {
            break;
        }
        for (row, task, now) in page {
            cursor = Some(row);
            match start(tx, &task, false, now) {
                Ok(()) => {}
                Err(e) if matches!(e.code.as_str(), "storage" | "read_only" | "disk_full") => {
                    return Err(e);
                }
                Err(e) => {
                    set_state(tx, &task, "blocked", &e.code)?;
                    tx.execute("DELETE FROM scheduler_queue WHERE task_id=?1", [&task])
                        .map_err(sql)?;
                }
            }
            let queued: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM scheduler_queue WHERE task_id=?1)",
                    [&task],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            if !queued {
                tx.execute("UPDATE tasks SET revision=revision+1,updated_ms=cast(unixepoch('subsec')*1000 AS INTEGER) WHERE id=?1",[&task]).map_err(sql)?;
                tx.execute("INSERT INTO execution_events(task_id,kind,payload) SELECT id,'queueAdvanced',json_object('id',id,'revision',revision) FROM tasks WHERE id=?1",[&task]).map_err(sql)?;
                prepared.push(task);
            }
        }
    }
    Ok(prepared)
}

fn prepare(tx: &Transaction, task: &str, c: &Context) -> Result<(), AppError> {
    prepare_profile(tx, task, c, 0, None)
}
fn prepare_profile(
    tx: &Transaction,
    task: &str,
    c: &Context,
    profile_index: usize,
    previous: Option<(&str, &str)>,
) -> Result<(), AppError> {
    let (stage_id, work, run, epoch): (String, String, String, i64) = tx
        .query_row(
            "SELECT stage_id,work_item_id,run_id,requirements_epoch FROM schedule WHERE task_id=?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(sql)?;
    let Some(stage) = c.plan.stages.iter().find(|s| s.stage.id == stage_id) else {
        return Err(error("stage_changed", "Текущий этап удалён"));
    };
    if matches!(stage.stage.kind, StageKind::Manual { .. }) {
        return set_state(tx, task, "awaiting_decision", "manual_decision");
    }
    let active: i64 = tx
        .query_row(
            "SELECT count(*) FROM tasks WHERE status='running' AND id<>?1",
            [task],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if active as u64 >= c.slots {
        return Err(error("slots_busy", "Все места исполнения заняты"));
    }
    let selected = stage.connections.get(profile_index);
    if let Some(profile) = selected {
        let unverified: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM workspace_settings WHERE key=?1)",
                [format!("unverified/{}", profile.id)],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if unverified {
            return set_state(tx, task, "blocked", "imported_profile_unverified");
        }
    }
    let fixture = cfg!(feature = "test-fixtures")
        && matches!(&stage.stage.kind, StageKind::Model { .. })
        && selected.is_some_and(|p| {
            p.command.as_deref() == Some("orkestrator-fixture") && p.args.is_empty()
        });
    if fixture && c.folder.is_none() {
        return Err(repository_error());
    }
    let codex = selected.is_some_and(crate::execution::adapters::codex::profile_supported);
    let kimi = selected.is_some_and(crate::execution::adapters::kimi::profile_supported);
    if !fixture && !codex && !kimi {
        tx.execute("UPDATE runs SET status='blocked' WHERE id=?1", [&run])
            .map_err(sql)?;
        release(tx, task)?;
        return set_state(tx, task, "blocked", "adapter_unavailable");
    }
    if matches!(&stage.stage.kind,StageKind::Model{role:Some(r),..} if matches!(r.as_str(),"decomposer"|"smallExecutor"|"largeExecutor"))
        && !super::development::approved(tx, task)?
    {
        return set_state(tx, task, "blocked", "approval_required");
    }
    let instance:String=tx.query_row("INSERT INTO stage_instances VALUES(?1,?2,?3,?4,?5) ON CONFLICT(task_id,workflow_id,stage_id,work_item_id) DO UPDATE SET stage_id=excluded.stage_id RETURNING id",params![fresh(tx)?,task,c.config.workflow_id,stage_id,work],|r|r.get(0)).map_err(sql)?;
    let ordinal: i64 = tx
        .query_row(
            "SELECT coalesce(max(ordinal),0)+1 FROM attempts WHERE instance_id=?1",
            [&instance],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if ordinal as u64 > stage.settings.max_attempts.map_or(3, |x| x.get()) {
        return set_state(tx, task, "blocked", "attempt_limit");
    }
    let mut ledger = super::budgets::load(tx, task)?;
    // This executable implements a fixed protocol, performs no model calls and
    // exposes no model tools. Its measured bound cannot be reused for a CLI.
    let capabilities = if kimi {
        crate::execution::adapters::kimi::capabilities()
    } else if codex {
        crate::execution::adapters::codex::capabilities()
    } else {
        crate::execution::adapter::AdapterCapabilities {
            fresh_session: true,
            native_delegation_off: true,
            broker: true,
            strict_budget: true,
            tool_policy: true,
            ..Default::default()
        }
    };
    let empty;
    let directory = if let Some(folder) = &c.folder {
        folder.as_path()
    } else {
        use std::os::unix::fs::DirBuilderExt;
        let root = tx
            .path()
            .and_then(|p| std::path::Path::new(p).parent())
            .ok_or_else(repository_error)?;
        empty = root.join("work").join(task);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&empty)
            .map_err(|_| repository_error())?;
        &empty
    };
    let admission = match crate::execution::admission::admit_profile(
        &c.plan,
        stage,
        selected.ok_or_else(|| error("profile", "Профиль отсутствует"))?,
        directory,
        crate::execution::admission::ProfileLimits {
            cap: &capabilities,
            upper_bound: fixture.then_some(0),
        },
        !super::development::has_spec_process(&c.plan) || super::development::approved(tx, task)?,
        &mut ledger,
    ) {
        Ok(a) => a,
        Err(e) => return set_state(tx, task, "blocked", &e.code),
    };
    let attempt = fresh(tx)?;
    tx.execute("INSERT INTO attempts(id,run_id,instance_id,ordinal,status,plan,requirements_epoch) VALUES(?1,?2,?3,?4,'prepared',?5,?6)",params![attempt,run,instance,ordinal,serde_json::to_string(&c.plan).unwrap(),epoch]).map_err(sql)?;
    super::budgets::bind(
        tx,
        task,
        &attempt,
        &ledger,
        &admission,
        if fixture {
            "fixture"
        } else if kimi {
            "kimi"
        } else {
            "codex"
        },
    )?;
    tx.execute("UPDATE attempt_reservations SET profile_index=?2,previous_attempt=?3,expected_tree=?4 WHERE attempt_id=?1",
        params![attempt,profile_index as i64,previous.map(|v|v.0),previous.map(|v|v.1)]).map_err(sql)?;
    if !fixture {
        let profile = selected.ok_or_else(|| error("profile", "Нет выбранного профиля"))?;
        let provider = if kimi { "kimi" } else { "codex" };
        tx.execute("UPDATE attempt_reservations SET usage_snapshot=json_object(
            'model',json_array(?2,?3),'modelName',?2||' / '||?3,'chat',?4,'chatName',(SELECT title FROM tasks WHERE id=?4),
            'workflow',?5,'workflowName',(SELECT json_extract(config,'$.name') FROM workflows WHERE id=?5),'stage',?6,'stageName',?7)
            WHERE attempt_id=?1",params![attempt,provider,profile.model_id,task,c.config.workflow_id,stage_id,stage.stage.name]).map_err(sql)?;
    }
    tx.execute("INSERT INTO execution_events(task_id,attempt_id,kind,payload) VALUES(?1,?2,'attemptPrepared',?3)",params![task,attempt,json!({"stageId":stage_id,"ordinal":ordinal}).to_string()]).map_err(sql)?;
    set_state(tx, task, "running", "prepared")
}

pub(super) fn clarify(tx: &Transaction, task: &str) -> Result<(), AppError> {
    let status: Option<String> = tx
        .query_row(
            "SELECT t.status FROM tasks t JOIN schedule s ON s.task_id=t.id WHERE t.id=?1",
            [task],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    let Some(status) = status else {
        return Ok(());
    };
    tx.execute("DELETE FROM test_diagnostics WHERE task_id=?1", [task])
        .map_err(sql)?;
    tx.execute(
        "UPDATE schedule SET requirements_epoch=requirements_epoch+1 WHERE task_id=?1",
        [task],
    )
    .map_err(sql)?;
    if status == "awaiting_decision" {
        require_revision(tx, task, &context(tx, task)?)?;
    }
    Ok(())
}
fn require_revision(tx: &Transaction, task: &str, c: &Context) -> Result<(), AppError> {
    let stage = c
        .plan
        .stages
        .iter()
        .find(|s| super::development::role(&s.stage.kind) == Some("specAuthor"))
        .unwrap_or(&c.plan.stages[0]);
    tx.execute(
        "UPDATE schedule SET stage_id=?2,work_item_id=?3 WHERE task_id=?1",
        params![task, stage.stage.id, format!("root:{task}")],
    )
    .map_err(sql)?;
    set_state(tx, task, "blocked", "requirements_changed")
}

pub(super) fn stop(tx: &Transaction, task: &str) -> Result<(), AppError> {
    let (status,owned):(String,bool)=tx.query_row("SELECT status,EXISTS(SELECT 1 FROM schedule s WHERE s.task_id=t.id) FROM tasks t WHERE id=?1",[task],|r|Ok((r.get(0)?,r.get(1)?))).map_err(sql)?;
    if !owned
        || !matches!(
            status.as_str(),
            "running" | "awaiting_decision" | "blocked" | "interrupted" | "queued"
        )
    {
        return Err(error("invalid_state", "Задача не ожидает остановки"));
    }
    if status == "interrupted" {
        check_drained(tx, task)?;
    }
    tx.execute(
        "UPDATE runs SET status='stopped' WHERE id=(SELECT run_id FROM schedule WHERE task_id=?1)",
        [task],
    )
    .map_err(sql)?;
    tx.execute("UPDATE attempts SET status='cancelled' WHERE run_id IN (SELECT id FROM runs WHERE task_id=?1) AND status IN ('prepared','running')",[task]).map_err(sql)?;
    tx.execute("DELETE FROM scheduler_queue WHERE task_id=?1", [task])
        .map_err(sql)?;
    super::budgets::interrupt(tx, Some(task))?;
    release(tx, task)?;
    set_state(tx, task, "stopped", "user_stop")
}

fn advance(
    tx: &Transaction,
    task: &str,
    c: &Context,
    success: bool,
    tested_now: bool,
) -> Result<(), AppError> {
    let (id, cycles, run): (String, i64, String) = tx
        .query_row(
            "SELECT stage_id,cycles,run_id FROM schedule WHERE task_id=?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(sql)?;
    let index = c
        .plan
        .stages
        .iter()
        .position(|s| s.stage.id == id)
        .ok_or_else(|| error("stage_changed", "Текущий этап удалён"))?;
    let stage = &c.plan.stages[index].stage;
    let route = if success {
        &stage.success_route
    } else {
        &stage.error_route
    };
    let next = match route.as_str() {
        "next" => c.plan.stages.get(index + 1).map(|_| index + 1),
        "finish" if !success => return set_state(tx, task, "blocked", "criteria_not_met"),
        "finish" => None,
        "stop" => {
            stop(tx, task)?;
            return set_state(tx, task, "stopped", "workflow_stop");
        }
        id => Some(
            c.plan
                .stages
                .iter()
                .position(|s| s.stage.id == id)
                .ok_or_else(|| error("unknown_route", "Этап перехода отсутствует"))?,
        ),
    };
    if let Some(next) = next {
        let correction = next <= index || !success;
        if correction && cycles as u64 >= c.plan.settings.max_cycles.unwrap_or(3) {
            tx.execute(
                "UPDATE schedule SET pending_correction=?2 WHERE task_id=?1",
                params![task, c.plan.stages[next].stage.id],
            )
            .map_err(sql)?;
            return set_state(tx, task, "blocked", "cycle_limit");
        }
        tx.execute(
            "UPDATE schedule SET stage_id=?2,cycles=cycles+?3 WHERE task_id=?1",
            params![task, c.plan.stages[next].stage.id, correction],
        )
        .map_err(sql)?;
        tx.execute("INSERT INTO execution_events(task_id,kind,payload) VALUES(?1,'transition',?2)",params![task,json!({"reason":if correction{"correction"}else{"advance"},"from":id,"to":c.plan.stages[next].stage.id}).to_string()]).map_err(sql)?;
        prepare(tx, task, c)
    } else {
        if super::development::has_spec_process(&c.plan)
            && c.plan.stages.iter().any(|s| {
                matches!(
                    super::development::role(&s.stage.kind),
                    Some("smallExecutor" | "largeExecutor")
                )
            })
        {
            if super::development::next_item(tx, task, &c.plan)? {
                return prepare(tx, task, c);
            }
            if !tested_now || !super::development::verified_items(tx, task)? {
                return set_state(tx, task, "blocked", "verification_required");
            }
        }
        tx.execute("UPDATE runs SET status='completed' WHERE id=?1", [run])
            .map_err(sql)?;
        release(tx, task)?;
        set_state(tx, task, "completed", "workflow_finished")
    }
}

pub(super) fn decision_target(
    db: &rusqlite::Connection,
    task: &str,
) -> Result<Option<super::VersionRef>, AppError> {
    let waiting: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND status='awaiting_decision')",
            [task],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if !waiting {
        return Ok(None);
    }
    if super::development::has_spec_process(&context(db, task)?.plan) {
        return super::development::reviewed_spec(db, task);
    }
    db.query_row("SELECT v.id,v.digest FROM tasks t JOIN schedule s ON s.task_id=t.id JOIN artifacts a ON a.task_id=t.id JOIN artifact_versions v ON v.artifact_id=a.id JOIN stage_outputs o ON o.version_id=v.id WHERE t.id=?1 AND t.status='awaiting_decision' AND o.requirements_epoch=s.requirements_epoch ORDER BY v.rowid DESC LIMIT 1",[task],|r|Ok(super::VersionRef{id:r.get(0)?,digest:r.get(1)?})).optional().map_err(sql)
}

fn route_role(
    tx: &Transaction,
    task: &str,
    c: &Context,
    roles: &[&str],
    correction: bool,
) -> Result<(), AppError> {
    let Some(target) = c
        .plan
        .stages
        .iter()
        .find(|s| super::development::role(&s.stage.kind).is_some_and(|r| roles.contains(&r)))
    else {
        return set_state(tx, task, "blocked", "missing_role");
    };
    if correction {
        let cycles: i64 = tx
            .query_row(
                "SELECT cycles FROM schedule WHERE task_id=?1",
                [task],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if cycles as u64 >= c.plan.settings.max_cycles.unwrap_or(3) {
            tx.execute(
                "UPDATE schedule SET pending_correction=?2 WHERE task_id=?1",
                params![task, target.stage.id],
            )
            .map_err(sql)?;
            return set_state(tx, task, "blocked", "cycle_limit");
        }
    }
    tx.execute(
        "UPDATE schedule SET stage_id=?2,cycles=cycles+?3 WHERE task_id=?1",
        params![task, target.stage.id, correction],
    )
    .map_err(sql)?;
    tx.execute("INSERT INTO execution_events(task_id,kind,payload) VALUES(?1,'transition',json_object('reason',?2,'to',?3))",params![task,if correction{"correction"}else{"advance"},target.stage.id]).map_err(sql)?;
    prepare(tx, task, c)
}
struct StageCompletion<'a> {
    version: &'a str,
    epoch: i64,
    kind: Option<&'a str>,
    met: bool,
    evidence: super::DevelopmentResult,
    witness: Option<super::CodeWitness>,
}
fn finish_stage(
    tx: &Transaction,
    task: &str,
    c: &Context,
    completion: StageCompletion<'_>,
) -> Result<(), AppError> {
    let StageCompletion {
        version,
        epoch,
        kind,
        met,
        evidence,
        witness,
    } = completion;
    use crate::domain::workflow::Remediation;
    if kind == Some("tester") && !met {
        tx.execute("INSERT INTO test_diagnostics VALUES(?1,?2) ON CONFLICT(task_id) DO UPDATE SET failed_version=excluded.failed_version",params![task,version]).map_err(sql)?;
        return route_role(tx, task, c, &["specReviewer"], false);
    }
    if kind == Some("specReviewer")
        && let Some(failed) = super::development::failed_test(tx, task)?
    {
        let d = evidence
            .diagnosis
            .filter(|d| d.failure == failed)
            .ok_or_else(|| {
                error(
                    "missing_diagnosis",
                    "Требуется заключение по текущей неудачной проверке",
                )
            })?;
        tx.execute("DELETE FROM test_diagnostics WHERE task_id=?1", [task])
            .map_err(sql)?;
        return match d.cause.remediation() {
            Remediation::Block => set_state(tx, task, "blocked", "environment_failure"),
            Remediation::ReviseCode => {
                route_role(tx, task, c, &["smallExecutor", "largeExecutor"], true)
            }
            Remediation::ReviseTest => route_role(tx, task, c, &["tester"], true),
            Remediation::ReviseSpecification => {
                tx.execute("UPDATE specification_state SET review_id=NULL,approved_review=NULL WHERE task_id=?1",[task]).map_err(sql)?;
                tx.execute(
                    "UPDATE schedule SET work_item_id=?2 WHERE task_id=?1",
                    params![task, format!("root:{task}")],
                )
                .map_err(sql)?;
                route_role(tx, task, c, &["specAuthor"], true)
            }
        };
    }
    if met {
        super::development::record_code(tx, task, kind, version, &evidence, witness.as_ref())?;
    }
    super::development::record(tx, task, version, epoch, kind, evidence, met)?;
    advance(
        tx,
        task,
        c,
        met,
        met && kind == Some("tester") && witness.is_some(),
    )
}

pub(super) fn decide(
    tx: &Transaction,
    task: &str,
    d: &ArtifactDecision,
    now: i64,
) -> Result<(), AppError> {
    let c = context(tx, task)?;
    if let Some(e) = c.plan.errors.first() {
        return Err(e.clone());
    }
    let specification = super::development::has_spec_process(&c.plan);
    let target = decision_target(tx, task)?
        .ok_or_else(|| error("no_current_version", "Нет актуальной проверенной версии"))?;
    let (version, digest) = (target.id, target.digest);
    check_decision(d, &version, &digest)?;
    let approved = d.kind == DecisionKind::Approve;
    tx.execute("INSERT INTO decisions(id,version_id,digest,decision,comment,created_ms) VALUES(?1,?2,?3,?4,?5,?6)",params![fresh(tx)?,version,digest,if approved{"approved"}else{"returned"},d.comment,now]).map_err(sql)?;
    if specification {
        tx.execute("UPDATE specification_state SET approved_review=CASE WHEN ?2 THEN review_id END,review_id=CASE WHEN ?2 THEN review_id END WHERE task_id=?1",params![task,approved]).map_err(sql)?;
    }
    advance(tx, task, &c, approved, false)
}

#[derive(Clone, Debug)]
pub struct PendingAttempt {
    pub id: String,
    pub cwd: PathBuf,
    pub input: String,
    pub timeout_ms: u64,
    pub check_allowed: bool,
    pub fallback_available: bool,
    pub expected_tree: Option<String>,
    pub previous_input: Option<String>,
    pub(crate) worktree_snapshot: Option<ArtifactRef>,
    pub profile: crate::domain::types::Connection,
    pub settings: crate::domain::types::Settings,
    pub sandbox: crate::execution::sandbox::SandboxSpec,
    pub locks: Vec<PathBuf>,
}
pub(super) fn pending(
    db: &rusqlite::Connection,
    task: &str,
) -> Result<Option<PendingAttempt>, AppError> {
    type PreparedRow = (
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
    );
    let data:Option<PreparedRow>=db.query_row(
        "SELECT a.id,t.title,s.stage_id,w.criteria,json_extract(p.config,'$.folder'),a.plan,s.work_item_id
         FROM schedule s JOIN tasks t ON t.id=s.task_id JOIN projects p ON p.id=t.project_id
         JOIN work_items w ON w.id=s.work_item_id JOIN attempts a ON a.run_id=s.run_id
         WHERE t.id=?1 AND t.status='running' AND a.status='prepared' AND a.parent_id IS NULL ORDER BY a.rowid DESC LIMIT 1",
         [task],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).
         optional().map_err(sql)?;
    let Some((id, title, stage, criteria, folder, plan, item)) = data else {
        return Ok(None);
    };
    let plan: serde_json::Value =
        serde_json::from_str(&plan).map_err(|_| error("invalid_plan", "Повреждён план"))?;
    let settings = plan["stages"]
        .as_array()
        .and_then(|stages| {
            stages
                .iter()
                .find(|s| s["stage"]["id"].as_str() == Some(&stage))
        })
        .ok_or_else(|| error("invalid_plan", "Этап отсутствует"))?;
    let timeout_ms = settings["settings"]["timeoutMinutes"]
        .as_u64()
        .unwrap_or(1)
        .saturating_mul(60000);
    let mut inputs=db.prepare("SELECT a.kind,v.id,v.digest FROM artifacts a JOIN artifact_versions v ON v.artifact_id=a.id WHERE a.task_id=?1 AND a.kind<>'delegate_result' AND v.ordinal=(SELECT max(ordinal) FROM artifact_versions WHERE artifact_id=a.id) ORDER BY a.kind LIMIT 257").map_err(sql)?;
    let inputs=inputs.query_map([task],|r|Ok(json!({"kind":r.get::<_,String>(0)?,"id":r.get::<_,String>(1)?,"digest":r.get::<_,String>(2)?}))).map_err(sql)?.collect::<Result<Vec<_>,_>>().map_err(sql)?;
    if inputs.len() > 256 {
        return Err(error("input_limit", "Слишком много входных артефактов"));
    }
    let mut stmt=db.prepare("SELECT id,body FROM messages WHERE task_id=?1 AND role='user' ORDER BY created_ms,rowid").map_err(sql)?;
    let mut rows = stmt.query([task]).map_err(sql)?;
    let mut requirements = Vec::new();
    let mut total_bytes = 0;
    while let Some(row) = rows.next().map_err(sql)? {
        let body: String = row.get(1).map_err(sql)?;
        total_bytes += body.len();
        if total_bytes > 512 * 1024 || requirements.len() >= 512 {
            return Err(error(
                "input_limit",
                "Требования превышают предел входа попытки",
            ));
        }
        requirements.push(json!({"id":row.get::<_,String>(0).map_err(sql)?,"text":body}));
    }
    let code = super::development::code_input(db, task)?;
    // Reviews use the exact item's version. The next implementation starts
    // with the most recent implementation for this approved specification.
    let version: Option<String> = match settings["stage"]["role"].as_str() {
        Some("codeReviewer" | "tester") => code.as_ref().and_then(|c| c["version"]["id"].as_str()).map(str::to_owned),
        Some("largeExecutor" | "smallExecutor") => db.query_row(
            "SELECT c.code_id FROM code_acceptance c JOIN specification_state s ON s.version_id=c.spec_id
             JOIN artifact_versions v ON v.id=c.code_id JOIN schedule q ON q.task_id=s.task_id
             WHERE s.task_id=?1 AND q.requirements_epoch=s.requirements_epoch AND s.approved_review=s.review_id ORDER BY v.rowid DESC LIMIT 1",
            [task], |r| r.get(0)).optional().map_err(sql)?,
        _ => None,
    };
    let worktree_snapshot = db
        .query_row(
            "SELECT o.digest,o.size_bytes FROM object_refs r JOIN objects o ON o.digest=r.digest
         WHERE r.owner_type='worktree_snapshot' AND r.owner_id=?1",
            [version],
            |r| {
                Ok(ArtifactRef {
                    digest: r.get(0)?,
                    size_bytes: r.get::<_, i64>(1)? as u64,
                })
            },
        )
        .optional()
        .map_err(sql)?;
    let input=json!({"code":code,"failedTest":super::development::failed_test(db,task)?,"harness":super::development::harness(db,task)?,"requirements":requirements,"specification":super::development::current_spec(db,task)?,"stage":stage,"role":settings["stage"]["role"],"workItem":item,"title":title,"criteria":criteria,"inputs":inputs,"instructions":settings["settings"]["instructions"]}).to_string();

    let (frozen,profile_index,expected_tree,previous_input):(String,u32,Option<String>,Option<String>)=db.query_row("SELECT b.sandbox,b.profile_index,b.expected_tree,a.input_digest FROM attempt_reservations b LEFT JOIN attempts a ON a.id=b.previous_attempt WHERE b.attempt_id=?1 AND b.usage IS NULL",[&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(sql)?;
    let profile_index = profile_index as usize;
    let sandbox: crate::execution::sandbox::SandboxSpec = serde_json::from_str(&frozen)
        .map_err(|_| error("corrupt", "Повреждён снимок изоляции попытки"))?;
    Ok(Some(PendingAttempt {
        locks: guard_paths(db, task)?,
        id,
        cwd: folder
            .map(PathBuf::from)
            .unwrap_or_else(|| sandbox.directory.clone()),
        fallback_available: settings["connections"]
            .as_array()
            .is_some_and(|v| profile_index + 1 < v.len()),
        previous_input,
        worktree_snapshot,
        expected_tree,
        profile: serde_json::from_value(settings["connections"][profile_index].clone())
            .map_err(|_| error("profile", "Снимок профиля недоступен"))?,
        settings: serde_json::from_value(settings["settings"].clone())
            .map_err(|_| error("invalid_plan", "Повреждены настройки этапа"))?,
        check_allowed: plan["policy"]["tools"] == true
            && plan["policy"]["commands"] == true
            && (plan["policy"]["allowedTools"].is_null()
                || plan["policy"]["allowedTools"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "run_check"))),
        sandbox,
        input,
        timeout_ms,
    }))
}
fn repository_error() -> AppError {
    error("folder_required", "Для исполнения требуется рабочая папка")
}
#[derive(Debug)]
pub enum AttemptUpdate {
    ModelUsage(crate::domain::budget::UsageDelta),
    RetryableFailure {
        code: String,
        tree: String,
    },
    Input(ArtifactRef),
    Spawned {
        pid: u32,
        identity: String,
    },
    Complete {
        artifact: ArtifactRef,
        criteria_met: bool,
        evidence: Box<super::DevelopmentResult>,
        witness: Option<super::CodeWitness>,
        usage: Option<crate::domain::budget::UsageDelta>,
    },
    Failed {
        code: String,
    },
}
pub(super) fn update(
    tx: &Transaction,
    task: &str,
    id: &str,
    update: AttemptUpdate,
) -> Result<(), AppError> {
    let row:Option<(String,i64,i64,String,String)>=tx.query_row("SELECT a.status,a.requirements_epoch,s.requirements_epoch,s.stage_id,a.plan FROM attempts a JOIN schedule s ON s.run_id=a.run_id JOIN tasks t ON t.id=s.task_id WHERE s.task_id=?1 AND a.id=?2 AND a.parent_id IS NULL AND t.status='running' AND a.status IN ('prepared','running')",params![task,id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(sql)?;
    let (state, epoch, current_epoch, stage, stored_plan) =
        row.ok_or_else(|| error("attempt_closed", "Попытка закрыта"))?;
    let c = context(tx, task)?;
    let policy_changed = !c.plan.runnable || serde_json::to_string(&c.plan).unwrap() != stored_plan;
    let input = matches!(update, AttemptUpdate::Input(_));
    let terminal = matches!(
        &update,
        AttemptUpdate::Complete { .. }
            | AttemptUpdate::Failed { .. }
            | AttemptUpdate::RetryableFailure { .. }
    );
    if terminal {
        let observed = match &update {
            AttemptUpdate::Complete { usage, .. } => *usage,
            _ => None,
        };
        super::budgets::finish(tx, id, observed)?;
    }
    let mut retry = None;
    let fail = match update {
        AttemptUpdate::ModelUsage(usage) if state == "running" => {
            let size=tx.execute("UPDATE attempt_reservations SET reported_usage=?2 WHERE attempt_id=?1 AND source<>'fixture' AND usage IS NULL",params![id,serde_json::to_string(&usage).unwrap()]).map_err(sql)?;
            if size != 1 {
                return Err(error(
                    "usage_conflict",
                    "Попытка не принимает расход модели",
                ));
            }
            return Ok(());
        }
        AttemptUpdate::Input(_) if policy_changed || epoch != current_epoch => {
            Some("inputs_changed".into())
        }
        AttemptUpdate::Input(r) if state == "prepared" => {
            record_object(tx, "attempt_input", id, &r)?;
            tx.execute(
                "UPDATE attempts SET input_digest=?2 WHERE id=?1",
                params![id, r.digest],
            )
            .map_err(sql)?;
            None
        }
        AttemptUpdate::Spawned { pid, identity } if state == "prepared" => {
            tx.execute(
                "UPDATE attempts SET status='running',pid=?2,supervisor_identity=?3 WHERE id=?1",
                params![id, pid, identity],
            )
            .map_err(sql)?;
            None
        }
        AttemptUpdate::Complete {
            artifact,
            criteria_met,
            evidence,
            witness,
            usage: _,
        } if state == "running" => {
            record_object(tx, "stage_result", id, &artifact)?;
            let a = format!("{task}:{stage}");
            tx.execute(
                "INSERT INTO artifacts VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",
                params![a, task, stage],
            )
            .map_err(sql)?;
            let v = fresh(tx)?;
            tx.execute("INSERT INTO artifact_versions SELECT ?1,?2,?3,coalesce(max(ordinal),0)+1 FROM artifact_versions WHERE artifact_id=?2",params![v,a,artifact.digest]).map_err(sql)?;
            tx.execute(
                "INSERT INTO stage_outputs VALUES(?1,?2,?3,?4)",
                params![id, v, epoch, criteria_met],
            )
            .map_err(sql)?;
            tx.execute(
                "UPDATE attempts SET status=?2 WHERE id=?1",
                params![id, if criteria_met { "succeeded" } else { "failed" }],
            )
            .map_err(sql)?;
            if current_epoch != epoch {
                require_revision(tx, task, &c)?;
            } else if policy_changed {
                set_state(tx, task, "blocked", "inputs_changed")?;
            } else {
                let kind = &c
                    .plan
                    .stages
                    .iter()
                    .find(|item| item.stage.id == stage)
                    .ok_or_else(|| error("stage_changed", "Этап удалён"))?
                    .stage
                    .kind;
                finish_stage(
                    tx,
                    task,
                    &c,
                    StageCompletion {
                        version: &v,
                        epoch,
                        kind: super::development::role(kind),
                        met: criteria_met,
                        evidence: *evidence,
                        witness,
                    },
                )?;
            }
            None
        }
        AttemptUpdate::RetryableFailure { code, tree } => {
            let index: u32 = tx
                .query_row(
                    "SELECT profile_index FROM attempt_reservations WHERE attempt_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            if !policy_changed
                && epoch == current_epoch
                && let Some(stage) = c.plan.stages.iter().find(|v| v.stage.id == stage)
                && let Some(next) = crate::execution::adapters::next_fallback(
                    &code,
                    index as usize,
                    stage.connections.len(),
                    check_drained(tx, task).is_ok(),
                    tree.len() == 64,
                )
            {
                retry = Some((next, tree));
            }
            Some(code)
        }
        AttemptUpdate::Failed { code } => Some(code),
        _ => return Err(error("invalid_state", "Неожиданный переход попытки")),
    };
    if let Some(reason) = &fail {
        if !terminal {
            super::budgets::finish(tx, id, None)?;
        }
        tx.execute("UPDATE attempts SET status='failed' WHERE id=?1", [id])
            .map_err(sql)?;
        tx.execute(
            "UPDATE runs SET status='blocked' WHERE id=(SELECT run_id FROM attempts WHERE id=?1)",
            [id],
        )
        .map_err(sql)?;
        if let Some((next, tree)) = retry {
            tx.execute("UPDATE runs SET status='running' WHERE id=(SELECT run_id FROM attempts WHERE id=?1)",[id]).map_err(sql)?;
            tx.execute("INSERT INTO execution_events(task_id,attempt_id,kind,payload) VALUES(?1,?2,'fallback',json_object('reason',?3,'nextProfileIndex',?4))",params![task,id,reason,next as i64]).map_err(sql)?;
            prepare_profile(tx, task, &c, next, Some((id, &tree)))?;
        } else if epoch != current_epoch {
            require_revision(tx, task, &c)?;
        } else {
            set_state(tx, task, "blocked", reason)?;
        }
    }
    if !input || fail.is_some() {
        tx.execute("UPDATE tasks SET revision=revision+1,updated_ms=cast(unixepoch('subsec')*1000 AS INTEGER) WHERE id=?1",[task]).map_err(sql)?;
        tx.execute("INSERT INTO execution_events(task_id,attempt_id,kind,payload) SELECT t.id,?2,'attemptUpdated',json_object('status',t.status,'reason',s.reason,'revision',t.revision) FROM tasks t JOIN schedule s ON s.task_id=t.id WHERE t.id=?1",params![task,id]).map_err(sql)?;
    }
    Ok(())
}
pub(super) fn record_object(
    tx: &Transaction,
    owner: &str,
    id: &str,
    r: &ArtifactRef,
) -> Result<(), AppError> {
    tx.execute(
        "INSERT INTO objects VALUES(?1,?2) ON CONFLICT DO NOTHING",
        params![
            r.digest,
            i64::try_from(r.size_bytes).map_err(|_| error("object_limit", "Большой объект"))?
        ],
    )
    .map_err(sql)?;
    tx.execute(
        "INSERT INTO object_refs VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",
        params![owner, id, r.digest],
    )
    .map_err(sql)?;
    Ok(())
}
