//! The tray icon and the automatic checks.

use std::thread;
use std::time::{Duration, Instant};

use tauri::{
    AppHandle, Emitter, Manager as _,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_notification::NotificationExt;

use crate::app_update;
use crate::manager::{Data, Manager, now};

const RETRY: Duration = Duration::from_secs(15 * 60);

pub fn is_german() -> bool {
    sys_locale::get_locale().is_some_and(|locale| locale.to_lowercase().starts_with("de"))
}

fn text(english: &'static str, german: &'static str) -> &'static str {
    if is_german() { german } else { english }
}

pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn create_tray(app: &AppHandle, visible: bool) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", text("Open", "Öffnen"), true, None::<&str>)?;
    let check = text("Check for updates", "Nach Updates suchen");
    let check = MenuItem::with_id(app, "check", check, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", text("Quit", "Beenden"), true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &check, &separator, &quit])?;

    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("Extension Manager")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_window(app),
            "check" => {
                let app = app.clone();
                thread::spawn(move || check_and_notify(&app));
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?.set_visible(visible)
}

/// Updates the window when something changes in the browsers.
pub fn watch_browsers(app: AppHandle) {
    thread::spawn(move || {
        let manager = app.state::<Manager>();
        if let Err(e) = manager.refresh_helper() {
            eprintln!("helper: {e:?}");
        }
        let mut shown = None;
        loop {
            thread::sleep(Duration::from_secs(1));
            let visible = app.get_webview_window("main").is_some_and(|w| w.is_visible().unwrap_or(false));
            let mut data = manager.data();
            if !visible || data.helper.is_none() {
                continue;
            }
            let running = manager.add_browser_states(&mut data);
            let states: Vec<_> = data.extensions.into_iter().map(|e| (e.repo, e.browser)).collect();
            let current = Some((running, states));
            if current != shown {
                shown = current;
                let _ = app.emit("changed", ());
            }
        }
    });
}

/// Checks whenever the interval has passed, also when that happened while the app was closed.
pub fn start_checks(app: AppHandle) {
    thread::spawn(move || {
        let mut last_attempt: Option<Instant> = None;
        loop {
            let Data { settings, last_check, .. } = app.state::<Manager>().data();
            let due = settings.interval > 0
                && now().saturating_sub(last_check) >= settings.interval * 3600
                && last_attempt.is_none_or(|at| at.elapsed() >= RETRY);
            if due {
                last_attempt = Some(Instant::now());
                check_and_notify(&app);
            }
            thread::sleep(Duration::from_secs(60));
        }
    });
}

fn check_and_notify(app: &AppHandle) {
    let manager = app.state::<Manager>();
    let before = manager.data();
    if let Err(e) = manager.check_all(before.settings.auto_install) {
        eprintln!("check: {e:?}");
    }
    if let Err(e) = app_update::check(&manager) {
        eprintln!("app update: {e:?}");
    }
    let _ = app.emit("changed", ());

    let focused = app.get_webview_window("main").is_some_and(|w| w.is_focused().unwrap_or(false));
    if focused {
        return;
    }
    let after = manager.data();
    if after.app_update.is_some() && after.app_update != before.app_update {
        let body = text("A new version is available.", "Eine neue Version ist verfügbar.");
        let _ = app.notification().builder().title("Extension Manager").body(body).show();
    }
    for extension in &after.extensions {
        let old = before.extensions.iter().find(|e| e.repo == extension.repo);
        let has_new_update = !extension.updates.is_empty()
            && old.is_none_or(|old| old.updates != extension.updates);
        let was_installed = extension.packages.iter().any(|(browser, package)| {
            let old = old.and_then(|e| e.packages.get(browser));
            package.pending && old.is_none_or(|old| !old.pending || old.version != package.version)
        });
        let body = if was_installed {
            text("Updated. Reload it in your browser.", "Aktualisiert. Lade sie im Browser neu.")
        } else if has_new_update {
            text("An update is available.", "Ein Update ist verfügbar.")
        } else {
            continue;
        };
        let _ = app.notification().builder().title(&extension.name).body(body).show();
    }
}
