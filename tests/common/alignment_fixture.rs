use super::interpretation_fixture::write;
use std::path::Path;
pub fn anchors(path: &Path, shift: u64, disagreement: i64, valid: bool) {
    write(
        path,
        &[
            ("/SystemStats/SystemTimeValid", "boolean"),
            ("/SystemStats/EpochTimeMicros", "int64"),
            ("x", "int64"),
        ],
        &[
            (1, 10 + shift, vec![u8::from(valid)]),
            (2, 11 + shift, (1000011i64).to_le_bytes().to_vec()),
            (3, 15 + shift, 42i64.to_le_bytes().to_vec()),
            (
                2,
                20 + shift,
                (1000020i64 + disagreement).to_le_bytes().to_vec(),
            ),
            (3, 30 + shift, 43i64.to_le_bytes().to_vec()),
        ],
    );
}
/// A clock step after startup: two agreeing anchors, then one 500 ms later 20 s on.
pub fn transitions(path: &Path, seconds: &[u64]) {
    let last = seconds.len().saturating_sub(1);
    write(
        path,
        &[("/DriverStation/Enabled", "boolean")],
        &seconds
            .iter()
            .chain(seconds.last().map(|t| t + 5).as_ref())
            .enumerate()
            .map(|(i, t)| (1, *t * 1_000_000, vec![(i.min(last) % 2) as u8]))
            .collect::<Vec<_>>(),
    );
}

pub fn numeric(path: &Path, shift: u64) {
    write(
        path,
        &[("speed", "double")],
        &[
            (10, 0.0f64),
            (20, 3.0),
            (30, -1.0),
            (40, 7.0),
            (50, 2.0),
            (60, 5.0),
        ]
        .map(|(t, v)| (1, t + shift, v.to_le_bytes().to_vec())),
    );
}
