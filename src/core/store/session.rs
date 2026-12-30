//! Match labels are scoped to a robot. Keep the event to distinguish Q5 at two venues.
use super::*;
use std::collections::HashSet;

fn label(event: &str, kind: &str, number: i64) -> Option<String> {
    let event = event.trim();
    if number <= 0 || event.is_empty() || event.chars().any(char::is_control) {
        return None;
    }
    let name = format!("{} {kind}{number}", event.to_ascii_uppercase());
    (name.len() <= 256).then_some(name)
}

pub(super) fn filename_match(stem: &str) -> Option<(&str, &str, i64)> {
    // AdvantageKit puts event and match after the timestamp. Phoenix puts
    // them before the logger name and timestamp, including on CANivore logs.
    let mut parts = stem.split('_');
    let mut event = parts.next()?;
    for part in parts {
        let (kind, digits) = part.split_at(
            part.find(|c: char| c.is_ascii_digit())
                .unwrap_or(part.len()),
        );
        if matches!(
            kind.to_ascii_uppercase().as_str(),
            "Q" | "E" | "P" | "QM" | "PM" | "EF" | "QF" | "SF" | "F"
        ) && event
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && event.bytes().any(|c| c.is_ascii_alphabetic())
            && digits.bytes().all(|c| c.is_ascii_digit())
            && let Ok(number) = digits.parse()
            && number > 0
        {
            return Some((event, kind, number));
        }
        event = part;
    }
    None
}

pub(super) fn name(filename: &str, identity: &MatchIdentity) -> String {
    let stem = filename.rsplit_once('.').unwrap().0.trim();
    let recorded = match identity.kind {
        Some(1) => Some("P"),
        Some(2) => Some("Q"),
        Some(3) => Some("E"),
        _ => None,
    };
    if let (Some(event), Some(number)) = (&identity.event, identity.number)
        && let Some(name) = label(event, recorded.unwrap_or("Match "), number)
    {
        return name;
    }
    filename_match(stem)
        .and_then(|(event, kind, number)| label(event, &kind.to_ascii_uppercase(), number))
        .unwrap_or_else(|| {
            if stem.is_empty() {
                filename.trim()
            } else {
                stem
            }
            .to_owned()
        })
}

// Compare event keys with or without their year, but never join known
// different years. Keep the original event label for display.
fn same_event(a: &str, b: &str) -> bool {
    fn split(key: &str) -> (Option<&str>, &str) {
        if event::valid_key(key) {
            (Some(&key[..4]), &key[4..])
        } else {
            (None, key)
        }
    }
    let (left, a) = split(a);
    let (right, b) = split(b);
    a == b && left.zip(right).is_none_or(|(l, r)| l == r)
}

fn match_key(
    filename: &str,
    kind: Option<i64>,
    number: Option<i64>,
) -> Option<(&'static str, i64)> {
    let hint = filename_match(filename.rsplit_once('.')?.0).map(|(_, k, n)| (k, n));
    game(kind, number, hint)
}

pub(super) fn game(
    kind: Option<i64>,
    number: Option<i64>,
    hint: Option<(&str, i64)>,
) -> Option<(&'static str, i64)> {
    let number = number.filter(|n| *n > 0).or_else(|| hint.map(|h| h.1))?;
    let kind = match kind {
        Some(1) => "P",
        Some(2) => "Q",
        Some(3) => "E",
        _ => match hint
            .filter(|h| h.1 == number)?
            .0
            .to_ascii_uppercase()
            .as_str()
        {
            "P" | "PM" => "P",
            "Q" | "QM" => "Q",
            "E" | "EF" => "E",
            "QF" => "QF",
            "SF" => "SF",
            "F" => "F",
            _ => return None,
        },
    };
    Some((kind, number))
}

pub(super) fn choose(
    conn: &Connection,
    source: &str,
    entry: &Entry,
    stats: &Stats,
) -> Result<String> {
    let identity = &stats.identity;
    let base = name(&entry.filename, identity);
    let (label, code) = event::resolve(
        &entry.filename,
        identity.event.as_deref(),
        stats.recorded_year,
        &entry.metadata,
    );
    let key = code.or(label).map(|s| s.to_ascii_lowercase());
    let game = match_key(&entry.filename, identity.kind, identity.number);
    let mut used = HashSet::new();
    let mut candidates = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT session, source_id, lower(coalesce(event_code, event)), filename, match_type, match_number
         FROM sources WHERE robot_id=?"
    )?;
    let mut rows = stmt.query([entry.metadata.ids().0])?;
    while let Some(row) = rows.next()? {
        let session: String = row.get(0)?;
        used.insert(session.clone());
        if let (Some(game), Some(key), Some(existing)) =
            (game, &key, row.get::<_, Option<String>>(2)?)
            && same_event(key, &existing)
            && match_key(&row.get::<_, String>(3)?, row.get(4)?, row.get(5)?) == Some(game)
        {
            candidates.insert(row.get::<_, String>(1)?, session);
        }
    }
    if !candidates.is_empty()
        && let Some(session) = alignment::verified_session(conn, source, &candidates)?
    {
        return Ok(session);
    }
    Ok(available_name(base, &used))
}

pub(super) fn available_name(base: String, used: &HashSet<String>) -> String {
    if !used.contains(&base) {
        return base;
    }
    // Different captures can share a name, including two practice files.
    for index in 2.. {
        let suffix = format!(" ({index})");
        let end = base.floor_char_boundary(256 - suffix.len());
        let session = format!("{}{}", &base[..end], suffix);
        if !used.contains(&session) {
            return session;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_filenames_and_recorded_identity() {
        for filename in [
            "akit_26-03-14_16-24-15_marea_q5.wpilog",
            "MAREA_Q5_rio_2026-03-14_16-24-12.hoot",
            "MAREA_Q05_5534B49C46324B532020204A1D0B12FF_2026-03-14_16-24-12.hoot",
        ] {
            assert_eq!(name(filename, &MatchIdentity::default()), "MAREA Q5");
        }
        let recorded = MatchIdentity {
            event: Some(" txcmp2 ".into()),
            number: Some(42),
            kind: Some(2),
        };
        assert_eq!(name("MAREA_Q5.wpilog", &recorded), "TXCMP2 Q42");
        for stem in ["practice.2", "test_Q0", "Q5", "drive_🚀"] {
            assert_eq!(
                name(&format!("{stem}.HOOT"), &MatchIdentity::default()),
                stem
            );
        }
    }
}
