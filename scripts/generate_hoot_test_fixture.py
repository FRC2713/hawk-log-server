"""Generate tiny application preservation fixtures using the pinned reader codebook.
Synthetic data only; this is a fixture builder, not a decoder oracle.
"""
from pathlib import Path
import re
import struct
from hoot_dependency import hoot_source_dir
ROOT = Path(__file__).resolve().parents[1]
source = (hoot_source_dir() / "src/huffman.rs").read_text(encoding="utf-8")
book = source.split("const CODEBOOK: [(u16, u8); 257] = [", 1)[1].split("];", 1)[0]
codes = [(int(a, 0), int(b)) for a, b in re.findall(r"\((0b[01]+|0x[0-9a-f]+|[0-9]+), ([0-9]+)\)", book)]
assert len(codes) == 257
body = bytearray()
previous = {}
lengths = [0,1,2,3,4,5,6,7,8,12,16,20,24,32,48,64]
def frame(header, value, timestamp):
    dlc = next(i for i,n in enumerate(lengths) if n >= len(value))
    padded = value.ljust(lengths[dlc], b"\0")
    old = previous.get(header, bytes(len(padded)))
    delta = bytes((a-b) % 256 for a,b in zip(padded,old))
    previous[header] = padded
    body.extend(struct.pack("<I", header) + timestamp.to_bytes(5,"little") + bytes([dlc << 4]) + delta)

def record(index, kind, subtype, value, timestamp=0):
    header = 0xe0000000 | (subtype << 24) | ((kind * 64 + len(value)) << 12) | index
    frame(header, value, timestamp)

values = [b"\xff\0\x80", b"\x01", struct.pack("<q", -(2**60)), struct.pack("<f", 1.25), struct.pack("<d", -2.5), b"text", b"\0\1", struct.pack("<qq", -9, 2**55), struct.pack("<ff", 1.25,-4.5), struct.pack("<dd", 2.5,-8.25), struct.pack("<I",1)+b"a"+struct.pack("<I",1)+b"b"]
for kind,value in enumerate(values):
    record(kind+1,kind,1,("value"+str(kind)).encode())
    record(kind+1,kind,0,value)
# One field crosses the 8192-observation flush boundary. Same timestamps,
# unchanged duplicates and changed collisions must all survive projection.
for n in range(8200):
    record(5,4,0,struct.pack("<d", float(n//2)), timestamp=7 if n%3 else 2)
# An unsupported physical record and incomplete tail exercise diagnostics.
body.extend(struct.pack("<I", 0x123456) + bytes(6))
body.extend(bytes(3))
def write_fixture(name, *, end_marker=False):
    bits = []
    for byte in [*body, 256] if end_marker else body:
        code,length = codes[byte]
        bits.extend((code >> shift) & 1 for shift in reversed(range(length)))
    compressed = bytearray((len(bits)+7)//8)
    for i,bit in enumerate(bits): compressed[i//8] |= bit << (i%8)
    header = bytearray(80)
    header[:3] = b"rio"
    header[70:72] = bytes([19,1])
    header[72:80] = struct.pack("<Q", 1772296966)
    (ROOT / "tests/fixtures" / name).write_bytes(header+compressed)


write_fixture("typed-collisions.hoot")

# Same state on different fields, repeated writes, and a clock regression.
body.clear()
previous.clear()
record(1, 5, 1, b"left")
record(2, 5, 1, b"right")
for index, text, time in [(1, b"Enabled", 7), (2, b"Enabled", 7),
                          (1, b"Enabled", 7), (1, b"Disabled", 7),
                          (2, b"Disabled", 3), (1, b"Enabled", 8)]:
    record(index, 5, 0, text, timestamp=time)
write_fixture("text-states.hoot")

# A CANcoder and Pigeon 2 share CAN ID 7 on the same bus.
body.clear()
previous.clear()
can_fd = 3 << 29
for version in (0x05046BC0, 0x15046BC0):
    frame(can_fd | version | 7, bytes.fromhex("0000011a0000"), 10)
encoder = bytearray(32)
encoder[:8] = ((512 << 19) | (1024 << 46)).to_bytes(8, "little")
encoder[16] = 160  # 12 V
encoder[17] = 3 << 6  # green
frame(can_fd | 0x05042BC0 | 7, encoder, 20)
imu = bytearray(64)
imu[:4] = (32768).to_bytes(4, "little")  # 90 degrees
imu[45:48] = ((1 << 20) - 512).to_bytes(3, "little")  # -2 deg/s
imu[56:58] = (11 * 2048).to_bytes(2, "little")
frame(can_fd | 0x15042C00 | 7, imu, 20)
write_fixture("can-fd-devices.hoot", end_marker=True)
