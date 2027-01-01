//! The managed extensions, the settings, and everything that changes them.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::app_update;
use crate::builder;
use crate::error::{Error, Result, err};
use crate::crx;
use crate::github::{self, Browser, Release, Source};
use crate::helper::{Helper, InBrowser, Switch};
use crate::sideload::{Direct, Sideload};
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

    pub fn browsers(&self) -> Vec<Browser> {
        let enabled = [(self.chromium, Browser::Chromium), (self.firefox, Browser::Firefox)];
        enabled.into_iter().filter_map(|(on, browser)| on.then_some(browser)).collect()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Extension {
    /// "owner/name" on GitHub
    pub repo: String,
    pub source: Source,
    pub name: String,
    pub description: String,
    pub icon: Option<String>,
    pub packages: BTreeMap<Browser, Installed>,
    /// Set if the Chromium package is installed directly instead of being loaded by hand
    pub direct: Option<Direct>,
    /// Turned on or off in the app
    switched: Option<Switch>,
    /// What the browsers report, filled in for the window
    #[serde(skip_deserializing)]
    pub browser: Option<InBrowser>,
    /// Newer versions found by the last check
    pub updates: BTreeMap<Browser, String>,
    /// Downloads that turned out not to work in a browser, by fingerprint
    unsupported: BTreeMap<Browser, String>,
    /// Fingerprints of release files that are something else
    not_extensions: Vec<String>,
    #[serde(skip_deserializing)]
    pub error: Option<Error>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Installed {
    /// Fingerprint of the release file this came from
    asset: String,
    /// Name of that file
    file: String,
    /// When its release was published
    released: String,
    /// The commit, if it came from a folder of the repository
    pub commit: Option<String>,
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
    /// The extension that turns others on and off
    pub helper: Option<Direct>,
}

pub struct Manager {
    file: PathBuf,
    /// Only if a browser on this computer supports it
    sideload: Option<Sideload>,
    helper: Option<Helper>,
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

/// The ID of the extension in Chromium browsers.
fn browser_id(storage: &Path, extension: &Extension) -> Option<String> {
    extension.packages.get(&Browser::Chromium)?;
    match &extension.direct {
        Some(direct) => Some(direct.id.clone()),
        None => crx::unpacked_id(&package_path(storage, &extension.repo, Browser::Chromium)),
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
        Self { file, sideload: None, helper: None, data: Mutex::new(data), work: Mutex::new(()) }
    }

    /// Installs new extensions directly from now on.
    pub fn with_sideload(mut self, sideload: Sideload) -> Self {
        self.sideload = Some(sideload);
        self
    }

    pub fn with_helper(mut self, helper: Helper) -> Self {
        self.helper = Some(helper);
        self
    }

    pub fn helper(&self) -> Option<&Helper> {
        self.helper.as_ref()
    }

    /// Installs or removes the helper extension.
    pub fn set_helper(&self, on: bool) -> Result<()> {
        let _work = lock(&self.work);
        let Some(helper) = &self.helper else { return Err(err("helper", "")) };
        let previous = lock(&self.data).helper.clone();
        let installed = if on {
            Some(helper.install(previous.as_ref(), &std::env::current_exe()?)?)
        } else {
            if let Some(previous) = &previous {
                helper.remove(previous)?;
            }
            None
        };
        self.change(|data| {
            if installed.is_none() || previous.is_none() {
                // A new helper would follow old switches again
                data.extensions.iter_mut().for_each(|extension| extension.switched = None);
            }
            data.helper = installed;
        })
    }

    /// Updates the helper after an update of the app, or removes what is left of it.
    pub fn refresh_helper(&self) -> Result<()> {
        if lock(&self.data).helper.is_some() {
            return self.set_helper(true);
        }
        if let Some(helper) = &self.helper {
            helper.clean_up();
        }
        Ok(())
    }

    /// Turns an extension on or off in all browser profiles that have the helper.
    pub fn set_enabled(&self, repo: &str, on: bool) -> Result<()> {
        if lock(&self.data).helper.is_none() {
            return Err(err("helper", ""));
        }
        self.change(|data| {
            if let Some(extension) = data.extensions.iter_mut().find(|e| e.repo == repo) {
                let last = extension.switched.map_or(0, |switch| switch.revision);
                extension.switched = Some(Switch { on, revision: now().max(last + 1) });
            }
        })
    }

    /// Adds what the browsers report. Returns how many profiles are connected.
    pub fn add_browser_states(&self, data: &mut Data) -> usize {
        let (Some(helper), Some(_)) = (&self.helper, &data.helper) else { return 0 };
        let reports = helper.reports();
        for extension in &mut data.extensions {
            let id = browser_id(&data.settings.storage, extension);
            extension.browser = id.map(|id| reports.state(&id, extension.switched));
        }
        reports.running
    }

    /// Brings the version in the browsers up to date with the storage folder.
    fn update_direct(&self, extension: &mut Extension) -> Result<()> {
        let (Some(sideload), Some(direct)) = (&self.sideload, &extension.direct) else { return Ok(()) };
        let Some(package) = extension.packages.get_mut(&Browser::Chromium) else { return Ok(()) };
        if !sideload.is_current(direct, &package.asset) {
            let unpacked =
                package_path(&lock(&self.data).settings.storage, &extension.repo, Browser::Chromium);
            let previous = Some(direct).filter(|direct| !direct.id.is_empty());
            let updated = sideload.install(&unpacked, previous, &package.asset)?;
            if updated.id != direct.id {
                // The browser asks about a new extension
                package.set_up = false;
            }
            extension.direct = Some(updated);
        }
        package.pending = false;
        Ok(())
    }

    /// Switches between direct installation and loading by hand. Installs it as a new extension
    /// if it already was direct, because browsers do not bring back what the user removed there.
    pub fn set_direct(&self, repo: &str, on: bool) -> Result<()> {
        let _work = lock(&self.work);
        let Some(sideload) = &self.sideload else { return Err(err("direct", "")) };
        let mut extension = self.extension(repo)?;
        if let Some(direct) = extension.direct.take().filter(|direct| !direct.id.is_empty()) {
            sideload.remove(&direct)?;
        }
        if let Some(package) = extension.packages.get_mut(&Browser::Chromium) {
            package.set_up = false;
            package.pending = false;
        }
        // It gets another ID, and switches only count for the old one
        extension.switched = None;
        let mut result = Ok(());
        if on {
            extension.direct = Some(Direct::default());
            result = self.update_direct(&mut extension);
            if result.is_err() {
                extension.direct = None;
            }
        }
        self.store(extension)?;
        result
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
        if let (Some(helper), Some(_)) = (&self.helper, &data.helper) {
            let extensions: Vec<_> = data
                .extensions
                .iter()
                .filter_map(|e| Some((browser_id(&data.settings.storage, e)?, e.switched)))
                .collect();
            if let Err(e) = helper.publish(&extensions) {
                eprintln!("helper: {e:?}");
            }
        }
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

    /// Without a source it uses the folder in the link, the releases, or the repository itself
    /// if the releases contain no extension.
    pub fn add(&self, input: &str, source: Option<Source>) -> Result<()> {
        let (repo, linked) = github::parse_repo(input)?;
        let source = source.map(Source::normalized).transpose()?.or(linked);
        let _work = lock(&self.work);
        let Data { settings, extensions, .. } = self.data();
        if extensions.iter().any(|e| e.repo.eq_ignore_ascii_case(&repo)) {
            return Err(err("duplicate", repo));
        }
        let name = repo.rsplit('/').next().unwrap_or(&repo).to_owned();
        let new = |source| Extension { repo: repo.clone(), source, name: name.clone(), ..Default::default() };
        let mut extension = new(source.clone().unwrap_or_default());
        let mut result = refresh(&mut extension, &settings, true);
        let without_release = |e: &Error| ["noRelease", "noPackage", "noManifest"].contains(&e.code);
        if source.is_none() && result.as_ref().is_err_and(without_release) {
            let (branch, path, build) = Default::default();
            let mut from_repo = new(Source::Folder { branch, path, build });
            match refresh(&mut from_repo, &settings, true) {
                Ok(()) => (extension, result) = (from_repo, Ok(())),
                Err(e) if e.code == "needsBuild" => result = Err(e),
                Err(_) => {}
            }
        }
        if result.is_err() {
            let _ = remove_files(&settings.storage, &repo);
            return result;
        }
        if self.sideload.is_some() && extension.packages.contains_key(&Browser::Chromium) {
            extension.direct = Some(Direct::default());
            if let Err(e) = self.update_direct(&mut extension) {
                eprintln!("direct: {e:?}");
                extension.direct = None; // loading by hand still works
            }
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
        let result = result.and(self.update_direct(&mut extension));
        extension.error = result.as_ref().err().cloned();
        self.store(extension)?;
        result
    }

    /// Switches to another version or folder. Nothing changes if that does not work.
    pub fn set_source(&self, repo: &str, source: Source) -> Result<()> {
        let _work = lock(&self.work);
        let before = self.extension(repo)?;
        let settings = self.data().settings;
        let mut extension = before.clone();
        extension.source = source.normalized()?;
        extension.error = None;
        extension.unsupported.clear();
        for package in extension.packages.values_mut() {
            // Allow older versions
            package.released.clear();
        }
        let mut result = refresh(&mut extension, &settings, true);
        let assets = |e: &Extension| e.packages.values().map(|p| p.asset.clone()).collect::<Vec<_>>();
        if result.is_ok() || assets(&extension) != assets(&before) {
            result = result.and(self.update_direct(&mut extension));
            extension.error = result.as_ref().err().cloned();
            self.store(extension)?;
        }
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
        let extension = self.extension(repo)?;
        if let (Some(sideload), Some(direct)) = (&self.sideload, &extension.direct) {
            sideload.remove(direct)?;
        }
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
                for extension in &mut data.extensions {
                    for (browser, package) in &mut extension.packages {
                        if extension.direct.is_none() || *browser != Browser::Chromium {
                            // The browser still points at the old folder
                            package.set_up = false;
                            package.pending = false;
                            if *browser == Browser::Chromium {
                                extension.switched = None;
                            }
                        }
                    }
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

/// A package that is ready to be written to the storage folder.
struct Ready {
    browser: Browser,
    installed: Installed,
    bytes: Rc<Vec<u8>>,
    /// Folder inside the archive of a repository
    folder: Option<String>,
}

impl Ready {
    fn open(&self) -> Result<Package<'_>> {
        match &self.folder {
            Some(folder) => Package::open_folder(&self.bytes, folder, self.browser),
            None => Package::open(&self.bytes),
        }
    }
}

/// Looks for the version the source asks for. Everything is downloaded and checked before
/// the first file is replaced, so that a bad download leaves the extension as it was.
fn refresh(extension: &mut Extension, settings: &Settings, install: bool) -> Result<()> {
    extension.updates.clear();
    let ready = match extension.source.clone() {
        Source::Release { tag, prerelease } => {
            from_releases(extension, settings, install, tag.as_deref(), prerelease)?
        }
        Source::Folder { branch, path, build } => {
            from_folder(extension, settings, install, &branch, &path, &build)?
        }
    };
    for ready in ready {
        let mut package = ready.open()?;
        let path = package_path(&settings.storage, &extension.repo, ready.browser);
        match ready.browser {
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
        let set_up = extension.packages.get(&ready.browser).is_some_and(|p| p.set_up);
        let installed = Installed {
            version: package.version(),
            signed: package.is_signed(),
            set_up,
            pending: set_up,
            ..ready.installed
        };
        extension.packages.insert(ready.browser, installed);
        extension.updates.remove(&ready.browser);
    }
    Ok(())
}

fn from_releases(
    extension: &mut Extension,
    settings: &Settings,
    install: bool,
    tag: Option<&str>,
    prerelease: bool,
) -> Result<Vec<Ready>> {
    let repo = extension.repo.clone();
    let first = match tag {
        Some(tag) => vec![github::release_by_tag(&repo, tag)?],
        None if prerelease => github::releases(&repo, 30)?,
        None => vec![github::latest_release(&repo)?],
    };
    let mut reason = err("noPackage", "");
    for release in &first {
        if let Some(ready) = from_release(extension, settings, install, release, tag.is_some(), &mut reason)? {
            return Ok(ready);
        }
    }
    // Repositories with several products can have something else in the latest release
    if tag.is_none() && !prerelease {
        for release in github::releases(&repo, 30)? {
            if release.prerelease || first.iter().any(|r| r.tag_name == release.tag_name) {
                continue;
            }
            if let Some(ready) = from_release(extension, settings, install, &release, false, &mut reason)? {
                return Ok(ready);
            }
        }
    }
    if extension.packages.is_empty() { Err(reason) } else { Ok(Vec::new()) }
}

/// `None` if the release does not contain an extension.
fn from_release(
    extension: &mut Extension,
    settings: &Settings,
    install: bool,
    release: &Release,
    fixed: bool,
    reason: &mut Error,
) -> Result<Option<Vec<Ready>>> {
    let date = release.published_at.clone().unwrap_or_default();
    let mut found = false;
    let mut ready = Vec::new();
    let mut downloaded: Option<(u64, Rc<Vec<u8>>)> = None;
    for browser in settings.browsers() {
        // Can be missing for a moment while a release is being replaced
        let Some(asset) = release.asset_for(browser) else { continue };
        let fingerprint = asset.fingerprint();
        if extension.not_extensions.contains(&fingerprint) {
            continue;
        }
        let path = package_path(&settings.storage, &extension.repo, browser);
        let current = extension.packages.get(&browser).filter(|_| path.exists());
        // Never go back to an older release on its own
        let outdated = |p: &Installed| !fixed && !date.is_empty() && date < p.released;
        if extension.unsupported.get(&browser) == Some(&fingerprint)
            || current.is_some_and(|p| p.asset == fingerprint || outdated(p))
        {
            found = true;
            continue;
        }
        // A file with another name may belong to another product, so look inside
        let familiar = current.is_none_or(|p| p.file.is_empty() || same_file(&p.file, &asset.name));
        if !install && familiar {
            found = true;
            extension.updates.insert(browser, release.version());
            continue;
        }

        let bytes = match &downloaded {
            Some((id, bytes)) if *id == asset.id => bytes.clone(),
            _ => Rc::new(github::download(asset)?),
        };
        downloaded = Some((asset.id, bytes.clone()));
        let package = match Package::open(&bytes) {
            Err(e) if e.code == "noManifest" => {
                extension.not_extensions.push(fingerprint);
                *reason = e;
                continue;
            }
            package => package?,
        };
        found = true;
        if browser == Browser::Firefox && !package.runs_in_firefox() {
            extension.unsupported.insert(browser, fingerprint);
            continue;
        }
        if !install {
            extension.updates.insert(browser, release.version());
            continue;
        }
        let installed = Installed {
            asset: fingerprint,
            file: asset.name.clone(),
            released: date.clone(),
            ..Default::default()
        };
        ready.push(Ready { browser, installed, bytes, folder: None });
    }
    if found {
        return Ok(Some(ready));
    }
    // Say so if there is only something for a browser that is turned off
    let enabled = settings.browsers();
    let off = [(Browser::Chromium, "Chromium"), (Browser::Firefox, "Firefox")].into_iter().find(|(b, _)| {
        let asset = release.asset_for(*b);
        !enabled.contains(b) && asset.is_some_and(|a| !extension.not_extensions.contains(&a.fingerprint()))
    });
    match off {
        Some((_, name)) if extension.packages.is_empty() => Err(err("turnedOff", name)),
        Some(_) => Ok(Some(ready)),
        None => Ok(None),
    }
}

/// Whether two file names only differ in their version.
fn same_file(a: &str, b: &str) -> bool {
    let plain = |name: &str| name.replace(|c: char| c.is_ascii_digit() || c == '.', "");
    plain(a) == plain(b)
}

fn from_folder(
    extension: &mut Extension,
    settings: &Settings,
    install: bool,
    branch: &str,
    path: &str,
    build: &str,
) -> Result<Vec<Ready>> {
    let repo = extension.repo.clone();
    // A build can depend on every file, and its folder is not part of the repository
    let watched = if build.is_empty() { path } else { "" };
    let mut commit = github::latest_commit(&repo, branch, watched)?;
    let fingerprint = |commit: &str, path: &str| [commit, path, build].join("|");

    let mut ready = Vec::new();
    let mut downloaded: Option<Rc<Vec<u8>>> = None;
    let mut folder = path.to_owned();
    for browser in settings.browsers() {
        let asset = fingerprint(&commit, &folder);
        let exists = package_path(&settings.storage, &repo, browser).exists();
        if extension.unsupported.get(&browser) == Some(&asset)
            || extension.packages.get(&browser).is_some_and(|p| p.asset == asset && exists)
        {
            continue;
        }
        if !install {
            extension.updates.insert(browser, short(&commit));
            continue;
        }
        let bytes = match &downloaded {
            Some(bytes) => bytes.clone(),
            None => {
                let archive = github::download_repo(&repo, &commit)?;
                let archive = if build.is_empty() { archive } else { builder::build(&archive, build, path)? };
                downloaded.insert(Rc::new(archive)).clone()
            }
        };
        let package = Package::open_folder(&bytes, &folder, browser)?;
        if let Some(file) = package.missing_file() {
            return Err(err("needsBuild", file));
        }
        if folder != package.folder() {
            // Remember the folder that was found, to only follow its changes from now on
            folder = package.folder().to_owned();
            if build.is_empty() {
                commit = github::latest_commit(&repo, branch, &folder)?;
            }
            extension.source =
                Source::Folder { branch: branch.into(), path: folder.clone(), build: build.into() };
        }
        let asset = fingerprint(&commit, &folder);
        if browser == Browser::Firefox && !package.runs_in_firefox() {
            extension.unsupported.insert(browser, asset);
            continue;
        }
        let installed = Installed { asset, commit: Some(short(&commit)), ..Default::default() };
        ready.push(Ready { browser, installed, bytes, folder: Some(folder.clone()) });
    }
    if ready.is_empty() && extension.packages.is_empty() && extension.updates.is_empty() {
        return Err(err("noPackage", ""));
    }
    Ok(ready)
}

fn short(commit: &str) -> String {
    commit.chars().take(7).collect()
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
        manager.add("https://github.com/OhMyGuus/I-Still-Dont-Care-About-Cookies", None).unwrap();
        let extension = manager.data().extensions.remove(0);
        assert_eq!(extension.packages.keys().collect::<Vec<_>>(), [&Browser::Chromium]);
        assert!(extension.packages[&Browser::Chromium].path.join("manifest.json").exists());
        println!("{} {}", extension.name, extension.packages[&Browser::Chromium].version);
        if std::env::var_os("KEEP").is_none() {
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn switches_to_direct_and_back() {
        let dir = temp("direct");
        let registry = format!(r"Software\extension-manager-test-direct-{}", std::process::id());
        let manager = manager(&dir).with_sideload(Sideload::new(dir.join("direct"), Some(&registry)));
        let manifest = r#"{"manifest_version":3,"name":"A","version":"1.0"}"#;
        fs::write(dir.join("a/o/ext/chromium/manifest.json"), manifest).unwrap();
        let state = || {
            let extension = manager.data().extensions.remove(0);
            (extension.direct.clone(), extension.packages[&Browser::Chromium].set_up)
        };
        assert_eq!(state(), (None, true));

        manager.set_direct("o/ext", true).unwrap();
        let (first, set_up) = state();
        assert!(!set_up);
        manager.mark_set_up("o/ext", Browser::Chromium).unwrap();
        manager.move_storage(&dir.join("b")).unwrap();
        assert_eq!(state(), (first.clone(), true));

        // Installing again gives it a new ID
        manager.set_direct("o/ext", true).unwrap();
        assert_ne!(state().0.unwrap().id, first.unwrap().id);
        manager.set_direct("o/ext", false).unwrap();
        assert_eq!(state(), (None, false));
        assert!(dir.join("b/o/ext/chromium/manifest.json").exists());

        manager.set_direct("o/ext", true).unwrap();
        manager.remove("o/ext").unwrap();
        let user = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        assert_eq!(user.open_subkey(&registry).unwrap().enum_keys().count(), 0);
        user.delete_subkey_all(&registry).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    /// Needs the network: cargo test -- --ignored
    #[test]
    #[ignore]
    fn installs_and_updates_from_github() {
        let dir = temp("github");
        let manager = Manager::load(dir.join("config.json"), dir.join("store"));
        let repo = "NUCL3ARN30N/openinstreamtube";
        manager.add(&format!("https://github.com/{repo}"), None).unwrap();
        assert_eq!(manager.add(repo, None).unwrap_err().code, "duplicate");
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
