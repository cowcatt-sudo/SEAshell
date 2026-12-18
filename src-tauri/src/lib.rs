// SEAshell desktop backend (internal crate name & `tshell://` event prefix kept as `tshell`)
mod commands;
mod db;
mod manager;

use db::Database;
use manager::AppState;
use tauri::Manager;

pub use tshell_core;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            std::env::var("RUST_LOG")
                .unwrap_or_else(|_| "tshell=info,tshell_core=info,russh=warn".into()),
        )
        .init();

    let database = Database::open_default().expect("failed to initialize SQLite database");
    let app_state = AppState::new(database);

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(app_state)
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                let state = window.state::<AppState>();
                tauri::async_runtime::block_on(state.disconnect_all());
            }
        })
        .invoke_handler(tauri::generate_handler![
            // Core 8 SSH commands
            commands::connect,
            commands::disconnect,
            commands::shell_open,
            commands::shell_write,
            commands::shell_resize,
            commands::shell_close,
            commands::exec,
            commands::ping,
            // M2 monitor commands
            commands::monitor_static,
            commands::monitor_sample,
            // SFTP 11 commands + download dir helper
            commands::default_download_dir,
            commands::sftp_list,
            commands::sftp_stat,
            commands::sftp_mkdir,
            commands::sftp_rename,
            commands::sftp_remove,
            commands::sftp_chmod,
            commands::sftp_read,
            commands::sftp_write,
            commands::sftp_download,
            commands::sftp_upload,
            commands::transfer_cancel,
            // M1 Teleport, nodes, groups & settings
            commands::teleport_status,
            commands::teleport_login,
            commands::nodes_list,
            commands::nodes_toggle_star,
            commands::nodes_set_group,
            commands::nodes_set_last_login,
            commands::groups_create,
            commands::groups_delete,
            commands::settings_get,
            commands::settings_save,
            // M3 quick commands
            commands::cmds_list,
            commands::cmd_category_upsert,
            commands::cmd_category_delete,
            commands::cmd_category_reorder,
            commands::cmd_item_upsert,
            commands::cmd_item_delete,
            commands::cmd_item_reorder,
            commands::cmds_export,
            commands::cmds_import,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tshell tauri application");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            let state = app_handle.state::<AppState>();
            tauri::async_runtime::block_on(state.disconnect_all());
        }
    });
}
