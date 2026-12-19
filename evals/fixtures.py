"""Four synthetic sessions with known answers, isolated from any team library."""
import struct
STEP_US = 20_000
LENGTH_US = 60_000_000


def segments(t, table, default):
    """Value at time t (us) from [(start_s, end_s, value)], else default."""
    for start, end, value in table:
        if round(start * 1e6) <= t < round(end * 1e6):
            return value
    return default


# Per session: shooter flywheel (RPS, every 20 ms), battery (V, every 20 ms) and
# enabled (logged only when it changes, as robots usually do).
SESSIONS = {
    ('Hawk 2026', 'Qual 12'): dict(
        flywheel=lambda t: 91.5 if t == 32_000_000 else segments(t, [(10, 15, 60.0), (30, 35, 85.25)], 0.0),
        battery=lambda t: segments(t, [(31, 32.5, 10.6)], 12.4),
        enabled=[(0, False), (5, True), (20, False), (23, True), (50, False)]),
    ('Hawk 2026', 'Qual 27'): dict(
        flywheel=lambda t: segments(t, [(20, 40, 70.0)], 0.0),
        battery=lambda t: segments(t, [(20, 23.2, 10.9), (40, 41, 10.5)], 12.2),
        enabled=[(0, False), (2, True)]),
    ('Hawk 2026', 'Practice 1'): dict(
        flywheel=lambda t: segments(t, [(5, 50, 95.0)], 0.0),
        battery=lambda t: segments(t, [(5, 50, 10.2)], 12.6),
        enabled=[(0, True)]),
    # Same match label on another robot, with different answers.
    ('Hawk 2025', 'Qual 12'): dict(
        flywheel=lambda t: segments(t, [(10, 40, 99.0)], 0.0),
        battery=lambda t: segments(t, [(10, 20, 10.4)], 12.0),
        enabled=[(0, False), (3, True), (40, False)]),
}


def wpilog(session):
    def record(entry, timestamp, payload):
        return struct.pack('<BIIQ', 0x7f, entry, len(payload), timestamp) + payload

    def start(entry, name, kind):
        payload = struct.pack('<BI', 0, entry)
        for text in (name, kind, ''):
            payload += struct.pack('<I', len(text.encode())) + text.encode()
        return record(0, 0, payload)

    data = bytearray(b'WPILOG' + struct.pack('<HI', 0x100, 0))
    data += start(1, '/Flywheel/VelocityRPS', 'double')
    data += start(2, '/SystemStats/BatteryVoltage', 'double')
    data += start(3, '/DriverStation/Enabled', 'boolean')
    changes = {int(s * 1e6): v for s, v in session['enabled']}
    for t in range(0, LENGTH_US, STEP_US):
        data += record(1, t, struct.pack('<d', session['flywheel'](t)))
        data += record(2, t, struct.pack('<d', session['battery'](t)))
        if t in changes:
            data += record(3, t, struct.pack('<?', changes[t]))
    return bytes(data)
