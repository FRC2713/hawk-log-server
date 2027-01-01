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
    #[serde(default)]
    scouting: Vec<String>,
    /// Robot ID and text.
    robot_notes: Vec<(String, String)>,
    feedback: Vec<feedback::Report>,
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
            let scouting = self
                .conn
                .prepare("SELECT sha256 FROM scouting_exports ORDER BY sha256")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<duckdb::Result<Vec<_>>>()?;
            let mut query = self
                .conn
                .prepare("SELECT meta_json,frames_json FROM scouting_exports WHERE sha256=?")?;
            for hash in &scouting {
                let pair =
                    query.query_row([hash], |r| Ok(scouting::Pair::new(r.get(0)?, r.get(1)?)))?;
                if pair.hash() != *hash {
                    return Err(Error::new("backup", "Scouting export checksum mismatch."));
                }
                for (name, text) in [("meta", &pair.meta), ("frames", &pair.frames)] {
                    let path = originals.join(format!("{hash}.{name}.json"));
                    save_original(&originals, &path, text.as_bytes())?;
                }
            }
            let robot_notes = self
                .conn
                .prepare("SELECT robot_id, body FROM robot_notes WHERE body<>'' ORDER BY robot_id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<duckdb::Result<_>>()?;
            let file = File::create_new(dir.join("manifest.json"))?;
            let count = entries.len();
            serde_json::to_writer(
                &file,
                &Manifest {
                    version: 5,
                    entries,
                    scouting,
                    robot_notes,
                    feedback: self.feedback().reports()?,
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
        if manifest.version != 5 {
            return Err(Error::new("invalid_backup", "Unsupported backup version."));
        }
        publish(target, |dir| {
            let mut db = Self::open_with_options(dir, options)?;
            for hash in manifest.scouting {
                let invalid = || Error::new("invalid_backup", "Invalid scouting export checksum.");
                if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(invalid());
                }
                let read = |name: &str| -> Result<String> {
                    let mut text = String::new();
                    File::open(backup.join("originals").join(format!("{hash}.{name}.json")))?
                        .take(scouting::MAX_FILE as u64 + 1)
                        .read_to_string(&mut text)?;
                    if text.len() > scouting::MAX_FILE {
                        return Err(invalid());
                    }
                    Ok(text)
                };
                let pair = scouting::Pair::new(read("meta")?, read("frames")?);
                if pair.hash() != hash {
                    return Err(invalid());
                }
                db.import_scout(pair, false)?;
            }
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
            for (robot, body) in manifest.robot_notes {
                db.save_robot_notes(&robot, "", &body)?;
            }
            db.feedback().restore(&manifest.feedback)?;
            Ok(count)
        })
    }
}
