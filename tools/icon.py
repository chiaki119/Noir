"""Regenerate the native icon group. Uses only Python's standard library."""
from math import hypot
from pathlib import Path
from struct import pack
from zlib import compress, crc32


def sample(u, v, size):
    radius = hypot(max(abs(u) - .56, 0), max(abs(v) - .56, 0))
    if radius > .42:
        return None
    # Preserve the rim and the diagonal gap in the small shell icons.
    # Leave the original artwork at 48 px and above unchanged.
    if radius > .42 - max(.038, 1.65 / size):
        return 73
    cut = u + v * .64
    if hypot(u, v) > .67 or abs(cut) < max(.058, 1.45 / size):
        return 7
    return 248 if cut < 0 else int(158 - 74 * v)


def pixel(s, x, y):
    values = [c for i in range(8) for j in range(8)
              if (c := sample((x + (i + .5) / 8) * 2 / s - 1,
                              (y + (j + .5) / 8) * 2 / s - 1, s)) is not None]
    gray = sum(values) // max(len(values), 1)
    return bytes([gray, gray, gray, len(values) * 255 // 64])


def chunk(name, data):
    return pack('>I', len(data)) + name + data + pack('>I', crc32(name + data))


def icon(s):
    rows = [b''.join(pixel(s, x, y) for x in range(s)) for y in range(s)]
    if s <= 32:
        # Keep small icons usable in legacy Windows shell controls.
        head = pack('<10I', 40, s, 2*s, 0x200001, 0, s*s*4, 0, 0, 0, 0)
        return head + b''.join(reversed(rows)) + bytes(s * 4)
    data = b''.join(b'\0' + row for row in rows)
    return (b'\x89PNG\r\n\x1a\n'
            + chunk(b'IHDR', pack('>IIBBBBB', s, s, 8, 6, 0, 0, 0))
            + chunk(b'IDAT', compress(data, 9)) + chunk(b'IEND', b''))


if __name__ == '__main__':
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    header = pack('<HHH', 0, 1, len(sizes))
    body = b''
    for size in sizes:
        encoded = icon(size)
        header += pack('<BBBBHHII', size % 256, size % 256, 0, 0, 1, 32,
                       len(encoded), 6 + len(sizes)*16 + len(body))
        body += encoded
    (Path(__file__).resolve().parents[1] / 'assets/noir.ico').write_bytes(header + body)
