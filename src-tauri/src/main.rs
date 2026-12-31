#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_update;
mod background;
mod builder;
mod commands;
mod crx;
mod error;
mod github;
mod manager;
mod package;
mod sideload;
mod system;

use tauri::{Manager as _, WindowEvent};

use manager::Manager;
use sideload::Sideload;

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| background::show_window(app)))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            commands::state,
            commands::add,
            commands::check,
            commands::update,
            commands::set_source,
            commands::versions,
            commands::folders,
            commands::remove,
            commands::mark_set_up,
            commands::set_direct,
            commands::change_settings,
            commands::choose_storage,
            commands::open_storage,
            commands::reveal,
            commands::open_repo,
            commands::open_in_firefox,
            commands::check_app,
            commands::update_app,
        ])
        .setup(|app| {
            let config = app.path().app_config_dir()?.join("config.json");
            let storage = app.path().home_dir()?.join("Browser Extensions");
            let direct = config.with_file_name("direct");
            let mut manager = Manager::load(config, storage);
            if !system::direct_browsers().is_empty() {
                manager = manager.with_sideload(Sideload::new(direct, sideload::REGISTRY));
            }
            if let Err(e) = system::repair_autostart() {
                eprintln!("autostart: {e}");
            }
            // The entry can also be changed outside the app
            let mut settings = manager.data().settings;
            let in_background = settings.background;
            let needs_tray = settings.needs_tray();
            let autostart = system::autostart();
            if settings.autostart != autostart {
                settings.autostart = autostart;
                let _ = manager.change_settings(settings);
            }
            app.manage(manager);

            background::create_tray(app.handle(), needs_tray)?;
            if !(in_background && std::env::args().any(|arg| arg == system::HIDDEN_FLAG)) {
                background::show_window(app.handle());
            }
            app_update::clean_up();
            background::start_checks(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            let settings = || window.state::<Manager>().data().settings;
            match event {
                WindowEvent::CloseRequested { api, .. } if settings().background => {
                    api.prevent_close();
                    let _ = window.hide();
                }
                // Minimizing arrives as a resize
                WindowEvent::Resized(_)
                    if cfg!(windows)
                        && window.is_minimized().unwrap_or(false)
                        && settings().minimize_to_tray =>
                {
                    let _ = window.hide();
                }
                _ => {}
            }
        })
        .run(tauri::generate_context!())
        .expect("could not start Extension Manager");
}
