use crate::application::queries::EventCursor;
use std::sync::Mutex;
use tauri::ipc::Channel;

/// At most one outstanding wake-up per main window. Durable payloads are
/// paged from SQLite. A reconnect replaces any previous one-shot channel.
#[derive(Clone, Default)]
pub struct Events(std::sync::Arc<Mutex<Option<Channel<EventCursor>>>>);
impl Events {
    pub fn arm(&self, channel: Channel<EventCursor>) {
        *self.0.lock().unwrap() = Some(channel);
    }
    pub fn notify(&self, cursor: EventCursor) {
        let channel = self.0.lock().unwrap().take();
        if let Some(ch) = channel {
            let _ = ch.send(cursor);
        }
    }
}
