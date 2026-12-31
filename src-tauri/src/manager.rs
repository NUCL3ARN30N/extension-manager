//! The managed extensions, the settings, and everything that changes them.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::app_update;
use crate::error::{Error, Result, err};
use crate::github::{self, Browser};
use crate::package::{Package, copy_dir, remove_dir};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub storage: PathBuf,
    pub chromium: bool,
    pub firefox: bool,
    /// Hours between automatic checks, 0 for never.
    pub interval: u64,
    /// Install updates as soon as a check finds them.
    pub auto_install: bool,
    /// Start when the user signs in, hidden in the tray if `background` is on.
    pub autostart: bool,
    /// Stay in the tray when the window is closed.
    pub background: bool,
    /// Hide in the tray when the window is minimized. Windows only.
    pub minimize_to_tray: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            storage: PathBuf::new(),
            chromium: true,
            firefox: true,
            interval: 24,
            auto_install: false,
            autostart: false,
            background: false,
            minimize_to_tray: false,
        }
    }
}

impl Settings {
    pub fn needs_tray(&self) -> bool {
        self.background || self.minimize_to_tray
    }

    fn browsers(&self) -> Vec<Browser> {
        let enabled = [(self.chromium, Browser::Chromium), (self.firefox, Browser::Firefox)];
        enabled.into_iter().filter_map(|(on, browser)| on.then_some(browser)).collect()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Extension {
    /// "owner/name" on GitHub
    pub repo: String,
    pub name: String,
    pub description: String,
    pub icon: Option<String>,
    pub packages: BTreeMap<Browser, Installed>,
    /// Newer versions found by the last check
    pub updates: BTreeMap<Browser, String>,
    /// Downloads that turned out not to work in a browser, by fingerprint
    unsupported: BTreeMap<Browser, String>,
    #[serde(skip_deserializing)]
    pub error: Option<Error>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Installed {
    /// Fingerprint of the release file this came from
    asset: String,
    pub version: String,
    pub signed: bool,
    /// The user has added it to the browser
    pub set_up: bool,
    /// Updated on disk, but the browser still runs the previous version
    pub pending: bool,
    /// Filled in for the window
    #[serde(skip_deserializing)]
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Data {
    pub settings: Settings,
    pub extensions: Vec<Extension>,
    /// Unix time in seconds
    pub last_check: u64,
    /// Newer version of the app itself, found by the last check
    pub app_update: Option<String>,
}

pub struct Manager {
    file: PathBuf,
    data: Mutex<Data>,
    /// Held while downloading or touching the storage folder, so that these never overlap
    work: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn repo_dir(storage: &Path, repo: &str) -> PathBuf {
    repo.split('/').fold(storage.to_owned(), |path, part| path.join(part))
}

fn package_path(storage: &Path, repo: &str, browser: Browser) -> PathBuf {
    let dir = repo_dir(storage, repo);
    match browser {
        Browser::Chromium => dir.join("chromium"),
        Browser::Firefox => {
            let name = repo.rsplit('/').next().unwrap_or(repo);
            dir.join("firefox").join(format!("{name}.xpi"))
        }
    }
}

/// Deletes only what the manager created, and the parent folders if nothing else is in them.
fn remove_files(storage: &Path, repo: &str) -> Result<()> {
    let dir = repo_dir(storage, repo);
    for name in ["chromium", "chromium.new", "chromium.old", "firefox"] {
        remove_dir(&dir.join(name)).map_err(|e| err("inUse", e.detail))?;
    }
    if fs::remove_dir(&dir).is_ok() && let Some(owner) = dir.parent() {
        let _ = fs::remove_dir(owner);
    }
    Ok(())
}

impl Manager {
    pub fn load(file: PathBuf, default_storage: PathBuf) -> Self {
        let mut data = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                eprintln!("{}: {e}", file.display());
                let _ = fs::rename(&file, file.with_extension("broken.json"));
                Data::default()
            }),
            Err(_) => Data::default(),
        };
        if data.settings.storage.as_os_str().is_empty() {
            data.settings.storage = default_storage;
        }
        Self { file, data: Mutex::new(data), work: Mutex::new(()) }
    }

    /// A copy of the current state with the package paths filled in.
    pub fn data(&self) -> Data {
        let mut data = lock(&self.data).clone();
        // Outdated once the update is installed
        data.app_update.take_if(|version| !app_update::is_newer(version));
        for extension in &mut data.extensions {
            for (browser, package) in &mut extension.packages {
                package.path = package_path(&data.settings.storage, &extension.repo, *browser);
            }
        }
        data
    }

    fn change<T>(&self, f: impl FnOnce(&mut Data) -> T) -> Result<T> {
        let mut data = lock(&self.data);
        let result = f(&mut data);
        let json = serde_json::to_vec_pretty(&*data).map_err(|e| err("io", e))?;
        if let Some(dir) = self.file.parent() {
            fs::create_dir_all(dir)?;
        }
        let staging = self.file.with_extension("tmp");
        fs::write(&staging, json)?;
        fs::rename(staging, &self.file)?;
        Ok(result)
    }

    fn store(&self, extension: Extension) -> Result<()> {
        self.change(|data| {
            if let Some(slot) = data.extensions.iter_mut().find(|e| e.repo == extension.repo) {
                *slot = extension;
            }
        })
    }

    pub fn set_app_update(&self, version: Option<String>) -> Result<()> {
        if lock(&self.data).app_update == version {
            return Ok(());
        }
        self.change(|data| data.app_update = version)
    }

    /// Waits for running work and blocks new work until the result is dropped.
    pub fn pause(&self) -> MutexGuard<'_, ()> {
        lock(&self.work)
    }

    pub fn package_path(&self, repo: &str, browser: Browser) -> Result<PathBuf> {
        let extension = self.extension(repo)?;
        Ok(package_path(&self.data().settings.storage, &extension.repo, browser))
    }

    fn extension(&self, repo: &str) -> Result<Extension> {
        lock(&self.data)
            .extensions
            .iter()
            .find(|e| e.repo == repo)
            .cloned()
            .ok_or_else(|| err("notFound", repo))
    }

    pub fn add(&self, input: &str) -> Result<()> {
        let repo = github::parse_repo(input)?;
        let _work = lock(&self.work);
        let Data { settings, extensions, .. } = self.data();
        if extensions.iter().any(|e| e.repo.eq_ignore_ascii_case(&repo)) {
            return Err(err("duplicate", repo));
        }
        let name = repo.rsplit('/').next().unwrap_or(&repo).to_owned();
        let mut extension = Extension { repo: repo.clone(), name, ..Default::default() };
        let result = refresh(&mut extension, &settings, true);
        if result.is_err() {
            let _ = remove_files(&settings.storage, &repo);
            return result;
        }
        self.change(|data| {
            data.extensions.push(extension);
            data.extensions.sort_by_key(|e| e.name.to_lowercase());
        })
    }

    /// Looks for a new release and, with `install`, installs it.
    pub fn refresh(&self, repo: &str, install: bool) -> Result<()> {
        let _work = lock(&self.work);
        // Read after taking the lock: it may have been moved or removed in the meantime
        let mut extension = self.extension(repo)?;
        let settings = self.data().settings;
        let result = refresh(&mut extension, &settings, install);
        extension.error = result.as_ref().err().cloned();
        self.store(extension)?;
        result
    }

    pub fn check_all(&self, install: bool) -> Result<()> {
        let repos: Vec<String> = self.data().extensions.into_iter().map(|e| e.repo).collect();
        let mut reached = repos.is_empty();
        for repo in repos {
            reached |= self.refresh(&repo, install).is_ok();
        }
        if reached { self.change(|data| data.last_check = now()) } else { Ok(()) }
    }

    pub fn remove(&self, repo: &str) -> Result<()> {
        let _work = lock(&self.work);
        self.extension(repo)?;
        remove_files(&self.data().settings.storage, repo)?;
        self.change(|data| data.extensions.retain(|e| e.repo != repo))
    }

    /// The user has added or reloaded the extension in the browser.
    pub fn mark_set_up(&self, repo: &str, browser: Browser) -> Result<()> {
        let _work = lock(&self.work);
        self.change(|data| {
            let extension = data.extensions.iter_mut().find(|e| e.repo == repo);
            if let Some(package) = extension.and_then(|e| e.packages.get_mut(&browser)) {
                package.set_up = true;
                package.pending = false;
            }
        })
    }

    /// Changes everything except the storage folder, which needs `move_storage`.
    pub fn change_settings(&self, settings: Settings) -> Result<()> {
        self.change(|data| {
            let storage = std::mem::take(&mut data.settings.storage);
            data.settings = Settings { storage, ..settings };
        })
    }

    /// Moves all extensions to another folder. Nothing changes if one of them cannot be copied.
    pub fn move_storage(&self, target: &Path) -> Result<()> {
        let _work = lock(&self.work);
        let Data { settings: Settings { storage, .. }, extensions, .. } = self.data();
        fs::create_dir_all(target)?;
        if storage.exists() && fs::canonicalize(&storage)? == fs::canonicalize(target)? {
            return Ok(());
        }
        let repos: Vec<&str> = extensions.iter().map(|e| e.repo.as_str()).collect();
        for repo in &repos {
            if repo_dir(target, repo).exists() || target.starts_with(repo_dir(&storage, repo)) {
                return Err(err("conflict", repo_dir(target, repo).display()));
            }
        }
        let copied = repos.iter().try_for_each(|repo| {
            let from = repo_dir(&storage, repo);
            if from.exists() { copy_dir(&from, &repo_dir(target, repo)) } else { Ok(()) }
        });
        let saved = copied.and_then(|()| {
            self.change(|data| {
                data.settings.storage = target.to_owned();
                for package in data.extensions.iter_mut().flat_map(|e| e.packages.values_mut()) {
                    // The browser still points at the old folder
                    package.set_up = false;
                    package.pending = false;
                }
            })
        });
        let obsolete = if saved.is_ok() { &storage } else { target };
        for repo in repos {
            let _ = remove_files(obsolete, repo);
        }
        saved
    }
}

fn refresh(extension: &mut Extension, settings: &Settings, install: bool) -> Result<()> {
    let release = github::latest_release(&extension.repo)?;
    extension.updates.clear();
    let mut downloaded: Option<(u64, Vec<u8>)> = None;
    let mut not_an_extension = None;

    for browser in settings.browsers() {
        // Can be missing for a moment while a release is being replaced
        let Some(asset) = release.asset_for(browser) else { continue };
        let fingerprint = asset.fingerprint();
        let path = package_path(&settings.storage, &extension.repo, browser);
        let current = extension.packages.get(&browser);
        if extension.unsupported.get(&browser) == Some(&fingerprint)
            || current.is_some_and(|p| p.asset == fingerprint && path.exists())
        {
            continue;
        }
        extension.updates.insert(browser, release.version());
        if !install {
            continue;
        }

        if downloaded.as_ref().is_none_or(|(id, _)| *id != asset.id) {
            downloaded = Some((asset.id, github::download(asset)?));
        }
        let Some((_, bytes)) = &downloaded else { continue };
        let mut package = match Package::open(bytes) {
            // Such as real source code. The other browser may still have a proper download.
            Err(e) if e.code == "noManifest" => {
                extension.unsupported.insert(browser, fingerprint);
                extension.updates.remove(&browser);
                not_an_extension = Some(e);
                continue;
            }
            package => package?,
        };
        if browser == Browser::Firefox && !package.runs_in_firefox() {
            extension.unsupported.insert(browser, fingerprint);
            extension.updates.remove(&browser);
            continue;
        }
        match browser {
            Browser::Chromium => package.unpack(&path)?,
            Browser::Firefox => package.save(&path)?,
        }
        if let Some(name) = package.name() {
            extension.name = name;
        }
        if let Some(description) = package.description() {
            extension.description = description;
        }
        extension.icon = package.icon().or(extension.icon.take());
        let set_up = extension.packages.get(&browser).is_some_and(|p| p.set_up);
        extension.packages.insert(
            browser,
            Installed {
                asset: fingerprint,
                version: package.version(),
                signed: package.is_signed(),
                set_up,
                pending: set_up,
                path: PathBuf::new(),
            },
        );
        extension.updates.remove(&browser);
    }
    if !extension.packages.is_empty() || !extension.updates.is_empty() {
        return Ok(());
    }
    // Say why there is nothing to install
    if let Some(e) = not_an_extension {
        return Err(e);
    }
    let enabled = settings.browsers();
    let off = [(Browser::Chromium, "Chromium"), (Browser::Firefox, "Firefox")]
        .into_iter()
        .find(|(browser, _)| !enabled.contains(browser) && release.asset_for(*browser).is_some());
    Err(match off {
        Some((_, name)) => err("turnedOff", name),
        None => err("noPackage", ""),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::tests::temp;

    fn manager(dir: &Path) -> Manager {
        let manager = Manager::load(dir.join("config/config.json"), dir.join("a"));
        let installed = Installed { version: "1".into(), set_up: true, ..Default::default() };
        let packages = BTreeMap::from([(Browser::Chromium, installed.clone()), (Browser::Firefox, installed)]);
        let extension = Extension { repo: "o/ext".into(), packages, ..Default::default() };
        manager.change(|data| data.extensions.push(extension)).unwrap();
        for (path, content) in [("chromium/js/a.js", "a"), ("firefox/ext.xpi", "x")] {
            let path = dir.join("a/o/ext").join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        manager
    }

    #[test]
    fn moves_storage() {
        let dir = temp("move");
        let manager = manager(&dir);
        manager.move_storage(&dir.join("b")).unwrap();
        assert!(dir.join("b/o/ext/chromium/js/a.js").exists());
        assert!(dir.join("b/o/ext/firefox/ext.xpi").exists());
        assert!(!dir.join("a/o").exists());

        // Survives a restart
        let data = Manager::load(dir.join("config/config.json"), dir.join("unused")).data();
        assert_eq!(data.settings.storage, dir.join("b"));
        let package = &data.extensions[0].packages[&Browser::Firefox];
        assert!(!package.set_up);
        assert_eq!(package.path, dir.join("b/o/ext/firefox/ext.xpi"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_to_move_over_other_files() {
        let dir = temp("conflict");
        let manager = manager(&dir);
        fs::create_dir_all(dir.join("b/o/ext")).unwrap();
        fs::write(dir.join("b/o/ext/mine.txt"), "").unwrap();
        assert_eq!(manager.move_storage(&dir.join("b")).unwrap_err().code, "conflict");
        assert_eq!(manager.move_storage(&dir.join("a/o/ext/chromium")).unwrap_err().code, "conflict");
        assert!(dir.join("a/o/ext/chromium/js/a.js").exists());
        assert!(dir.join("b/o/ext/mine.txt").exists());
        assert_eq!(manager.data().settings.storage, dir.join("a"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removes_only_its_own_files() {
        let dir = temp("remove");
        let manager = manager(&dir);
        fs::write(dir.join("a/o/other.txt"), "").unwrap();
        manager.remove("o/ext").unwrap();
        assert!(!dir.join("a/o/ext").exists());
        assert!(dir.join("a/o/other.txt").exists());
        assert!(manager.data().extensions.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    /// Its only download is called "ISDCAC-chrome-source.zip".
    /// Needs the network: cargo test -- --ignored
    #[test]
    #[ignore]
    fn installs_a_finished_extension_called_source() {
        let dir = temp("source");
        let manager = Manager::load(dir.join("config.json"), dir.join("store"));
        manager.add("https://github.com/OhMyGuus/I-Still-Dont-Care-About-Cookies").unwrap();
        let extension = manager.data().extensions.remove(0);
        assert_eq!(extension.packages.keys().collect::<Vec<_>>(), [&Browser::Chromium]);
        assert!(extension.packages[&Browser::Chromium].path.join("manifest.json").exists());
        println!("{} {}", extension.name, extension.packages[&Browser::Chromium].version);
        if std::env::var_os("KEEP").is_none() {
            fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Needs the network: cargo test -- --ignored
    #[test]
    #[ignore]
    fn installs_and_updates_from_github() {
        let dir = temp("github");
        let manager = Manager::load(dir.join("config.json"), dir.join("store"));
        let repo = "NUCL3ARN30N/openinstreamtube";
        manager.add(&format!("https://github.com/{repo}")).unwrap();
        assert_eq!(manager.add(repo).unwrap_err().code, "duplicate");
        let extension = manager.data().extensions.remove(0);
        assert_eq!(extension.name, "Open in Stream Tube");
        assert!(extension.icon.is_some());
        assert!(extension.packages[&Browser::Chromium].path.join("manifest.json").exists());
        assert!(extension.packages[&Browser::Firefox].path.exists());

        // Pretend an older build is installed
        manager.mark_set_up(repo, Browser::Chromium).unwrap();
        manager
            .change(|d| d.extensions[0].packages.get_mut(&Browser::Chromium).unwrap().asset = "old".into())
            .unwrap();
        manager.check_all(false).unwrap();
        let updates = manager.data().extensions.remove(0).updates;
        assert_eq!(updates.keys().collect::<Vec<_>>(), [&Browser::Chromium]);
        manager.refresh(repo, true).unwrap();
        let extension = manager.data().extensions.remove(0);
        assert!(extension.updates.is_empty());
        assert!(extension.packages[&Browser::Chromium].pending);
        assert!(!extension.packages[&Browser::Firefox].pending);

        manager.remove(repo).unwrap();
        assert_eq!(fs::read_dir(dir.join("store")).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
