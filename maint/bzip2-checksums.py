# Prints the expected values for the test in
# crates/osmium-oxide/src/bzip2_output.rs, computed by the bzip2 library.
import bz2
import zlib


def numbers():
    state = 1
    while True:
        state = (state * 1103515245 + 12345) % 2**32
        yield state >> 16


def sample(kind, size):
    if kind == 5:
        # Rotations that are equal.
        return sample(2, size // 2) * 2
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


def main():
    for kind in range(6):
        check = 0
        for size in range(400):
            check = zlib.crc32(bz2.compress(sample(kind, size), 6), check)
        checks = [check]
        for size in (5000, 130000, 700000):
            checks.append(zlib.crc32(bz2.compress(sample(kind, size), 6)))
        print("        [" + ", ".join("0x%04x_%04x" % divmod(c, 1 << 16) for c in checks) + "],")


main()
