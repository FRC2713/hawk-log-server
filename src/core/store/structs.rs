//! Read the numbers inside struct values, such as the x of a Pose2d. WPILogs carry each struct's
//! layout as text: `Translation2d translation;Rotation2d rotation`.
use std::collections::HashMap;

const MAX_DEPTH: usize = 8;
const MAX_MEMBERS: usize = 64;
/// Longer arrays, such as trajectories, stay as bytes. Four swerve modules fit.
const MAX_ARRAY_NUMBERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Bool,
    Int8,
    Uint8,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float,
    Double,
}

/// One number inside a struct.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Member {
    /// Such as `translation/x`, as AdvantageScope names it.
    pub path: String,
    offset: usize,
    kind: Kind,
}

impl Member {
    /// None when the value is too short for its type.
    pub fn read(&self, value: &[u8]) -> Option<f64> {
        fn bytes<const N: usize>(value: &[u8], offset: usize) -> Option<[u8; N]> {
            value.get(offset..)?.first_chunk().copied()
        }
        let o = self.offset;
        Some(match self.kind {
            Kind::Bool => f64::from(bytes::<1>(value, o)?[0] != 0),
            Kind::Int8 => i8::from_le_bytes(bytes(value, o)?).into(),
            Kind::Uint8 => u8::from_le_bytes(bytes(value, o)?).into(),
            Kind::Int16 => i16::from_le_bytes(bytes(value, o)?).into(),
            Kind::Uint16 => u16::from_le_bytes(bytes(value, o)?).into(),
            Kind::Int32 => i32::from_le_bytes(bytes(value, o)?).into(),
            Kind::Uint32 => u32::from_le_bytes(bytes(value, o)?).into(),
            Kind::Float => f32::from_le_bytes(bytes(value, o)?).into(),
            Kind::Double => f64::from_le_bytes(bytes(value, o)?),
        })
    }

    /// Units are fixed for WPILib's own types. Schemas don't state any.
    pub fn unit(&self, declared: &str) -> Option<&'static str> {
        let path = self
            .path
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '/');
        match declared.strip_prefix("struct:")?.trim_end_matches("[]") {
            "Pose2d" | "Pose3d" | "Transform2d" | "Transform3d" | "Translation2d"
            | "Translation3d"
                if matches!(path.rsplit('/').next()?, "x" | "y" | "z") && !path.contains("/q/") =>
            {
                Some("m")
            }
            "Pose2d" | "Transform2d" | "Rotation2d" if path.ends_with("value") => Some("rad"),
            "ChassisSpeeds" | "SwerveModuleState" if matches!(path, "vx" | "vy" | "speed") => {
                Some("m/s")
            }
            "ChassisSpeeds" if path == "omega" => Some("rad/s"),
            "SwerveModuleState" | "SwerveModulePosition" if path == "angle/value" => Some("rad"),
            "SwerveModulePosition" if path == "distance" => Some("m"),
            _ => None,
        }
    }
}

/// The struct definitions in one log. They can arrive in any order, and after the first values.
#[derive(Default)]
pub(super) struct Schemas(HashMap<String, Option<String>>);

impl Schemas {
    /// Keep a definition from a `.schema/struct:Name` signal.
    pub fn add(&mut self, signal: &str, text: &str) {
        let Some((_, name)) = signal.split_once(".schema/struct:") else {
            return;
        };
        self.0
            .entry(name.to_owned())
            .and_modify(|known| {
                // Two definitions of one name leave no way to tell which a value uses.
                if known.as_deref() != Some(text) {
                    *known = None;
                }
            })
            .or_insert_with(|| Some(text.to_owned()));
    }

    /// The numbers in a declared type, given the longest value logged. Empty when it isn't a
    /// struct, its definition is missing or unsupported, or an array is too long to expand.
    pub fn members(&self, declared: &str, longest: usize) -> Vec<Member> {
        self.try_members(declared, longest).unwrap_or_default()
    }

    fn try_members(&self, declared: &str, longest: usize) -> Option<Vec<Member>> {
        let name = declared.strip_prefix("struct:")?;
        let (name, array) = match name.strip_suffix("[]") {
            Some(name) => (name, true),
            None => (name, false),
        };
        let mut one = Vec::new();
        let size = self.expand(name, "", 0, 0, &mut one)?;
        if size == 0 || longest % size != 0 || (!array && longest != size) {
            return None;
        }
        if !array {
            return Some(one);
        }
        let count = longest / size;
        (count * one.len() <= MAX_ARRAY_NUMBERS).then(|| {
            (0..count)
                .flat_map(|i| {
                    one.iter().map(move |m| Member {
                        path: format!("{i}/{}", m.path),
                        offset: i * size + m.offset,
                        kind: m.kind,
                    })
                })
                .collect()
        })
    }

    /// Add a type's members and return where it ends.
    fn expand(
        &self,
        name: &str,
        prefix: &str,
        mut offset: usize,
        depth: usize,
        found: &mut Vec<Member>,
    ) -> Option<usize> {
        if depth == MAX_DEPTH {
            return None;
        }
        for declaration in self.0.get(name)?.as_deref()?.split(';') {
            let mut text = declaration.trim();
            if text.is_empty() {
                continue;
            }
            // `enum {idle=0, shooting=1} int8 state`. Keep the number.
            if let Some(values) = text
                .strip_prefix("enum")
                .unwrap_or(text)
                .trim()
                .strip_prefix('{')
            {
                text = values.split_once('}')?.1.trim();
            }
            let (kind, member) = text.split_once(char::is_whitespace)?;
            if member.contains(':') {
                return None; // a bit field
            }
            let (member, count) = match member.trim().split_once('[') {
                Some((member, count)) => (
                    member.trim(),
                    Some(
                        count
                            .trim()
                            .strip_suffix(']')?
                            .trim()
                            .parse::<usize>()
                            .ok()?,
                    ),
                ),
                None => (member.trim(), None),
            };
            if count.is_some_and(|n| n > MAX_MEMBERS) {
                return None;
            }
            for i in 0..count.unwrap_or(1) {
                let path = match count {
                    Some(_) => format!("{prefix}{member}/{i}"),
                    None => format!("{prefix}{member}"),
                };
                let (kind, size) = match kind {
                    "bool" => (Some(Kind::Bool), 1),
                    "int8" => (Some(Kind::Int8), 1),
                    "uint8" => (Some(Kind::Uint8), 1),
                    "int16" => (Some(Kind::Int16), 2),
                    "uint16" => (Some(Kind::Uint16), 2),
                    "int32" => (Some(Kind::Int32), 4),
                    "uint32" => (Some(Kind::Uint32), 4),
                    "float" | "float32" => (Some(Kind::Float), 4),
                    "double" | "float64" => (Some(Kind::Double), 8),
                    // Text, and integers that a double can't hold exactly.
                    "char" => (None, 1),
                    "int64" | "uint64" => (None, 8),
                    nested => {
                        offset =
                            self.expand(nested, &format!("{path}/"), offset, depth + 1, found)?;
                        continue;
                    }
                };
                if let Some(kind) = kind {
                    if found.len() == MAX_MEMBERS {
                        return None;
                    }
                    found.push(Member { path, offset, kind });
                }
                offset += size;
            }
        }
        Some(offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schemas(types: &[(&str, &str)]) -> Schemas {
        let mut schemas = Schemas::default();
        for (name, text) in types {
            schemas.add(&format!("/.schema/struct:{name}"), text);
        }
        schemas
    }

    fn read(schemas: &Schemas, declared: &str, value: &[u8]) -> Vec<(String, f64)> {
        schemas
            .members(declared, value.len())
            .into_iter()
            .map(|m| (m.path.clone(), m.read(value).unwrap()))
            .collect()
    }

    #[test]
    fn team_types_read_every_kind_of_member() {
        let s = schemas(&[
            // The nested type is defined later.
            (
                "Shot",
                "Rotation2d yaw;float rpm;bool valid; enum {idle=0, far=2} int8 mode;int16 offsets[2];char name[2];uint64 id;int32 tags;",
            ),
            ("Rotation2d", "double value"),
        ]);
        let mut value = 1.5f64.to_le_bytes().to_vec();
        value.extend(3000f32.to_le_bytes());
        value.extend([1, 2]);
        value.extend((-7i16).to_le_bytes());
        value.extend(9i16.to_le_bytes());
        value.extend(b"ab");
        value.extend(u64::MAX.to_le_bytes());
        value.extend(4i32.to_le_bytes());
        let found = read(&s, "struct:Shot", &value);
        let expected = [
            ("yaw/value", 1.5),
            ("rpm", 3000.0),
            ("valid", 1.0),
            ("mode", 2.0),
            ("offsets/0", -7.0),
            ("offsets/1", 9.0),
            ("tags", 4.0),
        ];
        assert_eq!(found, expected.map(|(path, v)| (path.to_owned(), v)));
        // A short value is a different layout, so it is left alone.
        assert!(s.members("struct:Shot", value.len() - 1).is_empty());
    }

    #[test]
    fn short_arrays_expand_and_long_ones_stay_as_bytes() {
        let s = schemas(&[
            ("SwerveModuleState", "double speed;Rotation2d angle"),
            ("Rotation2d", "double value"),
        ]);
        let value: Vec<u8> = (0..8u8).flat_map(|v| f64::from(v).to_le_bytes()).collect();
        let modules = read(&s, "struct:SwerveModuleState[]", &value);
        assert_eq!(modules.len(), 8);
        assert_eq!(modules[7], ("3/angle/value".into(), 7.0));
        assert!(s.members("struct:SwerveModuleState[]", 80).is_empty());
        assert!(s.members("struct:SwerveModuleState[]", 0).is_empty());
        // An earlier value in the same log can hold fewer modules.
        let members = s.members("struct:SwerveModuleState[]", 64);
        assert_eq!(members[2].read(&value[..16]), None);
        assert_eq!(members[2].unit("struct:SwerveModuleState[]"), Some("m/s"));
        assert_eq!(members[3].unit("struct:SwerveModuleState[]"), Some("rad"));
    }

    #[test]
    fn unusable_definitions_give_no_members() {
        let s = schemas(&[
            ("Loop", "Loop again"),
            ("Bits", "int32 a:4;int32 b:28"),
            ("Huge", "double x[99999999999]"),
            ("Broken", "double"),
            ("Missing", "Nowhere place"),
            ("Twice", "double x"),
            ("Twice", "float x;float y"),
        ]);
        for name in [
            "Loop", "Bits", "Huge", "Broken", "Missing", "Twice", "Unknown",
        ] {
            assert!(s.members(&format!("struct:{name}"), 8).is_empty(), "{name}");
        }
        assert!(s.members("double", 8).is_empty());
    }

    #[test]
    fn imported_poses_are_ordinary_signals() {
        use crate::core::store::{Store, Upload};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(dir.path()).unwrap();
        let path = dir.path().join("pose.wpilog");
        let pose: Vec<u8> = [4.37, 0.47, 1.57f64]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let text = |s: &str| s.as_bytes().to_vec();
        // The layouts follow the value, outermost first.
        crate::fixture::metadata_fixture(
            &path,
            &[
                ("/Robot", "struct:Pose2d", pose.clone()),
                ("/Unknown", "struct:Secret", pose.clone()),
                (
                    "/.schema/struct:Pose2d",
                    "structschema",
                    text("Translation2d translation;Rotation2d rotation"),
                ),
                (
                    "NT:/.schema/struct:Translation2d",
                    "structschema",
                    text("double x;double y"),
                ),
                (
                    "/.schema/struct:Rotation2d",
                    "structschema",
                    text("double value"),
                ),
            ],
        );
        let receipt = db
            .upload(
                Upload {
                    robot: "Hawk".into(),
                    team: None,
                    season: None,
                    session: "Q1".into(),
                    filename: "pose.wpilog".into(),
                },
                &std::fs::read(path).unwrap(),
            )
            .unwrap();
        let rows = |db: &Store, sql: &str| json!(db.reader().unwrap().query(sql).unwrap().rows);
        let members =
            "SELECT x.name, x.declared_type, unit, value_double, source_sequence, x.field_id
             FROM signal_summaries x JOIN records USING (field_id)
             WHERE value_double IS NOT NULL ORDER BY x.name";
        let found = rows(&db, members);
        let expected = [
            ("rotation/value", "rad", 1.57),
            ("translation/x", "m", 4.37),
            ("translation/y", "m", 0.47),
        ];
        assert_eq!(found.as_array().unwrap().len(), 3, "{found}");
        for (row, (path, unit, value)) in found.as_array().unwrap().iter().zip(expected) {
            let known = json!([row[0], row[1], row[2], row[3], row[4]]);
            assert_eq!(
                known,
                json!([format!("/Robot/{path}"), "double", unit, value, "0"])
            );
        }
        // The recorded value and the count of recorded samples stay as they were.
        assert_eq!(
            rows(
                &db,
                "SELECT observations, (SELECT count(*) FROM records WHERE value_blob IS NOT NULL) FROM sources"
            ),
            json!([["5", "5"]])
        );
        for _ in 0..2 {
            db.reprocess(&receipt.sha256).unwrap();
            assert_eq!(rows(&db, members), found);
        }
    }
}
