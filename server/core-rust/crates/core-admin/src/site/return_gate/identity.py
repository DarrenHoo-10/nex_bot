"""Private Darwin reader. No environment, paths or arguments are returned."""
import ctypes as c
import hashlib
import json
import os
import sys

if sys.platform != "darwin" or os.geteuid() != 0 or len(sys.argv) != 3:
    raise SystemExit(20)
pid, uid = map(int, sys.argv[1:])
if not 1 < pid < 2**31 or uid != 501:
    raise SystemExit(20)

lib = c.CDLL("/usr/lib/libSystem.B.dylib")
lib.proc_pidinfo.argtypes = [c.c_int, c.c_int, c.c_uint64, c.c_void_p, c.c_int]
lib.proc_pidpath.argtypes = [c.c_int, c.c_void_p, c.c_uint32]
lib.sysctl.argtypes = [c.POINTER(c.c_int), c.c_uint, c.c_void_p, c.POINTER(c.c_size_t),
                       c.c_void_p, c.c_size_t]


class BsdInfo(c.Structure):
    # Darwin proc_bsdinfo, PROC_PIDTBSDINFO. Reject an incompatible layout.
    _fields_ = [("ids", c.c_uint32 * 12), ("names", c.c_char * 48),
                ("state", c.c_uint32 * 6), ("seconds", c.c_uint64), ("micros", c.c_uint64)]


def identity():
    info = BsdInfo()
    if c.sizeof(info) != 136 or lib.proc_pidinfo(pid, 3, 0, c.byref(info), 136) != 136:
        raise SystemExit(20)
    if (info.ids[3] != pid or info.ids[4] != 1 or info.ids[5] != uid
            or info.ids[7] != uid or info.ids[9] != uid
            or not info.seconds or info.micros >= 1000000):
        raise SystemExit(20)
    image = c.create_string_buffer(4096)
    if lib.proc_pidpath(pid, image, len(image)) <= 0 or not image.value:
        raise SystemExit(20)
    return info.seconds * 1000000 + info.micros, hashlib.sha256(image.value).hexdigest()


def read(mib, buf):
    size = c.c_size_t(c.sizeof(buf))
    key = (c.c_int * len(mib))(*mib)
    if lib.sysctl(key, len(mib), c.byref(buf), c.byref(size), None, 0) or size.value > c.sizeof(buf):
        raise SystemExit(20)
    return size.value


before = identity()
limit = c.c_int()
if read([1, 8], limit) != c.sizeof(limit) or not 0 < limit.value <= 4 * 1024 * 1024:
    raise SystemExit(20)
# CTL_KERN, KERN_PROCARGS2. Consume exactly argc NUL-terminated arguments.
# Never decode the environment tail, even on a malformed argument block.
buf = c.create_string_buffer(limit.value)
try:
    size = read([1, 49, pid], buf)
    argc = c.c_int.from_buffer(buf).value
    if not 4 <= argc <= 8 or size < 5:
        raise SystemExit(20)
    off = 4
    while off < size and buf[off] != b"\0":
        off += 1
    while off < size and buf[off] == b"\0":
        off += 1
    start = off
    for _ in range(argc):
        while off < size and buf[off] != b"\0":
            off += 1
        if off >= size:
            raise SystemExit(20)
        off += 1
    argv = hashlib.sha256(buf[start:off]).hexdigest()
finally:
    c.memset(buf, 0, len(buf))
if identity() != before:
    raise SystemExit(20)
print(json.dumps(dict(pid=pid, uid=uid, started_us=before[0], image=before[1], argc=argc, argv=argv)))
