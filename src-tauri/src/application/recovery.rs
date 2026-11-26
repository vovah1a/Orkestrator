//! Called with the exclusive workspace writer lock before any IPC is admitted.
use crate::{domain::types::AppError, storage::migrations::sql};
use rusqlite::Connection;

pub(crate) fn recover_workspace(db: &mut Connection) -> Result<(), AppError> {
    let tx = db.transaction().map_err(sql)?;
    tx.execute("DELETE FROM snapshot_pins", []).map_err(sql)?;
    // A persisted PID alone cannot identify a surviving process across restart.
    // Liveness-pipe closure triggers supervisor cleanup. Keep reservations until
    // explicit reconciliation, including for prepared attempts without a PID.
    crate::storage::budgets::interrupt(&tx, None)?;
    tx.execute(
        "UPDATE attempts SET status='interrupted' WHERE status IN ('running','prepared')",
        [],
    )
    .map_err(sql)?;
    tx.execute(
        "UPDATE runs SET status='interrupted' WHERE status IN ('running','prepared')",
        [],
    )
    .map_err(sql)?;
    tx.execute("INSERT INTO execution_events(task_id,kind,payload) SELECT id,'taskInterrupted',json_object('id',id,'revision',revision+1,'reason','workspace_restart') FROM tasks WHERE status='running'", []).map_err(sql)?;
    tx.execute("UPDATE schedule SET reason='workspace_restart' WHERE task_id IN (SELECT id FROM tasks WHERE status='running')",[]).map_err(sql)?;
    tx.execute("UPDATE tasks SET status='interrupted', revision=revision+1, updated_ms=cast(unixepoch('subsec')*1000 AS INTEGER) WHERE status='running'", []).map_err(sql)?;
    // Queued requests belong to the previous application lifetime.
    tx.execute("INSERT INTO execution_events(task_id,kind,payload) SELECT task_id,'taskInterrupted',json_object('reason','queue_restart') FROM scheduler_queue",[]).map_err(sql)?;
    tx.execute("UPDATE schedule SET reason='queue_restart' WHERE task_id IN (SELECT task_id FROM scheduler_queue)",[]).map_err(sql)?;
    tx.execute("UPDATE tasks SET status='interrupted',revision=revision+1,updated_ms=cast(unixepoch('subsec')*1000 AS INTEGER) WHERE id IN (SELECT task_id FROM scheduler_queue)",[]).map_err(sql)?;
    tx.execute("DELETE FROM scheduler_queue", []).map_err(sql)?;
    tx.commit().map_err(sql)
}
