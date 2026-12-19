//! One-way transfer of original logs and their catalog entries. The cloud
//! decides what is missing on every attempt, including after a lost receipt.
use super::*;
use serde::de::DeserializeOwned;
use std::io::Cursor;

const BATCH_SIZE: usize = 64;
const MAX_MANIFEST: usize = MAX_METADATA;

pub(super) fn initialize(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS uploads (
            remote VARCHAR, sha256 VARCHAR, fingerprint VARCHAR NOT NULL,
            status VARCHAR NOT NULL, message VARCHAR NOT NULL, updated_at TIMESTAMP NOT NULL,
            PRIMARY KEY (remote, sha256)
        )",
    )?;
    Ok(())
}

#[derive(Serialize)]
pub struct UploadStatus {
    pub sha256: String,
    pub status: String,
    pub message: String,
}

pub struct Remote {
    url: String,
    authorization: String,
    agent: ureq::Agent,
}

impl Remote {
    pub fn new(url: &str, token: &str) -> Result<Self> {
        let url = crate::core::address(url)?;
        if token.len() < 16 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::new(
                "invalid_arguments",
                "Check the cloud access token.",
            ));
        }
        let mut config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(240)));
        // Never relay a loopback HTTP token through an environment proxy.
        if url.starts_with("http://") {
            config = config.proxy(None);
        }
        Ok(Self {
            url,
            authorization: format!("Bearer {token}"),
            agent: config.build().into(),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    fn check(&self, json: &[u8], count: usize) -> Result<Vec<Decision>> {
        let response = self
            .agent
            .post(format!("{}/manifest", self.url))
            .header("Authorization", &self.authorization)
            .header("Content-Type", "application/json")
            .send(json);
        let decisions: Vec<Decision> = read(response)?;
        if decisions.len() != count {
            return Err(invalid_response());
        }
        Ok(decisions)
    }

    fn send(&self, entry: &Entry, original: &[u8]) -> Result<()> {
        let header = encode_entry(entry)?;
        // Stream the prefix and the verified file without copying the file
        // into another request-sized buffer.
        let len = (header.len() as u32).to_be_bytes();
        let mut body = Cursor::new(len).chain(header.as_slice()).chain(original);
        let response = self
            .agent
            .post(format!("{}/receive", self.url))
            .header("Authorization", &self.authorization)
            .header("Content-Type", "application/octet-stream")
            .header(
                "Content-Length",
                (4 + header.len() + original.len()).to_string(),
            )
            .send(ureq::SendBody::from_reader(&mut body));
        let receipt: Receipt = read(response)?;
        if receipt.source_id != file_id(&entry.sha256) {
            return Err(invalid_response());
        }
        Ok(())
    }
}

fn invalid_response() -> Error {
    Error::new(
        "invalid_response",
        "The cloud returned an unexpected reply. Check the server address and retry.",
    )
}

fn read<T: DeserializeOwned>(
    response: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<T> {
    let mut response = response.map_err(|_| {
        Error::new(
            "offline",
            "Could not reach the cloud. Check the connection and retry.",
        )
    })?;
    match response.status().as_u16() {
        200 => response
            .body_mut()
            .with_config()
            .limit(MAX_MANIFEST as u64)
            .read_json()
            .map_err(|_| invalid_response()),
        401 | 403 => Err(Error::new(
            "unauthorized",
            "The cloud refused access. Check the cloud token.",
        )),
        409 => Err(Error::new(
            "assignment_conflict",
            "The cloud assignment changed. Review the log and retry.",
        )),
        503 => Err(Error::new(
            "busy",
            "The cloud is busy. Retry when the other upload finishes.",
        )),
        code => Err(Error::new(
            "cloud",
            format!("Cloud request failed (HTTP {code}). Check the server and retry."),
        )),
    }
}

fn encode_entry(entry: &Entry) -> Result<Vec<u8>> {
    serde_json::to_vec(entry).map_err(|e| Error::new("serialization", e))
}

fn fingerprint(entry: &Entry) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(encode_entry(entry)?)))
}

/// Bound the actual JSON byte length, including escaping, separators and brackets.
fn batch(entries: &[Entry]) -> Result<(Vec<u8>, usize)> {
    let mut bytes = vec![b'['];
    let mut count = 0;
    for entry in entries.iter().take(BATCH_SIZE) {
        let encoded = encode_entry(entry)?;
        if bytes.len() + usize::from(count != 0) + encoded.len() + 1 > MAX_MANIFEST {
            break;
        }
        if count != 0 {
            bytes.push(b',');
        }
        bytes.extend_from_slice(&encoded);
        count += 1;
    }
    bytes.push(b']');
    Ok((bytes, count))
}

impl Store {
    #[cfg(test)]
    pub fn statuses(&self, remote: &Remote) -> Result<Vec<UploadStatus>> {
        self.current_statuses(remote, &self.entries()?)
    }

    pub fn current_statuses(
        &self,
        remote: &Remote,
        entries: &[Entry],
    ) -> Result<Vec<UploadStatus>> {
        let mut stmt = self
            .conn
            .prepare("SELECT sha256, fingerprint, status, message FROM uploads WHERE remote=?")?;
        let mut saved = stmt
            .query_map([remote.url()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ),
                ))
            })?
            .collect::<duckdb::Result<HashMap<_, _>>>()?;
        entries
            .iter()
            .map(|entry| {
                let (status, message) = match saved.remove(&entry.sha256) {
                    Some((key, status, message)) if key == fingerprint(entry)? => (status, message),
                    _ => ("pending".to_owned(), String::new()),
                };
                Ok(UploadStatus {
                    sha256: entry.sha256.clone(),
                    status,
                    message,
                })
            })
            .collect()
    }

    fn record_upload(
        &self,
        remote: &Remote,
        entry: &Entry,
        status: &str,
        message: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO uploads VALUES (?, ?, ?, ?, ?, current_timestamp)",
            params![
                remote.url(),
                entry.sha256,
                fingerprint(entry)?,
                status,
                message
            ],
        )?;
        Ok(())
    }

    pub fn push(&mut self, remote: &Remote) -> Result<Vec<UploadStatus>> {
        let entries = self.entries()?;
        let mut rest = entries.as_slice();
        'batches: while !rest.is_empty() {
            let (json, count) = batch(rest)?;
            if count == 0 {
                self.record_upload(
                    remote,
                    &rest[0],
                    "failed",
                    "This log's metadata exceeds the 4 MiB transfer limit.",
                )?;
                rest = &rest[1..];
                continue;
            }
            let (group, remaining) = rest.split_at(count);
            let decisions = match remote.check(&json, count) {
                Ok(decisions) => decisions,
                Err(e) => {
                    for entry in group {
                        self.record_upload(remote, entry, "failed", &e.message)?;
                    }
                    break;
                }
            };
            for (entry, decision) in group.iter().zip(decisions) {
                let result = match decision {
                    Decision::Present => Ok(()),
                    Decision::Conflict(message) => Err(Error::new("assignment_conflict", message)),
                    Decision::Missing => self
                        .original(entry)
                        .and_then(|bytes| remote.send(entry, &bytes)),
                };
                match result {
                    Ok(()) => self.record_upload(remote, entry, "uploaded", "")?,
                    Err(e) if e.code == "assignment_conflict" => {
                        self.record_upload(remote, entry, "conflict", &e.message)?
                    }
                    Err(e) => {
                        self.record_upload(remote, entry, "failed", &e.message)?;
                        if matches!(
                            e.code.as_str(),
                            "offline" | "unauthorized" | "busy" | "invalid_response"
                        ) {
                            break 'batches;
                        }
                    }
                }
            }
            rest = remaining;
        }
        self.current_statuses(remote, &entries)
    }
}
