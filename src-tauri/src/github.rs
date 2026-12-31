//! Reads releases from the GitHub API and picks the download for each browser.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result, err};

const API: &str = "https://api.github.com/repos";
const USER_AGENT: &str = concat!("extension-manager/", env!("CARGO_PKG_VERSION"));
const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Browser {
    Chromium,
    Firefox,
}

#[derive(Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub name: Option<String>,
    #[serde(default)]
    pub draft: bool,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub id: u64,
    pub name: String,
    pub updated_at: String,
    pub digest: Option<String>,
    pub browser_download_url: String,
}

impl Asset {
    /// Changes whenever the file changes, even if the release keeps its tag.
    pub fn fingerprint(&self) -> String {
        self.digest.clone().unwrap_or_else(|| format!("{}@{}", self.id, self.updated_at))
    }
}

impl Release {
    /// The version in the tag or, for rolling tags such as "latest", in the title.
    pub fn version(&self) -> String {
        find_version(&self.tag_name)
            .or_else(|| self.name.as_deref().and_then(find_version))
            .unwrap_or_else(|| self.tag_name.clone())
    }

    pub fn asset_for(&self, browser: Browser) -> Option<&Asset> {
        self.assets
            .iter()
            .filter_map(|asset| Some((score(&asset.name, browser)?, asset)))
            .max_by(|(a, x), (b, y)| {
                a.cmp(b).then_with(|| (y.name.len(), &y.name).cmp(&(x.name.len(), &x.name)))
            })
            .map(|(_, asset)| asset)
    }
}

/// Finds the first dotted number, e.g. "1.2.0" in "my-extension v1.2.0 (latest build)".
fn find_version(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .map(|part| part.trim_matches('.'))
        .find(|part| part.contains('.'))
        .map(str::to_owned)
}

/// How well a file suits a browser, best last. `None` means it does not.
fn score(name: &str, browser: Browser) -> Option<impl Ord + use<>> {
    let (stem, extension) = name.rsplit_once('.')?;
    let words = words(stem);
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    let stem = stem.to_lowercase();

    if has(&["safari", "thunderbird"]) {
        return None;
    }
    let chrome = stem.contains("chrom");
    // Builds for one browser can lack features in the others
    let relative = has(&["edge", "brave", "opera", "vivaldi"]);
    let firefox = stem.contains("firefox") || stem.contains("mozilla") || has(&["gecko", "ff", "amo"]);
    let (this, other) = match browser {
        Browser::Chromium => (chrome || relative, firefox),
        Browser::Firefox => (firefox, chrome || relative),
    };
    let elsewhere = has(&["windows", "win", "win32", "win64", "linux", "macos", "darwin", "android", "ios"]);
    let only_relative = relative && !chrome;

    let kind = match (extension.to_lowercase().as_str(), browser) {
        // Some projects call the finished extension "source", so it is the last resort
        ("zip", _) if has(&["source", "sources", "src"]) => (this && !other).then_some(1)?,
        ("xpi", Browser::Firefox) => 6,
        ("zip" | "crx", Browser::Chromium) if only_relative && !other => 2,
        ("zip", _) if this && !other => 5,
        ("crx", Browser::Chromium) => 4,
        ("zip", _) if this == other && !elsewhere => 3,
        _ => return None,
    };
    let (mv2, mv3) = (has(&["mv2"]), has(&["mv3"]));
    let (current, preferred) = match browser {
        // Chrome no longer runs Manifest V2
        Browser::Chromium => (!mv2, mv3),
        Browser::Firefox => (true, !mv3),
    };
    let stable = !has(&["alpha", "beta", "nightly", "canary", "dev", "debug", "automation"]);
    Some((current, stable, kind, preferred))
}

/// "ChromeExtension-mv3_v1" → chrome, extension, mv3, v1
fn words(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut previous = ' ';
    for c in text.chars() {
        if !c.is_ascii_alphanumeric() || (previous.is_ascii_lowercase() && c.is_ascii_uppercase()) {
            words.push(String::new());
        }
        if c.is_ascii_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.push(c.to_ascii_lowercase());
        }
        previous = c;
    }
    words
}

/// Accepts "owner/name" and any GitHub link into the repository.
pub fn parse_repo(input: &str) -> Result<String> {
    let invalid = || err("invalidRepo", input);
    let path = input.trim();
    let path = path.strip_prefix("https://").or_else(|| path.strip_prefix("http://")).unwrap_or(path);
    let path = path.strip_prefix("www.").unwrap_or(path);
    let path = path.strip_prefix("github.com/").unwrap_or(path);
    let path = path.split(['?', '#']).next().unwrap_or_default();

    let mut parts = path.split('/');
    let (Some(owner), Some(name)) = (parts.next(), parts.next()) else { return Err(invalid()) };
    let name = name.strip_suffix(".git").unwrap_or(name);

    let owner_ok = !owner.is_empty() && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let name_ok = !name.is_empty()
        && !name.starts_with("..")
        && name != "."
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if owner_ok && name_ok { Ok(format!("{owner}/{name}")) } else { Err(invalid()) }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .into()
}

fn request_error(e: ureq::Error) -> Error {
    match e {
        ureq::Error::StatusCode(404) => err("notFound", ""),
        ureq::Error::StatusCode(403 | 429) => err("rateLimit", ""),
        e => err("network", e),
    }
}

fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T> {
    agent()
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .and_then(|mut response| response.body_mut().read_json())
        .map_err(request_error)
}

/// The latest release, or the newest pre-release if there is nothing else.
pub fn latest_release(repo: &str) -> Result<Release> {
    match get_json(&format!("{API}/{repo}/releases/latest")) {
        Err(e) if e.code == "notFound" => {
            let releases: Vec<Release> = get_json(&format!("{API}/{repo}/releases?per_page=10"))?;
            releases.into_iter().find(|r| !r.draft).ok_or_else(|| err("noRelease", ""))
        }
        result => result,
    }
}

pub fn download(asset: &Asset) -> Result<Vec<u8>> {
    let bytes = agent()
        .get(&asset.browser_download_url)
        .call()
        .and_then(|mut r| r.body_mut().with_config().limit(MAX_DOWNLOAD).read_to_vec())
        .map_err(request_error)?;
    if let Some(expected) = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")) {
        let actual: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(err("checksum", &asset.name));
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, title: &str, assets: &[&str]) -> Release {
        let assets = assets
            .iter()
            .map(|name| Asset {
                id: 1,
                name: name.to_string(),
                updated_at: String::new(),
                digest: None,
                browser_download_url: String::new(),
            })
            .collect();
        Release { tag_name: tag.into(), name: Some(title.into()), draft: false, assets }
    }

    fn picks(assets: &[&str]) -> (Option<String>, Option<String>) {
        let release = release("v1", "", assets);
        let pick = |browser| release.asset_for(browser).map(|a| a.name.clone());
        (pick(Browser::Chromium), pick(Browser::Firefox))
    }

    #[test]
    fn picks_the_file_for_each_browser() {
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            picks(&["a-chrome.zip", "a-firefox.zip", "a-firefox.xpi", "updates.json"]),
            (some("a-chrome.zip"), some("a-firefox.xpi"))
        );
        assert_eq!(picks(&["a-chrome.zip", "a-firefox.zip"]), (some("a-chrome.zip"), some("a-firefox.zip")));
        assert_eq!(picks(&["a.zip", "a-src.zip"]), (some("a.zip"), some("a.zip")));
        assert_eq!(picks(&["knowledge.crx", "a.xpi"]), (some("knowledge.crx"), some("a.xpi")));
        assert_eq!(picks(&["a-chrome.zip"]), (some("a-chrome.zip"), None));
        assert_eq!(picks(&["A-chrome-source.zip"]), (some("A-chrome-source.zip"), None));
        assert_eq!(picks(&["a-chrome-source.zip", "a.zip"]), (some("a.zip"), some("a.zip")));
        assert_eq!(picks(&["a-source.zip"]), (None, None));
        assert_eq!(picks(&["readme.txt", "checksums"]), (None, None));
    }

    /// File lists of real releases
    #[test]
    fn picks_from_real_releases() {
        for (files, chromium, firefox) in [
            ("singlefile-extension-chromium.zip singlefile-extension-edge.zip", "singlefile-extension-chromium.zip", ""),
            ("singlefile-extension-firefox.zip singlefile-extension-source.zip", "", "singlefile-extension-firefox.zip"),
            ("uBOLite_1.chromium.zip uBOLite_1.edge.zip uBOLite_1.firefox.signed.xpi uBOLite_1.safari.zip", "uBOLite_1.chromium.zip", "uBOLite_1.firefox.signed.xpi"),
            ("ChromeExtension.zip ChromeExtensionBeta.zip EdgeExtension.zip FirefoxExtension.zip FirefoxSignedInstaller.xpi SafariExtension.zip SourceCodeUseThisOne.zip", "ChromeExtension.zip", "FirefoxSignedInstaller.xpi"),
            ("EdgeExtension.zip SafariExtension.zip SourceCodeUseThisOne.zip", "EdgeExtension.zip", ""),
            ("darkreader-chrome-mv3.zip darkreader-chrome.zip darkreader-firefox.xpi darkreader-thunderbird.xpi", "darkreader-chrome-mv3.zip", "darkreader-firefox.xpi"),
            ("Violentmonkey-mv2-v2.50.0.crx Violentmonkey-mv3-v2.50.0.zip Violentmonkey-webext-v2.50.0.zip", "Violentmonkey-mv3-v2.50.0.zip", "Violentmonkey-webext-v2.50.0.zip"),
            ("stylus-chrome-mv3-v2.4.21-id.zip stylus-firefox-v2.4.21.zip stylus-mv2-v2.4.21-id.zip", "stylus-chrome-mv3-v2.4.21-id.zip", "stylus-firefox-v2.4.21.zip"),
            ("chrome-mv2.zip chrome-mv3.zip edge-mv2.zip edge-mv3.zip firefox.zip opera-mv2.zip opera-mv3.zip", "chrome-mv3.zip", "firefox.zip"),
            ("cat-catch-2.7.4-edge.crx cat-catch-2.7.4.crx cat-catch-2.7.4.firefox.xpi", "cat-catch-2.7.4.crx", "cat-catch-2.7.4.firefox.xpi"),
            ("chromium-without-katex-and-tiktoken.zip chromium.crx chromium.zip firefox-without-katex-and-tiktoken.zip firefox.zip safari.dmg", "chromium.zip", "firefox.zip"),
            ("ghostery-automation-chromium-1.zip ghostery-automation-firefox-1.zip ghostery-chromium-1.zip ghostery-firefox-1.zip ghostery-1.zip.asc", "ghostery-chromium-1.zip", "ghostery-firefox-1.zip"),
            ("read-frogextension-1-chrome.zip read-frogextension-1-edge.zip read-frogextension-1-firefox.zip read-frogextension-1-sources.zip", "read-frogextension-1-chrome.zip", "read-frogextension-1-firefox.zip"),
            ("chrome-mv3-prod.zip firefox-mv3-prod.zip safari-mv3-prod.zip", "chrome-mv3-prod.zip", "firefox-mv3-prod.zip"),
            ("TwitchNoSub-0.9.3.zip TwitchNoSub-firefox-0.9.3.xpi", "TwitchNoSub-0.9.3.zip", "TwitchNoSub-firefox-0.9.3.xpi"),
            ("SwitchyOmega_Chromium.crx proxy_switchyomega-2.5.20-an+fx.xpi", "SwitchyOmega_Chromium.crx", "proxy_switchyomega-2.5.20-an+fx.xpi"),
            ("chromium-release.zip chromium-release.zip.sha256 firefox-release.zip zeroomega-3.6.0.crx zeroomega-3.6.0.xpi", "chromium-release.zip", "zeroomega-3.6.0.xpi"),
            ("app-linux-x64.zip app-windows.zip app.crx", "app.crx", ""),
        ] {
            let files: Vec<&str> = files.split(' ').collect();
            let some = |name: &str| (!name.is_empty()).then(|| name.to_string());
            assert_eq!(picks(&files), (some(chromium), some(firefox)));
        }
    }

    #[test]
    fn finds_versions() {
        assert_eq!(release("v2.0.1", "Big one 3.0", &[]).version(), "2.0.1");
        assert_eq!(release("latest", "Open in Stream Tube v1.1.0 (latest build)", &[]).version(), "1.1.0");
        assert_eq!(release("nightly", "Nightly", &[]).version(), "nightly");
    }

    #[test]
    fn parses_repositories() {
        for input in [
            "o-1/my.ext",
            " https://github.com/o-1/my.ext ",
            "https://github.com/o-1/my.ext.git",
            "github.com/o-1/my.ext/releases/latest?x=1#y",
        ] {
            assert_eq!(parse_repo(input).unwrap(), "o-1/my.ext", "{input}");
        }
        for input in ["", "owner", "owner/", "owner/..", "../x", "https://example.com/a/b", "a b/c", "a/b\\c"] {
            assert!(parse_repo(input).is_err(), "{input}");
        }
    }
}
