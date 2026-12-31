//! Reads extension packages (zip, crx, xpi) and puts them into the storage folder.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use base64::{Engine, prelude::BASE64_STANDARD};
use serde_json::Value;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::error::{Result, err};
use crate::github::Browser;

const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;
const MAX_ICON: u64 = 512 * 1024;

pub struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    /// Folder inside the archive that holds manifest.json: "" or "folder/".
    root: String,
    /// Usually manifest.json, some projects have another one for Firefox next to it
    manifest_name: &'static str,
    manifest: Value,
}

impl<'a> Package<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self> {
        Self::open_first(bytes, |_| true)
    }

    /// Opens the extension closest to the top among the folders that qualify.
    fn open_first(bytes: &'a [u8], qualifies: impl Fn(&str) -> bool) -> Result<Self> {
        // A crx file is a zip behind a signature header, which the zip reader skips.
        let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| err("badPackage", e))?;
        let mut roots: Vec<String> = archive
            .file_names()
            .filter_map(|name| name.ok()?.strip_suffix("manifest.json").map(str::to_owned))
            .filter(|root| (root.is_empty() || root.ends_with('/')) && qualifies(root))
            .collect();
        roots.sort_by_key(|root| root.matches('/').count());
        for root in roots {
            if let Some(manifest) = read_manifest(&mut archive, &format!("{root}manifest.json")) {
                return Ok(Self { archive, root, manifest_name: "manifest.json", manifest });
            }
        }
        Err(err("noManifest", ""))
    }

    /// Opens a folder in the archive of a repository, or the first extension inside that folder.
    pub fn open_folder(bytes: &'a [u8], folder: &str, browser: Browser) -> Result<Self> {
        let inside = |root: &str| {
            let root = root.split_once('/').map_or("", |(_, path)| path);
            folder.is_empty() || root.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
        };
        let Self { mut archive, root, manifest_name, manifest } = Self::open_first(bytes, inside)?;
        let names: &[&'static str] = match browser {
            Browser::Chromium => &["manifest.chrome.json", "manifest-chrome.json", "manifest_chrome.json"],
            Browser::Firefox => {
                &["manifest.firefox.json", "manifest-firefox.json", "manifest_firefox.json", "manifest_ff.json"]
            }
        };
        for manifest_name in names.iter().copied() {
            if let Some(manifest) = read_manifest(&mut archive, &format!("{root}{manifest_name}")) {
                return Ok(Self { archive, root, manifest_name, manifest });
            }
        }
        Ok(Self { archive, root, manifest_name, manifest })
    }

    /// The folder in the repository, for packages from `open_folder`.
    pub fn folder(&self) -> &str {
        self.root.split_once('/').map_or("", |(_, folder)| folder.trim_end_matches('/'))
    }

    /// A file the extension needs that is not there, because the code has not been built.
    pub fn missing_file(&self) -> Option<String> {
        let files: HashSet<String> = self.archive.file_names().flatten().map(|n| n.to_lowercase()).collect();
        let manifest = &self.manifest;
        let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
        let mut needed = vec![
            manifest["background"]["service_worker"].clone(),
            manifest["background"]["page"].clone(),
            manifest["action"]["default_popup"].clone(),
            manifest["browser_action"]["default_popup"].clone(),
            manifest["options_ui"]["page"].clone(),
        ];
        needed.extend(list(&manifest["background"]["scripts"]));
        for script in list(&manifest["content_scripts"]) {
            needed.extend(list(&script["js"]));
            needed.extend(list(&script["css"]));
        }
        needed.iter().filter_map(Value::as_str).find_map(|file| {
            let path = file.split(['?', '#']).next()?.trim_start_matches("./").trim_start_matches('/');
            let exists = path.is_empty() || files.contains(&format!("{}{path}", self.root).to_lowercase());
            (!exists).then(|| file.to_owned())
        })
    }

    /// Name of an entry in the installed extension. `None` if it is left out.
    fn target_name(&self, name: &str) -> Option<String> {
        let name = name.strip_prefix(&self.root)?;
        match name {
            "" => None,
            name if name == self.manifest_name => Some("manifest.json".into()),
            "manifest.json" => None,
            name => Some(name.into()),
        }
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

    fn target_names(&self) -> HashMap<String, String> {
        let names = self.archive.file_names().flatten();
        names.filter_map(|name| Some((name.to_string(), self.target_name(&name)?))).collect()
    }

    fn extract(&mut self, target: &Path) -> Result<()> {
        fs::create_dir_all(target)?;
        let names = self.target_names();
        let mut budget = MAX_UNPACKED;
        for i in 0..self.archive.len() {
            let mut entry = self.archive.by_index(i).map_err(|e| err("badPackage", e))?;
            if !entry.is_file() {
                continue;
            }
            // Checks for paths that lead out of the folder
            entry.enclosed_name().ok_or_else(|| err("badPackage", "unsafe path"))?;
            let name = entry.name().map_err(|e| err("badPackage", e))?.into_owned();
            let Some(name) = names.get(&name) else { continue };
            // Chromium refuses to load a folder with other names that start like this,
            // such as the store signatures in _metadata
            if name.starts_with('_') && !name.starts_with("_locales/") {
                continue;
            }
            let path = target.join(name);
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
        let names = self.target_names();
        let mut budget = MAX_UNPACKED;
        for i in 0..self.archive.len() {
            let mut entry = self.archive.by_index(i).map_err(|e| err("badPackage", e))?;
            let name = entry.name().map_err(|e| err("badPackage", e))?.into_owned();
            let Some(name) = names.get(&name) else { continue };
            if !entry.is_file() {
                continue;
            }
            writer.start_file(name.as_str(), SimpleFileOptions::default()).map_err(|e| err("io", e))?;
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

fn read_manifest(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Value> {
    // Websites also have a manifest.json, but without a manifest_version
    read_json(archive, name).filter(|manifest| manifest["manifest_version"].is_number())
}

fn read_json(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Value> {
    let bytes = read_entry(archive, name, 8 * 1024 * 1024)?;
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()
}

/// Adds a folder to an archive, without the files and folders that `include` rejects.
pub fn add_dir(
    writer: &mut ZipWriter<Cursor<Vec<u8>>>,
    dir: &Path,
    prefix: &str,
    include: &dyn Fn(&str) -> bool,
) -> Result<()> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?.map(|entry| Ok(entry?.path())).collect::<Result<_>>()?;
    entries.sort();
    for path in entries {
        let file_name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = if prefix.is_empty() { file_name.into_owned() } else { format!("{prefix}/{file_name}") };
        let kind = fs::symlink_metadata(&path)?;
        if !include(&name) {
            continue;
        }
        if kind.is_dir() {
            add_dir(writer, &path, &name, include)?;
        } else if kind.is_file() {
            writer.start_file(name.as_str(), SimpleFileOptions::default()).map_err(|e| err("io", e))?;
            writer.write_all(&fs::read(&path)?)?;
        }
    }
    Ok(())
}

pub fn file_names(bytes: &[u8]) -> Result<Vec<String>> {
    let archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| err("badPackage", e))?;
    Ok(archive.file_names().flatten().map(|name| name.to_string()).collect())
}

/// Unpacks the archive of a repository without its top folder.
pub fn unpack_repo(bytes: &[u8], target: &Path) -> Result<()> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| err("badPackage", e))?;
    let mut budget = MAX_UNPACKED;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| err("badPackage", e))?;
        let path = entry.enclosed_name().ok_or_else(|| err("badPackage", "unsafe path"))?;
        if !entry.is_file() {
            continue;
        }
        let path = target.join(path.components().skip(1).collect::<PathBuf>());
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        budget -= copy_limited(&mut entry, &mut File::create(&path)?, budget)?;
    }
    Ok(())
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
    fn opens_repository_folders() {
        let manifest = |script: &str| {
            format!(r#"{{"manifest_version":3,"name":"A","version":"1","content_scripts":[{{"js":["{script}"]}}]}}"#)
        };
        let (chrome, firefox) = (manifest("/js/a.js"), manifest("js/b.js?x"));
        let bytes = archive(&[
            ("repo-1/site/manifest.json", r#"{"name":"website"}"#),
            ("repo-1/ext/src/manifest.json", &chrome),
            ("repo-1/ext/src/manifest_ff.json", &firefox),
            ("repo-1/ext/src/js/A.js", "a"),
            ("repo-1/ext/src/_config.yml", ""),
            ("repo-1/README.md", ""),
        ]);
        let mut package = Package::open_folder(&bytes, "", Browser::Chromium).unwrap();
        assert_eq!(package.folder(), "ext/src");
        assert_eq!(package.missing_file(), None);
        let dir = temp("folder");
        package.unpack(&dir.join("chromium")).unwrap();
        assert!(dir.join("chromium/js/A.js").exists());
        assert!(!dir.join("chromium/_config.yml").exists());

        let mut package = Package::open_folder(&bytes, "ext/src", Browser::Firefox).unwrap();
        assert_eq!(package.missing_file().as_deref(), Some("js/b.js?x"));
        package.save(&dir.join("a.xpi")).unwrap();
        let saved = fs::read(dir.join("a.xpi")).unwrap();
        assert_eq!(Package::open(&saved).unwrap().missing_file().as_deref(), Some("js/b.js?x"));

        let error = |folder| Package::open_folder(&bytes, folder, Browser::Chromium).err().unwrap().code;
        assert_eq!(error("site"), "noManifest");
        assert_eq!(error("ex"), "noManifest");
        assert_eq!(Package::open_folder(&bytes, "ext", Browser::Chromium).unwrap().folder(), "ext/src");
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
