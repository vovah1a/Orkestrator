pub mod commands;
mod delegation;
pub mod queries;
pub(crate) mod recovery;
mod runtime;
pub mod scheduler;
use crate::{domain::types::AppError, storage::Store};
use commands::{CommandEnvelope, CommandResult};
use queries::{Query, QueryResult};

pub struct Application {
    pub store: std::sync::Arc<Store>,
    driver: std::sync::Mutex<runtime::QueueDriver>,
}
impl Application {
    pub fn new(store: Store) -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        let cli = exe.with_file_name("fixture_cli");
        Self::with_driver(store, exe, cli)
    }
    fn with_driver(
        store: Store,
        supervisor: std::path::PathBuf,
        fixture: std::path::PathBuf,
    ) -> Self {
        Self {
            store: std::sync::Arc::new(store),
            driver: std::sync::Mutex::new(runtime::QueueDriver::new(supervisor, fixture)),
        }
    }
    #[cfg(feature = "test-fixtures")]
    pub fn with_fixture_binaries(
        store: Store,
        supervisor: std::path::PathBuf,
        fixture: std::path::PathBuf,
    ) -> Self {
        Self::with_driver(store, supervisor, fixture)
    }
    pub fn notify_execution_events(&self, n: std::sync::Arc<dyn Fn(i64) + Send + Sync>) {
        self.driver.lock().unwrap().runtime.lock().unwrap().notify = n;
    }
    pub fn dispatch(&self, e: CommandEnvelope) -> Result<CommandResult, AppError> {
        let mut driver = self.driver.lock().unwrap();
        let action = match &e.command {
            commands::Command::StartTask { task_id }
            | commands::Command::ResumeTask { task_id }
            | commands::Command::DecideArtifact { task_id, .. } => Some((task_id.clone(), false)),
            commands::Command::StopTask { task_id } => Some((task_id.clone(), true)),
            _ => None,
        };
        if action.is_some() {
            driver.activate(self.store.clone())?;
        }
        let mut runtime = driver.runtime.lock().unwrap();
        let closing = matches!(e.command, commands::Command::PrepareClose);
        let pump = matches!(
            e.command,
            commands::Command::SaveCatalogEntity { .. }
                | commands::Command::StartTask { .. }
                | commands::Command::StopTask { .. }
                | commands::Command::ResumeTask { .. }
                | commands::Command::DecideArtifact { .. }
        );
        let result = match self
            .store
            .write(crate::storage::Mutation::Command(Box::new(e)))?
        {
            crate::storage::MutationResult::ReplayedCommand(result) => return Ok(result),
            crate::storage::MutationResult::Command(result) => result,
            _ => unreachable!(),
        };
        {
            if closing {
                runtime.drain();
            }
            if let Some((task, true)) = action {
                runtime.stop(&task);
            }
            if pump {
                runtime.pump(&self.store)?;
            }
        }
        Ok(result)
    }
    pub fn query(&self, q: Query) -> Result<QueryResult, AppError> {
        self.store.query_application(q)
    }
}
