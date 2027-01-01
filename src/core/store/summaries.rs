//! Compute whole-recording statistics once, in the import transaction.
use super::{Connection, Result};

pub(super) fn insert(conn: &Connection, source: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO telemetry.field_stats
         WITH samples AS (
             SELECT field_id, source_time_us, value_bigint,
                    coalesce(value_double, value_float::DOUBLE, value_bigint::DOUBLE) AS x
             FROM telemetry.all_samples WHERE source_id = ?1
         ), numeric_samples AS (
             SELECT *, CASE WHEN isfinite(x) THEN x END AS v FROM samples
         )
         SELECT ?1, field_id, count(*), min(source_time_us), max(source_time_us),
                count(v), min(v), max(v), avg(v), min(value_bigint), max(value_bigint)
         FROM numeric_samples GROUP BY field_id",
        [source],
    )?;
    Ok(())
}

// Every committed source has at least one sample. Process missing sources
// individually so opening a populated library never groups a whole season.
pub(super) fn fill_missing(conn: &Connection) -> Result<()> {
    let mut missing = conn.prepare(
        "SELECT source_id FROM source_files ANTI JOIN telemetry.field_stats USING (source_id)",
    )?;
    for source in missing.query_map([], |row| row.get::<_, String>(0))? {
        insert(conn, &source?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::store::{Store, Upload};

    #[test]
    fn units_come_from_either_log_format() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Store::open(dir.path())?;
        db.upload(
            Upload {
                robot: "Test".into(),
                team: None,
                season: None,
                session: "Practice".into(),
                filename: "a.hoot".into(),
            },
            include_bytes!("../../../tests/fixtures/synthetic-two-double.hoot"),
        )?;
        for (metadata, unit) in [
            (r#"{"unit":"volts"}"#, serde_json::json!("volts")),
            (r#"{"units":"A"}"#, serde_json::json!("A")),
            (r#"{"units":""}"#, serde_json::Value::Null),
            ("", serde_json::Value::Null),
            ("not JSON", serde_json::Value::Null),
        ] {
            db.conn
                .execute("UPDATE fields SET metadata=?", [metadata])?;
            let found = db.reader()?.query("SELECT unit FROM signal_summaries")?;
            assert_eq!(found.rows[0][0], unit, "{metadata}");
        }
        Ok(())
    }

    #[test]
    fn missing_statistics_are_reconstructed_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Store::open(dir.path())?;
        db.upload(
            Upload {
                robot: "Test".into(),
                team: None,
                season: None,
                session: "Practice".into(),
                filename: "a.hoot".into(),
            },
            include_bytes!("../../../tests/fixtures/synthetic-two-double.hoot"),
        )?;
        db.conn.execute_batch("DELETE FROM telemetry.field_stats")?;
        drop(db);
        for _ in 0..2 {
            let db = Store::open(dir.path())?;
            let result = db
                .reader()?
                .query("SELECT sample_count, mean_value FROM signal_summaries")?;
            assert_eq!(
                serde_json::json!(result.rows),
                serde_json::json!([["2", 1.5]])
            );
        }
        Ok(())
    }
}
