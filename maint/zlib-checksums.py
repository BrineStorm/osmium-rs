# Prints the expected values for the test in crates/osmium-oxide/src/deflate.rs.
# Calls compress2 of zlib itself, because the Python module passes the data in
# parts, which changes the output of level 0.
import ctypes
import zlib

library = ctypes.CDLL("libz.so.1")


def compress(data, level):
    size = ctypes.c_ulong(library.compressBound(ctypes.c_ulong(len(data))))
    out = ctypes.create_string_buffer(size.value)
    result = library.compress2(out, ctypes.byref(size), data, ctypes.c_ulong(len(data)), level)
    assert result == 0
    return out.raw[: size.value]


def numbers():
    state = 1
    while True:
        state = (state * 1103515245 + 12345) % 2**32
        yield state >> 16


def sample(kind, size):
    data = bytearray()
    random = numbers()
    while len(data) < size:
        n = next(random)
        if kind == 0:
            data.append(n % 256)
        elif kind == 1:
            data.append(b"node way relation "[n % 18])
        elif kind == 2:
            data.append(data[-777] if len(data) >= 777 and n % 256 < 250 else n % 256)
        elif kind == 3:
            data += b'<nd ref="%d"/>\n' % (n % 5000)
        else:
            data.append(n % 256 if len(data) // 40000 % 2 == 0 else 0)
    return bytes(data[:size])


for kind in range(5):
    data = sample(kind, 300000)
    checks = [zlib.crc32(compress(data, level)) for level in range(10)]
    print("[" + ", ".join("0x%08x" % c for c in checks) + "],")
for kind in range(5):
    data = sample(kind, 700)
    check = 0
    for size in range(701):
        for level in (1, 6, 9):
            check = zlib.crc32(compress(data[:size], level), check)
    print("0x%08x," % check)
