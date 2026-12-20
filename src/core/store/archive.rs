//! A portable backup holds the verified files and a versioned metadata manifest.
//! Rebuild telemetry using the same importer as a cloud push.
use super::*;
use std::fs;
use std::io::BufReader;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    entries: Vec<Entry>,
}

pub(super) fn read_original(originals: &Path, entry: &Entry) -> Result<Vec<u8>> {
    let path = entry.path(originals)?;
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(Error::new(
            "invalid_original",
            "Expected a regular log file.",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_UPLOAD as u64 + 1)
        .read_to_end(&mut bytes)?;
    entry.verify(&bytes)?;
    Ok(bytes)
}

fn publish(destination: &Path, write: impl FnOnce(&Path) -> Result<usize>) -> Result<usize> {
    if destination.try_exists()? {
        return Err(Error::new(
            "invalid_directory",
            "Choose a destination that does not exist.",
        ));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    let count = write(stage.path())?;
    fs::rename(stage.path(), destination)?;
    Ok(count)
}

impl Store {
    pub fn backup(&self, target: &Path) -> Result<usize> {
        publish(target, |dir| {
            let entries = self.entries()?;
            let originals = dir.join("originals");
            fs::create_dir(&originals)?;
            for entry in &entries {
                let bytes = self.original(entry)?;
                save_original(&originals, &entry.path(&originals)?, &bytes)?;
            }
            let file = File::create_new(dir.join("manifest.json"))?;
            let count = entries.len();
            serde_json::to_writer(
                &file,
                &Manifest {
                    version: 3,
                    entries,
                },
            )
            .map_err(|e| Error::new("backup", e))?;
            file.sync_all()?;
            Ok(count)
        })
    }

    #[cfg(test)]
    pub fn restore(backup: &Path, target: &Path) -> Result<usize> {
        Self::restore_with_options(backup, target, DatabaseOptions::default())
    }

    pub fn restore_with_options(
        backup: &Path,
        target: &Path,
        options: DatabaseOptions,
    ) -> Result<usize> {
        let file = File::open(backup.join("manifest.json"))?;
        let manifest: Manifest = serde_json::from_reader(BufReader::new(file))
            .map_err(|e| Error::new("invalid_backup", e))?;
        if manifest.version != 3 {
            return Err(Error::new("invalid_backup", "Unsupported backup version."));
        }
        publish(target, |dir| {
            let mut db = Self::open_with_options(dir, options)?;
            let count = manifest.entries.len();
            for entry in manifest.entries {
                let bytes = read_original(&backup.join("originals"), &entry)?;
                if db.import(entry, &bytes)?.duplicate {
                    return Err(Error::new(
                        "invalid_backup",
                        "The manifest lists a file twice.",
                    ));
                }
            }
            Ok(count)
        })
    }
}
