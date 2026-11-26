pub mod commands;
pub mod events;
pub mod transfer;

use crate::application::Application;
use std::sync::{Arc, Mutex};
pub struct DesktopState(pub Mutex<Arc<Application>>);
impl DesktopState {
    pub fn current(&self) -> Arc<Application> {
        self.0.lock().unwrap().clone()
    }
    pub fn attach(app: Application, events: &events::Events) -> Arc<Application> {
        let generation = app.store.generation().to_string();
        let events = events.clone();
        app.notify_execution_events(Arc::new(move |sequence| {
            events.notify(crate::application::queries::EventCursor {
                generation: generation.clone(),
                sequence,
            })
        }));
        Arc::new(app)
    }
}
