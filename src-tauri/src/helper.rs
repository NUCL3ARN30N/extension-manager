//! Turns extensions on and off in Chromium browsers.
//!
//! Only an extension may do that, so a small helper extension (see the `helper` folder) connects
//! to this program through native messaging: the browser starts it as a "host" and talks to it
//! over standard input and output. The app and the hosts share a folder:
//!
//! - `wanted.json` is written by the app: the extensions in the list and what was switched
//! - `reports/<profile>.json` is written by the host of a browser profile: what is turned on.
//!   The host keeps the file open, which shows that the profile is running.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{Result, err};
use crate::package::remove_dir;
use crate::sideload::{Direct, Sideload};

/// Has to match background.js.
const HOST: &str = "org.genius_space.extension_manager";
const ORIGIN: &str = "chrome-extension://";
/// Below HKEY_CURRENT_USER
pub const HOST_REGISTRIES: [&str; 3] = [
    r"Software\Chromium\NativeMessagingHosts",
    r"Software\Google\Chrome\NativeMessagingHosts",
    r"Software\Microsoft\Edge\NativeMessagingHosts",
];
const FILES: [(&str, &[u8]); 5] = [
    ("manifest.json", include_bytes!("../helper/manifest.json")),
    ("background.js", include_bytes!("../helper/background.js")),
    ("_locales/en/messages.json", include_bytes!("../helper/_locales/en/messages.json")),
    ("_locales/de/messages.json", include_bytes!("../helper/_locales/de/messages.json")),
    ("icon.png", include_bytes!("../icons/128x128.png")),
];
/// Limit of browsers for messages to a host is higher, but a report is never that long.
const MAX_MESSAGE: u32 = 1024 * 1024;

/// What the user switched in the app.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Switch {
    pub on: bool,
    /// Higher for every change
    pub revision: u64,
}

#[derive(Serialize)]
struct Wanted<'a> {
    watch: Vec<&'a str>,
    switches: BTreeMap<&'a str, Switch>,
}

#[derive(Debug, Deserialize)]
struct Report {
    profile: String,
    states: BTreeMap<String, Reported>,
}

#[derive(Debug, Deserialize)]
struct Reported {
    enabled: bool,
    /// Revision of the last switch this profile has followed
    applied: u64,
    error: Option<String>,
}

/// The state of an extension in the browser, over all profiles with the helper.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct InBrowser {
    pub on: bool,
    /// Profiles that have the extension, and those where it is turned on
    pub profiles: usize,
    pub enabled: usize,
    /// Switched in the app, but not in the browser yet
    pub waiting: bool,
    pub error: Option<String>,
}

pub struct Reports {
    reports: Vec<Report>,
    /// Running profiles. Without any, the reports are what was known last.
    pub running: usize,
}

pub struct Helper {
    dir: PathBuf,
    sideload: Sideload,
    registries: Vec<String>,
}

impl Helper {
    pub fn new(dir: PathBuf, sideload: Sideload, registries: &[&str]) -> Self {
        Self { dir, sideload, registries: registries.iter().map(|key| key.to_string()).collect() }
    }

    /// The unpacked extension, for browsers that do not accept it directly.
    pub fn folder(&self) -> PathBuf {
        self.dir.join("Extension Manager Helper")
    }

    /// Installs the helper or brings it up to date.
    pub fn install(&self, previous: Option<&Direct>, program: &Path) -> Result<Direct> {
        fs::create_dir_all(self.dir.join("reports"))?;
        let host = self.copy_program(program)?;

        let asset: String =
            FILES.iter().fold(Sha256::new(), |hash, (_, bytes)| hash.chain_update(bytes)).finalize()[..8]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
        let folder = self.folder();
        let current = previous.filter(|p| self.sideload.is_current(p, &asset) && folder.exists());
        let key = match current {
            Some(direct) => direct.clone(),
            None => self.sideload.prepare(previous)?,
        };
        // The browser may start the host as soon as it has the extension
        let manifest = json!({
            "name": HOST,
            "description": "Extension Manager",
            "path": host.to_string_lossy().replace('/', "\\"),
            "type": "stdio",
            "allowed_origins": [format!("{ORIGIN}{}/", key.id)],
        });
        let file = self.dir.join("host.json");
        fs::write(&file, serde_json::to_vec_pretty(&manifest).map_err(|e| err("io", e))?)?;
        self.register_host(&file)?;
        if current.is_some() {
            return Ok(key);
        }

        remove_dir(&folder)?;
        for (name, bytes) in FILES {
            let path = folder.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, bytes)?;
        }
        let direct = self.sideload.install(&folder, Some(&key), &asset)?;
        // Gives it the same ID if it is loaded by hand
        let mut manifest: Value = serde_json::from_slice(FILES[0].1).map_err(|e| err("io", e))?;
        manifest["key"] = self.sideload.public_key(&direct.id)?.into();
        fs::write(folder.join("manifest.json"), serde_json::to_vec_pretty(&manifest).map_err(|e| err("io", e))?)?;
        Ok(direct)
    }

    pub fn remove(&self, direct: &Direct) -> Result<()> {
        self.sideload.remove(direct)?;
        self.unregister_host()?;
        self.clean_up();
        Ok(())
    }

    /// Removes the files of a helper that is turned off. Hosts that still run keep theirs until
    /// the next time.
    pub fn clean_up(&self) {
        let _ = fs::remove_file(self.dir.join("wanted.json"));
        let _ = fs::remove_dir_all(&self.dir);
    }

    /// Browsers keep the host running, which would block updates of the app. So it is a copy.
    fn copy_program(&self, program: &Path) -> Result<PathBuf> {
        let name = format!("host-{}.exe", env!("CARGO_PKG_VERSION"));
        let host = self.dir.join(&name);
        for entry in fs::read_dir(&self.dir)?.flatten() {
            let other = entry.file_name().to_string_lossy().into_owned();
            if other.starts_with("host-") && other != name {
                let _ = fs::remove_file(entry.path()); // fails while it runs
            }
        }
        let size = |path: &Path| fs::metadata(path).map(|data| data.len()).ok();
        if size(&host) != size(program)
            && let Err(e) = fs::copy(program, &host)
            && !host.exists()
        {
            return Err(e.into());
        }
        Ok(host)
    }

    /// Tells the hosts which extensions to look after.
    pub fn publish(&self, extensions: &[(String, Option<Switch>)]) -> Result<()> {
        let wanted = Wanted {
            watch: extensions.iter().map(|(id, _)| id.as_str()).collect(),
            switches: extensions.iter().filter_map(|(id, switch)| Some((id.as_str(), (*switch)?))).collect(),
        };
        let bytes = serde_json::to_vec(&wanted).map_err(|e| err("io", e))?;
        let file = self.dir.join("wanted.json");
        if fs::read(&file).is_ok_and(|current| current == bytes) {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        let staging = self.dir.join("wanted.tmp");
        fs::write(&staging, bytes)?;
        fs::rename(staging, file)?;
        Ok(())
    }

    pub fn reports(&self) -> Reports {
        let files = fs::read_dir(self.dir.join("reports")).into_iter().flatten().flatten();
        let all: Vec<(bool, Report)> = files
            .filter_map(|entry| {
                let path = entry.path();
                Some((is_held(&path), read_report(&path)?))
            })
            .collect();
        let running = all.iter().filter(|(running, _)| *running).count();
        let reports =
            all.into_iter().filter(|(is_running, _)| *is_running || running == 0).map(|(_, r)| r).collect();
        Reports { reports, running }
    }
}

impl Reports {
    pub fn state(&self, id: &str, switched: Option<Switch>) -> InBrowser {
        let states: Vec<&Reported> = self.reports.iter().filter_map(|report| report.states.get(id)).collect();
        let enabled = states.iter().filter(|state| state.enabled).count();
        let waiting = switched.filter(|switch| states.iter().any(|state| state.applied < switch.revision));
        InBrowser {
            on: waiting.map_or(enabled > 0, |switch| switch.on),
            profiles: states.len(),
            enabled,
            waiting: waiting.is_some(),
            error: states.iter().find_map(|state| state.error.clone()),
        }
    }
}

fn read_report(path: &Path) -> Option<Report> {
    // The host may be writing it right now
    (0..3).find_map(|attempt| {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(15));
        }
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    })
}

/// Whether a host has the file open, see `hold`.
fn is_held(path: &Path) -> bool {
    path.exists() && fs::OpenOptions::new().write(true).open(path).is_err()
}

/// Opens a file so that others can read it, but not write or delete it.
fn hold(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

#[cfg(windows)]
impl Helper {
    fn register_host(&self, file: &Path) -> Result<()> {
        let user = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        for registry in &self.registries {
            let (key, _) = user.create_subkey(format!(r"{registry}\{HOST}"))?;
            key.set_value("", &file.to_string_lossy().replace('/', "\\"))?;
        }
        Ok(())
    }

    fn unregister_host(&self) -> Result<()> {
        let user = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        for registry in &self.registries {
            match user.delete_subkey(format!(r"{registry}\{HOST}")) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
impl Helper {
    fn register_host(&self, _: &Path) -> Result<()> {
        Err(err("helper", self.registries.join(" ")))
    }

    fn unregister_host(&self) -> Result<()> {
        Ok(())
    }
}

/// Whether a browser started this program as the host of the helper.
pub fn is_host() -> bool {
    std::env::args().nth(1).is_some_and(|argument| argument.starts_with(ORIGIN))
}

/// Connects a browser profile with the app until the browser ends the connection.
pub fn run_host() {
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_owned())) else {
        return;
    };
    if let Err(e) = connect(&dir, io::stdin(), &mut io::stdout()) {
        eprintln!("host: {e}");
    }
}

fn connect(dir: &Path, mut input: impl Read + Send + 'static, output: &mut impl Write) -> io::Result<()> {
    let (sender, messages) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(message) = read_message(&mut input) {
            if sender.send(message).is_err() {
                break;
            }
        }
    });

    let mut sent = Vec::new();
    let mut report: Option<Vec<u8>> = None;
    let mut held: Option<(String, File)> = None;
    loop {
        let wanted = fs::read(dir.join("wanted.json"))?;
        if wanted != sent {
            write_message(output, &wanted)?;
            sent = wanted;
        }
        match messages.recv_timeout(Duration::from_millis(250)) {
            Ok(message) => report = Some(message),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        // Tried again in the next round if the previous host of this profile is still there
        if let Some(bytes) = &report
            && save_report(dir, bytes, &mut held).is_ok()
        {
            report = None;
        }
    }
}

fn save_report(dir: &Path, bytes: &[u8], held: &mut Option<(String, File)>) -> io::Result<()> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let Report { profile, .. } = serde_json::from_slice(bytes)?;
    // It becomes a file name
    if profile.len() != 36 || !profile.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err(invalid());
    }
    if held.as_ref().is_none_or(|(name, _)| *name != profile) {
        let file = hold(&dir.join("reports").join(format!("{profile}.json")))?;
        *held = Some((profile, file));
    }
    let (_, file) = held.as_mut().ok_or_else(invalid)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.flush()
}

/// Messages have their length in front.
fn read_message(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length);
    if length > MAX_MESSAGE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut message = vec![0; length as usize];
    input.read_exact(&mut message)?;
    Ok(message)
}

fn write_message(output: &mut impl Write, message: &[u8]) -> io::Result<()> {
    output.write_all(&(message.len() as u32).to_le_bytes())?;
    output.write_all(message)?;
    output.flush()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::package::tests::temp;
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    const PROFILE: &str = "123e4567-e89b-42d3-a456-426614174000";

    fn helper(dir: &Path, registry: &str) -> Helper {
        let sideload = Sideload::new(dir.join("direct"), Some(&format!(r"{registry}\Extensions")));
        Helper::new(dir.join("helper"), sideload, &[&format!(r"{registry}\Hosts")])
    }

    #[test]
    fn installs_and_removes() {
        let dir = temp("helper");
        let registry = format!(r"Software\extension-manager-test-helper-{}", std::process::id());
        let helper = helper(&dir, &registry);
        let program = dir.join("app.exe");
        fs::write(&program, "program").unwrap();

        let first = helper.install(None, &program).unwrap();
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let host: String = user.open_subkey(format!(r"{registry}\Hosts\{HOST}")).unwrap().get_value("").unwrap();
        let host: Value = serde_json::from_slice(&fs::read(host).unwrap()).unwrap();
        assert_eq!(host["allowed_origins"][0], format!("chrome-extension://{}/", first.id));
        assert_eq!(fs::read_to_string(host["path"].as_str().unwrap()).unwrap(), "program");
        // The same ID when it is loaded by hand
        assert_eq!(crate::crx::unpacked_id(&helper.folder()).unwrap(), first.id);
        // Nothing to do for the browser
        assert_eq!(helper.install(Some(&first), &program).unwrap(), first);

        helper.remove(&first).unwrap();
        assert!(!dir.join("helper").exists());
        assert!(user.open_subkey(format!(r"{registry}\Hosts\{HOST}")).is_err());
        user.delete_subkey_all(&registry).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn connects_browser_and_app() {
        let dir = temp("host");
        let helper = helper(&dir, "unused");
        let id = "a".repeat(32);
        let on = Switch { on: true, revision: 5 };
        helper.publish(&[(id.clone(), Some(on)), ("b".repeat(32), None)]).unwrap();
        fs::create_dir_all(dir.join("helper/reports")).unwrap();

        let (input, mut browser) = io::pipe().unwrap();
        let (mut from_host, mut output) = io::pipe().unwrap();
        let shared = dir.join("helper");
        let host = thread::spawn(move || connect(&shared, input, &mut output));
        let wanted: Value = serde_json::from_slice(&read_message(&mut from_host).unwrap()).unwrap();
        assert_eq!(wanted["switches"][&id]["revision"], 5);
        assert_eq!(wanted["watch"].as_array().unwrap().len(), 2);

        let mut report = |profile: &str, enabled: bool, applied: u64| {
            let state = json!({ "enabled": enabled, "applied": applied, "error": null });
            let message = json!({ "profile": profile, "states": { &id: state } }).to_string();
            write_message(&mut browser, message.as_bytes()).unwrap();
            thread::sleep(Duration::from_millis(400));
            helper.reports()
        };
        let reports = report("../../outside", true, 5);
        assert_eq!(reports.running, 0);
        let reports = report(PROFILE, false, 4);
        assert_eq!(reports.running, 1);
        let state = reports.state(&id, Some(on));
        assert!(state.on && state.waiting && state.enabled == 0);
        // Turned off in the browser after the switch was followed
        let state = report(PROFILE, false, 5).state(&id, Some(on));
        assert!(!state.on && !state.waiting && state.profiles == 1);
        assert_eq!(helper.reports().state("c", None), InBrowser::default());

        helper.publish(&[]).unwrap();
        assert_eq!(read_message(&mut from_host).unwrap(), br#"{"watch":[],"switches":{}}"#);
        drop(browser);
        host.join().unwrap().unwrap();
        // The last report stays known
        let reports = helper.reports();
        assert_eq!((reports.running, reports.state(&id, None).profiles), (0, 1));
        fs::remove_dir_all(dir).unwrap();
    }
}
