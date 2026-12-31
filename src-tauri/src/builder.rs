//! Builds extensions whose repository only contains uncompiled code.
//! The user enters the command, which then runs code of the project on this computer.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::error::{Result, err};
use crate::package::{file_names, remove_dir, unpack_repo};

const TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Runs the command at the top of the repository. Returns the folder it created, which is found
/// automatically if it is empty, in the same layout as the repository archive.
pub fn build(repo_archive: &[u8], command: &str, folder: &str) -> Result<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("extension-manager-build-{}", std::process::id()));
    remove_dir(&dir)?;
    let result = build_in(&dir, repo_archive, command, folder);
    let _ = remove_dir(&dir);
    result
}

fn build_in(dir: &Path, repo_archive: &[u8], command: &str, folder: &str) -> Result<Vec<u8>> {
    let repo = dir.join("repo");
    unpack_repo(repo_archive, &repo)?;
    let log = dir.join("build.log");
    let output = File::create(&log)?;
    let mut child = shell(command)
        .current_dir(&repo)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output)
        .spawn()?;

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > TIMEOUT {
            stop(&mut child);
            return Err(err("buildFailed", "timeout"));
        }
        thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let log = fs::read(&log).unwrap_or_default();
        return Err(err("buildFailed", last_lines(&String::from_utf8_lossy(&log))));
    }
    let folder = match folder {
        "" => find_output(&repo, repo_archive)?,
        folder => folder.to_owned(),
    };
    let built = folder.split('/').fold(repo, |path, part| path.join(part));
    if !built.is_dir() {
        return Err(err("noFolder", folder));
    }
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let prefix = if folder.is_empty() { "build".to_owned() } else { format!("build/{folder}") };
    add_dir(&mut writer, &built, &prefix)?;
    Ok(writer.finish().map_err(|e| err("io", e))?.into_inner())
}

/// The folder closest to the top whose manifest.json did not exist before the build.
fn find_output(repo: &Path, repo_archive: &[u8]) -> Result<String> {
    let known: HashSet<String> = file_names(repo_archive)?
        .iter()
        .filter_map(|name| Some(name.split_once('/')?.1.to_owned()))
        .collect();
    let mut level = vec![String::new()];
    while !level.is_empty() {
        let mut next = Vec::new();
        for folder in &level {
            let path = folder.split('/').fold(repo.to_owned(), |path, part| path.join(part));
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let inner = if folder.is_empty() { name.clone() } else { format!("{folder}/{name}") };
                let kind = entry.file_type()?;
                if kind.is_dir() && name != "node_modules" && name != ".git" {
                    next.push(inner);
                } else if kind.is_file()
                    && name == "manifest.json"
                    && !known.contains(&inner)
                    && fs::read_to_string(entry.path()).is_ok_and(|text| text.contains("\"manifest_version\""))
                {
                    return Ok(folder.clone());
                }
            }
        }
        next.sort();
        level = next;
    }
    Err(err("noOutput", ""))
}

#[cfg(windows)]
fn shell(command: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut shell = Command::new("cmd");
    shell.raw_arg(format!("/D /S /C \"{command}\"")).creation_flags(CREATE_NO_WINDOW);
    shell
}

#[cfg(not(windows))]
fn shell(command: &str) -> Command {
    use std::os::unix::process::CommandExt;
    let mut shell = Command::new("sh");
    shell.args(["-c", command]).process_group(0);
    shell
}

/// Ends the command together with everything it started.
fn stop(child: &mut Child) {
    let id = child.id().to_string();
    let _ = if cfg!(windows) {
        shell(&format!("taskkill /T /F /PID {id}")).status()
    } else {
        shell(&format!("kill -9 -{id}")).status()
    };
    let _ = child.kill();
    let _ = child.wait();
}

fn last_lines(log: &str) -> String {
    let lines: Vec<&str> = log.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let text = lines[lines.len().saturating_sub(4)..].join(" ");
    let start = text.char_indices().rev().nth(299).map_or(0, |(i, _)| i);
    text[start..].to_owned()
}

fn add_dir(writer: &mut ZipWriter<Cursor<Vec<u8>>>, dir: &Path, prefix: &str) -> Result<()> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?.map(|entry| Ok(entry?.path())).collect::<Result<_>>()?;
    entries.sort();
    for path in entries {
        let file_name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let name = format!("{prefix}/{file_name}");
        let kind = fs::symlink_metadata(&path)?;
        if kind.is_dir() && file_name != "node_modules" {
            add_dir(writer, &path, &name)?;
        } else if kind.is_file() {
            writer.start_file(name.as_str(), options).map_err(|e| err("io", e))?;
            writer.write_all(&fs::read(&path)?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Browser;
    use crate::package::{Package, tests::archive};

    #[test]
    fn builds() {
        let manifest = r#"{"manifest_version":3,"name":"A","version":"7"}"#;
        let repo = archive(&[("repo-1/src/m.json", manifest), ("repo-1/node_modules/x", "")]);
        let command = if cfg!(windows) {
            r#"cd src && mkdir "out dir" && copy m.json "out dir\manifest.json""#
        } else {
            r#"cd src && mkdir "out dir" && cp m.json "out dir/manifest.json""#
        };
        let built = build(&repo, command, "src/out dir").unwrap();
        let package = Package::open_folder(&built, "src/out dir", Browser::Chromium).unwrap();
        assert_eq!(package.version(), "7");
        let built = build(&repo, command, "").unwrap();
        assert_eq!(Package::open_folder(&built, "", Browser::Chromium).unwrap().folder(), "src/out dir");
        assert_eq!(build(&repo, "echo ok", "").unwrap_err().code, "noOutput");

        assert_eq!(build(&repo, "echo ok", "missing").unwrap_err().code, "noFolder");
        let error = build(&repo, "echo Something broke && exit 3", "src").unwrap_err();
        assert_eq!((error.code, error.detail.as_str()), ("buildFailed", "Something broke"));
    }

    #[test]
    fn shortens_logs() {
        assert_eq!(last_lines("a\n\nb\nc\nd\ne\n"), "b c d e");
        assert_eq!(last_lines(&"ä".repeat(500)).chars().count(), 300);
        assert_eq!(last_lines(""), "");
    }
}
