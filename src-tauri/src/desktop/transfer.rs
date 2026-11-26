use super::commands::main_window;
use crate::{
    application::Application,
    domain::types::AppError,
    transfer::export::{prepare_export, write_export},
};
use gtk::prelude::*;
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::{Manager, State, WebviewWindow, ipc::Channel};

#[derive(Default)]
pub struct Transfers {
    active: Mutex<Weak<AtomicBool>>,
    preview: Mutex<Option<crate::transfer::import::ImportPreview>>,
}
impl Transfers {
    fn begin(&self) -> Result<Arc<AtomicBool>, AppError> {
        let mut active = self.active.lock().unwrap();
        if active.upgrade().is_some() {
            return Err(AppError::new("busy", "transfer", "Уже выполняется перенос"));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *active = Arc::downgrade(&cancel);
        Ok(cancel)
    }
}
fn unavailable() -> AppError {
    AppError::new("transfer_io", "transfer", "Операция переноса недоступна")
}
pub(super) async fn picker(
    window: &WebviewWindow,
    save: bool,
) -> Result<Option<PathBuf>, AppError> {
    let main = window.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    window
        .run_on_main_thread(move || {
            let result = main
                .gtk_window()
                .map(|parent| {
                    let (title, action, button) = if save {
                        (
                            "Экспорт рабочего пространства",
                            gtk::FileChooserAction::Save,
                            "Сохранить",
                        )
                    } else {
                        (
                            "Импорт рабочего пространства",
                            gtk::FileChooserAction::Open,
                            "Открыть",
                        )
                    };
                    let chooser = gtk::FileChooserDialog::with_buttons(
                        Some(title),
                        Some(&parent),
                        action,
                        &[
                            ("Отмена", gtk::ResponseType::Cancel),
                            (button, gtk::ResponseType::Accept),
                        ],
                    );
                    if !save
                        && let Some(dir) =
                            gtk::glib::user_special_dir(gtk::glib::UserDirectory::Documents)
                        && dir.is_dir()
                    {
                        chooser.set_current_folder(dir);
                    }
                    if save {
                        chooser.set_current_name("orkestrator.zip");
                    }
                    let path = if chooser.run() == gtk::ResponseType::Accept {
                        chooser.filename()
                    } else {
                        None
                    };
                    chooser.close();
                    path
                })
                .map_err(|_| unavailable());
            let _ = tx.send(result);
        })
        .map_err(|_| unavailable())?;
    rx.await.map_err(|_| unavailable())?
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSummary {
    tasks: i64,
    objects: i64,
    external_projects: Vec<String>,
    required_cli: Vec<String>,
}
#[tauri::command]
pub async fn export_workspace(
    window: WebviewWindow,
    app: State<'_, super::DesktopState>,
    transfers: State<'_, Transfers>,
    progress: Channel<String>,
) -> Result<Option<ExportSummary>, AppError> {
    main_window(&window)?;
    let cancel = transfers.begin()?;
    let store = app.current().store.clone();
    let Some(path) = picker(&window, true).await? else {
        return Ok(None);
    };
    tauri::async_runtime::spawn_blocking(move || {
        let snap = prepare_export(&store)?;
        let mut last = Instant::now();
        let m = write_export(&snap, &path, &cancel, |n| {
            if last.elapsed() >= Duration::from_millis(150) {
                let _ = progress.send(n.to_string());
                last = Instant::now();
            }
        })?;
        Ok(Some(ExportSummary {
            tasks: m.counts["tasks"],
            objects: m.counts["objects"],
            external_projects: m.external_projects,
            required_cli: m.required_cli,
        }))
    })
    .await
    .map_err(|_| unavailable())?
}
#[tauri::command]
pub fn cancel_transfer(
    window: WebviewWindow,
    transfers: State<'_, Transfers>,
) -> Result<(), AppError> {
    main_window(&window)?;
    if let Some(c) = transfers.active.lock().unwrap().upgrade() {
        c.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSummary {
    digest: String,
    tasks: i64,
    objects: i64,
    projects: Vec<crate::transfer::import::ProjectPath>,
    required_cli: Vec<String>,
}
#[tauri::command]
pub async fn prepare_archive_import(
    window: WebviewWindow,
    app: State<'_, super::DesktopState>,
    transfers: State<'_, Transfers>,
) -> Result<Option<PreviewSummary>, AppError> {
    use crate::transfer::import::{ImportLimits, prepare_import};
    main_window(&window)?;
    let cancel = transfers.begin()?;
    transfers.preview.lock().unwrap().take();
    let store = app.current().store.clone();
    let Some(path) = picker(&window, false).await? else {
        return Ok(None);
    };
    let worker_cancel = cancel.clone();
    let (preview, summary) = tauri::async_runtime::spawn_blocking(move || {
        let p = prepare_import(&store, &path, &ImportLimits::default(), &worker_cancel)?;
        let s = PreviewSummary {
            digest: p.digest().into(),
            tasks: p.manifest().counts["tasks"],
            objects: p.manifest().counts["objects"],
            projects: p.projects()?,
            required_cli: p.manifest().required_cli.clone(),
        };
        Ok::<_, AppError>((p, s))
    })
    .await
    .map_err(|_| unavailable())??;
    *transfers.preview.lock().unwrap() = Some(preview);
    Ok(Some(summary))
}
#[tauri::command]
pub async fn discard_archive_import(
    window: WebviewWindow,
    transfers: State<'_, Transfers>,
) -> Result<(), AppError> {
    main_window(&window)?;
    let active = transfers.begin()?;
    let preview = transfers.preview.lock().unwrap().take();
    tauri::async_runtime::spawn_blocking(move || {
        drop(preview);
        drop(active);
    })
    .await
    .map_err(|_| unavailable())
}
#[tauri::command]
pub async fn confirm_archive_import(
    window: WebviewWindow,
    app: State<'_, super::DesktopState>,
    transfers: State<'_, Transfers>,
    events: State<'_, super::events::Events>,
    digest: String,
    accepted: bool,
    mapping: crate::transfer::import::PathMapping,
) -> Result<crate::transfer::import::ImportReport, AppError> {
    use crate::transfer::import::{ConfirmedReplacement, apply_import};
    main_window(&window)?;
    let confirmed = ConfirmedReplacement::confirm(&digest, accepted)?;
    let cancel = transfers.begin()?;
    let preview = transfers
        .preview
        .lock()
        .unwrap()
        .take_if(|preview| preview.digest() == digest)
        .ok_or_else(|| AppError::new("stale_preview", "transfer", "Откройте архив для проверки"))?;
    let old = app.current();
    let handle = window.app_handle().clone();
    let events = events.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let root = old.store.root().to_owned();
        let report = apply_import(&old.store, preview, &mapping, confirmed, &cancel)?;
        let new = Application::new(crate::storage::Store::open(&root)?);

        let rolled_back = new.store.generation() != report.generation;
        *handle.state::<super::DesktopState>().0.lock().unwrap() =
            super::DesktopState::attach(new, &events);
        if rolled_back {
            return Err(AppError::new(
                "activation_rollback",
                "transfer",
                "Восстановлено предыдущее пространство",
            ));
        }
        Ok(report)
    })
    .await
    .map_err(|_| unavailable())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_slot_is_released_after_the_last_worker_or_caller_exits() {
        let transfers = Transfers::default();
        let caller = transfers.begin().unwrap();
        let worker = caller.clone();
        drop(caller);
        assert_eq!(transfers.begin().unwrap_err().code, "busy");
        drop(worker);
        let next = transfers.begin().unwrap();
        assert!(!next.load(Ordering::Relaxed));
    }
}
