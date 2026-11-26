use super::{
    cancellation::StopToken,
    protocol::*,
    supervisor::{MAX_REQUEST, Notice},
};
use crate::domain::types::AppError;
use std::{path::PathBuf, process::Stdio};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

pub struct Executor {
    pub supervisor: PathBuf,
}
type Decoder = fn(&[u8]) -> Result<Vec<ExecutionEvent>, AppError>;
pub struct ExecutionHandle {
    pub supervisor_pid: u32,
    events: mpsc::Receiver<ExecutionEvent>,
    checked: Option<(super::sandbox::SandboxSpec, PathBuf, String, StopToken)>,
    cancel: Option<oneshot::Sender<()>>,
    finished: JoinHandle<Result<ExitReport, AppError>>,
}
async fn line<R: AsyncBufRead + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> Result<bool, AppError> {
    buf.clear();
    loop {
        let part = r
            .fill_buf()
            .await
            .map_err(|_| error("io", "Ошибка чтения процесса"))?;
        if part.is_empty() {
            return Ok(!buf.is_empty());
        }
        let end = part.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(part.len());
        if n > max - buf.len() {
            return Err(error("frame_limit", "Превышен предел размера кадра"));
        }
        buf.extend_from_slice(&part[..n]);
        r.consume(n + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(true);
        }
    }
}
async fn notice<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Notice, AppError> {
    let mut buf = Vec::new();
    if !line(reader, &mut buf, 2048).await? {
        return Err(error("supervisor", "Супервизор завершился без статуса"));
    }
    serde_json::from_slice(&buf).map_err(|_| error("supervisor", "Ошибка протокола супервизора"))
}

impl Executor {
    pub async fn start_admitted(
        &self,
        attempt: super::admission::AdmittedAttempt,
    ) -> Result<ExecutionHandle, AppError> {
        self.start_until(attempt, &StopToken::default()).await
    }

    pub(crate) async fn start_until(
        &self,
        attempt: super::admission::AdmittedAttempt,
        stop: &StopToken,
    ) -> Result<ExecutionHandle, AppError> {
        let mut spec = attempt.spec;
        let checked = if let Some(expected) = &spec.tool_baseline {
            let policy = spec
                .sandbox
                .as_mut()
                .ok_or_else(|| error("sandbox_policy", "Проверке требуется изоляция"))?;
            policy.writable = false;
            if &policy.code_state_async(&spec.cwd, stop).await? != expected {
                return Err(error("code_changed", "Код изменился до начала проверки"));
            }
            Some((
                policy.clone(),
                spec.cwd.clone(),
                expected.clone(),
                stop.clone(),
            ))
        } else {
            None
        };
        stop.check()?;
        let codex = spec.sandbox.as_ref().is_some_and(|s| s.codex_transport);
        let kimi = spec.sandbox.as_ref().is_some_and(|s| s.kimi_transport);
        let mut handle = if kimi {
            use super::adapter::Adapter;
            self.start_with(spec, |frame| super::adapters::kimi::Kimi.decode(frame))
                .await?
        } else if codex {
            use super::adapter::Adapter;
            self.start_with(spec, |frame| super::adapters::codex::Codex.decode(frame))
                .await?
        } else {
            self.normalized(spec).await?
        };
        handle.checked = checked;
        Ok(handle)
    }
    #[cfg(feature = "test-fixtures")]
    pub async fn start(&self, spec: SpawnSpec) -> Result<ExecutionHandle, AppError> {
        self.normalized(spec).await
    }
    async fn normalized(&self, spec: SpawnSpec) -> Result<ExecutionHandle, AppError> {
        self.start_with(spec, |frame| {
            serde_json::from_slice(frame)
                .map(|e| vec![e])
                .map_err(|_| error("protocol", "Некорректное событие протокола"))
        })
        .await
    }
    async fn start_with(
        &self,
        spec: SpawnSpec,
        decode: Decoder,
    ) -> Result<ExecutionHandle, AppError> {
        let request =
            serde_json::to_vec(&spec).map_err(|_| error("request", "Некорректные входы"))?;
        if request.len() > MAX_REQUEST {
            return Err(error("request_limit", "Слишком большой вход попытки"));
        }
        let tool_baseline = spec.tool_baseline;
        let tool = tool_baseline.is_some();
        let mut child = Command::new(&self.supervisor)
            .arg("--supervise")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| error("spawn_failed", "Не удалось открыть супервизор"))?;
        let supervisor_pid = child
            .id()
            .ok_or_else(|| error("supervisor", "Нет идентификатора супервизора"))?;
        let mut control = child.stdin.take().unwrap();
        let mut status = BufReader::new(child.stderr.take().unwrap());
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let handshake = async {
            control
                .write_all(&(request.len() as u32).to_be_bytes())
                .await
                .map_err(|_| error("supervisor", "Ошибка передачи входа"))?;
            control
                .write_all(&request)
                .await
                .map_err(|_| error("supervisor", "Ошибка передачи входа"))?;
            match notice(&mut status).await? {
                Notice::Started => Ok(()),
                Notice::Refused { code } => Err(error(&code, "Супервизор отклонил запуск")),
                _ => Err(error("supervisor", "Нет подтверждения запуска")),
            }
        }
        .await;
        if let Err(e) = handshake {
            drop(control);
            let _ = child.wait().await;
            return Err(e);
        }
        let (tx, events) = mpsc::channel(EVENT_CAPACITY);
        let (cancel, mut stop) = oneshot::channel();
        let finished = tokio::spawn(async move {
            let mut parser = tokio::spawn(async move {
                let mut transcript = AttemptTranscript::default();
                if tool {
                    transcript.baseline = tool_baseline;
                    transcript.stdout_bytes = tokio::io::copy(&mut stdout, &mut tokio::io::sink())
                        .await
                        .map_err(|_| error("io", "Ошибка чтения stdout"))?;
                    return Ok(transcript);
                }
                let mut buf = Vec::new();
                while line(&mut stdout, &mut buf, FRAME_BYTES).await? {
                    if buf.is_empty() {
                        continue;
                    }
                    for event in decode(&buf)? {
                        if transcript.result.is_some() {
                            return Err(error("protocol", "Событие после завершения"));
                        }
                        if let ExecutionEvent::Usage { usage } = event {
                            transcript.usage = usage;
                        }
                        if let ExecutionEvent::Finished { ok } = event {
                            transcript.result = Some(ok)
                        }
                        if tx.send(event).await.is_err() {
                            return Ok(transcript);
                        }
                    }
                }
                Ok(transcript)
            });
            let (parsed, cancelled) = tokio::select! {
                biased;
                _ = &mut stop=>{drop(control);(parser.await,true)},
                result=&mut parser=>{drop(control);(result,false)},
            };
            let _ = child
                .wait()
                .await
                .map_err(|_| error("supervisor", "Ошибка ожидания процесса"))?;
            let Notice::Exited {
                code,
                stderr_bytes,
                timed_out,
            } = notice(&mut status).await?
            else {
                return Err(error("supervisor", "Нет подтверждения выхода"));
            };
            if timed_out && !cancelled {
                return Err(error("timeout", "Истекло время попытки"));
            }
            let mut transcript =
                parsed.map_err(|_| error("protocol", "Ошибка разбора потока"))??;
            transcript.stderr_bytes = stderr_bytes;
            if tool {
                transcript.result = Some(code == Some(0) && !cancelled);
            }
            if !tool && !cancelled && code != Some(0) {
                return Err(error("process_exit", "Процесс завершился с ошибкой"));
            }
            if !cancelled && transcript.result.is_none() {
                return Err(error("missing_result", "Нет обязательного результата"));
            }
            Ok(ExitReport {
                exit_code: code,
                cancelled,
                transcript,
            })
        });
        Ok(ExecutionHandle {
            supervisor_pid,
            events,
            checked: None,
            cancel: Some(cancel),
            finished,
        })
    }
}
impl ExecutionHandle {
    pub async fn next(&mut self) -> Option<ExecutionEvent> {
        self.events.recv().await
    }
    pub async fn wait(mut self) -> Result<ExitReport, AppError> {
        while self.events.recv().await.is_some() {}
        let report = self
            .finished
            .await
            .map_err(|_| error("supervisor", "Не удалось дождаться супервизора"))??;
        if !report.cancelled
            && let Some((sandbox, cwd, digest, stop)) = &self.checked
            && sandbox.code_state_async(cwd, stop).await? != *digest
        {
            return Err(error("code_changed", "Код изменился во время проверки"));
        }
        Ok(report)
    }
    pub async fn cancel(mut self) -> Result<ExitReport, AppError> {
        if let Some(stop) = self.cancel.take() {
            let _ = stop.send(());
        }
        self.events.close();
        self.wait().await
    }
}
