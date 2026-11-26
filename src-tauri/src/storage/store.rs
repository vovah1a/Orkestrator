use super::{generations, migrations::sql, objects::ObjectStore};
use crate::domain::types::{AppError, ArtifactRef};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    path::Path,
    sync::mpsc::{self, SyncSender},
    thread::{self, JoinHandle},
};

use crate::application::{commands, queries};

pub enum Mutation {
    VerifyProfile {
        id: String,
        profile: serde_json::Value,
    },
    PromoteQueue,
    Attempt {
        task: String,
        id: String,
        update: super::AttemptUpdate,
    },
    Command(Box<commands::CommandEnvelope>),
    RegisterObject(ArtifactRef),
    SelectFile(ArtifactRef),
    PinSnapshot(Vec<ArtifactRef>),
    ReleasePin(String),
}
#[derive(Debug)]
pub enum MutationResult {
    Promoted(Vec<String>),
    ReplayedCommand(commands::CommandResult),
    Command(commands::CommandResult),
    Stored,
    SelectedFile(String),
    SnapshotPin(String),
}

pub enum Query {
    ResumeObjects {
        task: String,
        after: String,
        request: String,
    },
    PreparedId(String),
    Pending(String),
    Application(Box<queries::Query>),
    ObjectCount,
    Cursor,
}
#[derive(Debug)]
pub enum QueryResult {
    Objects(Vec<ArtifactRef>),
    PreparedId(Option<String>),
    Pending(Option<Box<super::PendingAttempt>>),
    Application(Box<queries::QueryResult>),
    Count(i64),
    Cursor { generation: String, sequence: i64 },
}

type Reply<T> = SyncSender<Result<T, AppError>>;
enum Request {
    Delegate(
        String,
        super::delegation::Operation,
        Reply<serde_json::Value>,
    ),
    Export(std::path::PathBuf, Reply<String>),
    Activate(crate::transfer::import::Activation, Reply<String>),
    Write(Mutation, Reply<MutationResult>),
    Read(Query, Reply<QueryResult>),
    Close,
}

fn closed() -> AppError {
    AppError::new("storage_closed", "storage", "Хранилище закрыто")
}

pub struct Store {
    root: std::path::PathBuf,
    sender: SyncSender<Request>,
    worker: Option<JoinHandle<()>>,
    generation: String,
    objects: ObjectStore,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self, AppError> {
        let opened = generations::open(root)?;
        let generation = opened.generation.clone();
        let objects = opened.objects.clone();
        let (sender, requests) = mpsc::sync_channel(32);
        let root = root.canonicalize().map_err(|_| closed())?;
        let owned_root = root.clone();
        let worker = thread::Builder::new()
            .name("sqlite-writer".into())
            .spawn(move || {
                let _lock = opened.lock;
                let mut db = opened.db;
                let mut write_failed = false;
                while let Ok(request) = requests.recv() {
                    match request {
                        Request::Close => break,
                        Request::Activate(candidate, reply) => {
                            let result = crate::transfer::import::activate(
                                &owned_root,
                                &db,
                                &opened.generation,
                                candidate,
                            );
                            if result.is_ok() {
                                drop(db);
                                drop(_lock);
                                let _ = reply.send(result);
                                return;
                            }
                            let _ = reply.send(result);
                        }
                        Request::Delegate(parent, op, reply) => {
                            let result = (|| {
                                if write_failed {
                                    return Err(storage_failed());
                                }
                                let tx = db.transaction().map_err(sql)?;
                                let value =
                                    super::delegation::execute(&tx, &opened.objects, &parent, op)?;
                                tx.commit().map_err(sql)?;
                                Ok(value)
                            })();
                            write_failed |= fatal_write_error(&result);
                            let _ = reply.send(result);
                        }
                        Request::Export(path, reply) => {
                            let result = crate::transfer::export::barrier(&mut db, &path);
                            let _ = reply.send(result);
                        }
                        Request::Write(mutation, reply) => {
                            let result = if write_failed {
                                Err(storage_failed())
                            } else {
                                write_mutation(&mut db, mutation, &opened.generation)
                            };
                            write_failed |= fatal_write_error(&result);
                            let _ = reply.send(result);
                        }
                        Request::Read(query, reply) => {
                            let _ = reply.send(read_query(&db, query, &opened.generation));
                        }
                    }
                }
            })
            .map_err(|_| closed())?;
        Ok(Self {
            root,
            sender,
            worker: Some(worker),
            generation,
            objects,
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn objects(&self) -> &ObjectStore {
        &self.objects
    }
    pub fn write(&self, mutation: Mutation) -> Result<MutationResult, AppError> {
        if let Mutation::Command(envelope) = &mutation
            && let commands::Command::ResumeTask { task_id } = &envelope.command
        {
            let mut after = String::new();
            loop {
                let QueryResult::Objects(page) = self.read(Query::ResumeObjects {
                    task: task_id.clone(),
                    after,
                    request: envelope.request_id.clone(),
                })?
                else {
                    unreachable!()
                };
                for object in &page {
                    self.objects.read(object)?;
                }
                if page.len() < 64 {
                    break;
                }
                after = page.last().unwrap().digest.clone();
            }
        }
        // Verify immutable files before taking a writer transaction.
        match &mutation {
            Mutation::Attempt {
                update:
                    super::AttemptUpdate::Input(r) | super::AttemptUpdate::Complete { artifact: r, .. },
                ..
            }
            | Mutation::RegisterObject(r)
            | Mutation::SelectFile(r) => {
                self.objects.read(r)?;
            }
            Mutation::PinSnapshot(refs) => {
                for r in refs {
                    self.objects.read(r)?;
                }
            }
            Mutation::VerifyProfile { .. }
            | Mutation::PromoteQueue
            | Mutation::Attempt { .. }
            | Mutation::ReleasePin(_)
            | Mutation::Command(_) => {}
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(Request::Write(mutation, reply))
            .map_err(|_| closed())?;
        result.recv().map_err(|_| closed())?
    }
    pub fn read(&self, query: Query) -> Result<QueryResult, AppError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(Request::Read(query, reply))
            .map_err(|_| closed())?;
        result.recv().map_err(|_| closed())?
    }

    pub(crate) fn delegate(
        &self,
        parent: &str,
        op: super::delegation::Operation,
    ) -> Result<serde_json::Value, AppError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(Request::Delegate(parent.into(), op, reply))
            .map_err(|_| closed())?;
        result.recv().map_err(|_| closed())?
    }
    pub(crate) fn activate_generation(
        &self,
        v: crate::transfer::import::Activation,
    ) -> Result<String, AppError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(Request::Activate(v, reply))
            .map_err(|_| closed())?;
        result.recv().map_err(|_| closed())?
    }
    pub(crate) fn export_barrier(&self, path: std::path::PathBuf) -> Result<String, AppError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(Request::Export(path, reply))
            .map_err(|_| closed())?;
        result.recv().map_err(|_| closed())?
    }
    pub fn query_application(&self, q: queries::Query) -> Result<queries::QueryResult, AppError> {
        let QueryResult::Application(r) = self.read(Query::Application(Box::new(q)))? else {
            unreachable!()
        };
        Ok(*r)
    }
    pub fn pin_snapshot(&self, refs: &[ArtifactRef]) -> Result<SnapshotPin, AppError> {
        let MutationResult::SnapshotPin(id) = self.write(Mutation::PinSnapshot(refs.to_vec()))?
        else {
            unreachable!()
        };
        Ok(SnapshotPin { id })
    }
}

pub struct SnapshotPin {
    pub id: String,
}
impl SnapshotPin {
    pub fn release(self, store: &Store) -> Result<(), AppError> {
        store.write(Mutation::ReleasePin(self.id)).map(|_| ())
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = self.sender.send(Request::Close);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn storage_failed() -> AppError {
    AppError::new(
        "storage_failed",
        "storage",
        "Требуется восстановление хранилища",
    )
}
fn fatal_write_error<T>(result: &Result<T, AppError>) -> bool {
    result
        .as_ref()
        .is_err_and(|e| matches!(e.code.as_str(), "disk_full" | "storage" | "read_only"))
}

fn read_query(db: &Connection, query: Query, generation: &str) -> Result<QueryResult, AppError> {
    match query {
        Query::ResumeObjects {
            task,
            after,
            request,
        } => {
            // Replays are checked against the original envelope by dispatch.
            let replay: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM mutation_requests WHERE request_id=?1)",
                    [request],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            if replay {
                return Ok(QueryResult::Objects(vec![]));
            }
            let mut st=db.prepare("SELECT o.digest,o.size_bytes FROM objects o WHERE o.digest>?2 AND o.digest IN (
              SELECT digest FROM object_refs WHERE owner_id=?1 AND owner_type='attachment'
              UNION SELECT v.digest FROM artifact_versions v JOIN artifacts a ON a.id=v.artifact_id WHERE a.task_id=?1
              UNION SELECT r.digest FROM object_refs r JOIN artifact_versions v ON v.id=r.owner_id
                  JOIN artifacts a ON a.id=v.artifact_id WHERE r.owner_type='worktree_snapshot' AND a.task_id=?1
              UNION SELECT a.input_digest FROM attempts a JOIN runs r ON r.id=a.run_id WHERE r.task_id=?1
            ) ORDER BY o.digest LIMIT 64").map_err(sql)?;
            Ok(QueryResult::Objects(
                st.query_map(params![task, after], |r| {
                    Ok(ArtifactRef {
                        digest: r.get(0)?,
                        size_bytes: r.get::<_, i64>(1)? as u64,
                    })
                })
                .map_err(sql)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql)?,
            ))
        }
        Query::PreparedId(task) => {
            db.query_row("SELECT a.id FROM attempts a JOIN schedule s ON s.run_id=a.run_id JOIN tasks t ON t.id=s.task_id WHERE t.id=?1 AND t.status='running' AND a.status='prepared' AND a.parent_id IS NULL LIMIT 1",[task],|r|r.get(0)).optional().map(QueryResult::PreparedId).map_err(sql)
        }
        Query::Pending(task) => {
            super::scheduling::pending(db, &task).map(|v| QueryResult::Pending(v.map(Box::new)))
        }
        Query::Application(q) => {
            super::actions::query(db, generation, *q).map(|r| QueryResult::Application(Box::new(r)))
        }
        Query::ObjectCount => db
            .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
            .map(QueryResult::Count)
            .map_err(sql),
        Query::Cursor => db
            .query_row(
                "SELECT coalesce(max(sequence),0) FROM execution_events",
                [],
                |r| r.get(0),
            )
            .map(|sequence| QueryResult::Cursor {
                generation: generation.into(),
                sequence,
            })
            .map_err(sql),
    }
}

fn write_mutation(
    db: &mut Connection,
    m: Mutation,
    generation: &str,
) -> Result<MutationResult, AppError> {
    let tx = db.transaction().map_err(sql)?;
    let result = match m {
        Mutation::PromoteQueue => MutationResult::Promoted(super::scheduling::promote(&tx)?),
        Mutation::Attempt { task, id, update } => {
            super::scheduling::update(&tx, &task, &id, update)?;
            MutationResult::Stored
        }
        Mutation::Command(e) => {
            let replay: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM mutation_requests WHERE request_id=?1)",
                    [&e.request_id],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            let result = super::actions::dispatch(&tx, generation, *e)?;
            if replay {
                MutationResult::ReplayedCommand(result)
            } else {
                MutationResult::Command(result)
            }
        }
        Mutation::VerifyProfile { id, profile } => {
            let stale = || {
                AppError::new(
                    "stale_profile",
                    "connection",
                    "Профиль изменился во время проверки",
                )
            };
            let raw: String = tx
                .query_row("SELECT config FROM connections WHERE id=?1", [&id], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(sql)?
                .ok_or_else(stale)?;
            let saved: crate::domain::types::Connection =
                serde_json::from_str(&raw).map_err(|_| closed())?;
            if serde_json::to_value(saved).map_err(|_| closed())? != profile {
                return Err(stale());
            }
            tx.execute(
                "DELETE FROM workspace_settings WHERE key=?1",
                [format!("unverified/{id}")],
            )
            .map_err(sql)?;
            MutationResult::Stored
        }
        Mutation::RegisterObject(r) => {
            tx.execute(
                "INSERT INTO objects VALUES(?1,?2) ON CONFLICT(digest) DO NOTHING",
                params![
                    r.digest,
                    i64::try_from(r.size_bytes).map_err(|_| AppError::new(
                        "overflow",
                        "sizeBytes",
                        "Слишком большой объект"
                    ))?
                ],
            )
            .map_err(sql)?;
            MutationResult::Stored
        }
        Mutation::SelectFile(r) => {
            tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS selected_files(handle TEXT PRIMARY KEY,digest TEXT NOT NULL,size INTEGER NOT NULL)") .map_err(sql)?;
            tx.execute("DELETE FROM selected_files WHERE rowid NOT IN (SELECT rowid FROM selected_files ORDER BY rowid DESC LIMIT 15)",[]).map_err(sql)?;
            let handle=tx.query_row("INSERT INTO selected_files VALUES(lower(hex(randomblob(16))),?1,?2) RETURNING handle",params![r.digest,i64::try_from(r.size_bytes).map_err(|_|AppError::new("overflow","size","Слишком большой файл"))?],|r|r.get(0)).map_err(sql)?;
            MutationResult::SelectedFile(handle)
        }
        Mutation::PinSnapshot(refs) => {
            let id: String = tx
                .query_row(
                    "INSERT INTO snapshot_pins VALUES(lower(hex(randomblob(16)))) RETURNING id",
                    [],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            for r in refs {
                tx.execute(
                    "INSERT INTO pinned_objects VALUES(?1,?2) ON CONFLICT DO NOTHING",
                    params![id, r.digest],
                )
                .map_err(sql)?;
            }
            MutationResult::SnapshotPin(id)
        }
        Mutation::ReleasePin(id) => {
            tx.execute("DELETE FROM snapshot_pins WHERE id=?1", [id])
                .map_err(sql)?;
            MutationResult::Stored
        }
    };
    tx.commit().map_err(sql)?;
    Ok(result)
}
