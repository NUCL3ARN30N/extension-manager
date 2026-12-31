//! Updates the app itself from its own GitHub releases.

use std::fs;
use std::path::Path;
use std::process::Command;

use tauri::{AppHandle, Manager as _};
use tauri_plugin_opener::OpenerExt;

use crate::error::{Result, err};
use crate::github::{self, Release};
use crate::manager::Manager;

const REPO: &str = "NUCL3ARN30N/extension-manager";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How this copy was installed, which decides the file that updates it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Install {
    Setup,
    Msi,
    Deb,
    /// Built from source or copied by hand
    Unknown,
}

impl Install {
    fn detect(exe: &Path) -> Self {
        let next_to_exe = |name: &str| exe.with_file_name(name).exists();
        if cfg!(windows) {
            if next_to_exe("uninstall.exe") {
                Self::Setup
            } else if next_to_exe("Uninstall Extension Manager.lnk") {
                Self::Msi
            } else {
                Self::Unknown
            }
        } else if exe.starts_with("/usr/bin") && Path::new("/usr/bin/apt-get").exists() {
            Self::Deb
        } else {
            Self::Unknown
        }
    }

    /// Has to match the file names in .github/workflows/build.yml.
    fn suffix(self) -> Option<&'static str> {
        match self {
            Self::Setup => Some("_x64-setup.exe"),
            Self::Msi => Some("_x64.msi"),
            Self::Deb => Some("_amd64.deb"),
            Self::Unknown => None,
        }
    }
}

pub fn is_newer(version: &str) -> bool {
    parse(version) > parse(VERSION)
}

fn parse(version: &str) -> Vec<u64> {
    version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// Remembers the latest version if it is newer than this one.
pub fn check(manager: &Manager) -> Result<()> {
    remember(manager, &github::latest_release(REPO)?)
}

fn remember(manager: &Manager, release: &Release) -> Result<()> {
    let version = release.version();
    manager.set_app_update(is_newer(&version).then_some(version))
}

/// Downloads the new version, starts its installer and quits. The installer starts the app again.
/// Opens the download page instead if it is unknown how the app was installed.
pub fn install(app: &AppHandle) -> Result<()> {
    let manager = app.state::<Manager>();
    let release = github::latest_release(REPO)?;
    remember(&manager, &release)?;
    if !is_newer(&release.version()) {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let kind = Install::detect(&exe);
    let Some(suffix) = kind.suffix() else {
        return app
            .opener()
            .open_url(format!("https://github.com/{REPO}/releases/latest"), None::<&str>)
            .map_err(|e| err("io", e));
    };
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name.ends_with(suffix))
        .ok_or_else(|| err("noInstaller", release.version()))?;
    // Never run an installer that cannot be verified
    if !asset.digest.as_deref().is_some_and(|digest| digest.starts_with("sha256:")) {
        return Err(err("checksum", &asset.name));
    }
    let bytes = github::download(asset)?;

    let dir = std::env::temp_dir().join("extension-manager-update");
    fs::create_dir_all(&dir)?;
    let file = dir.join(format!("update{suffix}"));
    fs::write(&file, bytes)?;

    // Quitting must not interrupt an extension that is being updated
    let _work = manager.pause();
    match kind {
        Install::Setup => {
            Command::new(&file).args(["/P", "/R", "/UPDATE"]).spawn()?;
        }
        Install::Msi => {
            Command::new("msiexec")
                .arg("/i")
                .arg(&file)
                .args(["/passive", "AUTOLAUNCHAPP=True"])
                .spawn()?;
        }
        Install::Deb => {
            let status = Command::new("pkexec").args(["apt-get", "install", "-y"]).arg(&file).status()?;
            if !status.success() {
                return Err(err("installFailed", ""));
            }
            // Wait until this process is gone, or the new one would only bring it to the front
            Command::new("sh").args(["-c", "sleep 2; exec \"$0\""]).arg(&exe).spawn()?;
        }
        Install::Unknown => {}
    }
    app.exit(0);
    Ok(())
}

/// Removes the installer of the previous update.
pub fn clean_up() {
    let _ = fs::remove_dir_all(std::env::temp_dir().join("extension-manager-update"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("999.0.0"));
        assert!(!is_newer(VERSION));
        assert!(!is_newer("0.9.12"));
        assert!(!is_newer("latest"));
        assert!(parse("1.0.10") > parse("1.0.9"));
        assert!(parse("1.1.0") > parse("1.0.9"));
    }

    #[cfg(windows)]
    #[test]
    fn detects_the_installer() {
        let dir = crate::package::tests::temp("install");
        let exe = dir.join("extension-manager.exe");
        assert_eq!(Install::detect(&exe), Install::Unknown);
        fs::write(dir.join("Uninstall Extension Manager.lnk"), "").unwrap();
        assert_eq!(Install::detect(&exe), Install::Msi);
        fs::write(dir.join("uninstall.exe"), "").unwrap();
        assert_eq!(Install::detect(&exe), Install::Setup);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Needs the network: cargo test -- --ignored
    #[test]
    #[ignore]
    fn release_has_every_installer() {
        let release = github::latest_release(REPO).unwrap();
        for kind in [Install::Setup, Install::Msi, Install::Deb] {
            let suffix = kind.suffix().unwrap();
            let mut assets = release.assets.iter().filter(|a| a.name.ends_with(suffix));
            assert!(assets.next().unwrap().digest.as_deref().unwrap().starts_with("sha256:"));
            assert!(assets.next().is_none());
        }
    }
}
