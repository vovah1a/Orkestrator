fn main() {
    #[cfg(feature = "desktop")]
    {
        let manifest = tauri_build::AppManifest::new().commands(&[
            "workspace_query",
            "workspace_dispatch",
            "subscribe",
            "select_attachment",
            "read_artifact",
            "probe_connection",
            "export_workspace",
            "cancel_transfer",
            "prepare_archive_import",
            "confirm_archive_import",
            "discard_archive_import",
        ]);
        tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
            .expect("Tauri build");
    }
}
