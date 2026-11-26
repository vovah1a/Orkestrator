pub mod application;
#[cfg(feature = "desktop")]
mod desktop;
pub mod domain;
pub mod execution;
pub mod storage;
pub mod transfer;

#[cfg(feature = "desktop")]
pub fn run() {
    use desktop::{commands::*, transfer::*};
    use tauri::Manager;
    tauri::Builder::default()
        .setup(|app| {
            let root =
                storage::generations::data_root().map_err(|e| std::io::Error::other(e.message))?;
            let store =
                storage::Store::open(&root).map_err(|e| std::io::Error::other(e.message))?;
            let application = application::Application::new(store);
            let events = desktop::events::Events::default();
            let current = desktop::DesktopState::attach(application, &events);
            app.manage(desktop::DesktopState(std::sync::Mutex::new(current)));
            app.manage(events);
            app.manage(Transfers::default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            workspace_query,
            workspace_dispatch,
            subscribe,
            select_attachment,
            read_artifact,
            probe_connection,
            export_workspace,
            cancel_transfer,
            prepare_archive_import,
            confirm_archive_import,
            discard_archive_import
        ])
        .run(tauri::generate_context!())
        .expect("Ошибка запуска приложения");
}
