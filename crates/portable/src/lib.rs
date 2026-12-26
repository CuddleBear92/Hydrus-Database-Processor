//! Portable preview updates. Trust the canonical GitHub release metadata over HTTPS,
/// require its SHA-256 asset digest, and never install anything from arbitrary ZIP paths.
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const REPO: &str = "CuddleBear92/Hydrus-Database-Processor";
const LIMIT: u64 = 256 * 1024 * 1024;
pub const WINDOWS_ZIP: &str = "HydrusDatabaseProcessor-windows-x64-preview.zip";
pub const LINUX_IMAGE: &str = "HydrusDatabaseProcessor-linux-x64-preview.AppImage";
pub const APP_EXE: &str = "hydrus-database-processor.exe";

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Update {
    pub number: u64,
    pub notes: String,
    pub asset: String,
    pub size: u64,
    pub digest: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    name: Option<String>,
    published_at: Option<String>,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

fn parse_preview(tag: &str) -> Option<u64> {
    tag.strip_prefix("preview-")?
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
}

fn select(releases: Vec<Release>, installed: u64, asset: &str) -> Option<Update> {
    releases
        .into_iter()
        .filter_map(|r| {
            if r.draft || !r.prerelease {
                return None;
            }
            let number = parse_preview(&r.tag_name)?;
            if number <= installed {
                return None;
            }
            let a = r
                .assets
                .into_iter()
                .find(|a| a.name == asset && a.size > 0 && a.size <= LIMIT)?;
            let digest = a.digest?.strip_prefix("sha256:")?.to_owned();
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            Some(Update {
                number,
                notes: r.body.unwrap_or_default().chars().take(32000).collect(),
                asset: a.name,
                size: a.size,
                digest,
            })
        })
        .max_by_key(|u| u.number)
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .user_agent("HydrusDatabaseProcessor/portable-preview")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("Too many redirects");
            }
            match attempt.url().host_str() {
                Some(
                    "github.com"
                    | "api.github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com",
                ) => attempt.follow(),
                _ => attempt.error("Unexpected update redirect"),
            }
        }))
        .build()?)
}

/// Display-only metadata; update authorization always uses a fresh HTTPS check.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct ReleaseEntry {
    pub number: u64,
    pub title: String,
    pub date: Option<String>,
    pub notes: String,
}
fn history(releases: &[Release]) -> Vec<ReleaseEntry> {
    let mut entries: Vec<_> = releases
        .iter()
        .filter_map(|r| {
            if r.draft || !r.prerelease {
                return None;
            }
            let number = parse_preview(&r.tag_name)?;
            Some(ReleaseEntry {
                number,
                title: r
                    .name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&r.tag_name)
                    .chars()
                    .take(256)
                    .collect(),
                date: r
                    .published_at
                    .as_deref()
                    .map(|s| s.chars().take(64).collect()),
                notes: r
                    .body
                    .as_deref()
                    .unwrap_or_default()
                    .chars()
                    .take(32000)
                    .collect(),
            })
        })
        .collect();
    entries.sort_unstable_by_key(|r| std::cmp::Reverse(r.number));
    entries.dedup_by_key(|r| r.number);
    entries
}

#[derive(Serialize)]
pub struct UpdateStatus {
    pub available: Option<Update>,
    pub releases: Vec<ReleaseEntry>,
    pub cached: bool,
}

pub fn check(installed: u64, asset: &str) -> Result<UpdateStatus> {
    if installed == 0 {
        return Ok(UpdateStatus {
            available: None,
            releases: Vec::new(),
            cached: false,
        });
    }
    let response = client()?
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases?per_page=50"
        ))
        .send()?
        .error_for_status()?;
    let mut body = Vec::new();
    response.take(4 * 1024 * 1024 + 1).read_to_end(&mut body)?;
    if body.len() > 4 * 1024 * 1024 {
        return Err("Release metadata exceeds limit".into());
    }
    let releases: Vec<Release> = serde_json::from_slice(&body)?;
    let history = history(&releases);
    Ok(UpdateStatus {
        available: select(releases, installed, asset),
        releases: history,
        cached: false,
    })
}

fn verify_to(
    mut source: impl Read,
    mut output: impl Write,
    update: &Update,
    progress: impl Fn(u64, u64),
) -> Result<()> {
    if update.size == 0 || update.size > LIMIT {
        return Err("Invalid package size".into());
    }
    let mut hash = Sha256::new();
    let mut remaining = update.size;
    let mut next_progress = 0;
    progress(0, update.size);
    let mut buf = [0u8; 65536];
    while remaining > 0 {
        let max = remaining.min(buf.len() as u64) as usize;
        let n = source.read(&mut buf[..max])?;
        if n == 0 {
            return Err("Incomplete update download".into());
        }
        hash.update(&buf[..n]);
        output.write_all(&buf[..n])?;
        remaining -= n as u64;
        let done = update.size - remaining;
        if done >= next_progress || remaining == 0 {
            progress(done, update.size);
            next_progress = done + 1024 * 1024;
        }
    }
    if source.read(&mut buf[..1])? != 0
        || !hex::encode(hash.finalize()).eq_ignore_ascii_case(&update.digest)
    {
        return Err("Update package size or SHA-256 mismatch".into());
    }
    output.flush()?;
    Ok(())
}

fn download(update: &Update, dest: &Path, progress: impl Fn(u64, u64)) -> Result<()> {
    // The URL is constructed from the hard-coded repository and selected numeric version.
    let url = format!(
        "https://github.com/{REPO}/releases/download/preview-{}/{}",
        update.number, update.asset
    );
    let response = client()?.get(url).send()?.error_for_status()?;
    let mut file = File::create(dest)?;
    verify_to(response, &mut file, update, progress)?;
    file.sync_all()?;
    Ok(())
}

fn extract_windows(archive: &Path, stage: &Path, number: u64) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    // Never use ZIP-supplied filesystem paths. Only the two required payload files.
    let prefix = format!("HydrusDatabaseProcessor/versions/{number}");
    for name in [APP_EXE, "resources/sqlite3.exe"] {
        let mut entry = zip.by_name(&format!("{prefix}/{name}"))?;
        if !entry.is_file() || entry.size() == 0 || entry.size() > LIMIT {
            return Err("Invalid packaged update member".into());
        }
        let dest = stage.join(name);
        fs::create_dir_all(dest.parent().ok_or("Missing destination parent")?)?;
        let mut output = File::create(dest)?;
        let count = io::copy(&mut entry.by_ref().take(LIMIT + 1), &mut output)?;
        if count != entry.size() || count > LIMIT {
            return Err("Invalid extracted member length".into());
        }
        output.sync_all()?;
    }
    Ok(())
}

pub fn active_version(root: &Path) -> Result<u64> {
    let s = fs::read_to_string(root.join("current-preview.txt"))?;
    let n = s.trim().parse::<u64>()?;
    if n == 0 {
        return Err("Invalid portable preview number".into());
    }
    Ok(n)
}

pub fn activate(root: &Path, number: u64) -> Result<()> {
    if !root
        .join("versions")
        .join(number.to_string())
        .join(APP_EXE)
        .is_file()
    {
        return Err("Portable version executable missing".into());
    }
    let mut marker = tempfile::NamedTempFile::new_in(root)?;
    writeln!(marker, "{number}")?;
    marker.as_file().sync_all()?;
    marker.persist(root.join("current-preview.txt"))?;
    Ok(())
}

pub fn windows_root(exe: &Path) -> Option<PathBuf> {
    let version = exe.parent()?;
    version.file_name()?.to_str()?.parse::<u64>().ok()?;
    let versions = version.parent()?;
    if versions.file_name()?.to_str()? != "versions" {
        return None;
    }
    let root = versions.parent()?;
    root.join("current-preview.txt")
        .is_file()
        .then(|| root.to_path_buf())
}

pub fn install_windows(
    root: &Path,
    installed: u64,
    update: &Update,
    progress: impl Fn(u64, u64),
) -> Result<()> {
    if update.asset != WINDOWS_ZIP
        || active_version(root)? != installed
        || update.number <= installed
    {
        return Err("This portable version is no longer the active version".into());
    }
    let versions = root.join("versions");
    let temp = tempfile::tempdir_in(&versions)?;
    let archive = temp.path().join("package.zip");
    download(update, &archive, progress)?;
    let payload = temp.path().join("payload");
    extract_windows(&archive, &payload, update.number)?;
    let target = versions.join(update.number.to_string());
    if target.exists() {
        return Err("An update directory already exists; use the portable ZIP to recover".into());
    }
    fs::rename(payload, &target)?;
    if let Err(e) = activate(root, update.number) {
        let _ = fs::remove_dir_all(&target);
        return Err(e);
    }
    Ok(())
}

#[cfg(unix)]
pub fn install_linux(
    image: &Path,
    installed: u64,
    update: &Update,
    progress: impl Fn(u64, u64),
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if update.asset != LINUX_IMAGE
        || update.number <= installed
        || !image.is_absolute()
        || !fs::symlink_metadata(image)?.is_file()
    {
        return Err("This is not a supported portable AppImage update".into());
    }
    let mut magic = [0u8; 11];
    File::open(image)?.read_exact(&mut magic)?;
    if &magic[..4] != b"\x7fELF" || &magic[8..10] != b"AI" {
        return Err("Running file is not an AppImage".into());
    }
    let parent = image.parent().ok_or("Missing AppImage parent")?;
    let temp = tempfile::tempdir_in(parent)?;
    let new = temp.path().join("new.AppImage");
    download(update, &new, progress)?;
    fs::set_permissions(&new, fs::Permissions::from_mode(0o755))?;
    // Preserve one rollback image, then atomically replace the currently running pathname.
    let backup = image.with_extension("AppImage.previous");
    let old = temp.path().join("old.AppImage");
    fs::copy(image, &old)?;
    fs::rename(old, backup)?;
    fs::rename(new, image)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selects_only_new_verified_portable_release() {
        let releases = serde_json::from_value(serde_json::json!([
            {"tag_name":"preview-9","draft":true,"prerelease":true,"assets":[]},
            {"tag_name":"preview-8","draft":false,"prerelease":true,"assets":[{"name":WINDOWS_ZIP,"size":9,"digest":null}]},
            {"tag_name":"preview-7","draft":false,"prerelease":true,"body":"Readable notes","assets":[{"name":WINDOWS_ZIP,"size":9,"digest":format!("sha256:{}", "a".repeat(64))}]}
        ])).unwrap();
        let update = select(releases, 6, WINDOWS_ZIP).unwrap();
        assert_eq!(update.number, 7);
        assert_eq!(update.notes, "Readable notes");
    }
    #[test]
    fn release_history_is_sorted_numeric_and_display_only() {
        let releases: Vec<Release> = serde_json::from_value(serde_json::json!([
            {"tag_name":"preview-9","draft":false,"prerelease":true,"assets":[]},
            {"tag_name":"preview-11","draft":true,"prerelease":true,"assets":[]},
            {"tag_name":"preview-12","draft":false,"prerelease":false,"assets":[]},
            {"tag_name":"unrelated","draft":false,"prerelease":true,"assets":[]},
            {"tag_name":"preview-10","draft":false,"prerelease":true,"name":"Title","published_at":"2026-12-26T12:00:00Z","body":"**Notes**","assets":[]}
        ])).unwrap();
        let entries = history(&releases);
        assert_eq!(
            entries.iter().map(|r| r.number).collect::<Vec<_>>(),
            vec![10, 9]
        );
        assert_eq!(entries[0].title, "Title");
        assert_eq!(entries[0].date.as_deref(), Some("2026-12-26T12:00:00Z"));
        assert_eq!(entries[0].notes, "**Notes**");
        assert!(select(releases, 9, WINDOWS_ZIP).is_none());
    }
    #[test]
    fn rejects_truncated_extended_and_changed_downloads() {
        let update = Update {
            number: 7,
            notes: String::new(),
            asset: WINDOWS_ZIP.into(),
            size: 3,
            digest: hex::encode(Sha256::digest(b"abc")),
        };
        for bytes in [b"ab".as_slice(), b"abcd", b"xyz"] {
            assert!(verify_to(bytes, Vec::new(), &update, |_, _| {}).is_err());
        }
        let progress = std::cell::RefCell::new(Vec::new());
        assert!(
            verify_to(b"abc".as_slice(), Vec::new(), &update, |done, total| {
                progress.borrow_mut().push((done, total))
            })
            .is_ok()
        );
        assert_eq!(*progress.borrow(), vec![(0, 3), (3, 3)]);
    }
    #[test]
    fn zip_extraction_is_fixed_to_the_selected_version_and_required_files() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("package.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for name in [
            "HydrusDatabaseProcessor/versions/7/hydrus-database-processor.exe",
            "HydrusDatabaseProcessor/versions/7/resources/sqlite3.exe",
            "../../outside",
        ] {
            zip.start_file(name, opts).unwrap();
            zip.write_all(b"fixture").unwrap();
        }
        zip.finish().unwrap();
        let stage = root.path().join("payload");
        extract_windows(&archive, &stage, 7).unwrap();
        assert!(stage.join(APP_EXE).is_file());
        assert!(stage.join("resources/sqlite3.exe").is_file());
        assert!(!root.path().join("outside").exists());
        assert!(extract_windows(&archive, &stage, 8).is_err());
    }
    #[test]
    fn activation_never_changes_marker_for_missing_version() {
        let root = tempfile::tempdir().unwrap();
        let version = root.path().join("versions/6");
        fs::create_dir_all(&version).unwrap();
        fs::write(version.join(APP_EXE), b"mock").unwrap();
        activate(root.path(), 6).unwrap();
        assert!(activate(root.path(), 7).is_err());
        assert_eq!(active_version(root.path()).unwrap(), 6);
        assert_eq!(windows_root(&version.join(APP_EXE)).unwrap(), root.path());
    }
}

pub mod log;
pub mod preferences;
