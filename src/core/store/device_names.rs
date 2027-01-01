//! Name CAN devices from the logs. Hoot logs know a motor only as `device_52`. The WPILog of the
//! same session has the same readings under its mechanism, such as `/Turret/AppliedVolts`.
use super::{Connection, Result};

/// Match a session's devices again after its recordings change.
pub(super) fn refresh(conn: &Connection, session: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM telemetry.device_names
         WHERE source_id IN (SELECT source_id FROM alignments WHERE session_id=?)",
        [session],
    )?;
    conn.execute(include_str!("device_names.sql"), [session])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::store::{Store, Upload};
    use serde_json::json;

    /// One session with a WPILog and a Hoot log, and no signals yet.
    fn session() -> (tempfile::TempDir, Store, [String; 2], String) {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(dir.path()).unwrap();
        let path = dir.path().join("a.wpilog");
        crate::fixture::metadata_fixture(&path, &[("/A", "boolean", vec![1])]);
        let logs: [(&str, Vec<u8>); 2] = [
            ("a.wpilog", std::fs::read(path).unwrap()),
            (
                "a.hoot",
                include_bytes!("../../../tests/fixtures/synthetic-two-double.hoot").to_vec(),
            ),
        ];
        let sources = logs.map(|(filename, bytes)| {
            let upload = Upload {
                robot: "Hawk".into(),
                team: None,
                season: None,
                session: "Q1".into(),
                filename: filename.into(),
            };
            db.upload(upload, &bytes).unwrap().source_id
        });
        db.conn
            .execute_batch("DELETE FROM telemetry.field_stats; DELETE FROM fields")
            .unwrap();
        let id = db
            .conn
            .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
            .unwrap();
        (dir, db, sources, id)
    }

    fn add(db: &Store, source: &str, signals: &[(&str, f64, f64)]) {
        for (name, low, high) in signals {
            db.conn
                .execute_batch(&format!(
                    "INSERT INTO fields VALUES ('{source}{name}','{source}','{name}','double','',0,0);
                     INSERT INTO telemetry.field_stats
                     VALUES ('{source}','{source}{name}',9,0,9,9,{low},{high},0,NULL,NULL)"
                ))
                .unwrap();
        }
    }

    fn names(db: &Store, session: &str) -> serde_json::Value {
        refresh(&db.conn, session).unwrap();
        json!(
            db.reader()
                .unwrap()
                .query("SELECT device, name FROM telemetry.device_names ORDER BY device")
                .unwrap()
                .rows
        )
    }

    const TURN: f64 = std::f64::consts::TAU;

    #[test]
    fn equal_extremes_name_motors_and_their_encoders() {
        let (_dir, db, [wpilog, hoot], id) = session();
        add(
            &db,
            &wpilog,
            &[
                ("/Turret/AppliedVolts", -9.0, 8.0),
                ("/Turret/PositionRad", -0.5 * TURN, 0.25 * TURN),
                ("/Drive/Module0/TurnCurrentAmps", -30.0, 40.0),
                // A group that repeats its leader, and a target that no device measured.
                ("/Arm/AppliedVolts", -3.0, 5.0),
                ("/Arm/Leader/AppliedVolts", -3.0, 5.0),
                ("/RealOutputs/Copy/AppliedVolts", -9.0, 8.0),
                // Both motors were idle.
                ("/Hood/AppliedVolts", 0.0, 0.01),
            ],
        );
        add(
            &db,
            &hoot,
            &[
                ("device_52_motor_voltage", -9.0, 8.0),
                ("device_52_position", -0.5, 0.25),
                ("cancoder_53_position", -0.51, 0.255),
                ("cancoder_54_position", -0.6, 0.25),
                ("device_11_stator_current", -30.0, 40.0),
                ("device_40_motor_voltage", -3.0, 5.0),
                ("device_54_motor_voltage", 0.0, 0.01),
                ("device_60_motor_voltage", -9.1, 8.1),
            ],
        );
        assert_eq!(
            names(&db, &id),
            json!([
                ["cancoder_53", "Turret"],
                ["device_11", "Drive/Module0/Turn"],
                ["device_40", "Arm/Leader"],
                ["device_52", "Turret"]
            ])
        );
        // Changing the recordings replaces the names.
        db.conn
            .execute_batch("UPDATE telemetry.field_stats SET max_value=8.01 WHERE ends_with(field_id,'_motor_voltage')")
            .unwrap();
        assert_eq!(
            names(&db, &id)[1],
            json!(["device_11", "Drive/Module0/Turn"])
        );
    }

    #[test]
    fn unclear_matches_give_no_name() {
        let (_dir, db, [wpilog, hoot], id) = session();
        add(
            &db,
            &wpilog,
            &[
                ("/Rollers/AppliedVolts", 0.0, 12.0),
                ("/Flywheel/AppliedVolts", -2.0, 11.0),
            ],
        );
        add(
            &db,
            &hoot,
            &[
                // Only one end can match, because the other is zero.
                ("device_1_motor_voltage", 0.0, 12.0),
                // Two motors with the same readings.
                ("device_2_motor_voltage", -2.0, 11.0),
                ("device_3_motor_voltage", -2.0, 11.0),
            ],
        );
        assert_eq!(names(&db, &id), json!([]));
    }
}
