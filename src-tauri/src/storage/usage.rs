use super::migrations::sql;
use crate::domain::{
    budget::UsageDelta,
    types::AppError,
    usage::{Counts, Detail, Filters, Group, GroupBy, Report, Totals, normalized},
};
use rusqlite::{Connection, Transaction, params};
const PAGE: u64 = 40;
pub(super) fn finalize(tx: &Transaction, id: &str, u: UsageDelta) -> Result<(), AppError> {
    let decimal = |n: Option<u64>| n.map(|v| v.to_string());
    let u = normalized(u);
    tx.execute("INSERT INTO usage_records(id,attempt_id,snapshot,input_tokens,output_tokens,cache_tokens)
        SELECT a.id,a.id,r.usage_snapshot,?2,?3,?4 FROM attempts a JOIN attempt_reservations r ON r.attempt_id=a.id
        WHERE a.id=?1 AND a.pid IS NOT NULL AND r.source IN ('codex','kimi') AND r.usage_snapshot IS NOT NULL
        ON CONFLICT DO NOTHING",params![id,decimal(u.input),decimal(u.output),decimal(u.cache)]).map_err(sql)?;
    Ok(())
}
fn counters(r: &rusqlite::Row, at: usize) -> rusqlite::Result<UsageDelta> {
    let component = |i| -> rusqlite::Result<Option<u64>> {
        Ok(r.get::<_, Option<String>>(i)?.and_then(|s| s.parse().ok()))
    };
    Ok(normalized(UsageDelta {
        input: component(at)?,
        output: component(at + 1)?,
        cache: component(at + 2)?,
    }))
}
pub fn report(
    db: &Connection,
    f: &Filters,
    by: GroupBy,
    group_page: u32,
    detail_page: u32,
) -> Result<Report, AppError> {
    let (key, name) = by.fields();
    let filter="(?1 IS NULL OR json_extract(u.snapshot,'$.model')=?1) AND (?2 IS NULL OR json_extract(u.snapshot,'$.chat')=?2)
        AND (?3 IS NULL OR json_extract(u.snapshot,'$.workflow')=?3) AND (?4 IS NULL OR json_extract(u.snapshot,'$.stage')=?4)";
    let args = params![f.model, f.chat, f.workflow, f.stage];
    let mut stmt=db.prepare(&format!("SELECT json_extract(u.snapshot,'$.{key}'),json_extract(u.snapshot,'$.{name}'),input_tokens,output_tokens,cache_tokens
        FROM usage_records u WHERE {filter} ORDER BY 1,u.rowid")).map_err(sql)?;
    let mut rows = stmt.query(args).map_err(sql)?;
    let mut summary = Counts::default();
    let mut groups = Vec::new();
    let mut group_count = 0;
    let start = PAGE * u64::from(group_page);
    let mut current: Option<(String, String, Counts)> = None;
    let mut emit = |(id, name, counts): (String, String, Counts)| {
        if (start..start + PAGE).contains(&group_count) {
            groups.push(Group {
                id,
                name,
                totals: Totals::from(&counts),
            });
        }
        group_count += 1;
    };
    while let Some(r) = rows.next().map_err(sql)? {
        let id: String = r.get(0).map_err(sql)?;
        if current.as_ref().is_none_or(|v| v.0 != id) {
            if let Some(g) = current.take() {
                emit(g)
            }
            current = Some((id, r.get(1).map_err(sql)?, Counts::default()));
        }
        let u = counters(r, 2).map_err(sql)?;
        summary.add(u);
        if let Some(g) = &mut current {
            g.2.add(u);
        }
    }
    if let Some(g) = current {
        emit(g)
    }
    let mut stmt=db.prepare(&format!("SELECT u.id,a.ordinal,a.status,a.parent_id,u.snapshot,input_tokens,output_tokens,cache_tokens FROM usage_records u JOIN attempts a ON a.id=u.attempt_id WHERE {filter} ORDER BY u.rowid DESC LIMIT ?5 OFFSET ?6")).map_err(sql)?;
    let mut details = stmt
        .query_map(
            params![
                f.model,
                f.chat,
                f.workflow,
                f.stage,
                PAGE as i64 + 1,
                PAGE as i64 * i64::from(detail_page)
            ],
            |r| {
                let raw: String = r.get(4)?;
                let snapshot =
                    serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
                let mut count = Counts::default();
                count.add(counters(r, 5)?);
                Ok(Detail {
                    id: r.get(0)?,
                    ordinal: r.get(1)?,
                    status: r.get(2)?,
                    parent: r.get(3)?,
                    snapshot,
                    totals: Totals::from(&count),
                })
            },
        )
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    let more_details = details.len() > PAGE as usize;
    details.truncate(PAGE as usize);
    Ok(Report {
        summary: Totals::from(&summary),
        groups,
        details,
        more_groups: group_count > start + PAGE,
        more_details,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finalized_attempts_are_immutable_and_filtered_after_deduplication() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE attempts(id TEXT PRIMARY KEY,pid INTEGER,ordinal INTEGER,status TEXT,parent_id TEXT);
          CREATE TABLE attempt_reservations(attempt_id TEXT PRIMARY KEY,source TEXT,usage_snapshot TEXT);
          CREATE TABLE usage_records(id TEXT PRIMARY KEY,attempt_id TEXT UNIQUE,snapshot TEXT,input_tokens TEXT,output_tokens TEXT,cache_tokens TEXT);").unwrap();
        let tx = db.transaction().unwrap();
        let u = UsageDelta {
            input: Some(12),
            output: Some(3),
            cache: Some(5),
        };
        for (id, provider, pid, chat) in [
            ("parent", "codex", Some(22), "one"),
            ("child", "codex", Some(23), "one"),
            ("retry", "kimi", Some(24), "two"),
            ("fixture", "fixture", Some(25), "two"),
            ("prepared", "codex", None, "two"),
        ] {
            tx.execute(
                "INSERT INTO attempts VALUES(?1,?2,1,'failed',?3)",
                params![id, pid, (id == "child").then_some("parent")],
            )
            .unwrap();
            let s = serde_json::json!({"model":provider,"modelName":provider,"chat":chat,"chatName":chat,"workflow":"w","workflowName":"process","stage":"s","stageName":"stage"});
            tx.execute(
                "INSERT INTO attempt_reservations VALUES(?1,?2,?3)",
                params![id, provider, s.to_string()],
            )
            .unwrap();
            finalize(&tx, id, u).unwrap();
        }
        tx.execute("UPDATE attempt_reservations SET usage_snapshot=json_set(usage_snapshot,'$.model','NEW')",[]).unwrap();
        finalize(&tx, "parent", UsageDelta::default()).unwrap();
        tx.commit().unwrap();
        for dim in [
            GroupBy::Model,
            GroupBy::Chat,
            GroupBy::Workflow,
            GroupBy::Stage,
        ] {
            let all = report(&db, &Filters::default(), dim, 0, 0).unwrap();
            assert_eq!(all.summary.total.as_deref(), Some("45"));
            assert_eq!(all.groups.iter().map(|g| g.totals.sessions).sum::<u64>(), 3);
            let f = Filters {
                model: Some("codex".into()),
                chat: Some("one".into()),
                workflow: Some("w".into()),
                stage: Some("s".into()),
            };
            let r = report(&db, &f, dim, 0, 0).unwrap();
            assert_eq!(r.summary.total.as_deref(), Some("30"));
            assert_eq!(r.details.iter().filter(|d| d.parent.is_some()).count(), 1);
            assert_eq!(
                report(
                    &db,
                    &Filters {
                        model: Some("NEW".into()),
                        ..Default::default()
                    },
                    dim,
                    0,
                    0
                )
                .unwrap()
                .summary
                .sessions,
                0
            );
        }
    }
}
