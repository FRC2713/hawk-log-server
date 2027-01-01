use super::*;
use std::collections::{BTreeSet, HashSet};

pub struct Missing {
    pub keys: BTreeSet<String>,
    covered: usize,
    unidentified: usize,
}

fn match_id(event: &str, kind: &str, number: i64) -> Option<String> {
    if !event::valid_key(event) || number <= 0 {
        return None;
    }
    let game = match kind {
        "Q" => format!("qm{number}"),
        // Standard eight-alliance double elimination numbers the finals from 14 to 19.
        "E" if &event[..4] >= "2023" => match number {
            1..=13 => format!("sf{number}m1"),
            14..=19 => format!("f1m{}", number - 13),
            _ => return None,
        },
        "SF" => format!("sf{number}m1"),
        "F" => format!("f1m{number}"),
        _ => return None,
    };
    let key = format!("{event}_{game}");
    valid_key(&key).then_some(key)
}

// Accept a short session label (Q33) or a full key (2026new_sf3m1).
// A bare number can't distinguish a qualifier from a playoff.
fn named_game(label: &str) -> Option<(&'static str, i64)> {
    let token = label.rsplit([' ', '_']).next()?;
    let (kind, digits) = token.split_at(token.find(|c: char| c.is_ascii_digit())?);
    let digits = if kind.eq_ignore_ascii_case("sf") {
        digits.strip_suffix("m1").unwrap_or(digits)
    } else if kind.eq_ignore_ascii_case("f") {
        digits.strip_prefix("1m").unwrap_or(digits)
    } else {
        digits
    };
    session::game(None, None, Some((kind, digits.parse().ok()?)))
}

/// The match named by a log's event, type and number, or by its filename or session.
pub(in crate::core::store) fn named_match(
    event_code: Option<&str>,
    session: &str,
    filename: &str,
    kind: Option<i64>,
    number: Option<i64>,
    edited: Option<i64>,
) -> Option<String> {
    let label = session.to_ascii_lowercase();
    let event = event_code.or_else(|| label.split_once('_').map(|(e, _)| e))?;
    let stem = filename.rsplit_once('.').map_or(filename, |(s, _)| s);
    let hint = session::filename_match(stem)
        .map(|(_, k, n)| (k, n))
        .or_else(|| named_game(stem))
        .or_else(|| named_game(&label))
        // An explicit session correction replaces the number in the filename too.
        .map(|(k, n)| (k, edited.unwrap_or(n)));
    let (kind, number) = session::game(kind, number, hint)?;
    match_id(event, kind, number)
}

impl Reader {
    pub fn video_matches(&self) -> Result<(BTreeSet<String>, usize)> {
        // Include scouting-only matches (ZIP imports) and logs awaiting a scout import.
        let (mut logged, scouted, unidentified) = self.match_inventory()?;
        logged.extend(scouted);
        Ok((logged, unidentified))
    }

    pub fn missing_scouting(&self) -> Result<Missing> {
        let (mut keys, scouted, unidentified) = self.match_inventory()?;
        let total = keys.len();
        for key in scouted {
            keys.remove(&key);
        }
        Ok(Missing {
            covered: total - keys.len(),
            unidentified,
            keys,
        })
    }

    fn match_inventory(&self) -> Result<(BTreeSet<String>, Vec<String>, usize)> {
        let tx = self.conn.unchecked_transaction()?;
        let mut keys = BTreeSet::new();
        let mut sessions = HashMap::new();
        let mut stmt = tx.prepare(
            "SELECT s.session_id, s.event_code, s.filename, s.match_type, s.match_number,
                    s.session, edits.match_number
             FROM sources s JOIN sessions edits USING(session_id)",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let identified = sessions.entry(row.get::<_, String>(0)?).or_insert(false);
            let key = named_match(
                row.get::<_, Option<String>>(1)?.as_deref(),
                &row.get::<_, String>(5)?,
                &row.get::<_, String>(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(6)?,
            );
            if let Some(key) = key {
                *identified = true;
                keys.insert(key);
            }
        }
        let scouted = tx
            .prepare("SELECT match_key FROM scout_matches")?
            .query_map([], |r| r.get(0))?
            .collect::<duckdb::Result<Vec<_>>>()?;
        let unidentified = sessions.values().filter(|&&known| !known).count();
        Ok((keys, scouted, unidentified))
    }
}

#[derive(Deserialize)]
struct Index {
    matches: Vec<PublishedMatch>,
}

#[derive(Deserialize)]
struct PublishedMatch {
    id: String,
}

impl Missing {
    pub fn search(self) -> Result<Value> {
        let index = if self.keys.is_empty() {
            Index { matches: vec![] }
        } else {
            let error = || {
                Error::new(
                    "download_failed",
                    "Could not read the FRC Vision Scout match list. Try again later.",
                )
            };
            let (text, _) = download(&agent(), "index.json").map_err(|_| error())?;
            serde_json::from_str(&text).map_err(|_| error())?
        };
        Ok(self.results(index))
    }

    fn results(self, index: Index) -> Value {
        let published: HashSet<_> = index.matches.into_iter().map(|m| m.id).collect();
        let (available, unavailable): (Vec<_>, Vec<_>) = self
            .keys
            .into_iter()
            .partition(|key| published.contains(key));
        json!({"available":available, "unavailable":unavailable,
               "covered":self.covered, "unidentified_sessions":self.unidentified})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scouting_matches_use_competition_keys() {
        for (kind, number, suffix) in [
            ("Q", 5, "qm5"),
            ("E", 1, "sf1m1"),
            ("E", 13, "sf13m1"),
            ("E", 14, "f1m1"),
            ("E", 16, "f1m3"),
            ("E", 19, "f1m6"),
            ("SF", 7, "sf7m1"),
            ("F", 2, "f1m2"),
        ] {
            assert_eq!(
                match_id("2026new", kind, number),
                Some(format!("2026new_{suffix}"))
            );
        }
        assert_eq!(match_id("2026new", "P", 1), None);
        assert_eq!(match_id("2026new", "E", 20), None);
        assert_eq!(match_id("2022new", "E", 5), None);
        assert_eq!(match_id("new", "Q", 5), None);
    }

    #[test]
    fn scouting_search_only_offers_published_missing_matches() {
        let index = serde_json::from_value(json!({"matches":[
            {"id":"2026new_qm1","teams":{}}, {"id":"2026new_qm3"}, {"id":"2026new_qm1"}
        ]}))
        .unwrap();
        let missing = Missing {
            keys: BTreeSet::from(["2026new_qm1".into(), "2026new_qm2".into()]),
            covered: 1,
            unidentified: 2,
        };
        assert_eq!(
            missing.results(index),
            json!({
                "available":["2026new_qm1"], "unavailable":["2026new_qm2"],
                "covered":1, "unidentified_sessions":2
            })
        );
    }
}
