use crate::wide;
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::Deserialize;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACE_FILE_FLAGS,
    ReplaceFileW,
};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows::core::PCWSTR;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const HOURLY_MS: u32 = 3_600_000;
const REPO: &str = "den-craft/ScannerRS";
const EXE: &str = "ScannerRS.exe";
const SIG: &str = "ScannerRS.exe.minisig";
const STAGE: &str = ".scanner-rs-update-";
const HELPER: &str = "apply.exe";
const BACKUP: &str = "previous.exe";
const READY: &str = "window-ready";
const HANDOFF: &str = "helper-ready";
const CLEANUP: &str = "cleanup";
const MAX_EXE: u64 = 64 * 1024 * 1024;
const MAX_SIG: u64 = 16 * 1024;
const STARTUP_LIMIT: Duration = Duration::from_secs(30);
const APPLY: &str = "--scanner-update-apply";
const START: &str = "--scanner-update-start";
const RECOVER: &str = "--scanner-update-recovered";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    pub date: String,
    pub notes: Vec<String>,
    bytes: u64,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    published_at: Option<String>,
    body: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
}

pub enum Check {
    Unchanged,
    Releases(Option<String>, Option<Release>),
}

#[derive(Default)]
pub enum Status {
    #[default]
    Idle,
    Downloading(u8),
    Applying,
    Failed,
}

pub struct Staged {
    folder: tempfile::TempDir,
    destination: PathBuf,
    version: Version,
}

pub struct Startup {
    pub path: Option<PathBuf>,
    pub validation: Option<PathBuf>,
    pub recovered: bool,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn key() -> Result<PublicKey> {
    let value = option_env!("SCANNER_RS_UPDATE_PUBLIC_KEY")
        .ok_or_else(|| invalid("Update public key is missing"))?;
    Ok(PublicKey::from_base64(value.trim())?)
}

pub fn enabled() -> bool {
    key().is_ok()
}

fn client(timeout: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(timeout)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

fn release_for(releases: Vec<GitHubRelease>, current: &Version) -> Option<Release> {
    releases
        .into_iter()
        .filter_map(|release| {
            if release.draft || release.prerelease {
                return None;
            }
            let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
            if !version.pre.is_empty()
                || version.cmp_precedence(current).is_le()
                || release.tag_name != format!("v{version}")
            {
                return None;
            }
            let bytes = release.assets.iter().find(|asset| asset.name == EXE)?.size;
            let signature = release.assets.iter().find(|asset| asset.name == SIG)?.size;
            if bytes == 0 || bytes > MAX_EXE || signature == 0 || signature > MAX_SIG {
                return None;
            }
            Some(Release {
                version,
                date: release
                    .published_at
                    .unwrap_or_default()
                    .split('T')
                    .next()
                    .unwrap_or("")
                    .into(),
                notes: paragraphs(release.body.as_deref().unwrap_or_default()),
                bytes,
            })
        })
        .max_by(|a, b| a.version.cmp_precedence(&b.version))
}

pub fn check(etag: Option<String>) -> Result<Check> {
    let agent = client(25);
    let mut request = agent
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases?per_page=30"
        ))
        .header(
            "User-Agent",
            concat!("ScannerRS/", env!("CARGO_PKG_VERSION")),
        )
        .header("Accept", "application/vnd.github+json");
    if let Some(etag) = etag {
        request = request.header("If-None-Match", etag);
    }
    let mut response = request.call()?;
    if response.status() == 304 {
        return Ok(Check::Unchanged);
    }
    if response.status() != 200 {
        return Err(invalid("Unexpected response from GitHub Releases").into());
    }
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut body = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut body)?;
    if body.len() > 2 * 1024 * 1024 {
        return Err(invalid("GitHub release list is too large").into());
    }
    let releases = serde_json::from_slice(&body)?;
    Ok(Check::Releases(
        etag,
        release_for(releases, &Version::parse(VERSION)?),
    ))
}

fn verified(bytes: &[u8], signature: &str, version: &Version) -> Result<()> {
    if version.cmp_precedence(&Version::parse(VERSION)?).is_le() || !version.pre.is_empty() {
        return Err(invalid("The update version is not newer").into());
    }
    let signature = Signature::decode(signature)?;
    key()?.verify(bytes, &signature, false)?;
    if signature.trusted_comment() != format!("ScannerRS.exe v{version}") {
        return Err(invalid("The signature is for a different file or version").into());
    }
    Ok(())
}

pub fn download(release: &Release, mut progress: impl FnMut(u8) -> bool) -> Result<Staged> {
    let agent = client(180);
    let url = format!(
        "https://github.com/{REPO}/releases/download/v{}",
        release.version
    );
    let mut signature = Vec::new();
    let mut response = agent.get(format!("{url}/{SIG}")).call()?;
    response
        .body_mut()
        .as_reader()
        .take(MAX_SIG + 1)
        .read_to_end(&mut signature)?;
    if signature.len() as u64 > MAX_SIG {
        return Err(invalid("The signature file is too large").into());
    }
    let signature = String::from_utf8(signature)?;
    let mut response = agent.get(format!("{url}/{EXE}")).call()?;
    let mut input = response.body_mut().as_reader().take(release.bytes + 1);
    let mut bytes = Vec::with_capacity(release.bytes as usize);
    let mut chunk = [0; 32 * 1024];
    let mut last = 0;
    loop {
        let count = input.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
        let percent = (bytes.len() as u64 * 100 / release.bytes).min(99) as u8;
        if percent != last {
            last = percent;
            if !progress(percent) {
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
        }
    }
    if bytes.len() as u64 != release.bytes {
        return Err(invalid("The update download has the wrong size").into());
    }
    verified(&bytes, &signature, &release.version)?;
    let destination = std::env::current_exe()?.canonicalize()?;
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("Missing application directory"))?;
    let folder = tempfile::Builder::new().prefix(STAGE).tempdir_in(parent)?;
    let mut file = fs::File::create(folder.path().join(EXE))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::write(folder.path().join(SIG), signature)?;
    fs::copy(&destination, folder.path().join(HELPER))?;
    Ok(Staged {
        folder,
        destination,
        version: release.version.clone(),
    })
}

impl Staged {
    pub fn handoff(self, path: Option<&Path>) -> Result<()> {
        let name = self
            .destination
            .file_name()
            .ok_or_else(|| invalid("Missing application name"))?;
        let folder = self.folder.path();
        let mut command = Command::new(folder.join(HELPER));
        if let Some(parent) = self.destination.parent() {
            command.current_dir(parent);
        }
        command
            .arg(APPLY)
            .arg(name)
            .arg(std::process::id().to_string())
            .arg(self.version.to_string());
        command.args(path);
        let mut child = command.spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !folder.join(HANDOFF).is_file() {
            if child.try_wait()?.is_some() {
                return Err(invalid("The update helper could not start").into());
            }
            if Instant::now() >= deadline {
                stop(&mut child);
                return Err(invalid("The update helper did not respond").into());
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = self.folder.keep();
        Ok(())
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn bounded_read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(invalid("The staged file is too large").into());
    }
    Ok(bytes)
}

fn stage_matches(executable: &Path, stage: &Path) -> bool {
    stage.parent() == executable.parent()
        && stage
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.starts_with(STAGE))
        && stage.symlink_metadata().is_ok_and(|meta| {
            use std::os::windows::fs::MetadataExt;
            meta.is_dir() && meta.file_attributes() & 0x400 == 0 // FILE_ATTRIBUTE_REPARSE_POINT
        })
}

fn apply(args: &[OsString]) -> Result<()> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let [name, pid, version, path @ ..] = args else {
        return Err(invalid("Invalid update arguments").into());
    };
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(invalid("Invalid application filename").into());
    }
    let helper = std::env::current_exe()?.canonicalize()?;
    let folder = helper
        .parent()
        .ok_or_else(|| invalid("Missing staging directory"))?;
    let parent = folder
        .parent()
        .ok_or_else(|| invalid("Missing application directory"))?;
    let target = parent.join(name);
    if !stage_matches(&target, folder) {
        return Err(invalid("Invalid staging directory").into());
    }
    let mut hash = DefaultHasher::new();
    target.to_string_lossy().to_lowercase().hash(&mut hash);
    let mutex_name = wide(format!("Local\\ScannerRS.Update.{:016x}", hash.finish()));
    let mutex = Handle(unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr()))? });
    if !matches!(
        unsafe { WaitForSingleObject(mutex.0, 0) },
        WAIT_OBJECT_0 | WAIT_ABANDONED
    ) {
        return Err(invalid("An update is already installing").into());
    }
    let pid = pid
        .to_str()
        .ok_or_else(|| invalid("Invalid process ID"))?
        .parse()?;
    let process = Handle(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid)? });
    // Validate before asking the running copy to close, then check the target again after it exits.
    let original = bounded_read(&helper, MAX_EXE)?;
    if bounded_read(&target, MAX_EXE)? != original {
        return Err(invalid("The installed executable changed").into());
    }
    let version = Version::parse(version.to_str().ok_or_else(|| invalid("Invalid version"))?)?;
    let replacement = folder.join(EXE);
    let backup = folder.join(BACKUP);
    let bytes = bounded_read(&replacement, MAX_EXE)?;
    let signature = String::from_utf8(bounded_read(&folder.join(SIG), MAX_SIG)?)?;
    verified(&bytes, &signature, &version)?;
    fs::write(folder.join(HANDOFF), [])?;
    if unsafe { WaitForSingleObject(process.0, 30_000) } != WAIT_OBJECT_0 {
        return Err(invalid("Scanner RS did not exit").into());
    }
    if bounded_read(&target, MAX_EXE).is_ok_and(|bytes| bytes != original) {
        return Err(invalid("The installed executable changed").into());
    }
    let target_w = wide(&target);
    let replace_w = wide(&replacement);
    let backup_w = wide(&backup);
    let result = unsafe {
        ReplaceFileW(
            PCWSTR(target_w.as_ptr()),
            PCWSTR(replace_w.as_ptr()),
            PCWSTR(backup_w.as_ptr()),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
    .map_err(Into::into)
    .and_then(|()| launch_updated(&target, folder, path));
    if let Err(error) = result {
        log_error("update", &error);
        if backup.exists() {
            unsafe {
                MoveFileExW(
                    PCWSTR(backup_w.as_ptr()),
                    PCWSTR(target_w.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )?;
            }
        }
        fs::write(folder.join(CLEANUP), [])?;
        Command::new(&target)
            .current_dir(parent)
            .arg(RECOVER)
            .arg(folder)
            .args(path)
            .spawn()?;
    } else {
        fs::write(folder.join(CLEANUP), [])?;
    }
    Ok(())
}

fn launch_updated(target: &Path, folder: &Path, path: &[OsString]) -> Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| invalid("Missing application directory"))?;
    let mut child = Command::new(target)
        .current_dir(parent)
        .arg(START)
        .arg(folder)
        .args(path)
        .spawn()?;
    let deadline = Instant::now() + STARTUP_LIMIT;
    loop {
        if child.try_wait()?.is_some() {
            return Err(invalid("The updated application exited during startup").into());
        }
        if folder.join(READY).is_file() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            stop(&mut child);
            return Err(invalid("The updated application did not open a window").into());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn startup(args: Vec<OsString>) -> Option<Startup> {
    let [mode, rest @ ..] = args.as_slice() else {
        return Some(Startup {
            path: None,
            validation: None,
            recovered: false,
        });
    };
    if mode == APPLY {
        if let Err(error) = apply(rest) {
            log_error("update helper", &error);
        }
        return None;
    }
    if (mode == START || mode == RECOVER)
        && let [stage, path @ ..] = rest
        && std::env::current_exe()
            .and_then(|exe| exe.canonicalize())
            .is_ok_and(|exe| stage_matches(&exe, Path::new(stage)))
    {
        return Some(Startup {
            path: path.first().cloned().map(crate::startup_path),
            validation: Some(stage.into()),
            recovered: mode == RECOVER,
        });
    }
    Some(Startup {
        path: Some(crate::startup_path(mode.clone())),
        validation: None,
        recovered: false,
    })
}

pub fn window_open(stage: PathBuf, recovered: bool) {
    if !recovered && let Err(error) = fs::write(stage.join(READY), []) {
        log_error("update startup", &error);
        return;
    }
    thread::spawn(move || {
        let deadline = Instant::now() + STARTUP_LIMIT;
        while Instant::now() < deadline {
            if stage.join(CLEANUP).is_file() {
                // Windows keeps the helper executable locked until that process exits.
                let helper_removed = remove_if_present(stage.join(HELPER));
                if helper_removed
                    && [EXE, SIG, BACKUP, READY, HANDOFF]
                        .iter()
                        .all(|name| remove_if_present(stage.join(name)))
                {
                    let _ = fs::remove_file(stage.join(CLEANUP));
                    if let Err(error) = fs::remove_dir(&stage) {
                        log_error("update cleanup", &error);
                    }
                    return;
                }
            }
            thread::sleep(Duration::from_millis(200));
        }
    });
}

fn remove_if_present(path: PathBuf) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

pub fn log_error(context: &str, error: &dyn std::fmt::Display) {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let path = PathBuf::from(base).join("ScannerRS");
    if fs::create_dir_all(&path).is_ok()
        && let Ok(mut log) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.join("errors.log"))
    {
        let _ = writeln!(log, "{context}: {error}");
    }
}

#[derive(Clone)]
pub struct Notes {
    pub version: String,
    pub date: String,
    pub points: Vec<String>,
    pub available: bool,
}

pub fn history(release: Option<&Release>) -> Vec<Notes> {
    let mut notes = Vec::new();
    if let Some(release) = release {
        notes.push(Notes {
            version: release.version.to_string(),
            date: release.date.clone(),
            points: release.notes.clone(),
            available: true,
        });
    }
    for section in include_str!("../CHANGELOG.md").split("\n## ").skip(1) {
        let (header, body) = section.split_once('\n').unwrap_or((section, ""));
        let (version, date) = header.split_once(" — ").unwrap_or((header, ""));
        if Version::parse(version).is_err() {
            continue;
        }
        notes.push(Notes {
            version: version.into(),
            date: date.trim().into(),
            points: paragraphs(body),
            available: false,
        });
    }
    notes
}

fn paragraphs(body: &str) -> Vec<String> {
    body.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(100)
        .map(|line| {
            line.trim_start_matches('#')
                .trim()
                .trim_start_matches("- ")
                .trim_start_matches("* ")
        })
        .map(|line| {
            line.chars()
                .filter(|ch| !ch.is_control())
                .take(2000)
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool, signature: bool) -> GitHubRelease {
        let mut assets = vec![Asset {
            name: EXE.into(),
            size: 1024,
        }];
        if signature {
            assets.push(Asset {
                name: SIG.into(),
                size: 160,
            });
        }
        GitHubRelease {
            tag_name: tag.into(),
            published_at: Some("2026-12-17T15:00:00Z".into()),
            body: Some("## Changes\n- New release".into()),
            draft: false,
            prerelease,
            assets,
        }
    }

    #[test]
    fn selects_highest_newer_stable_release_with_both_assets() {
        let current = Version::parse("0.1.9").unwrap();
        let mut draft = release("v0.9.0", false, true);
        draft.draft = true;
        let offered = release_for(
            vec![
                release("v0.1.9", false, true),
                release("v0.1.10", false, true),
                release("v0.1.12", false, true),
                release("v0.2.0", false, false),
                release("v0.3.0-rc.1", false, true),
                release("v0.4.0", true, true),
                release("v0.1.9+rebuild", false, true),
                draft,
            ],
            &current,
        )
        .unwrap();
        assert_eq!(offered.version, Version::parse("0.1.12").unwrap());
        assert_eq!(offered.date, "2026-12-17");
        assert_eq!(offered.notes, ["Changes", "New release"]);
    }

    #[test]
    fn history_works_offline_and_skips_unreleased_changes() {
        let notes = history(None);
        assert!(notes.iter().any(|entry| entry.version == "0.1.1"));
        assert!(notes.iter().any(|entry| entry.version == "0.1.0"));
        assert!(
            notes
                .iter()
                .all(|entry| Version::parse(&entry.version).is_ok() && !entry.available)
        );
    }
}
