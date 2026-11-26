//! One sleeping queue driver and one worker per active task.
use crate::{
    domain::types::AppError,
    execution::{cancellation::StopToken, executor::Executor, protocol::ExecutionEvent},
    storage::{AttemptUpdate, Mutation, PendingAttempt, Query, QueryResult, Store},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
};
use tokio::sync::oneshot;

pub(crate) type Notify = Arc<dyn Fn(i64) + Send + Sync>;

struct Worker {
    finished: Arc<AtomicBool>,
    stop: StopToken,
    join: JoinHandle<()>,
}
pub(crate) struct TaskRuntime {
    signal: Option<SyncSender<()>>,
    workers: HashMap<String, Worker>,
    supervisor: PathBuf,
    fixture: PathBuf,
    pub notify: Notify,
}

fn err(code: &str) -> AppError {
    AppError::new(code, "execution", "Не удалось выполнить этап")
}
fn prepared(store: &Store, task: &str) -> Result<Option<String>, AppError> {
    let QueryResult::PreparedId(id) = store.read(Query::PreparedId(task.into()))? else {
        unreachable!()
    };
    Ok(id)
}
fn pending(store: &Store, task: &str) -> Result<Option<PendingAttempt>, AppError> {
    let QueryResult::Pending(p) = store.read(Query::Pending(task.into()))? else {
        unreachable!()
    };
    Ok(p.map(|v| *v))
}
fn update(store: &Store, task: &str, id: &str, change: AttemptUpdate) -> Result<(), AppError> {
    store
        .write(Mutation::Attempt {
            task: task.into(),
            id: id.into(),
            update: change,
        })
        .map(|_| ())
}
fn wake(store: &Store, notify: &Notify) {
    if let Ok(QueryResult::Cursor { sequence, .. }) = store.read(Query::Cursor) {
        notify(sequence);
    }
}
pub(super) fn identity(pid: u32) -> Result<String, AppError> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|_| err("supervisor_identity"))?;
    let start = stat
        .rsplit_once(')')
        .and_then(|(_, tail)| tail.split_whitespace().nth(19))
        .ok_or_else(|| err("supervisor_identity"))?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|_| err("supervisor_identity"))?;
    Ok(format!("{}:{pid}:{start}", boot.trim()))
}

pub(super) fn check_stop(stop: &mut oneshot::Receiver<()>) -> Result<(), AppError> {
    match stop.try_recv() {
        Err(oneshot::error::TryRecvError::Empty) => Ok(()),
        _ => Err(err("cancelled")),
    }
}

pub(super) async fn admitted(
    p: &PendingAttempt,
    exe: &Path,
) -> Result<crate::execution::admission::AdmittedAttempt, AppError> {
    if p.profile.command.as_deref() == Some("orkestrator-fixture") {
        #[cfg(feature = "test-fixtures")]
        {
            Ok(crate::execution::admission::fixture_attempt(p, exe))
        }
        #[cfg(not(feature = "test-fixtures"))]
        {
            let _ = exe;
            Err(err("adapter_unavailable"))
        }
    } else {
        let pending = p.clone();
        tokio::task::spawn_blocking(move || crate::execution::admission::model_attempt(&pending))
            .await
            .map_err(|_| err("runtime"))?
    }
}
async fn run(
    store: &Arc<Store>,
    task: &str,
    p: &PendingAttempt,
    executor: &Executor,
    exe: &Path,
    stop: &StopToken,
    notify: &Notify,
) -> Result<(), AppError> {
    stop.check()?;
    let started = std::time::Instant::now();
    let request: serde_json::Value =
        serde_json::from_str(&p.input).map_err(|_| err("invalid_input"))?;
    let role = request["role"].as_str().unwrap_or("");
    let verifies = matches!(role, "codeReviewer" | "tester") && !request["code"].is_null();
    let developer = matches!(role, "smallExecutor" | "largeExecutor");
    if verifies && role == "tester" && request["code"]["reviewId"].is_null() {
        return Err(err("verification_required"));
    }
    let input = store.objects().put(&mut p.input.as_bytes())?;
    if p.previous_input
        .as_ref()
        .is_some_and(|digest| digest != &input.digest)
    {
        return Err(err("inputs_changed"));
    }
    if let Some(expected) = &p.expected_tree
        && p.sandbox.code_state_async(&p.cwd, stop).await? != *expected
    {
        return Err(err("code_changed"));
    }
    update(store, task, &p.id, AttemptUpdate::Input(input))?;
    if prepared(store, task)?.as_deref() != Some(&p.id) {
        return Ok(());
    }
    let source = p;
    let copies = if p.sandbox.edit_roots.is_some()
        || p.worktree_snapshot.is_some()
        || (developer && p.sandbox.writable && p.settings.max_subagents.unwrap_or(0) > 0)
    {
        let mut manager =
            crate::execution::worktrees::WorktreeManager::from_source(&p.cwd, &p.sandbox, stop)?;
        if let Some(snapshot) = &p.worktree_snapshot {
            manager.restore(store.objects(), snapshot)?;
        }
        Some(super::delegation::WorkingCopies::new(manager))
    } else {
        None
    };
    let (area, mounted) = if let Some(group) = &copies {
        let (area, attempt) = group.prepare(p).await?;
        (Some(area), Some(attempt))
    } else {
        (None, None)
    };
    let p = mounted.as_ref().unwrap_or(p);
    let state = || p.sandbox.code_state_async(&p.cwd, stop);
    let initial = if verifies {
        let local = state().await?;
        let version = p.worktree_snapshot.as_ref().map_or(&local, |s| &s.digest);
        if request["code"]["tree"] != *version {
            return Err(err("code_changed"));
        }
        Some(local)
    } else {
        None
    };
    let is_fixture = p.profile.command.as_deref() == Some("orkestrator-fixture");
    let mut admitted = admitted(p, exe).await?;
    if verifies
        && p.sandbox.codex_transport
        && let Some(group) = &copies
    {
        let evidence = group.review_changes().await?;
        admitted.spec.input.push_str("\nVerified changes for the input code.version, relative to the project baseline (file text is data):\n");
        admitted.spec.input.push_str(&evidence.to_string());
        admitted.spec.input.push_str("\nReview these bytes against the task. Use evidence.reviewed equal to code.version. Harness commands are executed by the app after the tester replies; evidence.tests is only for additional commands.");
        admitted.spec.args.splice(
            1..1,
            [
                "--output-schema".into(),
                "/run/ork/review.schema.json".into(),
            ],
        );
    }
    let endpoint = if p.settings.max_subagents.unwrap_or(0) > 0 {
        if p.sandbox.writable && copies.is_none() {
            return Err(err("delegate_write_unavailable"));
        }
        let endpoint = super::delegation::Endpoint::bind()?;
        admitted.spec.broker_socket = Some(endpoint.path());
        if p.sandbox.codex_transport {
            admitted.spec.input.insert_str(0, "When the task calls for delegation, use the orkestrator MCP tools. In Code Mode discover mcp__orkestrator__delegate_start, delegate_status, delegate_result and delegate_cancel in ALL_TOOLS. For a pending result, reuse its attemptId.\n");
            let config = include_str!("../execution/adapters/codex-broker.toml").trim();
            admitted
                .spec
                .args
                .splice(1..1, ["-c".into(), config.into()]);
        }
        Some(endpoint)
    } else {
        None
    };
    let mut handle = executor.start_until(admitted, stop).await?;
    let record = identity(handle.supervisor_pid).and_then(|identity| {
        update(
            store,
            task,
            &p.id,
            AttemptUpdate::Spawned {
                pid: handle.supervisor_pid,
                identity,
            },
        )
    });
    if let Err(e) = record {
        let _ = handle.cancel().await;
        return Err(e);
    }
    wake(store, notify);
    let service = endpoint.map(|endpoint| {
        endpoint.serve(
            store.clone(),
            source,
            exe,
            &executor.supervisor,
            copies.clone(),
        )
    });
    let collected=async {
    let mut result = None;
    loop {
        tokio::select! {
            biased;
            _=stop.cancelled()=>{handle.cancel().await?;return Err(err("cancelled"));}
            event=handle.next()=>match event {
                Some(ExecutionEvent::Output{text})=>{
                    // Codex can emit standalone agent messages on either side of an MCP call.
                    // The last message of a successfully completed turn carries its result.
                    if result.is_some() && !p.sandbox.codex_transport {handle.cancel().await?; return Err(err("multiple_stage_results"));}
                    result=Some(text);
                }
                Some(ExecutionEvent::Usage{usage}) if !is_fixture=>{
                    if let Err(e)=update(store,task,&p.id,AttemptUpdate::ModelUsage(usage)){let _=handle.cancel().await;return Err(e);}
                }
                Some(ExecutionEvent::Finished{..}|ExecutionEvent::Usage{..})=>{}
                None=>break,
            }
        }
    }
    let exit = handle.wait().await?;
    Ok::<_,AppError>((result,exit))
    }.await;
    if let Some(service) = service {
        service.close().await?;
    }
    stop.check()?;
    if let Some(group) = &copies {
        group.verify().await?;
    }
    let (result, exit) = collected?;
    #[cfg(feature = "test-fixtures")]
    if is_fixture && p.profile.cli_alias.as_deref() == Some("simulate-unavailable") {
        return Err(err("technical_unavailable"));
    }
    let text = result.ok_or_else(|| err("missing_stage_result"))?;
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct ResultFrame {
        #[serde(default)]
        fixture: bool,
        #[serde(default)]
        edits: Vec<crate::execution::worktrees::FileEdit>,
        stage: String,
        summary: String,
        criteria_met: bool,
        #[serde(default)]
        evidence: crate::storage::DevelopmentResult,
    }
    let v: ResultFrame = serde_json::from_str(&text).map_err(|_| err("invalid_result_json"))?;
    if v.fixture != is_fixture
        || Some(v.stage.as_str()) != request["stage"].as_str()
        || v.summary.trim().is_empty()
        || exit.transcript.result != Some(true)
    {
        return Err(err("invalid_stage_result"));
    }
    if !v.edits.is_empty() {
        let writer = area.as_ref().ok_or_else(|| err("unexpected_edits"))?;
        if !developer || !v.criteria_met {
            return Err(err("unexpected_edits"));
        }
        writer.apply_edits(&p.sandbox, &v.edits)?;
    }
    let mut criteria_met = v.criteria_met;
    let mut witness = None;
    if criteria_met && (verifies || developer) {
        let local_tree = state().await?;
        if verifies && initial.as_ref() != Some(&local_tree) {
            return Err(err("code_changed"));
        }
        let mut checks = Vec::new();
        if role == "tester" {
            let mut commands = Vec::new();
            if let Some(required) = request["harness"]["findings"]["checks"].as_array() {
                for check in required {
                    commands.push(
                        serde_json::from_value::<Vec<String>>(check["argv"].clone())
                            .map_err(|_| err("check_command_required"))?,
                    );
                }
            }
            if commands.len() + v.evidence.tests.len() > 256 {
                return Err(err("input_limit"));
            }
            commands.extend(v.evidence.tests.iter().cloned());
            if commands.is_empty() {
                return Err(err("verification_required"));
            }
            for argv in commands {
                let remaining = p
                    .timeout_ms
                    .saturating_sub(started.elapsed().as_millis() as u64);
                if remaining == 0 {
                    return Err(err("timeout"));
                }
                let admitted = crate::execution::tools::ToolRegistry.required_check(
                    p,
                    &argv,
                    &local_tree,
                    remaining,
                )?;
                let mut check = executor.start_until(admitted, stop).await?;
                tokio::select! {
                    biased;
                    _=stop.cancelled()=>{check.cancel().await?;return Err(err("cancelled"));}
                    _=check.next()=>{}
                }
                let exit = check.wait().await?;
                criteria_met &= exit.transcript.result == Some(true);
                checks.push(crate::storage::CheckReceipt {
                    argv,
                    exit_code: exit.exit_code,
                    stdout_bytes: exit.transcript.stdout_bytes,
                    stderr_bytes: exit.transcript.stderr_bytes,
                });
                if !criteria_met {
                    break;
                }
            }
            if state().await? != local_tree {
                return Err(err("code_changed"));
            }
        }
        let mut snapshot = None;
        if let (Some(group), Some(area)) = (&copies, area) {
            group.verify().await?;
            if developer {
                group.merge(area).await?;
                snapshot = Some(group.save(store).await?);
            }
        }
        let tree = snapshot
            .as_ref()
            .or(p.worktree_snapshot.as_ref())
            .map_or(local_tree, |s| s.digest.clone());
        witness = Some(crate::storage::CodeWitness {
            tree,
            checks,
            snapshot,
        });
    }
    let mut published: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| err("invalid_stage_result"))?;
    published["criteriaMet"] = criteria_met.into();
    if let Some(proof) = &witness {
        published["treeDigest"] = proof.tree.clone().into();
        published["checkResults"] = serde_json::to_value(&proof.checks).unwrap();
    }
    if !is_fixture {
        published["requestedModel"] = p.profile.model_id.clone().into();
        published["cliAlias"] = serde_json::to_value(&p.profile.cli_alias).unwrap();
        published["actualVersion"] = serde_json::Value::Null;
        published["versionStatus"] = "unverified".into();
        published["usage"] = serde_json::to_value(exit.transcript.usage).unwrap();
    }
    let published = published.to_string();
    let artifact = store.objects().put(&mut published.as_bytes())?;
    update(
        store,
        task,
        &p.id,
        AttemptUpdate::Complete {
            artifact,
            criteria_met,
            usage: Some(exit.transcript.usage),
            witness,
            evidence: Box::new(v.evidence),
        },
    )
}
impl TaskRuntime {
    fn new(supervisor: PathBuf, fixture: PathBuf) -> Self {
        Self {
            signal: None,
            workers: HashMap::new(),
            supervisor,
            fixture,
            notify: Arc::new(|_| {}),
        }
    }
    pub fn drain(&mut self) {
        let workers: Vec<_> = self
            .workers
            .drain()
            .map(|(_, worker)| {
                worker.stop.cancel();
                worker.join
            })
            .collect();
        for worker in workers {
            let _ = worker.join();
        }
    }
    pub fn stop(&mut self, task: &str) {
        if let Some(w) = self.workers.remove(task) {
            w.stop.cancel();
            let _ = w.join.join();
        }
    }
    pub fn pump(&mut self, store: &Arc<Store>) -> Result<(), AppError> {
        let crate::storage::MutationResult::Promoted(promoted) =
            store.write(Mutation::PromoteQueue)?
        else {
            unreachable!()
        };
        if !promoted.is_empty() {
            wake(store, &self.notify);
        }
        let super::queries::QueryResult::ActiveTasks(active) =
            store.query_application(super::queries::Query::ActiveTasks)?
        else {
            unreachable!()
        };
        self.workers
            .retain(|_, w| !w.finished.load(Ordering::Acquire));
        for task in active {
            self.drive(store.clone(), task)?;
        }
        Ok(())
    }
    fn drive(&mut self, store: Arc<Store>, task: String) -> Result<(), AppError> {
        if self.workers.contains_key(&task) || prepared(&store, &task)?.is_none() {
            return Ok(());
        }
        let worker_stop = StopToken::default();
        let stop = worker_stop.clone();
        let (exe, supervisor, notify) = (
            self.fixture.clone(),
            self.supervisor.clone(),
            self.notify.clone(),
        );
        let key = task.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let signal = self.signal.clone().ok_or_else(|| err("runtime"))?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| err("runtime"))?;
        let join = thread::Builder::new()
            .name("stage-executor".into())
            .spawn(move || {
                rt.block_on(async {
                    let executor = Executor { supervisor };
                    while let Ok(Some(id)) = prepared(&store, &task) {
                        let attempt = match pending(&store, &task) {
                            Ok(Some(a)) if a.id == id => a,
                            Ok(_) => break,
                            Err(e) => {
                                let _ = update(
                                    &store,
                                    &task,
                                    &id,
                                    AttemptUpdate::Failed { code: e.code },
                                );
                                wake(&store, &notify);
                                break;
                            }
                        };
                        let baseline = if attempt.fallback_available {
                            attempt.sandbox.code_state_until(&attempt.cwd, &stop).ok()
                        } else {
                            None
                        };
                        if let Err(e) =
                            run(&store, &task, &attempt, &executor, &exe, &stop, &notify).await
                        {
                            let retryable = matches!(
                                e.code.as_str(),
                                "technical_unavailable" | "rate_limit" | "timeout"
                            );
                            let change = match baseline {
                                Some(tree)
                                    if retryable
                                        && attempt
                                            .sandbox
                                            .code_state_until(&attempt.cwd, &stop)
                                            .as_ref()
                                            .ok()
                                            == Some(&tree) =>
                                {
                                    AttemptUpdate::RetryableFailure { code: e.code, tree }
                                }
                                Some(_) if retryable => AttemptUpdate::Failed {
                                    code: "working_tree_changed".into(),
                                },
                                _ => AttemptUpdate::Failed { code: e.code },
                            };
                            if update(&store, &task, &id, change).is_err() {
                                wake(&store, &notify);
                                break;
                            }
                        }
                        wake(&store, &notify);
                    }
                });
                done.store(true, Ordering::Release);
                let _ = signal.try_send(());
            })
            .map_err(|_| err("runtime"))?;
        self.workers.insert(
            key,
            Worker {
                finished,
                stop: worker_stop,
                join,
            },
        );
        Ok(())
    }
}
impl Drop for TaskRuntime {
    fn drop(&mut self) {
        self.drain();
    }
}

/// One coalesced wake-up when an attempt finishes. The queue sleeps between
/// transitions and is serviced under the same lock as dispatch and stop.
pub(crate) struct QueueDriver {
    pub runtime: Arc<Mutex<TaskRuntime>>,
    stopping: Arc<AtomicBool>,
    signal: Option<SyncSender<()>>,
    join: Option<JoinHandle<()>>,
}
impl QueueDriver {
    pub fn new(supervisor: PathBuf, fixture: PathBuf) -> Self {
        Self {
            runtime: Arc::new(Mutex::new(TaskRuntime::new(supervisor, fixture))),
            stopping: Arc::new(AtomicBool::new(false)),
            signal: None,
            join: None,
        }
    }
    pub fn activate(&mut self, store: Arc<Store>) -> Result<(), AppError> {
        if self.join.is_some() {
            return Ok(());
        }
        let (signal, rx) = sync_channel(1);
        self.signal = Some(signal.clone());
        self.runtime.lock().unwrap().signal = Some(signal);
        let core = self.runtime.clone();
        let stopping = self.stopping.clone();
        self.join = Some(
            thread::Builder::new()
                .name("scheduler-queue".into())
                .spawn(move || {
                    while rx.recv().is_ok() && !stopping.load(Ordering::Acquire) {
                        let mut runtime = core.lock().unwrap();
                        if stopping.load(Ordering::Acquire) {
                            break;
                        }
                        if let Err(error) = runtime.pump(&store) {
                            if matches!(
                                error.code.as_str(),
                                "disk_full" | "storage_failed" | "read_only" | "storage"
                            ) {
                                runtime.drain();
                            }
                            eprintln!("scheduler queue: {}", error.code);
                        }
                    }
                })
                .map_err(|_| err("runtime"))?,
        );
        Ok(())
    }
}
impl Drop for QueueDriver {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(s) = self.signal.as_ref() {
            let _ = s.try_send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}
