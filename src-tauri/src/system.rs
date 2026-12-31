//! Finds installed browsers and starts the app with the system.

use std::path::PathBuf;

use serde::Serialize;

pub const HIDDEN_FLAG: &str = "--hidden";

#[derive(Debug, Clone, Serialize)]
pub struct InstalledBrowser {
    pub name: String,
    #[serde(skip)]
    pub exe: PathBuf,
}

/// The browsers registered with Windows.
#[cfg(windows)]
fn browsers() -> Vec<InstalledBrowser> {
    use winreg::{RegKey, enums::*};

    let mut found: Vec<InstalledBrowser> = Vec::new();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let Ok(clients) = RegKey::predef(root).open_subkey(r"Software\Clients\StartMenuInternet") else {
            continue;
        };
        for key in clients.enum_keys().flatten() {
            let Ok(client) = clients.open_subkey(&key) else { continue };
            let Ok(command) = client
                .open_subkey(r"shell\open\command")
                .and_then(|c| c.get_value::<String, _>(""))
            else {
                continue;
            };
            let exe = match command.strip_prefix('"') {
                Some(quoted) => quoted.split('"').next().unwrap_or_default(),
                None => command.as_str(),
            };
            let exe = PathBuf::from(exe);
            if exe.exists() && !found.iter().any(|b| b.exe == exe) {
                let name = client.get_value("").unwrap_or(key);
                found.push(InstalledBrowser { name, exe });
            }
        }
    }
    found
}

/// Firefox and browsers based on it.
#[cfg(windows)]
pub fn firefox_browsers() -> Vec<InstalledBrowser> {
    // Only browsers built on Gecko ship this library
    browsers().into_iter().filter(|b| b.exe.with_file_name("xul.dll").exists()).collect()
}

/// Browsers known to accept extensions from this app. Others only take them from their store
/// or have not been tested.
#[cfg(windows)]
pub fn direct_browsers() -> Vec<String> {
    let mut names: Vec<String> = browsers()
        .iter()
        .filter_map(|browser| {
            let path = browser.exe.to_string_lossy().to_lowercase();
            [("Helium", r"\helium\"), ("Chromium", r"\chromium\")]
                .into_iter()
                .find(|(_, folder)| path.contains(folder))
                .map(|(name, _)| name.to_owned())
        })
        .collect();
    names.dedup();
    names
}

#[cfg(not(windows))]
pub fn direct_browsers() -> Vec<String> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn firefox_browsers() -> Vec<InstalledBrowser> {
    const KNOWN: [(&str, &str); 9] = [
        ("firefox", "Firefox"),
        ("firefox-esr", "Firefox ESR"),
        ("firefox-developer-edition", "Firefox Developer Edition"),
        ("firefox-devedition", "Firefox Developer Edition"),
        ("firefox-nightly", "Firefox Nightly"),
        ("librewolf", "LibreWolf"),
        ("waterfox", "Waterfox"),
        ("zen-browser", "Zen"),
        ("floorp", "Floorp"),
    ];
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    KNOWN
        .iter()
        .filter_map(|(command, name)| {
            let exe = dirs.iter().map(|dir| dir.join(command)).find(|exe| exe.is_file())?;
            Some(InstalledBrowser { name: name.to_string(), exe })
        })
        .collect()
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The product name, whose entry the uninstaller also removes.
#[cfg(windows)]
const NAME: &str = "Extension Manager";

#[cfg(windows)]
pub fn autostart() -> bool {
    autostart_command().is_some()
}

/// Points the entry to this program if the one it starts is gone, such as after installing
/// the app to another folder. A working entry of another copy is left alone.
pub fn repair_autostart() -> std::io::Result<()> {
    if autostart_command().is_some_and(|command| is_outdated(&command)) { set_autostart(true) } else { Ok(()) }
}

/// Whether the program in a command such as `"C:\folder\app.exe" --hidden` does not exist.
fn is_outdated(command: &str) -> bool {
    let program = command.strip_prefix('"').and_then(|rest| rest.split('"').next());
    program.is_some_and(|program| !program.is_empty() && !PathBuf::from(program).exists())
}

#[cfg(windows)]
fn autostart_command() -> Option<String> {
    let run = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(RUN_KEY).ok()?;
    run.get_value(NAME).ok()
}

#[cfg(not(windows))]
fn autostart_command() -> Option<String> {
    let entry = std::fs::read_to_string(autostart_file()?).ok()?;
    entry.lines().find_map(|line| line.strip_prefix("Exec=")).map(str::to_owned)
}

#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> std::io::Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    let (run, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
    if enabled {
        let exe = std::env::current_exe()?;
        run.set_value(NAME, &format!("\"{}\" {HIDDEN_FLAG}", exe.display()))
    } else {
        match run.delete_value(NAME) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(not(windows))]
fn autostart_file() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".config")))?;
    Some(config.join("autostart").join("extension-manager.desktop"))
}

#[cfg(not(windows))]
pub fn autostart() -> bool {
    autostart_file().is_some_and(|file| file.exists())
}

#[cfg(not(windows))]
pub fn set_autostart(enabled: bool) -> std::io::Result<()> {
    let file = autostart_file().ok_or(std::io::ErrorKind::NotFound)?;
    if enabled {
        let exe = std::env::current_exe()?;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(
            file,
            format!(
                "[Desktop Entry]\nType=Application\nName=Extension Manager\nIcon=extension-manager\nExec=\"{}\" {HIDDEN_FLAG}\n",
                exe.display()
            ),
        )
    } else {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_outdated_autostart() {
        let exe = std::env::current_exe().unwrap();
        assert!(!is_outdated(&format!("\"{}\" {HIDDEN_FLAG}", exe.display())));
        assert!(is_outdated(&format!("\"{}\" {HIDDEN_FLAG}", exe.with_file_name("gone app.exe").display())));
        // Not written by this app
        for command in ["", "\"\"", "app.exe --hidden"] {
            assert!(!is_outdated(command), "{command}");
        }
    }
}
