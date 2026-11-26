use super::events::Events;
use crate::{
    application::{commands::*, queries::*},
    domain::types::AppError,
};

use tauri::{State, WebviewWindow, ipc::Channel};

pub(super) fn main_window(window: &WebviewWindow) -> Result<(), AppError> {
    window_access(window.label())
}
fn window_access(label: &str) -> Result<(), AppError> {
    if label == "main" {
        Ok(())
    } else {
        Err(AppError::new(
            "forbidden",
            "window",
            "Недоступно для этого окна",
        ))
    }
}
fn unavailable() -> AppError {
    AppError::new("storage_closed", "storage", "Ошибка фоновой операции")
}

#[tauri::command]
pub async fn workspace_query(
    window: WebviewWindow,
    state: State<'_, super::DesktopState>,
    query: Query,
) -> Result<QueryResult, AppError> {
    main_window(&window)?;
    let app = state.current();
    tauri::async_runtime::spawn_blocking(move || app.query(query))
        .await
        .map_err(|_| unavailable())?
}
#[tauri::command]
pub async fn workspace_dispatch(
    window: WebviewWindow,
    state: State<'_, super::DesktopState>,
    events: State<'_, Events>,
    envelope: CommandEnvelope,
) -> Result<CommandResult, AppError> {
    main_window(&window)?;
    let app = state.current();
    let generation = app.store.generation().to_string();
    let result = tauri::async_runtime::spawn_blocking(move || app.dispatch(envelope))
        .await
        .map_err(|_| unavailable())??;
    events.notify(EventCursor {
        generation,
        sequence: result.sequence,
    });
    Ok(result)
}
#[tauri::command]
pub async fn subscribe(
    window: WebviewWindow,
    state: State<'_, super::DesktopState>,
    events: State<'_, Events>,
    after: Option<EventCursor>,
    channel: Channel<EventCursor>,
) -> Result<QueryResult, AppError> {
    main_window(&window)?;
    events.arm(channel);
    workspace_query(
        window,
        state,
        after.map_or(Query::Snapshot, |after| Query::Events { after }),
    )
    .await
}

#[tauri::command]
pub async fn select_attachment(
    window: WebviewWindow,
    state: State<'_, super::DesktopState>,
) -> Result<Option<String>, AppError> {
    use gtk::prelude::*;
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
    main_window(&window)?;
    let app = state.current();
    let main = window.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    window
        .run_on_main_thread(move || {
            let result = main.gtk_window().map(|parent| {
                let picker = gtk::FileChooserNative::new(
                    Some("Выбрать вложение"),
                    Some(&parent),
                    gtk::FileChooserAction::Open,
                    Some("Выбрать"),
                    Some("Отмена"),
                );
                if picker.run() == gtk::ResponseType::Accept {
                    picker.filename()
                } else {
                    None
                }
            });
            let _ = tx.send(result.map_err(|_| unavailable()));
        })
        .map_err(|_| unavailable())?;
    let Some(path) = rx.await.map_err(|_| unavailable())?? else {
        return Ok(None);
    };
    tauri::async_runtime::spawn_blocking(move || {
        let file_error = || {
            AppError::new(
                "invalid_file",
                "attachment",
                "Выберите обычный доступный файл",
            )
        };
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| file_error())?;
        if !file.metadata().map_err(|_| file_error())?.is_file() {
            return Err(file_error());
        }
        let object = app.store.objects().put(&mut file)?;
        let crate::storage::MutationResult::SelectedFile(handle) = app
            .store
            .write(crate::storage::Mutation::SelectFile(object))?
        else {
            unreachable!()
        };
        Ok(Some(handle))
    })
    .await
    .map_err(|_| unavailable())?
}

#[tauri::command]
pub async fn read_artifact(
    window: WebviewWindow,
    state: State<'_, super::DesktopState>,
    digest: String,
    offset: u64,
    length: usize,
) -> Result<Vec<u8>, AppError> {
    use std::io::{Read, Seek, SeekFrom};
    main_window(&window)?;
    if length > 65536 {
        return Err(AppError::new("invalid", "length", "Максимум 65536 байт"));
    }
    let app = state.current();
    tauri::async_runtime::spawn_blocking(move || {
        let QueryResult::ReferencedObject(r) = app.query(Query::ReferencedObject { digest })?
        else {
            unreachable!()
        };
        if offset > r.size_bytes {
            return Err(AppError::new("invalid", "offset", "За пределами объекта"));
        }
        let mut file = app.store.objects().read(&r)?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| unavailable())?;
        let mut bytes = Vec::new();
        file.take(length as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| unavailable())?;
        Ok(bytes)
    })
    .await
    .map_err(|_| unavailable())?
}

#[cfg(test)]
mod tests {
    #[test]
    fn ipc_is_scoped_to_main_window() {
        assert!(super::window_access("main").is_ok());
        assert_eq!(super::window_access("popup").unwrap_err().code, "forbidden");
    }
}

/// A local version check, scoped to a saved profile. No model request or project access.
#[tauri::command]
pub async fn probe_connection(
    window: WebviewWindow,
    state: State<'_, super::DesktopState>,
    id: String,
) -> Result<serde_json::Value, AppError> {
    use crate::execution::{
        adapter::Adapter,
        adapters::codex::{Codex, VERSION},
    };
    main_window(&window)?;
    let app = state.current();
    tauri::async_runtime::spawn_blocking(move||{
        let QueryResult::Catalog(catalog)=app.query(Query::Catalog)? else {return Err(unavailable());};
        let profile=catalog.connections.iter().find(|p|p.id==id).ok_or_else(||AppError::new("not_found","connection","Профиль не найден"))?;
        let (caps,version)=if profile.command.as_deref()==Some("kimi"){(crate::execution::adapters::kimi::Kimi.probe(profile),crate::execution::adapters::kimi::VERSION)}else{(Codex.probe(profile),VERSION)};
        if caps.fresh_session {
            app.store.write(crate::storage::Mutation::VerifyProfile{id:id.clone(),profile:serde_json::to_value(profile).map_err(|_|unavailable())?})?;
        }
        Ok(serde_json::json!({"cliVersion":caps.fresh_session.then_some(version),"modelVerified":false,"capabilities":caps}))
    }).await.map_err(|_|unavailable())?
}
