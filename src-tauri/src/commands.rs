//! What the window can ask for. Commands that change something return the new state.

use std::path::PathBuf;

use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::app_update;
use crate::background;
use crate::error::{Result, err};
use crate::github::{self, Browser, Source};
use crate::helper::Helper;
use crate::manager::{Data, Manager, Settings};
use crate::system::{self, InstalledBrowser};

#[derive(Serialize)]
pub struct View {
    #[serde(flatten)]
    data: Data,
    version: &'static str,
    language: &'static str,
    firefox_browsers: Vec<InstalledBrowser>,
    /// Browsers that extensions can be installed into directly
    direct_browsers: Vec<String>,
    /// Whether extensions can be turned on and off here
    can_switch: bool,
    /// Browser profiles that are connected with the helper
    connected: usize,
    helper_path: Option<PathBuf>,
}

fn view(manager: &Manager) -> Result<View> {
    let mut data = manager.data();
    let connected = manager.add_browser_states(&mut data);
    Ok(View {
        data,
        can_switch: manager.helper().is_some(),
        connected,
        helper_path: manager.helper().map(Helper::folder),
        version: app_update::VERSION,
        language: if background::is_german() { "de" } else { "en" },
        firefox_browsers: system::firefox_browsers(),
        direct_browsers: system::direct_browsers(),
    })
}

#[tauri::command(async)]
pub fn state(manager: State<Manager>) -> Result<View> {
    view(&manager)
}

#[tauri::command(async)]
pub fn add(manager: State<Manager>, input: String, source: Option<Source>) -> Result<View> {
    manager.add(&input, source)?;
    view(&manager)
}

/// Failures show up on the extension they belong to.
#[tauri::command(async)]
pub fn check(manager: State<Manager>) -> Result<View> {
    manager.check_all(false)?;
    if let Err(e) = app_update::check(&manager) {
        eprintln!("app update: {e:?}");
    }
    view(&manager)
}

#[tauri::command(async)]
pub fn update(manager: State<Manager>, repo: String) -> Result<View> {
    manager.refresh(&repo, true)?;
    view(&manager)
}

#[tauri::command(async)]
pub fn set_source(manager: State<Manager>, repo: String, source: Source) -> Result<View> {
    manager.set_source(&repo, source)?;
    view(&manager)
}

#[derive(Serialize)]
pub struct Version {
    tag: String,
    date: Option<String>,
    prerelease: bool,
}

/// Releases with a file for one of the browsers that are turned on.
#[tauri::command(async)]
pub fn versions(manager: State<Manager>, input: String) -> Result<Vec<Version>> {
    let (repo, _) = github::parse_repo(&input)?;
    let browsers = manager.data().settings.browsers();
    let releases = github::releases(&repo, 100)?;
    Ok(releases
        .into_iter()
        .filter(|release| browsers.iter().any(|browser| release.asset_for(*browser).is_some()))
        .map(|release| Version {
            tag: release.tag_name,
            date: release.published_at,
            prerelease: release.prerelease,
        })
        .collect())
}

#[derive(Serialize)]
pub struct Folders {
    branches: Vec<String>,
    folders: Vec<String>,
    build: Option<String>,
}

/// Suggestions for the folder of an extension.
#[tauri::command(async)]
pub fn folders(input: String, branch: String, path: String) -> Result<Folders> {
    let (repo, _) = github::parse_repo(&input)?;
    let files = github::files(&repo, branch.trim())?;
    Ok(Folders {
        branches: github::branches(&repo)?,
        folders: github::folders_with(&files, "manifest.json"),
        build: github::suggest_build(&files, path.trim().trim_matches('/')),
    })
}

#[tauri::command(async)]
pub fn remove(manager: State<Manager>, repo: String) -> Result<View> {
    manager.remove(&repo)?;
    view(&manager)
}

#[tauri::command(async)]
pub fn mark_set_up(manager: State<Manager>, repo: String, browser: Browser) -> Result<View> {
    manager.mark_set_up(&repo, browser)?;
    view(&manager)
}

#[tauri::command(async)]
pub fn set_direct(manager: State<Manager>, repo: String, on: bool) -> Result<View> {
    manager.set_direct(&repo, on)?;
    view(&manager)
}

#[tauri::command(async)]
pub fn set_helper(manager: State<Manager>, on: bool) -> Result<View> {
    manager.set_helper(on)?;
    view(&manager)
}

#[tauri::command(async)]
pub fn set_enabled(manager: State<Manager>, repo: String, on: bool) -> Result<View> {
    manager.set_enabled(&repo, on)?;
    view(&manager)
}

#[tauri::command(async)]
pub fn reveal_helper(app: AppHandle, manager: State<Manager>) -> Result<()> {
    let folder = manager.helper().map(Helper::folder).ok_or_else(|| err("helper", ""))?;
    app.opener().reveal_item_in_dir(folder).map_err(|e| err("io", e))
}

#[tauri::command(async)]
pub fn change_settings(app: AppHandle, manager: State<Manager>, settings: Settings) -> Result<View> {
    let current = manager.data().settings;
    if settings.autostart != current.autostart {
        system::set_autostart(settings.autostart)?;
    }
    if settings.needs_tray() != current.needs_tray() && let Some(tray) = app.tray_by_id("main") {
        tray.set_visible(settings.needs_tray()).map_err(|e| err("io", e))?;
    }
    manager.change_settings(settings)?;
    view(&manager)
}

#[tauri::command(async)]
pub fn choose_storage(app: AppHandle, manager: State<Manager>) -> Result<View> {
    let current = manager.data().settings.storage;
    if let Some(folder) = app.dialog().file().set_directory(current).blocking_pick_folder() {
        manager.move_storage(&folder.into_path().map_err(|e| err("io", e))?)?;
    }
    view(&manager)
}

#[tauri::command(async)]
pub fn open_storage(app: AppHandle, manager: State<Manager>) -> Result<()> {
    let storage = manager.data().settings.storage;
    std::fs::create_dir_all(&storage)?;
    app.opener().open_path(storage.to_string_lossy(), None::<&str>).map_err(|e| err("io", e))
}

/// Shows the folder or file in the file manager.
#[tauri::command(async)]
pub fn reveal(app: AppHandle, manager: State<Manager>, repo: String, browser: Browser) -> Result<()> {
    let path = manager.package_path(&repo, browser)?;
    app.opener().reveal_item_in_dir(path).map_err(|e| err("io", e))
}

#[tauri::command(async)]
pub fn open_repo(app: AppHandle, manager: State<Manager>, repo: String) -> Result<()> {
    manager.package_path(&repo, Browser::Chromium)?; // only repositories in the list
    app.opener()
        .open_url(format!("https://github.com/{repo}/releases"), None::<&str>)
        .map_err(|e| err("io", e))
}

#[tauri::command(async)]
pub fn check_app(manager: State<Manager>) -> Result<View> {
    app_update::check(&manager)?;
    view(&manager)
}

/// Quits the app if an installer was started.
#[tauri::command(async)]
pub fn update_app(app: AppHandle, manager: State<Manager>) -> Result<View> {
    app_update::install(&app)?;
    view(&manager)
}

/// Opens the add-on in Firefox, which then asks whether to install it.
#[tauri::command(async)]
pub fn open_in_firefox(manager: State<Manager>, repo: String, name: String) -> Result<()> {
    let path = manager.package_path(&repo, Browser::Firefox)?;
    let browser = system::firefox_browsers()
        .into_iter()
        .find(|b| b.name == name)
        .ok_or_else(|| err("io", &name))?;
    std::process::Command::new(browser.exe).arg(path).spawn()?;
    Ok(())
}
