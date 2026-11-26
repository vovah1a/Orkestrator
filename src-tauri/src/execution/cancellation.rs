use super::protocol::error;
use crate::domain::types::AppError;
use tokio::sync::watch;

/// The same stop request wakes async execution and interrupts blocking tree scans.
#[derive(Clone, Debug)]
pub(crate) struct StopToken(watch::Sender<bool>);

impl Default for StopToken {
    fn default() -> Self {
        Self(watch::channel(false).0)
    }
}

impl StopToken {
    pub(crate) fn cancel(&self) {
        self.0.send_replace(true);
    }

    pub(crate) fn check(&self) -> Result<(), AppError> {
        if *self.0.borrow() {
            return Err(error("cancelled", "Задача остановлена"));
        }
        Ok(())
    }

    pub(crate) async fn cancelled(&self) {
        // A new subscriber must also observe a stop sent during blocking work.
        let _ = self.0.subscribe().wait_for(|stopped| *stopped).await;
    }
}
