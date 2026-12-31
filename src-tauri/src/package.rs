//! Reads extension packages (zip, crx, xpi) and puts them into the storage folder.

use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use base64::{Engine, prelude::BASE64_STANDARD};
use serde_json::Value;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::error::{Result, err};

const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;
const MAX_ICON: u64 = 512 * 1024;

pub struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    /// Folder inside the archive that holds manifest.json: "" or "folder/".
    root: String,
    manifest: Value,
}

impl<'a> Package<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self> {
        // A crx file is a zip behind a signature header, which the zip reader skips.
        let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| err("badPackage", e))?;
        let root = archive
            .file_names()
            .filter_map(|name| name.ok()?.strip_suffix("manifest.json").map(str::to_owned))
            .filter(|root| root.is_empty() || root.ends_with('/'))
            .min_by_key(|root| root.matches('/').count())
            .ok_or_else(|| err("noManifest", ""))?;
        let manifest = read_json(&mut archive, &format!("{root}manifest.json"))
            .filter(|m| m["manifest_version"].is_number())
            .ok_or_else(|| err("noManifest", ""))?;
        Ok(Self { archive, root, manifest })
    }

    pub fn version(&self) -> String {
        self.manifest["version"].as_str().unwrap_or("?").to_owned()
    }

    pub fn name(&mut self) -> Option<String> {
        self.localized("name")
    }

    pub fn description(&mut self) -> Option<String> {
        self.localized("description")
    }

    /// Whether Mozilla signed the package, so that Firefox keeps it installed.
    pub fn is_signed(&self) -> bool {
        self.root.is_empty()
            && self
                .archive
                .file_names()
                .flatten()
                .any(|name| name == "META-INF/mozilla.rsa" || name == "META-INF/cose.sig")
    }

    /// Firefox has no extension service workers, so such a package needs a script fallback.
    pub fn runs_in_firefox(&self) -> bool {
        let background = &self.manifest["background"];
        background["service_worker"].is_null()
            || !background["scripts"].is_null()
            || !background["page"].is_null()
    }

    /// The icon closest to 48 pixels or larger, as a data URL.
    pub fn icon(&mut self) -> Option<String> {
        let mut icons: Vec<(u32, String)> = self.manifest["icons"]
            .as_object()?
            .iter()
            .filter_map(|(size, path)| Some((size.parse().ok()?, path.as_str()?.to_owned())))
            .collect();
        icons.sort();
        let (_, path) = icons.iter().find(|(size, _)| *size >= 48).or(icons.last())?;
        let mime = match path.rsplit('.').next()?.to_lowercase().as_str() {
            "png" => "image/png",
            "svg" => "image/svg+xml",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            _ => return None,
        };
        let path = format!("{}{}", self.root, path.trim_start_matches("./").trim_start_matches('/'));
        let bytes = read_entry(&mut self.archive, &path, MAX_ICON)?;
        Some(format!("data:{mime};base64,{}", BASE64_STANDARD.encode(bytes)))
    }

    /// Resolves `__MSG_key__` with the default locale of the extension.
    fn localized(&mut self, field: &str) -> Option<String> {
        let text = self.manifest[field].as_str()?.to_owned();
        let Some(key) = text.strip_prefix("__MSG_").and_then(|t| t.strip_suffix("__")) else {
            return Some(text);
        };
        let locale = self.manifest["default_locale"].as_str()?;
        let path = format!("{}_locales/{locale}/messages.json", self.root);
        let messages = read_json(&mut self.archive, &path)?;
        let (_, message) = messages.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?;
        message["message"].as_str().map(str::to_owned)
    }

    /// Unpacks into `dir`, replacing what is there. The folder keeps its path, because
    /// Chromium derives the extension's ID, and with it its settings, from that path.
    pub fn unpack(&mut self, dir: &Path) -> Result<()> {
        let staging = sibling(dir, "new");
        let previous = sibling(dir, "old");
        remove_dir(&staging)?;
        remove_dir(&previous)?;
        if let Err(e) = self.extract(&staging) {
            let _ = remove_dir(&staging);
            return Err(e);
        }
        let replacing = dir.exists();
        if replacing && let Err(e) = fs::rename(dir, &previous) {
            let _ = remove_dir(&staging);
            return Err(err("inUse", e));
        }
        if let Err(e) = fs::rename(&staging, dir) {
            if replacing {
                let _ = fs::rename(&previous, dir);
            }
            let _ = remove_dir(&staging);
            return Err(e.into());
        }
        let _ = remove_dir(&previous);
        Ok(())
    }

    fn extract(&mut self, target: &Path) -> Result<()> {
        fs::create_dir_all(target)?;
        let mut budget = MAX_UNPACKED;
        for i in 0..self.archive.len() {
            let mut entry = self.archive.by_index(i).map_err(|e| err("badPackage", e))?;
            if !entry.is_file() {
                continue;
            }
            let path = entry.enclosed_name().ok_or_else(|| err("badPackage", "unsafe path"))?;
            let Ok(path) = path.strip_prefix(&self.root) else { continue };
            // Store signatures; Chromium refuses to load a folder that contains them
            if path.starts_with("_metadata") {
                continue;
            }
            let path = target.join(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let written = copy_limited(&mut entry, &mut File::create(&path)?, budget)?;
            budget -= written;
        }
        Ok(())
    }

    /// Saves the package as a single file with manifest.json at the top, as Firefox needs it.
    pub fn save(&mut self, file: &Path) -> Result<()> {
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let staging = sibling(file, "new");
        let result = self.write_file(&staging).and_then(|()| {
            fs::rename(&staging, file).map_err(|e| err("inUse", e))
        });
        if result.is_err() {
            let _ = fs::remove_file(&staging);
        }
        result
    }

    fn write_file(&mut self, target: &Path) -> Result<()> {
        if self.root.is_empty() {
            fs::write(target, self.archive.clone().into_inner().into_inner())?;
            return Ok(());
        }
        let mut writer = ZipWriter::new(File::create(target)?);
        let mut budget = MAX_UNPACKED;
        for i in 0..self.archive.len() {
            let mut entry = self.archive.by_index(i).map_err(|e| err("badPackage", e))?;
            let name = entry.name().map_err(|e| err("badPackage", e))?.into_owned();
            let Some(name) = name.strip_prefix(&self.root) else { continue };
            if !entry.is_file() || name.is_empty() {
                continue;
            }
            writer.start_file(name, SimpleFileOptions::default()).map_err(|e| err("io", e))?;
            let written = copy_limited(&mut entry, &mut writer, budget)?;
            budget -= written;
        }
        writer.finish().map_err(|e| err("io", e))?;
        Ok(())
    }
}

fn copy_limited(from: &mut impl Read, to: &mut impl Write, limit: u64) -> Result<u64> {
    let written = std::io::copy(&mut from.take(limit + 1), to).map_err(|e| err("badPackage", e))?;
    if written > limit { Err(err("badPackage", "too large")) } else { Ok(written) }
}

fn read_entry(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str, limit: u64) -> Option<Vec<u8>> {
    let entry = archive.by_name(name).ok()?;
    let mut bytes = Vec::new();
    entry.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn read_json(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Value> {
    let bytes = read_entry(archive, name, 8 * 1024 * 1024)?;
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()
}

/// "folder/name" → "folder/name.suffix"
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

pub fn remove_dir(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn archive(files: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in files {
            writer.start_file(*name, SimpleFileOptions::default()).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    pub fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("extension-manager-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const MANIFEST: &str = r#"{"manifest_version":3,"name":"__MSG_extName__","default_locale":"en","version":"1.2"}"#;

    #[test]
    fn unpacks_nested_folder_and_removes_old_files() {
        let dir = temp("unpack");
        let target = dir.join("chromium");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("stale.js"), "old").unwrap();

        let bytes = archive(&[
            ("ext/manifest.json", MANIFEST),
            ("ext/_locales/en/messages.json", r#"{"extname":{"message":"Hello"}}"#),
            ("ext/js/a.js", "new"),
            ("ext/_metadata/verified_contents.json", "x"),
            ("other/manifest.json/readme", "x"),
        ]);
        let mut package = Package::open(&bytes).unwrap();
        assert_eq!(package.name().as_deref(), Some("Hello"));
        assert_eq!(package.version(), "1.2");
        assert!(!package.is_signed());
        package.unpack(&target).unwrap();

        assert!(target.join("manifest.json").exists());
        assert_eq!(fs::read_to_string(target.join("js/a.js")).unwrap(), "new");
        assert!(!target.join("stale.js").exists());
        assert!(!target.join("_metadata").exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_crx() {
        let mut bytes = b"Cr24\x03\0\0\0\x04\0\0\0abcd".to_vec();
        bytes.extend(archive(&[("manifest.json", r#"{"manifest_version":3,"name":"A","version":"3"}"#)]));
        assert_eq!(Package::open(&bytes).unwrap().version(), "3");
    }

    #[test]
    fn saves_for_firefox() {
        let dir = temp("save");
        let file = dir.join("firefox/a.xpi");

        // Signed files have to stay byte for byte the same
        let signed = archive(&[("manifest.json", MANIFEST), ("META-INF/mozilla.rsa", "s")]);
        let mut package = Package::open(&signed).unwrap();
        assert!(package.is_signed());
        package.save(&file).unwrap();
        assert_eq!(fs::read(&file).unwrap(), signed);

        let nested = archive(&[("ext/manifest.json", MANIFEST), ("ext/a.js", "a")]);
        Package::open(&nested).unwrap().save(&file).unwrap();
        let saved = fs::read(&file).unwrap();
        let package = Package::open(&saved).unwrap();
        assert_eq!(package.root, "");
        assert!(package.archive.file_names().flatten().any(|n| n == "a.js"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_bad_packages() {
        assert_eq!(Package::open(b"nope").err().unwrap().code, "badPackage");
        assert_eq!(Package::open(&archive(&[("a.js", "")])).err().unwrap().code, "noManifest");

        let dir = temp("escape");
        let bytes = archive(&[("manifest.json", MANIFEST), ("../evil.js", "x")]);
        assert!(Package::open(&bytes).unwrap().unpack(&dir.join("chromium")).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn knows_firefox_compatibility() {
        let check = |background: &str| {
            let manifest = format!(r#"{{"manifest_version":3,"version":"1","background":{background}}}"#);
            Package::open(&archive(&[("manifest.json", &manifest)])).unwrap().runs_in_firefox()
        };
        assert!(!check(r#"{"service_worker":"a.js"}"#));
        assert!(check(r#"{"service_worker":"a.js","scripts":["a.js"]}"#));
        assert!(check("null"));
    }
}
