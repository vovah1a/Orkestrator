//! Private listener mounted into one supervisor. Children never inherit it.
use crate::{
    domain::types::AppError,
    execution::{
        broker::{DelegateCall, DelegateRequest},
        executor::Executor,
        protocol::{ExecutionEvent, error},
        worktrees::{WorkArea, WorktreeManager},
    },
    storage::{PendingAttempt, Store, delegation::Operation},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
};
const MAX_RESULT_BYTES: usize = 8192;

fn unavailable() -> AppError {
    error("broker", "Канал делегирования недоступен")
}
// One merger per stage. A child can submit its own private area only after
// its supervisor exits. Any failed write keeps the stage from publishing.
pub(super) struct WorkingCopies {
    manager: Arc<tokio::sync::Mutex<WorktreeManager>>,
    failure: Mutex<Option<AppError>>,
}
impl WorkingCopies {
    pub fn new(manager: WorktreeManager) -> Arc<Self> {
        Arc::new(Self {
            manager: Arc::new(tokio::sync::Mutex::new(manager)),
            failure: Mutex::default(),
        })
    }
    async fn with_manager<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut WorktreeManager) -> Result<T, AppError> + Send + 'static,
    ) -> Result<T, AppError> {
        let mut manager = self.manager.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || work(&mut manager))
            .await
            .map_err(|_| unavailable())?
    }
    pub async fn prepare(
        &self,
        pending: &PendingAttempt,
    ) -> Result<(WorkArea, PendingAttempt), AppError> {
        let area = self.with_manager(|manager| manager.prepare()).await?;
        let mut attempt = pending.clone();
        attempt.sandbox = area.mount(&pending.sandbox)?;
        attempt.cwd = area.path().into();
        Ok((area, attempt))
    }
    pub async fn merge(&self, area: WorkArea) -> Result<(), AppError> {
        self.with_manager(move |manager| manager.merge(&area)).await
    }
    pub async fn verify(&self) -> Result<(), AppError> {
        if let Some(failure) = self.failure.lock().unwrap().clone() {
            return Err(failure);
        }
        self.with_manager(|manager| manager.verify_source()).await
    }
    pub async fn review_changes(&self) -> Result<Value, AppError> {
        self.with_manager(|manager| manager.review_changes()).await
    }
    pub async fn save(&self, store: &Store) -> Result<crate::domain::types::ArtifactRef, AppError> {
        let objects = store.objects().clone();
        self.with_manager(move |manager| manager.save(&objects))
            .await
    }
    fn failed(&self, err: AppError) {
        self.failure.lock().unwrap().get_or_insert(err);
    }
}
pub(super) struct Endpoint {
    dir: tempfile::TempDir,
    listener: UnixListener,
}
impl Endpoint {
    pub fn bind() -> Result<Self, AppError> {
        let dir = tempfile::tempdir().map_err(|_| unavailable())?;
        let listener =
            UnixListener::bind(dir.path().join("broker.sock")).map_err(|_| unavailable())?;
        Ok(Self { dir, listener })
    }
    pub fn path(&self) -> PathBuf {
        self.dir.path().join("broker.sock")
    }
    pub fn serve(
        self,
        store: Arc<Store>,
        parent: &PendingAttempt,
        exe: &Path,
        supervisor: &Path,
        copies: Option<Arc<WorkingCopies>>,
    ) -> Service {
        let mut host = Host {
            store,
            parent: parent.clone(),
            exe: exe.into(),
            supervisor: supervisor.into(),
            stops: BTreeMap::new(),
            workers: JoinSet::new(),
            copies,
        };
        let (stop, closed) = oneshot::channel();
        let worker = tokio::spawn(async move {
            let mut failure = None;
            let listening = tokio::select! {
                biased;
                _ = closed => Ok(()),
                result = serve_peers(&self.listener, |call| {
                    while let Some(result) = host.workers.try_join_next() {
                        if let Err(error) = result.unwrap_or_else(|_| Err(unavailable())) {
                            failure.get_or_insert(error);
                        }
                    }
                    host.stops.retain(|_, stop| !stop.is_closed());
                    match &failure {
                        Some(error) => Err(error.clone()),
                        None => host.call(call),
                    }
                }) => result,
            };
            for (id, stop) in host.stops {
                if !stop.is_closed() {
                    let _ = host.store.delegate(&host.parent.id, Operation::Cancel(id));
                    let _ = stop.send(());
                }
            }
            while let Some(result) = host.workers.join_next().await {
                if let Err(error) = result.unwrap_or_else(|_| Err(unavailable())) {
                    failure.get_or_insert(error);
                }
            }
            drop(self);
            listening.map_err(|_| unavailable())?;
            failure.map_or(Ok(()), Err)
        });
        Service { stop, worker }
    }
}
pub(super) struct Service {
    stop: oneshot::Sender<()>,
    worker: JoinHandle<Result<(), AppError>>,
}
impl Service {
    pub async fn close(self) -> Result<(), AppError> {
        let _ = self.stop.send(());
        self.worker.await.map_err(|_| unavailable())?
    }
}
struct Host {
    store: Arc<Store>,
    parent: PendingAttempt,
    exe: PathBuf,
    supervisor: PathBuf,
    stops: BTreeMap<String, oneshot::Sender<()>>,
    workers: JoinSet<Result<(), AppError>>,
    copies: Option<Arc<WorkingCopies>>,
}
type PeerRequest = (DelegateCall, oneshot::Sender<Result<Value, AppError>>);

async fn serve_peers(
    listener: &UnixListener,
    mut call: impl FnMut(DelegateCall) -> Result<Value, AppError>,
) -> std::io::Result<()> {
    const MAX_PEERS: usize = 16;
    let mut peers = JoinSet::new();
    let (requests, mut incoming) = mpsc::channel::<PeerRequest>(MAX_PEERS);
    loop {
        tokio::select! {
            connection = listener.accept(), if peers.len() < MAX_PEERS => {
                let (stream, _) = connection?;
                peers.spawn(serve_peer(stream, requests.clone()));
            }
            Some((request, reply)) = incoming.recv() => {
                let _ = reply.send(call(request));
            }
            Some(joined) = peers.join_next() => {
                // A disconnected client only closes its own stream.
                let _ = joined.map_err(std::io::Error::other)?;
            }
        }
    }
}

async fn serve_peer(
    stream: UnixStream,
    requests: mpsc::Sender<PeerRequest>,
) -> std::io::Result<()> {
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    loop {
        let mut bytes = Vec::new();
        let n = (&mut reader)
            .take(32769)
            .read_until(b'\n', &mut bytes)
            .await?;
        if n == 0 {
            return Ok(());
        }
        if n > 32768 || bytes.last() != Some(&b'\n') {
            return Err(std::io::Error::other("invalid frame"));
        }
        let result = match serde_json::from_slice(&bytes) {
            Ok(call) => {
                let (reply, response) = oneshot::channel();
                requests
                    .send((call, reply))
                    .await
                    .map_err(|_| std::io::Error::other("broker closed"))?;
                response
                    .await
                    .map_err(|_| std::io::Error::other("broker closed"))?
            }
            Err(_) => Err(error("delegate_input", "Некорректная команда")),
        };
        let mut out = serde_json::to_vec(&result.unwrap_or_else(|e| json!({"error":e.code})))?;
        out.push(b'\n');
        w.write_all(&out).await?;
    }
}

impl Host {
    fn call(&mut self, call: DelegateCall) -> Result<Value, AppError> {
        let parent = &self.parent.id;
        match call {
            DelegateCall::DelegateStart(req) => self.start(req),
            DelegateCall::DelegateStatus(arg) => self
                .store
                .delegate(parent, Operation::Status(arg.attempt_id)),
            DelegateCall::DelegateResult(arg) => {
                let mut result = self
                    .store
                    .delegate(parent, Operation::Result(arg.attempt_id))?;
                // The result was committed by this parent-owned child and is bounded at creation.
                let digest = result["digest"].as_str().ok_or_else(unavailable)?;
                let obj = crate::domain::types::ArtifactRef {
                    digest: digest.into(),
                    size_bytes: result["sizeBytes"]
                        .as_u64()
                        .filter(|n| *n <= MAX_RESULT_BYTES as u64)
                        .ok_or_else(unavailable)?,
                };
                let content: Value = serde_json::from_reader(self.store.objects().read(&obj)?)
                    .map_err(|_| unavailable())?;
                result["result"] = content;
                Ok(result)
            }
            DelegateCall::DelegateCancel(arg) => {
                let status = self
                    .store
                    .delegate(parent, Operation::Cancel(arg.attempt_id.clone()))?;
                if let Some(stop) = self.stops.remove(&arg.attempt_id) {
                    let _ = stop.send(());
                }
                Ok(status)
            }
        }
    }
    fn start(&mut self, req: DelegateRequest) -> Result<Value, AppError> {
        let parent = &self.parent;
        let original: Value = serde_json::from_str(&parent.input).map_err(|_| unavailable())?;
        let available = original["inputs"].as_array().ok_or_else(unavailable)?;
        let ids = available
            .iter()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        req.validate(&ids)?;
        let selected = available
            .iter()
            .filter(|v| req.artifacts.iter().any(|id| v["id"] == id.as_str()))
            .collect::<Vec<_>>();
        let mut child = parent.clone();
        child.input =
            json!({"stage":original["stage"],"goal":req.goal,"inputs":selected,"maxSubagents":0})
                .to_string();
        child.locks.clear(); // The parent supervisor owns the repository lock for the family.
        child.fallback_available = false;
        child.settings.max_subagents = Some(0);
        let input = child.input.clone();
        let reserved = self.store.delegate(&parent.id, Operation::Reserve(input))?;
        child.id = reserved["attemptId"]
            .as_str()
            .ok_or_else(unavailable)?
            .into();
        let (stop, mut close) = oneshot::channel();
        let id = child.id.clone();
        let store = self.store.clone();
        let parent = parent.id.clone();
        let exe = self.exe.clone();
        let executor = Executor {
            supervisor: self.supervisor.clone(),
        };
        let copies = self.copies.clone();
        self.workers.spawn(async move {
            let result = async {
                let private = if let Some(group) = &copies {
                    Some(group.prepare(&child).await?)
                } else {
                    None
                };
                let attempt = private.as_ref().map_or(&child, |(_, p)| p);
                if attempt.sandbox.accepts_changes() && !attempt.sandbox.private_copy {
                    return Err(error(
                        "delegate_write_unavailable",
                        "Для записи требуется отдельная копия",
                    ));
                }
                super::runtime::check_stop(&mut close)?;
                let (result, edits) =
                    run_child(&store, &parent, attempt, &executor, &exe, &mut close).await?;
                let attempt_policy = attempt.sandbox.clone();
                if child.sandbox.accepts_changes()
                    && let (Some(group), Some((area, _))) = (copies.clone(), private)
                {
                    if !edits.is_empty() {
                        area.apply_edits(&attempt_policy, &edits)?;
                    }
                    group.merge(area).await?;
                }
                Ok::<_, AppError>(result)
            }
            .await;
            if child.sandbox.accepts_changes()
                && let (Err(e), Some(group)) = (&result, &copies)
            {
                group.failed(e.clone());
            }
            let (object, reason) = match result {
                Ok(r) => (Some(r), "complete".into()),
                Err(e) => (None, e.code),
            };
            let status = store.delegate(
                &parent,
                Operation::Finish {
                    id: child.id,
                    result: object,
                    reason,
                },
            )?;
            if child.sandbox.accepts_changes()
                && let Some(group) = copies
                && status["status"] != "succeeded"
            {
                group.failed(error(
                    "delegate_incomplete",
                    "Изменения вложенной попытки не приняты",
                ));
            }
            Ok(())
        });
        self.stops.insert(id, stop);
        Ok(reserved)
    }
}
async fn run_child(
    store: &Store,
    parent: &str,
    p: &PendingAttempt,
    executor: &Executor,
    exe: &Path,
    stop: &mut oneshot::Receiver<()>,
) -> Result<
    (
        crate::domain::types::ArtifactRef,
        Vec<crate::execution::worktrees::FileEdit>,
    ),
    AppError,
> {
    let admitted = super::runtime::admitted(p, exe).await?;
    super::runtime::check_stop(stop)?;
    let mut handle = executor.start_admitted(admitted).await?;
    let spawned = super::runtime::identity(handle.supervisor_pid).and_then(|identity| {
        store.delegate(
            parent,
            Operation::Spawn {
                id: p.id.clone(),
                pid: handle.supervisor_pid,
                identity,
            },
        )
    });
    if let Err(e) = spawned {
        let _ = handle.cancel().await;
        return Err(e);
    }
    let mut value = None;
    loop {
        tokio::select! {
            biased;
            _=&mut *stop=>{handle.cancel().await?;return Err(error("cancelled","Вложенная попытка остановлена"))}
            event=handle.next()=>match event{
                Some(ExecutionEvent::Output{text})=>{
                    if (text.len()>8192 && p.sandbox.edit_roots.is_none()) || (value.is_some() && !p.sandbox.codex_transport){handle.cancel().await?;return Err(error("invalid_stage_result","Некорректный результат делегирования"));}
                    value=Some(text);
                }
                Some(ExecutionEvent::Usage{usage})=>{
                    if let Err(e)=store.delegate(parent,Operation::Usage{id:p.id.clone(),usage}){let _=handle.cancel().await;return Err(e);}
                }
                Some(ExecutionEvent::Finished{..})=>{}
                None=>break,
            }
        }
    }
    let exit = handle.wait().await?;
    let msg: Value =
        serde_json::from_str(&value.ok_or_else(unavailable)?).map_err(|_| unavailable())?;
    let input: Value = serde_json::from_str(&p.input).map_err(|_| unavailable())?;
    if exit.transcript.result != Some(true)
        || msg["stage"] != input["stage"]
        || msg["criteriaMet"] != true
        || msg["summary"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty() || s.len() > 4096)
    {
        return Err(error(
            "invalid_stage_result",
            "Вложенная попытка не вернула итог",
        ));
    }
    let published = json!({"summary":msg["summary"],"requestedModel":p.profile.model_id,"actualVersion":Value::Null,
        "fixture":p.profile.command.as_deref()==Some("orkestrator-fixture"),"usage":exit.transcript.usage});
    let edits = match msg.get("edits") {
        Some(value) if p.sandbox.edit_roots.is_some() && p.sandbox.private_copy => {
            serde_json::from_value(value.clone())
                .map_err(|_| error("invalid_edits", "Некорректные изменения файлов"))?
        }
        Some(_) => {
            return Err(error(
                "unexpected_edits",
                "Для этой попытки запись запрещена",
            ));
        }
        None => Vec::new(),
    };
    let bytes = serde_json::to_vec(&published).map_err(|_| unavailable())?;
    if bytes.len() > MAX_RESULT_BYTES {
        return Err(error(
            "invalid_stage_result",
            "Результат делегирования слишком велик",
        ));
    }
    Ok((store.objects().put(&mut bytes.as_slice())?, edits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn idle_peer_does_not_block_another_clients_request() {
        let endpoint = Endpoint::bind().unwrap();
        let _idle = UnixStream::connect(endpoint.path()).await.unwrap();
        let mut active = UnixStream::connect(endpoint.path()).await.unwrap();
        let server = serve_peers(&endpoint.listener, |_| Ok(json!({"status":"running"})));
        let client = async {
            active
                .write_all(b"{\"name\":\"delegate_status\",\"arguments\":{\"attemptId\":\"a\"}}\n")
                .await
                .unwrap();
            let mut line = String::new();
            BufReader::new(active).read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap(),
                json!({"status":"running"})
            );
        };
        tokio::select! {
            result = server => panic!("broker stopped: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(2), client) => result.unwrap(),
        }
    }
}
