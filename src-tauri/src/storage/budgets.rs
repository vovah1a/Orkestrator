use super::migrations::sql;
use crate::domain::{
    budget::{BudgetLedger, Reservation, UsageDelta},
    types::AppError,
};
use rusqlite::{OptionalExtension, Transaction, params};
fn corrupt() -> AppError {
    AppError::new("corrupt", "budget", "Повреждена запись бюджета")
}
pub(crate) fn load(tx: &Transaction, task: &str) -> Result<BudgetLedger, AppError> {
    let saved: Option<String> = tx
        .query_row(
            "SELECT ledger FROM task_budgets WHERE task_id=?1",
            [task],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    saved
        .map(|s| serde_json::from_str(&s).map_err(|_| corrupt()))
        .unwrap_or_else(|| Ok(BudgetLedger::default()))
}
fn save(tx: &Transaction, task: &str, ledger: &BudgetLedger) -> Result<(), AppError> {
    tx.execute("INSERT INTO task_budgets VALUES(?1,?2) ON CONFLICT(task_id) DO UPDATE SET ledger=excluded.ledger",params![task,serde_json::to_string(ledger).map_err(|_|corrupt())?]).map_err(sql)?;
    Ok(())
}
pub(crate) fn bind(
    tx: &Transaction,
    task: &str,
    attempt: &str,
    ledger: &BudgetLedger,
    admission: &crate::execution::admission::Admission,
    source: &str,
) -> Result<(), AppError> {
    save(tx, task, ledger)?;
    tx.execute("INSERT INTO attempt_reservations(attempt_id,task_id,handle,source,policy_digest,sandbox) VALUES(?1,?2,?3,?4,?5,?6)",params![attempt,task,admission.reservation.0.to_string(),source,admission.policy_digest,serde_json::to_string(&admission.sandbox).map_err(|_|corrupt())?]).map_err(sql)?;
    Ok(())
}
pub(crate) fn settle(tx: &Transaction, attempt: &str, usage: UsageDelta) -> Result<(), AppError> {
    let row: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT task_id,handle,usage FROM attempt_reservations WHERE attempt_id=?1",
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(sql)?;
    let Some((task, handle, previous)) = row else {
        return Ok(());
    }; // Manual and pre-migration attempts.
    let encoded = serde_json::to_string(&usage).map_err(|_| corrupt())?;
    if let Some(saved) = previous {
        return if saved == encoded {
            Ok(())
        } else {
            Err(AppError::new(
                "usage_conflict",
                "budget",
                "Расход попытки уже зафиксирован",
            ))
        };
    }
    let mut ledger = load(tx, &task)?;
    ledger.settle(Reservation(handle.parse().map_err(|_| corrupt())?), usage)?;
    save(tx, &task, &ledger)?;
    tx.execute(
        "UPDATE attempt_reservations SET usage=?2 WHERE attempt_id=?1",
        params![attempt, encoded],
    )
    .map_err(sql)?;
    Ok(())
}
/// Only the local fixture is known to consume exactly zero model tokens.
pub(crate) fn finish(
    tx: &Transaction,
    attempt: &str,
    observed: Option<UsageDelta>,
) -> Result<(), AppError> {
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT source,reported_usage FROM attempt_reservations WHERE attempt_id=?1",
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(sql)?;
    let Some((source, reported)) = row else {
        return Ok(());
    };
    let saved = reported
        .map(|v| serde_json::from_str(&v))
        .transpose()
        .map_err(|_| corrupt())?;
    let usage = if source == "fixture" {
        fixture_usage()
    } else {
        observed.or(saved).unwrap_or_default()
    };
    let usage = crate::domain::usage::normalized(usage);
    settle(tx, attempt, usage)?;
    super::usage::finalize(tx, attempt, usage)
}
pub(crate) fn interrupt(tx: &Transaction, task: Option<&str>) -> Result<(), AppError> {
    let mut st=tx.prepare("SELECT attempt_id FROM attempt_reservations WHERE usage IS NULL AND (?1 IS NULL OR task_id=?1)").map_err(sql)?;
    let rows = st
        .query_map([task], |r| r.get::<_, String>(0))
        .map_err(sql)?;
    for row in rows {
        let id = row.map_err(sql)?;
        finish(tx, &id, None)?;
    }
    Ok(())
}
pub(crate) fn fixture_usage() -> UsageDelta {
    UsageDelta {
        input: Some(0),
        output: Some(0),
        cache: None,
    }
}
