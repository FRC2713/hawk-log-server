//! Find a robot's readable columns from everyday words, such as "shooter speed" or
//! "battery voltage". Logged names vary by team and year, so words also match common
//! FRC synonyms. Results are candidates to inspect, never an automatic choice.
use super::names::Discovery;
use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// Words that teams use for the same thing. A query word matches any word in its group.
const SYNONYMS: &[&[&str]] = &[
    &["shooter", "flywheel", "launcher"],
    &["intake", "collector", "roller"],
    &["drive", "drivetrain", "chassis", "swerve"],
    &["pose", "odometry", "estimator", "position"],
    &["heading", "yaw", "gyro", "rotation"],
    &["angle", "rotation", "position"],
    &["battery", "vbus", "busvoltage", "voltage"],
    &["voltage", "volts", "volt"],
    &["current", "amps", "amperage"],
    &["velocity", "speed", "rpm", "rps"],
    &["elevator", "lift"],
    &["arm", "pivot", "wrist"],
    &["climber", "climb", "hang"],
    &["enabled", "enable", "robotenable"],
    &["temperature", "temp"],
    &["vision", "camera", "limelight", "photon", "photonvision"],
    &["auto", "autonomous"],
    &["setpoint", "target", "goal", "reference"],
    &["fault", "faults", "error", "warning"],
];

#[derive(Debug, Clone, Serialize)]
pub struct FieldMatch {
    /// Readable column in the robot's `observations`, `epochs` and `signals` relations.
    pub column: String,
    pub logical_type: Option<String>,
    /// Relations that publish this column.
    pub relations: Vec<String>,
    /// Paths as recorded in the logs.
    pub original_paths: Vec<String>,
    pub sources: usize,
    pub sessions: usize,
    /// Query words this column matched, with how: exact, synonym or partial.
    pub matched: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FieldSearch {
    pub snapshot_id: String,
    pub robot_id: String,
    pub text: String,
    /// Columns matching the most query words first.
    pub matches: Vec<FieldMatch>,
    pub truncated: bool,
}

/// Lowercase words in a name: splits on punctuation, camelCase and digit boundaries.
pub(crate) fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for ch in text.chars() {
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            previous = None;
            continue;
        }
        let boundary = previous.is_some_and(|p| {
            (p.is_lowercase() && ch.is_uppercase()) || (p.is_alphabetic() != ch.is_alphabetic())
        });
        if boundary && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        current.extend(ch.to_lowercase());
        previous = Some(ch);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// How well one query word matches a column's words: 3 exact, 2 synonym, 1 partial.
fn strength(query: &str, names: &BTreeSet<String>) -> Option<(u8, &'static str)> {
    if names.contains(query) {
        return Some((3, "exact"));
    }
    let synonym = SYNONYMS
        .iter()
        .filter(|group| group.contains(&query))
        .flat_map(|group| group.iter())
        .any(|s| names.contains(*s));
    if synonym {
        return Some((2, "synonym"));
    }
    let partial = query.len() >= 3
        && names
            .iter()
            .any(|n| n.len() >= 3 && (n.starts_with(query) || query.starts_with(n.as_str())));
    partial.then_some((1, "partial"))
}

/// Rank the robot's published fields against `text`.
pub(crate) fn rank(discovery: &Discovery, robot: &str, text: &str, limit: usize) -> FieldSearch {
    let query: Vec<String> = words(text)
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    #[derive(Default)]
    struct Column {
        logical_type: Option<String>,
        relations: BTreeSet<String>,
        paths: BTreeSet<String>,
        sources: BTreeSet<String>,
        sessions: BTreeSet<String>,
        names: BTreeSet<String>,
    }
    let mut columns: BTreeMap<String, Column> = BTreeMap::new();
    for field in discovery.fields.iter().filter(|f| f.robot_id == robot) {
        let column = columns.entry(field.preferred.clone()).or_default();
        column.logical_type = column.logical_type.take().or(field.logical_type.clone());
        column.relations.extend(field.relation.clone());
        column.paths.extend(field.original_path.clone());
        column.sources.extend(field.source_id.clone());
        column.sessions.extend(field.session_id.clone());
        for name in [&field.preferred, &field.label]
            .into_iter()
            .chain(&field.aliases)
            .chain(field.original_path.as_ref())
        {
            column.names.extend(words(name));
        }
    }
    for binding in discovery.analytical.iter().filter(|a| a.robot_id == robot) {
        let column = columns.entry(binding.column.clone()).or_default();
        column.logical_type = column
            .logical_type
            .take()
            .or(Some(binding.logical_type.clone()));
        column.relations.insert(binding.relation.clone());
        for name in std::iter::once(&binding.column).chain(&binding.aliases) {
            column.names.extend(words(name));
        }
    }
    let mut ranked: Vec<(usize, u32, FieldMatch)> = columns
        .into_iter()
        .filter_map(|(name, column)| {
            let matched: BTreeMap<String, (u8, &str)> = query
                .iter()
                .filter_map(|q| strength(q, &column.names).map(|s| (q.clone(), s)))
                .collect();
            if matched.is_empty() {
                return None;
            }
            let score = matched.values().map(|(s, _)| u32::from(*s)).sum();
            Some((
                matched.len(),
                score,
                FieldMatch {
                    column: name,
                    logical_type: column.logical_type,
                    relations: column.relations.into_iter().collect(),
                    original_paths: column.paths.into_iter().collect(),
                    sources: column.sources.len(),
                    sessions: column.sessions.len(),
                    matched: matched
                        .into_iter()
                        .map(|(q, (_, how))| (q, how.to_owned()))
                        .collect(),
                },
            ))
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then_with(|| a.2.column.cmp(&b.2.column))
    });
    let truncated = ranked.len() > limit;
    FieldSearch {
        snapshot_id: discovery.snapshot_id.clone(),
        robot_id: robot.to_owned(),
        text: text.to_owned(),
        matches: ranked.into_iter().take(limit).map(|(.., m)| m).collect(),
        truncated,
    }
}

impl Library {
    /// Published columns of one robot that match everyday words or their synonyms.
    pub fn find_fields(
        &self,
        robot: &str,
        text: &str,
        limit: usize,
        c: &Control,
    ) -> Result<FieldSearch> {
        if words(text).is_empty() {
            return Err(Error::new(
                "invalid_arguments",
                "Describe the field in words, such as shooter speed",
            ));
        }
        if !(1..=100).contains(&limit) {
            return Err(Error::new(
                "invalid_arguments",
                "Choose a limit between 1 and 100",
            ));
        }
        let discovery = self.readable_names(Some(robot), c)?;
        if !discovery.robots.iter().any(|r| r.entity_id == robot) {
            return Err(Error::new("missing_entity", "Robot does not exist"));
        }
        Ok(rank(&discovery, robot, text, limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_into_lowercase_words() {
        assert_eq!(
            words("Drive/FrontLeft/StatorCurrent_2"),
            ["drive", "front", "left", "stator", "current", "2"]
        );
        assert_eq!(words("RobotEnable"), ["robot", "enable"]);
        assert_eq!(words("shooter RPM"), ["shooter", "rpm"]);
    }

    #[test]
    fn query_words_match_exactly_then_by_synonym_then_partly() {
        let names: BTreeSet<String> = words("Flywheel/VelocityRPS").into_iter().collect();
        assert_eq!(strength("flywheel", &names), Some((3, "exact")));
        assert_eq!(strength("shooter", &names), Some((2, "synonym")));
        assert_eq!(strength("speed", &names), Some((2, "synonym")));
        assert_eq!(strength("velo", &names), Some((1, "partial")));
        assert_eq!(strength("intake", &names), None);
    }
}
