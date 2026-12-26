//! Small display/selection preferences kept in the existing portable data directory.
//! No database contents, API keys or offline-approval flags are read or persisted.
use crate::{ReleaseEntry, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Paths {
    pub source: String,
    pub output: String,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct PathStatus {
    pub source: &'static str,
    pub output: &'static str,
}
impl Paths {
    /// Metadata validation only, never open or read a database.
    pub fn status(&self) -> PathStatus {
        let source = Path::new(&self.source);
        let output = Path::new(&self.output);
        PathStatus {
            source: if self.source.trim().is_empty() {
                "empty"
            } else if source.is_dir() {
                "ready"
            } else if source.exists() {
                "not_directory"
            } else {
                "missing"
            },
            output: if self.output.trim().is_empty() {
                "empty"
            } else if fs::symlink_metadata(output).is_ok() {
                "exists"
            } else if output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .is_dir()
            {
                "ready"
            } else {
                "missing_parent"
            },
        }
    }
}

fn read<T: DeserializeOwned>(data: &Path, name: &str, limit: u64) -> Result<Option<T>> {
    let file = match File::open(data.join(name)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("Portable preference file exceeds size limit".into());
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn write(data: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    fs::create_dir_all(data)?;
    let mut file = tempfile::NamedTempFile::new_in(data)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(data.join(name))?;
    Ok(())
}

pub fn load_paths(data: &Path) -> Result<Paths> {
    Ok(read(data, "last-paths.json", 128 * 1024)?.unwrap_or_default())
}
pub fn save_paths(data: &Path, paths: &Paths) -> Result<()> {
    // Keep paths bounded to the same practical maximum used by Windows.
    if paths.source.len() > 32768 || paths.output.len() > 32768 {
        return Err("Selected path is too long".into());
    }
    write(data, "last-paths.json", paths)
}
pub fn load_history(data: &Path) -> Result<Vec<ReleaseEntry>> {
    Ok(read(data, "release-history.json", 8 * 1024 * 1024)?.unwrap_or_default())
}
pub fn save_history(data: &Path, releases: &[ReleaseEntry]) -> Result<()> {
    write(data, "release-history.json", &releases)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_paths_survive_update_and_folder_move_without_approval() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("portable-data");
        let source = root.path().join("db");
        fs::create_dir(&source).unwrap();
        let paths = Paths {
            source: source.to_string_lossy().into_owned(),
            output: root
                .path()
                .join("new-recovery")
                .to_string_lossy()
                .into_owned(),
        };
        assert_eq!(load_paths(&data).unwrap(), Paths::default());
        save_paths(&data, &paths).unwrap();
        assert_eq!(load_paths(&data).unwrap(), paths);
        assert_eq!(
            paths.status(),
            PathStatus {
                source: "ready",
                output: "ready"
            }
        );
        let moved = root.path().join("moved-data");
        fs::rename(&data, &moved).unwrap();
        fs::rename(&source, root.path().join("renamed-db")).unwrap();
        assert_eq!(load_paths(&moved).unwrap(), paths);
        assert_eq!(paths.status().source, "missing");
        fs::write(&source, b"not a directory").unwrap();
        assert_eq!(paths.status().source, "not_directory");
        let missing_parent = Paths {
            source: paths.source.clone(),
            output: root
                .path()
                .join("missing-parent/new")
                .to_string_lossy()
                .into_owned(),
        };
        assert_eq!(missing_parent.status().output, "missing_parent");
        fs::create_dir(&paths.output).unwrap();
        assert_eq!(paths.status().output, "exists");
        save_paths(&moved, &Paths::default()).unwrap();
        assert_eq!(load_paths(&moved).unwrap(), Paths::default());
        let json = fs::read_to_string(moved.join("last-paths.json")).unwrap();
        assert_eq!(json, r#"{"source":"","output":""}"#);
    }
    #[test]
    fn display_cache_only_roundtrips_public_release_history() {
        let root = tempfile::tempdir().unwrap();
        let entries = vec![ReleaseEntry {
            number: 2,
            title: "Preview 2".into(),
            date: Some("2026-01-01".into()),
            notes: "notes".into(),
        }];
        save_history(root.path(), &entries).unwrap();
        let cached = load_history(root.path()).unwrap();
        assert_eq!(cached[0].notes, "notes");
        assert_eq!(cached[0].number, 2);
        assert!(
            !fs::read_to_string(root.path().join("release-history.json"))
                .unwrap()
                .contains("digest")
        );
    }
}
