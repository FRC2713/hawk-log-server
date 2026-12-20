use std::path::Path;

// Literal source observations from the approved contract, independent of SQL views.
pub fn write(path: &Path, fields: &[(&str, &str)], observations: &[(u32, u64, Vec<u8>)]) {
    let mut bytes = b"WPILOG\x00\x01\x00\x00\x00\x00".to_vec();
    fn record(bytes: &mut Vec<u8>, entry: u32, time: u64, payload: &[u8]) {
        bytes.push(0x7f);
        bytes.extend(entry.to_le_bytes());
        bytes.extend((payload.len() as u32).to_le_bytes());
        bytes.extend(time.to_le_bytes());
        bytes.extend(payload);
    }
    for (i, (name, kind)) in fields.iter().enumerate() {
        let mut payload = vec![0];
        payload.extend((i as u32 + 1).to_le_bytes());
        for text in [*name, *kind, ""] {
            payload.extend((text.len() as u32).to_le_bytes());
            payload.extend(text.as_bytes());
        }
        record(&mut bytes, 0, 0, &payload);
    }
    for (entry, time, payload) in observations {
        record(&mut bytes, *entry, *time, payload);
    }
    std::fs::write(path, bytes).unwrap();
}
