use super::migrations::sql;
use crate::{
    application::{
        commands::*,
        queries::{self, Event, EventCursor, Message, Task},
    },
    domain::types::{AppError, Page},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const LIMIT: usize = 100;
fn sequence(db: &Connection) -> Result<i64, AppError> {
    db.query_row(
        "SELECT coalesce(max(sequence),0) FROM execution_events",
        [],
        |r| r.get(0),
    )
    .map_err(sql)
}
pub(super) fn fresh(db: &Connection) -> Result<String, AppError> {
    db.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))
        .map_err(sql)
}
pub(super) fn revision_error(current: i64) -> AppError {
    AppError {
        current_revision: Some(current),
        ..AppError::new(
            "revision_conflict",
            "expectedRevision",
            "Задача или объект уже изменены",
        )
    }
}
fn check_text(value: &str, max: usize, empty: bool, field: &str) -> Result<(), AppError> {
    if (!empty && value.trim().is_empty()) || value.len() > max {
        return Err(AppError::new("invalid", field, "Недопустимый размер поля"));
    }
    Ok(())
}
fn message(tx: &Transaction, task: &str, body: &str, now: i64) -> Result<(), AppError> {
    tx.execute(
        "INSERT INTO messages(id,task_id,role,body,created_ms) VALUES(?1,?2,'user',?3,?4)",
        params![fresh(tx)?, task, body, now],
    )
    .map_err(sql)?;
    Ok(())
}
fn require_revision(tx: &Transaction, id: &str, expected: i64) -> Result<i64, AppError> {
    let actual: i64 = tx
        .query_row("SELECT revision FROM tasks WHERE id=?1", [id], |r| r.get(0))
        .optional()
        .map_err(sql)?
        .ok_or_else(|| AppError::new("not_found", "taskId", "Задача отсутствует"))?;
    if actual != expected {
        return Err(revision_error(actual));
    }
    actual
        .checked_add(1)
        .ok_or_else(|| AppError::new("overflow", "revision", "Переполнение ревизии"))
}

pub(super) fn dispatch(
    tx: &Transaction,
    generation: &str,
    e: CommandEnvelope,
) -> Result<CommandResult, AppError> {
    if e.generation != generation {
        return Err(AppError::new(
            "generation_conflict",
            "generation",
            "Пространство сменилось",
        ));
    }
    check_text(&e.request_id, 128, false, "requestId")?;
    let digest: String = Sha256::digest(serde_json::to_vec(&e).expect("typed command"))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let cached: Option<(String, String)> = tx
        .query_row(
            "SELECT request_digest,response FROM mutation_requests WHERE request_id=?1",
            [&e.request_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(sql)?;
    if let Some((prior, response)) = cached {
        if prior != digest {
            return Err(AppError::new(
                "request_conflict",
                "requestId",
                "Этот запрос уже использован для другого действия",
            ));
        }
        return serde_json::from_str(&response)
            .map_err(|_| AppError::new("corrupt", "response", "Повреждён сохранённый ответ"));
    }
    if matches!(
        e.command,
        Command::StartTask { .. } | Command::ResumeTask { .. } | Command::DecideArtifact { .. }
    ) && tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE name='closing_guard')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(sql)?
    {
        return Err(AppError::new(
            "closing",
            "execution",
            "Приложение завершает работу",
        ));
    }
    let now = tx
        .query_row(
            "SELECT cast(unixepoch('subsec')*1000 AS INTEGER)",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map_err(sql)?;
    let mut artifact = None;
    let is_task = !matches!(
        e.command,
        Command::PrepareClose
            | Command::CancelClose
            | Command::SaveCatalogEntity { .. }
            | Command::SetTheme { .. }
    );
    let (id, revision, kind) = match e.command {
        Command::PrepareClose => {
            tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS closing_guard(singleton INTEGER PRIMARY KEY)",
            )
            .map_err(sql)?;
            let mut st=tx.prepare("SELECT id FROM tasks WHERE status='running' UNION SELECT task_id FROM scheduler_queue").map_err(sql)?;
            let ids = st
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql)?;
            for id in ids {
                super::scheduling::stop(tx, &id)?;
                tx.execute(
                    "UPDATE tasks SET revision=revision+1,updated_ms=?2 WHERE id=?1",
                    params![id, now],
                )
                .map_err(sql)?;
                tx.execute("INSERT INTO execution_events(task_id,kind,payload) SELECT id,'taskStopped',json_object('id',id,'revision',revision,'reason','exit') FROM tasks WHERE id=?1",[id]).map_err(sql)?;
            }
            ("workspace".into(), 0, "closing")
        }
        Command::CancelClose => {
            tx.execute_batch("DROP TABLE IF EXISTS temp.closing_guard")
                .map_err(sql)?;
            ("workspace".into(), 0, "closeCancelled")
        }
        Command::SetTheme { theme } => {
            if !matches!(theme.as_str(), "system" | "light" | "dark") {
                return Err(AppError::new("invalid", "theme", "Неизвестная тема"));
            }
            let rev = theme_setting(tx)?.1;
            if rev != e.expected_revision {
                return Err(revision_error(rev));
            }
            let next = rev
                .checked_add(1)
                .ok_or_else(|| AppError::new("overflow", "revision", "Переполнение ревизии"))?;
            tx.execute("INSERT INTO workspace_settings VALUES('theme',?1,?2) ON CONFLICT(key) DO UPDATE SET revision=excluded.revision,value=excluded.value",params![next,json!(theme).to_string()]).map_err(sql)?;
            ("theme".into(), next, "themeChanged")
        }
        Command::SaveCatalogEntity { edit } => {
            let previous = super::scheduling::active_snapshots(tx)?;
            let (id, revision) = super::catalog::save(tx, *edit, e.expected_revision)?;
            if !super::scheduling::affected_tasks(tx, &previous)?.is_empty() {
                return Err(AppError::new(
                    "stop_before_edit",
                    "execution",
                    "Для изменения плана остановите затронутые задачи",
                ));
            }
            (id, revision, "catalogChanged")
        }
        Command::CreateTask {
            title,
            description,
            config,
        } => {
            if e.expected_revision != 0 {
                return Err(revision_error(0));
            }
            check_text(&title, 1024, false, "title")?;
            check_text(&description, 1024 * 1024, true, "description")?;
            if let Some(t) = &config {
                crate::domain::plan::resolve_plan(&super::catalog::read(tx)?, t)?;
            }
            let id = fresh(tx)?;
            tx.execute("INSERT INTO tasks(id,revision,title,config,status,created_ms,updated_ms,project_id,workflow_id,mode_id) VALUES(?1,1,?2,?3,'queued',?4,?4,?5,?6,?7)",
                params![id,title,serde_json::to_string(&config).unwrap(),now,config.as_ref().map(|t|&t.project_id),config.as_ref().map(|t|&t.workflow_id),config.as_ref().map(|t|&t.mode_id)]).map_err(sql)?;
            if !description.is_empty() {
                message(tx, &id, &description, now)?
            }
            (id, 1, "taskCreated")
        }
        cmd => {
            let id = match &cmd {
                Command::StartTask { task_id }
                | Command::ResumeTask { task_id }
                | Command::StopTask { task_id }
                | Command::DecideArtifact { task_id, .. }
                | Command::SetTaskConfig { task_id, .. }
                | Command::AttachFile { task_id, .. }
                | Command::AppendMessage { task_id, .. }
                | Command::SaveDraft { task_id, .. }
                | Command::ArchiveTask { task_id, .. } => task_id.clone(),
                Command::PrepareClose
                | Command::CancelClose
                | Command::CreateTask { .. }
                | Command::SetTheme { .. }
                | Command::SaveCatalogEntity { .. } => unreachable!(),
            };
            let revision = require_revision(tx, &id, e.expected_revision)?;
            let kind = match cmd {
                Command::StartTask { .. } => {
                    super::scheduling::start(tx, &id, false, now)?;
                    "taskStarted"
                }
                Command::ResumeTask { .. } => {
                    super::scheduling::start(tx, &id, true, now)?;
                    "taskResumed"
                }
                Command::StopTask { .. } => {
                    super::scheduling::stop(tx, &id)?;
                    "taskStopped"
                }
                Command::DecideArtifact { decision, .. } => {
                    super::scheduling::decide(tx, &id, &decision, now)?;
                    "artifactDecided"
                }
                Command::SetTaskConfig { config, .. } => {
                    let active: bool = tx
                        .query_row(
                            "SELECT status='running' FROM tasks WHERE id=?1",
                            [&id],
                            |r| r.get(0),
                        )
                        .map_err(sql)?;
                    if active {
                        return Err(AppError::new(
                            "stop_before_edit",
                            "execution",
                            "Остановите задачу перед изменением её настроек",
                        ));
                    }
                    crate::domain::plan::resolve_plan(&super::catalog::read(tx)?, &config)?;
                    tx.execute("UPDATE tasks SET project_id=?1,workflow_id=?2,mode_id=?3,config=?4 WHERE id=?5",params![config.project_id,config.workflow_id,config.mode_id,serde_json::to_string(&config).unwrap(),id]).map_err(sql)?;
                    "taskConfigured"
                }
                Command::AttachFile {
                    selected_file_handle,
                    ..
                } => {
                    let has_table:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE name='selected_files')",[],|r|r.get(0)).map_err(sql)?;
                    let handle_error = || {
                        AppError::new(
                            "invalid_handle",
                            "selectedFileHandle",
                            "Выберите файл заново",
                        )
                    };
                    if !has_table {
                        return Err(handle_error());
                    }
                    let (digest, size): (String, i64) = tx
                        .query_row(
                            "DELETE FROM selected_files WHERE handle=?1 RETURNING digest,size",
                            [selected_file_handle],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_err(sql)?
                        .ok_or_else(handle_error)?;
                    tx.execute(
                        "INSERT INTO objects VALUES(?1,?2) ON CONFLICT(digest) DO NOTHING",
                        params![digest, size],
                    )
                    .map_err(sql)?;
                    tx.execute(
                        "INSERT INTO object_refs VALUES('attachment',?1,?2) ON CONFLICT DO NOTHING",
                        params![id, digest],
                    )
                    .map_err(sql)?;
                    artifact = Some(crate::domain::types::ArtifactRef {
                        digest,
                        size_bytes: size as u64,
                    });
                    "fileAttached"
                }
                Command::AppendMessage { body, .. } => {
                    check_text(&body, 1024 * 1024, false, "body")?;
                    message(tx, &id, &body, now)?;
                    super::scheduling::clarify(tx, &id)?;
                    tx.execute("DELETE FROM drafts WHERE task_id=?1", [&id])
                        .map_err(sql)?;
                    "messageAppended"
                }
                Command::SaveDraft { body, .. } => {
                    check_text(&body, 1024 * 1024, true, "body")?;
                    tx.execute("INSERT INTO drafts VALUES(?1,?2,?3) ON CONFLICT(task_id) DO UPDATE SET revision=excluded.revision,body=excluded.body",params![id,revision,body]).map_err(sql)?;
                    "draftSaved"
                }
                Command::ArchiveTask { archived, .. } => {
                    let status: String = tx
                        .query_row("SELECT status FROM tasks WHERE id=?1", [&id], |r| r.get(0))
                        .map_err(sql)?;
                    if archived
                        && !matches!(status.as_str(), "completed" | "stopped" | "interrupted")
                    {
                        return Err(AppError::new(
                            "archive_forbidden",
                            "status",
                            "Архивирование недоступно в этом состоянии",
                        ));
                    }
                    tx.execute(
                        "UPDATE tasks SET archived=?1 WHERE id=?2",
                        params![archived, id],
                    )
                    .map_err(sql)?;
                    if archived {
                        "taskArchived"
                    } else {
                        "taskUnarchived"
                    }
                }
                Command::PrepareClose
                | Command::CancelClose
                | Command::CreateTask { .. }
                | Command::SetTheme { .. }
                | Command::SaveCatalogEntity { .. } => unreachable!(),
            };
            tx.execute(
                "UPDATE tasks SET revision=?1,updated_ms=?2 WHERE id=?3",
                params![revision, now, id],
            )
            .map_err(sql)?;
            (id, revision, kind)
        }
    };
    let sequence=tx.query_row("INSERT INTO execution_events(task_id,kind,payload) VALUES(?1,?2,?3) RETURNING sequence",
        params![is_task.then_some(&id),kind,json!({"id":id,"revision":revision}).to_string()],|r|r.get(0)).map_err(sql)?;
    let result = CommandResult {
        id,
        revision,
        sequence,
        artifact,
    };
    tx.execute(
        "INSERT INTO mutation_requests VALUES(?1,?2,?3)",
        params![
            e.request_id,
            digest,
            serde_json::to_string(&result).unwrap()
        ],
    )
    .map_err(sql)?;
    Ok(result)
}

pub(super) fn query(
    db: &Connection,
    generation: &str,
    q: queries::Query,
) -> Result<queries::QueryResult, AppError> {
    use queries::{Query as Q, QueryResult as R};
    match q {
        Q::UsageReport {
            filters,
            group_by,
            group_page,
            detail_page,
        } => super::usage::report(db, &filters, group_by, group_page, detail_page)
            .map(R::UsageReport),
        Q::CatalogImpact {
            edit,
            expected_revision,
        } => {
            let tx = db.unchecked_transaction().map_err(sql)?;
            let before = super::scheduling::active_snapshots(&tx)?;
            super::catalog::save(&tx, *edit, expected_revision)?;
            let ids = super::scheduling::affected_tasks(&tx, &before)?;
            tx.rollback().map_err(sql)?;
            Ok(R::CatalogImpact(ids))
        }
        Q::ExecutionState { task_id } => {
            let state: Option<(String, String)> = db
                .query_row(
                    "SELECT reason,stage_id FROM schedule WHERE task_id=?1",
                    [&task_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sql)?;
            let (reason, stage) = state.unzip();
            Ok(R::ExecutionState {
                reason,
                stage,
                decision_target: super::scheduling::decision_target(db, &task_id)?,
            })
        }
        Q::ActiveTasks => {
            let mut st = db
                .prepare("SELECT id FROM tasks WHERE status='running' UNION SELECT task_id FROM scheduler_queue ORDER BY 1")
                .map_err(sql)?;
            Ok(R::ActiveTasks(
                st.query_map([], |r| r.get(0))
                    .map_err(sql)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql)?,
            ))
        }
        Q::Evidence { task_id, before } => {
            let mut st=db.prepare("SELECT v.rowid,v.id,a.kind,v.ordinal,v.digest,(SELECT decision FROM decisions d WHERE d.version_id=v.id AND d.digest=v.digest ORDER BY d.created_ms DESC,d.rowid DESC LIMIT 1) FROM artifact_versions v JOIN artifacts a ON v.artifact_id=a.id WHERE a.task_id=?1 AND (?2 IS NULL OR v.rowid<?2) ORDER BY v.rowid DESC LIMIT ?3").map_err(sql)?;
            let rows = st
                .query_map(params![task_id, before, (LIMIT + 1) as i64], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        queries::Version {
                            id: r.get(1)?,
                            kind: r.get(2)?,
                            ordinal: r.get(3)?,
                            digest: r.get(4)?,
                            decision: r.get(5)?,
                        },
                    ))
                })
                .map_err(sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql)?;
            Ok(R::Evidence(page(rows)))
        }
        Q::History {
            before,
            search,
            project,
            status,
            from_ms,
            to_ms,
        } => {
            let mut st=db.prepare("SELECT id,title,revision,status,archived,project_id,workflow_id,mode_id,updated_ms,rowid FROM tasks WHERE (archived OR status='completed') AND (?1 IS NULL OR rowid<?1) AND (?2='' OR instr(unicode_lower(title),?2)>0) AND (?3 IS NULL OR project_id=?3) AND (?4 IS NULL OR status=?4) AND (?5 IS NULL OR updated_ms>=?5) AND (?6 IS NULL OR updated_ms<?6) ORDER BY rowid DESC LIMIT ?7").map_err(sql)?;
            let rows = st
                .query_map(
                    params![
                        before,
                        search.trim().to_lowercase(),
                        project,
                        status,
                        from_ms,
                        to_ms,
                        (LIMIT + 1) as i64
                    ],
                    |r| Ok((r.get::<_, i64>(9)?, task_row(r)?)),
                )
                .map_err(sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql)?;
            Ok(R::History(page(rows)))
        }
        Q::Messages { task_id, before } => {
            let mut st=db.prepare("SELECT rowid,id,body,role,created_ms FROM messages WHERE task_id=?1 AND (?2 IS NULL OR rowid<?2) ORDER BY rowid DESC LIMIT ?3").map_err(sql)?;
            let rows = st
                .query_map(params![task_id, before, (LIMIT + 1) as i64], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        Message {
                            id: r.get(1)?,
                            body: r.get(2)?,
                            role: r.get(3)?,
                            created_ms: r.get(4)?,
                        },
                    ))
                })
                .map_err(sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql)?;
            Ok(R::Messages(page(rows)))
        }
        Q::Events { after } => {
            if after.generation != generation
                || after.sequence < 0
                || after.sequence > sequence(db)?
            {
                return Err(AppError::new(
                    "generation_conflict",
                    "after",
                    "Нужен новый снимок",
                ));
            }
            let mut st=db.prepare("SELECT sequence,task_id,kind,payload FROM execution_events WHERE sequence>?1 ORDER BY sequence LIMIT ?2").map_err(sql)?;
            let mut rows = st
                .query(params![after.sequence, LIMIT as i64])
                .map_err(sql)?;
            let mut events = Vec::new();
            while let Some(r) = rows.next().map_err(sql)? {
                let payload: String = r.get(3).map_err(sql)?;
                events.push(Event {
                    generation: generation.into(),
                    sequence: r.get(0).map_err(sql)?,
                    task_id: r.get(1).map_err(sql)?,
                    kind: r.get(2).map_err(sql)?,
                    payload: serde_json::from_str::<Value>(&payload)
                        .map_err(|_| AppError::new("corrupt", "payload", "Повреждено событие"))?,
                });
            }
            Ok(R::Events(events))
        }
        Q::ReferencedObject { digest } => {
            let size:i64=db.query_row("SELECT size_bytes FROM objects o WHERE digest=?1 AND (EXISTS(SELECT 1 FROM object_refs r WHERE r.digest=o.digest) OR EXISTS(SELECT 1 FROM artifact_versions v WHERE v.digest=o.digest))",[&digest],|r|r.get(0)).optional().map_err(sql)?.ok_or_else(||AppError::new("not_found","digest","Объект недоступен"))?;
            Ok(R::ReferencedObject(crate::domain::types::ArtifactRef {
                digest,
                size_bytes: size as u64,
            }))
        }
        Q::Theme => {
            let (theme, revision) = theme_setting(db)?;
            Ok(R::Theme { theme, revision })
        }
        Q::CatalogSnapshot => Ok(R::CatalogSnapshot {
            catalog: super::catalog::read(db)?,
            revisions: super::catalog::revisions(db)?,
        }),
        Q::Catalog => Ok(R::Catalog(super::catalog::read(db)?)),
        Q::ResolvePlan { config } => Ok(R::Plan(crate::domain::plan::resolve_plan(
            &super::catalog::read(db)?,
            &config,
        )?)),
        Q::Snapshot => {
            let tx = db.unchecked_transaction().map_err(sql)?;
            let tasks = tasks_page(&tx, None, false, false)?;
            let cursor = EventCursor {
                generation: generation.into(),
                sequence: sequence(&tx)?,
            };
            tx.commit().map_err(sql)?;
            Ok(R::Snapshot { cursor, tasks })
        }
        Q::Tasks {
            before,
            archived,
            include_completed,
        } => Ok(R::Tasks(tasks_page(
            db,
            before,
            archived,
            include_completed,
        )?)),
        Q::Task { id } => {
            let task = db
                .query_row(
                    "SELECT id,title,revision,status,archived,project_id,workflow_id,mode_id,updated_ms FROM tasks WHERE id=?1",
                    [&id],
                    task_row,
                )
                .optional()
                .map_err(sql)?
                .ok_or_else(|| AppError::new("not_found", "id", "Задача отсутствует"))?;
            let draft = db
                .query_row("SELECT body FROM drafts WHERE task_id=?1", [&id], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(sql)?
                .unwrap_or_default();
            let raw: String = db
                .query_row("SELECT config FROM tasks WHERE id=?1", [&id], |r| r.get(0))
                .map_err(sql)?;
            let config = serde_json::from_str(&raw)
                .map_err(|_| AppError::new("corrupt", "config", "Повреждены настройки задачи"))?;
            Ok(R::Task {
                task,
                draft,
                config,
            })
        }
    }
}
fn task_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        title: r.get(1)?,
        revision: r.get(2)?,
        status: r.get(3)?,
        archived: r.get(4)?,
        project_id: r.get(5)?,
        workflow_id: r.get(6)?,
        mode_id: r.get(7)?,
        updated_ms: r.get(8)?,
    })
}
fn tasks_page(
    db: &Connection,
    before: Option<i64>,
    archived: bool,
    include_completed: bool,
) -> Result<Page<Task>, AppError> {
    let mut st=db.prepare("SELECT id,title,revision,status,archived,project_id,workflow_id,mode_id,updated_ms,rowid FROM tasks WHERE ((?1 AND (archived OR status='completed')) OR (NOT ?1 AND NOT archived AND (?4 OR status!='completed'))) AND (?2 IS NULL OR rowid<?2) ORDER BY rowid DESC LIMIT ?3").map_err(sql)?;
    let mut rows = st
        .query_map(
            params![archived, before, (LIMIT + 1) as i64, include_completed],
            |r| Ok((r.get::<_, i64>(9)?, task_row(r)?)),
        )
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    let next_cursor = if rows.len() > LIMIT {
        rows.pop();
        rows.last().map(|r| r.0.to_string())
    } else {
        None
    };
    Ok(Page {
        items: rows.into_iter().map(|(_, t)| t).collect(),
        next_cursor,
    })
}

fn theme_setting(db: &Connection) -> Result<(String, i64), AppError> {
    let value: Option<(String, i64)> = db
        .query_row(
            "SELECT json_extract(value,'$'),revision FROM workspace_settings WHERE key='theme'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(sql)?;
    Ok(value.unwrap_or_else(|| ("system".into(), 0)))
}

fn page<T>(mut rows: Vec<(i64, T)>) -> Page<T> {
    let next_cursor = if rows.len() > LIMIT {
        rows.pop();
        rows.last().map(|r| r.0.to_string())
    } else {
        None
    };
    Page {
        items: rows.into_iter().map(|(_, v)| v).collect(),
        next_cursor,
    }
}
