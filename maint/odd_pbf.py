"""Makes PBF files with odd but often valid fields for fuzz.py."""

import struct
import zlib


def varint(n):
    out = bytearray()
    n &= (1 << 64) - 1
    while n >= 0x80:
        out.append(n & 0x7f | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def zz(n):
    return (n << 1) ^ (n >> 63)


def f_varint(tag, n):
    return varint(tag << 3) + varint(n)


def f_bytes(tag, data):
    return varint(tag << 3 | 2) + varint(len(data)) + data


def lz4_block(data):
    """A block of literals only."""
    n = len(data)
    if n < 15:
        return bytes([n << 4]) + data
    out = bytearray([0xf0])
    n -= 15
    while n >= 255:
        out.append(255)
        n -= 255
    out.append(n)
    return bytes(out) + data

class Gen:
    def __init__(self, rng, clean):
        self.rng = rng
        self.clean = clean
        self.count = 0
        self.scale = rng.choice([0.03, 0.1, 0.3, 1])

    def odd(self, chance=0.03):
        return not self.clean and self.rng.random() < chance * self.scale

    def number(self):
        rng = self.rng
        kind = rng.randrange(8)
        if kind < 4:
            return rng.randrange(0, 40)
        if kind == 4:
            return rng.randrange(0, 1 << 20)
        if kind == 5:
            return rng.choice([0x7fffffff, 0x80000000, 0xffffffff, 1 << 32, (1 << 63) - 1, 1 << 63, (1 << 64) - 1, 0xfffffffe])
        if kind == 6:
            return rng.randrange(1 << 64)
        return (1 << 64) - rng.randrange(1, 5)

    def var(self, n):
        """A varint, sometimes with more bytes than it needs."""
        data = varint(n)
        if self.odd(0.01):
            data = bytearray(data)
            room = 10 - len(data)
            if room > 0:
                extra = self.rng.randrange(1, room + 1)
                data[-1] |= 0x80
                data += b'\x80' * (extra - 1) + b'\0'
            return bytes(data)
        if self.odd(0.002):
            return b'\xff' * self.rng.randrange(8, 14)
        return data

    def field(self, tag, n):
        if self.odd(0.01):
            return self.junk(tag)
        return varint(tag << 3) + self.var(n)

    def bytes_field(self, tag, data):
        if self.odd(0.01):
            return self.junk(tag)
        length = len(data)
        if self.odd(0.005):
            length = max(0, length + self.rng.choice([-1, 1, 5, 1000]))
        return varint(tag << 3 | 2) + self.var(length) + data

    def junk(self, tag):
        rng = self.rng
        kind = rng.randrange(8)
        if kind == 0:
            return varint(tag << 3 | 1) + bytes(8)
        if kind == 1:
            return varint(tag << 3 | 5) + bytes(4)
        if kind == 2:
            return varint(tag << 3) + varint(self.number())
        if kind == 3:
            return f_bytes(tag, bytes(rng.randrange(256) for _ in range(rng.randrange(6))))
        if kind == 4:
            return b''
        if kind == 5:
            return varint(tag << 3 | rng.choice([3, 4, 6, 7]))
        if kind == 6:
            return varint(rng.choice([0, 19000, 19999, 18999, 20000, 100]) << 3 | rng.choice([0, 0, 1, 2, 5])) + bytes(8)
        return b'\x80'

    def packed(self, tag, numbers):
        """Mostly a packed list, sometimes single fields."""
        rng = self.rng
        if self.odd(0.02):
            return b''.join(self.field(tag, n) for n in numbers)
        if len(numbers) == 1 and rng.random() < 0.3:
            return self.field(tag, numbers[0])
        if not numbers and rng.random() < 0.7:
            return b''
        data = b''.join(self.var(n) for n in numbers)
        if self.odd(0.01):
            data = data[:-1]
        return self.bytes_field(tag, data)

    def deltas(self, values):
        last = 0
        out = []
        for value in values:
            d = (value - last + (1 << 63)) % (1 << 64) - (1 << 63)
            out.append(zz(d) & (1 << 64) - 1)
            last = value
        return out

    def ident(self):
        rng = self.rng
        self.count += 1
        kind = rng.randrange(20)
        if kind == 0:
            return rng.choice([0, -1, -self.count, (1 << 63) - 1, -(1 << 63), 1 << 40])
        return self.count

    def sid(self):
        if self.odd(0.004):
            return self.rng.choice([self.strings, self.strings + 1, 1000000, 0xffffffff, 0x80000000, (1 << 64) - 1, 1 << 32])
        return self.rng.randrange(self.strings) if self.strings else 0

    def coord(self, limit):
        rng = self.rng
        kind = rng.randrange(12)
        if kind == 0 and not self.clean:
            return rng.choice([(1 << 63) - 1, -(1 << 63), 1 << 40, 0, 214748364700, 2147483647, -214748364800])
        if kind == 1:
            return rng.choice([limit * 10**7, -limit * 10**7, limit * 10**7 + 1, 0])
        return rng.randrange(-limit * 10**7, limit * 10**7)

    def version(self):
        rng = self.rng
        if self.odd(0.004):
            return rng.choice([(1 << 64) - 2, 1 << 31, 0xffffffff, (1 << 64) - 1, 1 << 32, 0x7fffffff])
        return rng.choice([0, 1, 1, 2, 3, 100, (1 << 64) - 1] if rng.random() < 0.2 else [1, 2, 3])

    def changeset(self):
        rng = self.rng
        if self.odd(0.004):
            return rng.choice([-2, 0xffffffff, 0xfffffffe, -1, 1 << 32, 1 << 40])
        return rng.randrange(1000)

    def uid(self):
        rng = self.rng
        if rng.random() < 0.05:
            return rng.choice([-1, -5, 0, 0x7fffffff, -0x80000000])
        return rng.randrange(1000)

    def time(self):
        rng = self.rng
        if rng.random() < 0.05:
            return rng.choice([0, -1, 0xffffffff, 1 << 32, -(1 << 40), 1 << 62])
        return rng.randrange(1 << 31)

    def info(self):
        rng = self.rng
        parts = []
        if rng.random() < 0.9:
            parts.append(self.field(1, self.version()))
        if rng.random() < 0.9:
            parts.append(self.field(2, self.time() & (1 << 64) - 1))
        if rng.random() < 0.9:
            parts.append(self.field(3, self.changeset() & (1 << 64) - 1))
        if rng.random() < 0.9:
            parts.append(self.field(4, self.uid() & (1 << 64) - 1))
        if rng.random() < 0.9:
            parts.append(self.field(5, self.sid()))
        if rng.random() < 0.3:
            parts.append(self.field(6, rng.choice([0, 1, 1, 0, 2, 128, 256, 1 << 32])))
        if self.odd(0.05):
            parts.append(self.junk(rng.randrange(1, 9)))
        if rng.random() < 0.1:
            rng.shuffle(parts)
        return b''.join(parts)

    def shuffle(self, parts):
        if self.rng.random() < 0.1:
            self.rng.shuffle(parts)
        if self.odd(0.03):
            parts.insert(self.rng.randrange(len(parts) + 1), self.junk(self.rng.randrange(1, 13)))
        return b''.join(parts)

    def tag_lists(self):
        rng = self.rng
        n = rng.choice([0, 0, 1, 1, 2, 3, 8])
        keys = [self.sid() for _ in range(n)]
        vals = [self.sid() for _ in range(n)]
        if self.odd(0.05):
            (keys if rng.random() < 0.5 else vals).append(self.sid())
        if self.odd(0.03):
            (keys if rng.random() < 0.5 else vals).clear()
        return [self.packed(2, keys), self.packed(3, vals)]

    def node(self):
        rng = self.rng
        parts = [self.field(1, zz(self.ident()) & (1 << 64) - 1)] + self.tag_lists()
        if rng.random() < 0.9:
            parts.append(self.bytes_field(4, self.info()))
        if not self.odd(0.01):
            parts.append(self.field(8, zz(self.coord(90)) & (1 << 64) - 1))
        if not self.odd(0.01):
            parts.append(self.field(9, zz(self.coord(180)) & (1 << 64) - 1))
        return self.shuffle(parts)

    def way(self):
        rng = self.rng
        parts = [self.field(1, self.ident() & (1 << 64) - 1)] + self.tag_lists()
        if rng.random() < 0.9:
            parts.append(self.bytes_field(4, self.info()))
        n = rng.choice([0, 1, 2, 3, 10, 200])
        refs = [rng.randrange(-5, 1000) for _ in range(n)]
        parts.append(self.packed(8, self.deltas(refs)))
        if rng.random() < 0.3:
            for tag, limit in ((9, 90), (10, 180)):
                count = n + (rng.randrange(-2, 3) if self.odd(0.1) else 0)
                if not self.odd(0.05):
                    parts.append(self.packed(tag, self.deltas([self.coord(limit) for _ in range(max(0, count))])))
        return self.shuffle(parts)

    def relation(self):
        rng = self.rng
        parts = [self.field(1, self.ident() & (1 << 64) - 1)] + self.tag_lists()
        if rng.random() < 0.9:
            parts.append(self.bytes_field(4, self.info()))
        n = rng.choice([0, 1, 2, 3, 10, 100])
        counts = [max(0, n + (rng.randrange(-2, 3) if self.odd(0.04) else 0)) for _ in range(3)]
        parts.append(self.packed(8, [self.sid() for _ in range(counts[0])]))
        parts.append(self.packed(9, self.deltas([rng.randrange(-5, 1000) for _ in range(counts[1])])))
        parts.append(self.packed(10, [rng.randrange(3) if not self.odd(0.002) else rng.choice([3, 4, (1 << 64) - 1, 1 << 32]) for _ in range(counts[2])]))
        return self.shuffle(parts)

    def dense(self):
        rng = self.rng
        n = rng.choice([0, 1, 2, 5, 30, 200])
        def count():
            return max(0, n + (rng.randrange(-2, 3) if self.odd(0.03) else 0))
        parts = [self.packed(1, self.deltas([self.ident() for _ in range(n)]))]
        if rng.random() < 0.8:
            info = []
            if rng.random() < 0.95:
                info.append(self.packed(1, [self.version() for _ in range(count())]))
            if rng.random() < 0.95:
                info.append(self.packed(2, self.deltas([self.time() for _ in range(count())])))
            if rng.random() < 0.95:
                info.append(self.packed(3, self.deltas([self.changeset() for _ in range(count())])))
            if rng.random() < 0.95:
                uids = [self.uid() for _ in range(count())]
                info.append(self.packed(4, [zz((d + (1 << 31)) % (1 << 32) - (1 << 31)) & 0xffffffff for d in [b - a for a, b in zip([0] + uids, uids)]]))
            if rng.random() < 0.95:
                sids = [self.sid() for _ in range(count())]
                info.append(self.packed(5, [zz((d + (1 << 31)) % (1 << 32) - (1 << 31)) & 0xffffffff for d in [b - a for a, b in zip([0] + sids, sids)]]))
            if rng.random() < 0.3:
                info.append(self.packed(6, [rng.choice([0, 1, 1, 1, 2]) for _ in range(count())]))
            parts.append(self.bytes_field(5, self.shuffle(info) if info else b''))
        parts.append(self.packed(8, self.deltas([self.coord(90) for _ in range(count())])))
        parts.append(self.packed(9, self.deltas([self.coord(180) for _ in range(count())])))
        if rng.random() < 0.7:
            tags = []
            for _ in range(count()):
                for _ in range(rng.choice([0, 0, 0, 1, 2, 5])):
                    key = self.sid()
                    tags += [key or 1, self.sid()]
                tags.append(0)
            if self.odd(0.03) and tags:
                tags.pop()
            if self.odd(0.03) and tags:
                tags.insert(rng.randrange(len(tags)), rng.randrange(3))
            parts.append(self.packed(10, tags))
        return self.shuffle(parts)

    def string(self):
        rng = self.rng
        kind = rng.randrange(12)
        if kind == 0:
            return b''
        if kind == 1:
            return ('\u00e4\u4e2d\U0001f600' * rng.randrange(1, 9)).encode()
        if kind == 2:
            return bytes(rng.randrange(1, 256) for _ in range(rng.randrange(1, 9)))
        if kind == 3:
            return bytes(rng.randrange(33, 126) for _ in range(rng.choice([255, 256, 1023, 1024])))
        return bytes(rng.randrange(97, 123) for _ in range(rng.randrange(1, 16)))

    def block(self):
        rng = self.rng
        table = [b''] + [self.string() for _ in range(rng.choice([1, 5, 30]))]
        if self.odd(0.01):
            table.append(bytes(rng.randrange(33, 126) for _ in range(1025)))
        self.strings = len(table)
        parts = [self.bytes_field(1, b''.join(self.bytes_field(1, s) for s in table))]
        if self.odd(0.01):
            parts.append(f_bytes(1, f_bytes(1, b'x')))
        for _ in range(rng.choice([1, 1, 1, 2, 3])):
            group = []
            kind = rng.randrange(5)
            for _ in range(rng.choice([1, 3, 20])):
                now = kind if kind < 4 else rng.randrange(4)
                make = (self.node, self.dense, self.way, self.relation)[now]
                group.append(self.bytes_field(now + 1, make()))
                if now == 1 and rng.random() < 0.8:
                    break
            if self.odd(0.02):
                group.append(self.junk(rng.randrange(1, 7)))
            parts.append(self.bytes_field(2, b''.join(group)))
        if rng.random() < 0.15:
            parts.append(self.field(17, rng.choice([100, 1, 1000, 10000, 0, (1 << 64) - 1, 1 << 31, 99])))
        if rng.random() < 0.1:
            parts.append(self.field(18, rng.choice([1000, 1, 1000000, 0, (1 << 64) - 1, 999])))
        if rng.random() < 0.1:
            parts.append(self.field(19, rng.choice([0, 100, 10**9, (1 << 64) - 12345, (1 << 63) - 1, 1 << 63])))
        if rng.random() < 0.1:
            parts.append(self.field(20, rng.choice([0, 100, 10**9, (1 << 64) - 12345, (1 << 63) - 1, 1 << 63])))
        if rng.random() < 0.2:
            rng.shuffle(parts)
        data = b''.join(parts)
        if self.odd(0.02) and data:
            data = bytearray(data)
            data[rng.randrange(len(data))] ^= 1 << rng.randrange(8)
            data = bytes(data)
        return data

    def blob(self, data):
        rng = self.rng
        size = len(data)
        if self.odd(0.01):
            size = rng.choice([0, size - 1, size + 1, (1 << 64) - 1, 32 << 20, (32 << 20) + 1, 1 << 31, 1 << 32])
        kind = rng.randrange(4)
        if kind == 0:
            parts = [f_bytes(1, data)]
            if rng.random() < 0.5:
                parts.insert(0, self.field(2, size))
        elif kind == 1:
            parts = [self.field(2, size), f_bytes(6, lz4_block(data))]
        else:
            packed = zlib.compress(data, rng.choice([0, 1, 6, 9]))
            if self.odd(0.01):
                packed = bytearray(packed)
                packed[rng.randrange(len(packed))] ^= 1 << rng.randrange(8)
                packed = bytes(packed)
            parts = [self.field(2, size), f_bytes(3, packed)]
        if self.odd(0.005):
            parts.append(rng.choice([f_bytes(4, b'x'), f_bytes(5, b'x'), f_bytes(7, b'x'), b'\x22', b'\x3a', b'\x2a', f_varint(4, 1), f_varint(7, 1)]))
        if rng.random() < 0.1:
            rng.shuffle(parts)
        return b''.join(parts)

    def frame(self, kind, blob):
        rng = self.rng
        size = len(blob)
        if self.odd(0.005):
            size = rng.choice([0, size - 1, size + 1, 32 << 20, (32 << 20) + 1, (1 << 64) - 1, 1 << 31, 1 << 32])
        if self.odd(0.005):
            kind = rng.choice([b'', b'O', b'OSM', kind + b'\0', kind + b'\0x', kind + b'x', b'OSMData', b'OSMHeader'])
        parts = [self.bytes_field(1, kind), self.field(3, size)]
        if rng.random() < 0.1:
            parts.insert(1, f_bytes(2, b'index'))
        if rng.random() < 0.05:
            rng.shuffle(parts)
        header = b''.join(parts)
        length = len(header)
        if self.odd(0.003):
            length = rng.choice([0, length - 1, length + 1, 65536, 65537, 1 << 31])
        return struct.pack('>I', length) + header + blob

    def header(self):
        rng = self.rng
        parts = []
        if rng.random() < 0.5:
            box = [self.coord(180), self.coord(180), self.coord(90), self.coord(90)]
            sides = [self.field(i + 1, zz(v) & (1 << 64) - 1) for i, v in enumerate(box)]
            if self.odd(0.03):
                sides.pop()
            parts.append(self.bytes_field(1, b''.join(sides)))
            if rng.random() < 0.1:
                parts.append(parts[-1])
        for feature in (b'OsmSchema-V0.6', b'DenseNodes', b'HistoricalInformation'):
            if rng.random() < 0.7:
                parts.append(self.bytes_field(4, feature))
        if self.odd(0.02):
            parts.append(self.bytes_field(4, rng.choice([b'', b'O', b'Dense', b'DenseNodes\0', b'DenseNodes\0x', b'LocationsOnWays', b'\xff', b'a\0b'])))
        for _ in range(rng.choice([0, 0, 1, 2])):
            parts.append(self.bytes_field(5, rng.choice([b'Sort.Type_then_ID', b'LocationsOnWays', b'x', b'', b'a\0b', b'Has_Metadata'])))
        if rng.random() < 0.7:
            parts.append(self.bytes_field(16, rng.choice([b'gen', b'', b'a b', b'\xc3\xa4', b'<&>'])))
        if rng.random() < 0.3:
            parts.append(self.field(32, self.time() & (1 << 64) - 1))
        if rng.random() < 0.3:
            parts.append(self.field(33, self.number()))
        if rng.random() < 0.3:
            parts.append(self.bytes_field(34, b'http://x/' + self.string()))
        rng.shuffle(parts)
        return b''.join(parts)

    def file(self):
        rng = self.rng
        out = self.frame(b'OSMHeader', self.blob(self.header()))
        for _ in range(rng.choice([0, 1, 1, 2, 3])):
            out += self.frame(b'OSMData', self.blob(self.block()))
        if self.odd(0.02):
            out = out[:rng.randrange(len(out))]
        return out
