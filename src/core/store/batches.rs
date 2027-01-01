//! Reuse decoder buffers for general samples. Cluster Hoot doubles and struct members
//! by signal within bounded windows so DuckDB can skip unrelated row groups.
use super::structs::{Member, Schemas};
use super::*;
use duckdb::arrow::{
    array::{ArrayRef, AsArray, Float64Array, Int64Array, StringArray, StringBuilder},
    datatypes::{DataType, Float64Type, Int64Type, UInt32Type},
    record_batch::RecordBatch,
};
use std::collections::hash_map::Entry as Slot;

// These are the decoder revisions that produced the persisted samples.
// The part after the plus sign is this importer's own version.
pub(super) const WPILOG_REV: &str = "073dbec7f4a54ca2aeb25d2fb98599c53c51bd44+structs";
pub(super) const HOOT_REV: &str = "69a28a7584ef387a534c2b91c7e161e70bc727e5";

#[test]
fn decoder_revisions_match_cargo_pins() {
    for (name, rev) in [("wpilog-polars", WPILOG_REV), ("hoot-polars", HOOT_REV)] {
        assert!(
            include_str!("../../../Cargo.toml")
                .lines()
                .any(|line| line.starts_with(name)
                    && line.contains(rev.split('+').next().unwrap())),
            "Update {name} import diagnostics"
        );
    }
}

const BATCH_ROWS: usize = 32 * 1024;
const WINDOW_ROWS: i64 = 64 * BATCH_ROWS as i64;

fn batch<const N: usize>(columns: [(&str, ArrayRef); N]) -> Result<RecordBatch> {
    RecordBatch::try_from_iter(columns).map_err(|e| Error::new("arrow", e))
}

impl Stats {
    fn observe(&mut self, batch: &RecordBatch) {
        let times = batch["source_time_us"].as_primitive::<Int64Type>();
        if self.count == 0 {
            self.start = times.value(0);
            self.end = self.start;
        }
        for &time in times.values() {
            self.start = self.start.min(time);
            self.end = self.end.max(time);
        }
        self.count += batch.num_rows() as i64;
    }
}

// Each batch has exactly one payload type. Let DuckDB fill the other ten
// columns with NULL instead of constructing null arrays for each update.
struct Samples<'a> {
    conn: &'a Connection,
    source: &'a str,
    appenders: HashMap<&'static str, duckdb::Appender<'a>>,
}

impl<'a> Samples<'a> {
    fn new(conn: &'a Connection, source: &'a str) -> Self {
        Self {
            conn,
            source,
            appenders: HashMap::new(),
        }
    }

    fn append<'id>(
        &mut self,
        updates: &RecordBatch,
        declared: &str,
        ids: impl Iterator<Item = &'id str>,
    ) -> Result<()> {
        let column = payload_column(declared);
        let appender = match self.appenders.entry(column) {
            Slot::Occupied(e) => e.into_mut(),
            Slot::Vacant(e) => e.insert(self.conn.appender_with_columns_to_db(
                "samples",
                "telemetry",
                &[
                    "source_id",
                    "field_id",
                    "source_sequence",
                    "source_time_us",
                    column,
                ],
            )?),
        };
        let rows = updates.num_rows();
        let mut fields = StringBuilder::with_capacity(rows, rows * 32);
        for id in ids {
            fields.append_value(id);
        }
        let sources = StringArray::from_iter_values(std::iter::repeat_n(self.source, rows));
        appender.append_record_batch(batch([
            ("source_id", Arc::new(sources) as ArrayRef),
            ("field_id", Arc::new(fields.finish())),
            ("source_sequence", updates["source_sequence"].clone()),
            ("source_time_us", updates["source_time_us"].clone()),
            (column, updates["value"].clone()),
        ])?)?;
        Ok(())
    }

    fn finish(self) -> Result<()> {
        for mut appender in self.appenders.into_values() {
            appender.flush()?;
        }
        Ok(())
    }
}

pub(super) fn write_wpilog(
    conn: &Connection,
    source: &str,
    bytes: &[u8],
    c: &Control,
) -> Result<Stats> {
    let reader = DataLogReader::new(bytes);
    // The stream retains all Start records, even those with no samples. Check
    // admission before it can allocate a whole log's worth of declarations.
    // Struct layouts can also follow the first values, so collect them here.
    let mut ids = Vec::new();
    let mut samples = 0;
    let mut schemas = Schemas::default();
    let mut structs: Vec<Option<Struct>> = Vec::new();
    let mut active = HashMap::new();
    for (n, item) in reader.records()?.enumerate() {
        if n % BATCH_ROWS == 0 {
            c.check()?;
        }
        let record = item?;
        if record.is_start() {
            if ids.len() == 65_536 {
                return Err(Error::new(
                    "invalid_upload",
                    "The server supports up to 65,536 declarations per log.",
                ));
            }
            ids.push(derived_id(&["field", source, &ids.len().to_string()]));
            let start = record.get_start_data()?;
            active.insert(start.entry, structs.len());
            structs.push(
                (start.type_name == "structschema" || start.type_name.starts_with("struct:")).then(
                    || Struct {
                        name: start.name,
                        declared: start.type_name,
                        longest: 0,
                        first: 0,
                        members: Vec::new(),
                    },
                ),
            );
        } else if !record.is_control() {
            if let Some(Some(s)) = active.get(&record.entry).map(|&i| &mut structs[i]) {
                if s.declared == "structschema" {
                    schemas.add(&s.name, &record.get_str());
                } else {
                    s.longest = s.longest.max(record.data.len());
                }
            }
            samples += 1;
            if samples > 4_000_000 {
                return Err(Error::new(
                    "invalid_upload",
                    "The server supports up to four million samples per WPILog.",
                ));
            }
        }
    }

    let base = next_double_key(conn)?;
    let mut doubles = Doubles::new(
        conn,
        base,
        declare_members(conn, source, base, &schemas, &mut structs)?,
    )?;
    let mut stats = Stats::default();
    let mut recorded_at = i64::MIN;
    let mut writer = Samples::new(conn, source);
    let mut stream = reader.arrow_batches(BATCH_ROWS)?;
    while let Some(updates) = stream.next() {
        c.check()?;
        let updates = updates?;
        let fields = stream.declarations();
        let indices = updates["declaration_index"]
            .as_primitive::<UInt32Type>()
            .values();
        let values = &updates["value"];
        // Each metadata topic is read from a single value type. Within that
        // type rows are in source order, even across declaration reuse.
        match values.data_type() {
            DataType::Utf8 => {
                for (row, &i) in indices.iter().enumerate() {
                    if metadata_topic(&fields[i as usize].name) == Some("EventName") {
                        stats.identity.event =
                            Some(values.as_string::<i32>().value(row).to_owned());
                    }
                }
            }
            DataType::Int64 => {
                let integers = values.as_primitive::<Int64Type>().values();
                let times = updates["source_time_us"].as_primitive::<Int64Type>();
                for ((&i, &v), &time) in indices.iter().zip(integers).zip(times.values()) {
                    let name = &fields[i as usize].name;
                    match metadata_topic(name) {
                        Some("MatchNumber") => stats.identity.number = Some(v),
                        Some("MatchType") => stats.identity.kind = Some(v),
                        _ => {}
                    }
                    if matches!(
                        name.rsplit('/').next(),
                        Some(
                            "EpochTimeMicros"
                                | "SystemTime"
                                | "systemTime"
                                | "UnixTime"
                                | "unixTime"
                        )
                    ) {
                        // The roboRIO sets its clock after startup, so keep the last reading.
                        if time >= recorded_at
                            && let Some(epoch) = event::epoch_us(v)
                        {
                            recorded_at = time;
                            stats.recorded_us = Some(epoch - time);
                        }
                    }
                }
            }
            DataType::Binary => {
                let values = values.as_binary::<i32>();
                let sequences = updates["source_sequence"].as_primitive::<Int64Type>();
                let times = updates["source_time_us"].as_primitive::<Int64Type>();
                for (row, &i) in indices.iter().enumerate() {
                    let Some(s) = &structs[i as usize] else {
                        continue;
                    };
                    for (n, member) in s.members.iter().enumerate() {
                        // An array can be shorter than the longest one.
                        if let Some(value) = member.read(values.value(row)) {
                            let (sequence, time) = (sequences.value(row), times.value(row));
                            doubles.push(s.first + n, sequence, time, value, c)?;
                        }
                    }
                }
            }
            _ => {}
        }
        writer.append(
            &updates,
            &fields[indices[0] as usize].type_name,
            indices.iter().map(|&i| ids[i as usize].as_str()),
        )?;
        stats.observe(&updates);
    }
    writer.finish()?;
    doubles.finish(c)?;
    let mut fields = conn.appender("fields")?;
    for (i, f) in stream.declarations().iter().enumerate() {
        fields.append_row(params![
            ids[i],
            source,
            f.name,
            f.type_name,
            f.metadata,
            i64::from(f.entry),
            i as i64
        ])?;
    }
    fields.flush()?;
    conn.execute(
        "INSERT INTO import_diagnostics (source_id,decoder,decoder_revision,decoded_at,declarations)
         VALUES (?, 'wpilog-polars', ?, current_timestamp, ?)",
        params![source, WPILOG_REV, ids.len() as i64],
    )?;
    c.check()?;
    Ok(stats)
}

/// A struct signal and the numbers read from it.
struct Struct {
    name: String,
    declared: String,
    longest: usize,
    /// Where its members start among the log's decoded numbers.
    first: usize,
    members: Vec<Member>,
}

/// Give every number inside a struct its own signal, such as
/// `/RealOutputs/Odometry/Robot/translation/x`. Returns how many there are.
fn declare_members(
    conn: &Connection,
    source: &str,
    base: i64,
    schemas: &Schemas,
    structs: &mut [Option<Struct>],
) -> Result<usize> {
    let mut fields = conn.appender("fields")?;
    let mut dictionary = conn.appender_to_db("double_fields", "telemetry")?;
    let mut count = 0;
    for (i, s) in structs.iter_mut().enumerate() {
        let Some(s) = s else { continue };
        s.first = count;
        s.members = schemas.members(&s.declared, s.longest);
        for member in &s.members {
            let id = derived_id(&["field", source, &i.to_string(), &member.path]);
            let mut metadata = serde_json::json!({"struct": s.declared, "signal": s.name});
            if let Some(unit) = member.unit(&s.declared) {
                metadata["unit"] = unit.into();
            }
            let name = format!("{}/{}", s.name, member.path);
            fields.append_row(params![
                id,
                source,
                name,
                "double",
                metadata.to_string(),
                None::<i64>,
                i as i64
            ])?;
            dictionary.append_row(params![base + count as i64, source, id])?;
            count += 1;
        }
    }
    fields.flush()?;
    dictionary.flush()?;
    Ok(count)
}

// The store admits a single writer. Allocate compact double keys within the
// same transaction as the samples and their public field identities.
fn next_double_key(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT coalesce(max(field_key), -1) + 1 FROM telemetry.double_fields",
        [],
        |r| r.get(0),
    )?)
}

// Text states repeat across millions of frames. Store the field and text
// together so each sample needs just one key and the view needs one join.
struct StringStates<'a> {
    source: &'a str,
    dictionary: duckdb::Appender<'a>,
    samples: duckdb::Appender<'a>,
    by_signal: HashMap<u32, HashMap<String, i64>>,
    next: i64,
    start: i64,
}

impl<'a> StringStates<'a> {
    fn new(conn: &'a Connection, source: &'a str) -> Result<Self> {
        let start = conn.query_row(
            "SELECT coalesce(max(string_key), -1) + 1 FROM telemetry.string_keys",
            [],
            |row| row.get(0),
        )?;
        Ok(Self {
            source,
            dictionary: conn.appender_to_db("string_keys", "telemetry")?,
            samples: conn.appender_to_db("hoot_strings", "telemetry")?,
            by_signal: HashMap::new(),
            next: start,
            start,
        })
    }

    // A log with free-form messages can have an unbounded vocabulary. Stop
    // indexing at a batch boundary and send later text through the general
    // writer. At most two batches' worth of distinct keys can accumulate.
    fn accepting(&self) -> bool {
        self.next - self.start < BATCH_ROWS as i64
    }

    fn append<'id>(
        &mut self,
        updates: &RecordBatch,
        field: impl Fn(u32) -> &'id str,
    ) -> Result<()> {
        let raw = updates["raw_id"].as_primitive::<UInt32Type>().values();
        let text = updates["value"].as_string::<i32>();
        let mut keys = Vec::with_capacity(raw.len());
        for (row, &id) in raw.iter().enumerate() {
            let values = self.by_signal.entry(id).or_default();
            let value = text.value(row);
            let key = if let Some(&key) = values.get(value) {
                key
            } else {
                let key = self.next;
                self.dictionary
                    .append_row(params![key, self.source, field(id), value])?;
                values.insert(value.to_owned(), key);
                self.next += 1;
                key
            };
            keys.push(key);
        }
        self.samples.append_record_batch(batch([
            ("string_key", Arc::new(Int64Array::from(keys)) as ArrayRef),
            ("source_sequence", updates["source_sequence"].clone()),
            ("source_time_us", updates["source_time_us"].clone()),
        ])?)?;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.dictionary.flush()?;
        self.samples.flush()?;
        Ok(())
    }
}

// The decoder emits updates of each type in sequence order. Bucketing by the
// dense schema index preserves that order, including ties in the timestamps.
// Limit the window by source sequence so time-range scans retain locality.
struct Doubles<'a> {
    appender: duckdb::Appender<'a>,
    base: i64,
    window: i64,
    groups: Vec<Vec<(i64, i64, f64)>>,
}

impl<'a> Doubles<'a> {
    fn new(conn: &'a Connection, base: i64, fields: usize) -> Result<Self> {
        Ok(Self {
            appender: conn.appender_to_db("hoot_doubles", "telemetry")?,
            base,
            window: 0,
            groups: vec![Vec::new(); fields],
        })
    }

    fn append(
        &mut self,
        updates: &RecordBatch,
        fields: impl Iterator<Item = usize>,
        c: &Control,
    ) -> Result<()> {
        let sequences = updates["source_sequence"]
            .as_primitive::<Int64Type>()
            .values();
        let times = updates["source_time_us"]
            .as_primitive::<Int64Type>()
            .values();
        let values = updates["value"].as_primitive::<Float64Type>().values();
        for (row, field) in fields.enumerate() {
            self.push(field, sequences[row], times[row], values[row], c)?;
        }
        Ok(())
    }

    fn push(
        &mut self,
        field: usize,
        sequence: i64,
        time: i64,
        value: f64,
        c: &Control,
    ) -> Result<()> {
        let window = sequence / WINDOW_ROWS;
        if window != self.window {
            self.emit(c)?;
            self.window = window;
        }
        self.groups[field].push((sequence, time, value));
        Ok(())
    }

    fn emit(&mut self, c: &Control) -> Result<()> {
        for (index, group) in self.groups.iter_mut().enumerate() {
            // Drop each bucket after writing it. Different signals can dominate
            // successive windows, so retaining peak capacities is unbounded.
            for rows in std::mem::take(group).chunks(BATCH_ROWS) {
                c.check()?;
                let keys = Int64Array::from_value(self.base + index as i64, rows.len());
                let sequences = Int64Array::from_iter_values(rows.iter().map(|r| r.0));
                let times = Int64Array::from_iter_values(rows.iter().map(|r| r.1));
                let values = Float64Array::from_iter_values(rows.iter().map(|r| r.2));
                self.appender.append_record_batch(batch([
                    ("field_key", Arc::new(keys) as ArrayRef),
                    ("source_sequence", Arc::new(sequences)),
                    ("source_time_us", Arc::new(times)),
                    ("value_double", Arc::new(values)),
                ])?)?;
            }
        }
        Ok(())
    }

    fn finish(mut self, c: &Control) -> Result<()> {
        self.emit(c)?;
        self.appender.flush()?;
        Ok(())
    }
}

pub(super) fn write_hoot(
    conn: &Connection,
    source: &str,
    bytes: &[u8],
    c: &Control,
) -> Result<Stats> {
    let reader = hoot_polars::HootReader::with_options(
        bytes,
        hoot_polars::DecodeOptions {
            tail_policy: hoot_polars::TailPolicy::Lenient,
            ..Default::default()
        },
    )?;
    save_hoot_header(conn, source, reader.header())?;
    let report = reader.infer_schema()?;
    let base = next_double_key(conn)?;
    let mut fields = conn.appender("fields")?;
    let mut dictionary = conn.appender_to_db("double_fields", "telemetry")?;
    let mut signals = HashMap::new();
    for (i, s) in report.schema.signals().enumerate() {
        let id = derived_id(&["field", source, &i.to_string()]);
        let metadata = serde_json::to_string(s).map_err(|e| Error::new("serialization", e))?;
        fields.append_row(params![
            id,
            source,
            s.name,
            s.original_type,
            metadata,
            i64::from(s.raw_id),
            i as i64
        ])?;
        let key = base + i as i64;
        if s.original_type == "double" {
            dictionary.append_row(params![key, source, id])?;
        }
        signals.insert(s.raw_id, (i, id, &s.original_type));
    }
    fields.flush()?;
    dictionary.flush()?;
    let mut writer = Samples::new(conn, source);
    let mut strings = StringStates::new(conn, source)?;
    let mut doubles = Doubles::new(conn, base, signals.len())?;
    let mut stats = Stats::default();
    for updates in reader.arrow_batches(&report.schema, BATCH_ROWS)? {
        c.check()?;
        let updates = updates?;
        let raw = updates["raw_id"].as_primitive::<UInt32Type>().values();
        if updates["value"].data_type() == &DataType::Float64 {
            doubles.append(&updates, raw.iter().map(|id| signals[id].0), c)?;
        } else if updates["value"].data_type() == &DataType::Utf8 && strings.accepting() {
            strings.append(&updates, |id| &signals[&id].1)?;
        } else {
            writer.append(
                &updates,
                signals[&raw[0]].2,
                raw.iter().map(|id| signals[id].1.as_str()),
            )?;
        }
        stats.observe(&updates);
    }
    doubles.finish(c)?;
    strings.finish()?;
    writer.finish()?;
    let unsupported = report
        .unsupported_frames
        .iter()
        .map(|frame| frame.count)
        .sum::<u64>();
    let details = serde_json::to_string(&report).map_err(|e| Error::new("serialization", e))?;
    conn.execute(
        "INSERT INTO import_diagnostics VALUES (?, 'hoot-polars', ?, current_timestamp, ?, ?, ?, ?, ?, ?)",
        params![source, HOOT_REV, signals.len() as i64, report.raw_frames, unsupported,
            report.out_of_order_frames, report.recovered_tail.is_some(), details],
    )?;
    c.check()?;
    stats.recorded_us = event::epoch_us(reader.header().start_time_unix_seconds as i64)
        .map(|epoch| epoch - stats.start);
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_cluster_across_batches_and_flush_the_final_window() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(include_str!("schema.sql"))?;
        let c = Control::default();
        let mut doubles = Doubles::new(&conn, 40, 3)?;
        let updates = |seq: Vec<i64>, time: Vec<i64>, values: Vec<f64>| {
            batch([
                (
                    "source_sequence",
                    Arc::new(Int64Array::from(seq)) as ArrayRef,
                ),
                ("source_time_us", Arc::new(Int64Array::from(time))),
                ("value", Arc::new(Float64Array::from(values))),
            ])
        };
        doubles.append(
            &updates(vec![0, 2], vec![13, 12], vec![2.5, -1.0])?,
            [2, 0].into_iter(),
            &c,
        )?;
        doubles.append(
            &updates(
                vec![4, WINDOW_ROWS - 1, WINDOW_ROWS, WINDOW_ROWS + 1],
                vec![13, 9, 20, 21],
                vec![3.5, -2.0, 7.75, 9.0],
            )?,
            [2, 0, 2, 0].into_iter(),
            &c,
        )?;
        doubles.finish(&c)?;

        let mut stmt = conn.prepare("SELECT * FROM telemetry.hoot_doubles ORDER BY rowid")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;
        assert_eq!(
            rows,
            [
                (40, 2, 12, -1.0),
                (40, WINDOW_ROWS - 1, 9, -2.0),
                (42, 0, 13, 2.5),
                (42, 4, 13, 3.5),
                (40, WINDOW_ROWS + 1, 21, 9.0),
                (42, WINDOW_ROWS, 20, 7.75),
            ]
        );
        Ok(())
    }
}
