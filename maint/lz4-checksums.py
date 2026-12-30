# Prints the expected values for the test in crates/osmium-oxide/src/lz4.rs,
# computed by the LZ4 library.
import ctypes
import zlib

library = ctypes.CDLL("liblz4.so.1")


def compress(data, acceleration):
    size = library.LZ4_compressBound(len(data))
    out = ctypes.create_string_buffer(size)
    result = library.LZ4_compress_fast(data, out, len(data), size, acceleration)
    assert result > 0
    return out.raw[:result]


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
            data += b'<nd ref="%d"/>\n' % (n % 5000)
        elif kind == 3:
            data += bytes([97 + n % 3]) * (n // 3 % 700)
        else:
            data += b"n1 v1 x1 y2\n"
    return bytes(data[:size])


for kind in range(5):
    check = 0
    for size in range(400):
        check = zlib.crc32(compress(sample(kind, size), 1), check)
    checks = [check]
    for size in (5000, 65546, 65547, 300000):
        data = sample(kind, size)
        checks.append(zlib.crc32(compress(data, 7), zlib.crc32(compress(data, 1))))
    print("        [" + ", ".join("0x%04x_%04x" % divmod(c, 1 << 16) for c in checks) + "],")
