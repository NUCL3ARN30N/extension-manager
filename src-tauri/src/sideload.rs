//! Installs extensions directly into Chromium browsers on Windows.
//!
//! Chromium reads the extensions other programs offer from the registry, also while it runs.
//! It asks the user once whether to enable each of them, and installs every higher version.
//! Browsers with the Chrome or Edge brand only accept extensions from their stores there.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::crx::{self, Key};
use crate::error::Result;

#[cfg(windows)]
pub const REGISTRY: &str = r"Software\Google\Chrome\Extensions";
#[cfg(not(windows))]
pub const REGISTRY: &str = "";

/// An extension that is installed directly.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Direct {
    pub id: String,
    /// The version the browser sees, which can differ from the real one
    pub version: String,
    /// Fingerprint of the package it was made from
    pub asset: String,
}

pub struct Sideload {
    /// Keys and packages. Not in the storage folder, which may be shared or synchronized.
    dir: PathBuf,
    /// Below HKEY_CURRENT_USER
    registry: String,
}

impl Sideload {
    pub fn new(dir: PathBuf, registry: &str) -> Self {
        Self { dir, registry: registry.into() }
    }

    fn key_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.key"))
    }

    fn package(&self, direct: &Direct) -> PathBuf {
        self.dir.join(format!("{}-{}.crx", direct.id, direct.version))
    }

    pub fn is_current(&self, direct: &Direct, asset: &str) -> bool {
        direct.asset == asset && self.package(direct).exists() && self.is_registered(&direct.id)
    }

    /// Offers the unpacked extension to the browsers, as an update if it was there before.
    pub fn install(&self, unpacked: &Path, previous: Option<&Direct>, asset: &str) -> Result<Direct> {
        fs::create_dir_all(&self.dir)?;
        let saved = previous.and_then(|p| Some((Key::load(&fs::read(self.key_file(&p.id)).ok()?).ok()?, p)));
        let (key, version) = match saved {
            Some((key, previous)) if key.id() == previous.id => (key, Some(previous.version.as_str())),
            // Without its key it can only become a new extension
            _ => {
                if let Some(previous) = previous {
                    self.remove(previous)?;
                }
                let (key, private) = Key::generate()?;
                fs::write(self.key_file(&key.id()), private)?;
                (key, None)
            }
        };
        let (bytes, version) = crx::pack(unpacked, &key, version)?;
        let direct = Direct { id: key.id(), version, asset: asset.into() };
        let file = self.package(&direct);
        fs::write(&file, bytes)?;
        self.register(&direct, &file)?;
        self.remove_packages(&direct.id, Some(&file));
        Ok(direct)
    }

    /// The browsers uninstall it as soon as the entry is gone.
    pub fn remove(&self, direct: &Direct) -> Result<()> {
        self.unregister(&direct.id)?;
        self.remove_packages(&direct.id, None);
        let _ = fs::remove_file(self.key_file(&direct.id));
        Ok(())
    }

    fn remove_packages(&self, id: &str, keep: Option<&Path>) {
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_package = name.starts_with(&format!("{id}-")) && name.ends_with(".crx");
            if is_package && Some(entry.path().as_path()) != keep {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(windows)]
mod registry {
    use super::*;
    use crate::error::err;
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    /// Everything here deletes or changes keys, so never accept anything but an ID.
    fn key_path(registry: &str, id: &str) -> Result<String> {
        if id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b)) {
            Ok(format!("{registry}\\{id}"))
        } else {
            Err(err("direct", id))
        }
    }

    impl Sideload {
        pub(super) fn is_registered(&self, id: &str) -> bool {
            key_path(&self.registry, id)
                .is_ok_and(|path| RegKey::predef(HKEY_CURRENT_USER).open_subkey(path).is_ok())
        }

        pub(super) fn register(&self, direct: &Direct, file: &Path) -> Result<()> {
            let path = key_path(&self.registry, &direct.id)?;
            let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(path)?;
            // Running browsers react to every change. The version comes last, because nothing
            // happens until it is higher.
            key.set_value("path", &file.to_string_lossy().replace('/', "\\"))?;
            key.set_value("version", &direct.version)?;
            Ok(())
        }

        pub(super) fn unregister(&self, id: &str) -> Result<()> {
            match RegKey::predef(HKEY_CURRENT_USER).delete_subkey(key_path(&self.registry, id)?) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            }
        }
    }
}

#[cfg(not(windows))]
impl Sideload {
    fn is_registered(&self, _: &str) -> bool {
        false
    }

    fn register(&self, _: &Direct, _: &Path) -> Result<()> {
        Err(crate::error::err("direct", &self.registry))
    }

    fn unregister(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::package::tests::temp;
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    #[test]
    fn registers_updates_and_removes() {
        let dir = temp("sideload");
        let registry = format!(r"Software\extension-manager-test-{}", std::process::id());
        let user = RegKey::predef(HKEY_CURRENT_USER);
        user.create_subkey(format!(r"{registry}\other")).unwrap();
        let extension = dir.join("extension");
        fs::create_dir(&extension).unwrap();
        let manifest = |version: &str| {
            let text = format!(r#"{{"manifest_version":3,"name":"A","version":"{version}"}}"#);
            fs::write(extension.join("manifest.json"), text).unwrap();
        };
        let sideload = Sideload::new(dir.join("direct"), &registry);
        let value = |id: &str, name: &str| -> String {
            user.open_subkey(format!(r"{registry}\{id}")).unwrap().get_value(name).unwrap()
        };

        manifest("1.0");
        let first = sideload.install(&extension, None, "a").unwrap();
        assert_eq!(value(&first.id, "version"), "1.0");
        assert!(Path::new(&value(&first.id, "path")).exists());
        assert!(sideload.is_current(&first, "a") && !sideload.is_current(&first, "b"));

        manifest("0.9");
        let second = sideload.install(&extension, Some(&first), "b").unwrap();
        assert_eq!((&second.id, second.version.as_str()), (&first.id, "1.0.0.1"));
        assert_eq!(value(&first.id, "version"), "1.0.0.1");
        // The key and one package
        assert_eq!(fs::read_dir(dir.join("direct")).unwrap().count(), 2);

        sideload.remove(&second).unwrap();
        assert!(user.open_subkey(format!(r"{registry}\{}", first.id)).is_err());
        assert!(user.open_subkey(format!(r"{registry}\other")).is_ok());
        assert_eq!(fs::read_dir(dir.join("direct")).unwrap().count(), 0);
        for id in ["", "other", r"..\other"] {
            assert!(sideload.remove(&Direct { id: id.into(), ..Default::default() }).is_err());
        }
        user.delete_subkey_all(&registry).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
