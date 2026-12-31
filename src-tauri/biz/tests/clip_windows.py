"""クリップボードに絵を置く・Rust が作った PNG を Python の読み方と画素で比べる(`windows_parts.rs` から)

    clip_windows.py put emf|bitmap <EMFの写し>   置いて「ok」と書き、標準入力が閉じるまで持ち主でいる
    clip_windows.py same clip|<EMF> <PNG>        同じものを `clipboard_image.py` で読み、画素が同じなら 0
"""
import ctypes
import struct
import sys
import zlib
from ctypes import wintypes
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "tools" / "inspection"))
from app.services import clipboard_image as ci   # noqa: E402

u, g = ctypes.WinDLL("user32"), ctypes.WinDLL("gdi32")
P = ctypes.c_void_p
for func, args, result in (
        (u.CreateWindowExW, [wintypes.DWORD, wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD] + [ctypes.c_int] * 4 + [P] * 4, P),
        (u.OpenClipboard, [P], wintypes.BOOL), (u.SetClipboardData, [wintypes.UINT, P], P),
        (g.CreateEnhMetaFileW, [P, wintypes.LPCWSTR, P, wintypes.LPCWSTR], P), (g.CloseEnhMetaFile, [P], P),
        (g.CreateSolidBrush, [wintypes.DWORD], P), (g.SelectObject, [P, P], P), (g.CreateBitmap, [ctypes.c_int, ctypes.c_int, wintypes.UINT, wintypes.UINT, P], P),
        (g.Rectangle, [P] + [ctypes.c_int] * 4, wintypes.BOOL), (g.Ellipse, [P] + [ctypes.c_int] * 4, wintypes.BOOL),
        (g.TextOutW, [P, ctypes.c_int, ctypes.c_int, wintypes.LPCWSTR, ctypes.c_int], wintypes.BOOL),
        (g.GetEnhMetaFileBits, [P, wintypes.UINT, P], wintypes.UINT)):
    func.argtypes, func.restype = args, result


def put(kind: str, copy: str) -> None:
    window = u.CreateWindowExW(0, "STATIC", "", 0, 0, 0, 0, 0, None, None, None, None)
    if kind == "emf":
        frame = wintypes.RECT(0, 0, 21000, 14850)
        dc = g.CreateEnhMetaFileW(None, None, ctypes.byref(frame), None)
        for i, color in enumerate((0x2040E0, 0x30C060, 0xE08020)):
            g.SelectObject(dc, g.CreateSolidBrush(color))
            g.Rectangle(dc, 40 + i * 120, 40, 140 + i * 120, 140 + i * 30)
            g.Ellipse(dc, 60 + i * 120, 220, 150 + i * 120, 300)
        g.TextOutW(dc, 50, 330, "点検シート 1号機", 9)
        handle = g.CloseEnhMetaFile(dc)
        size = g.GetEnhMetaFileBits(handle, 0, None)
        data = ctypes.create_string_buffer(size)
        g.GetEnhMetaFileBits(handle, size, data)
        Path(copy).write_bytes(data.raw)
    else:
        w, h = 37, 23
        bits = b"".join(bytes(((x * 7) % 256, (y * 11) % 256, (x * y) % 256, 0)) for y in range(h) for x in range(w))
        handle = g.CreateBitmap(w, h, 1, 32, bits)
    assert handle and u.OpenClipboard(window), "クリップボードを開けない"
    u.EmptyClipboard()
    assert u.SetClipboardData(14 if kind == "emf" else 2, handle), "クリップボードに置けない"
    u.CloseClipboard()
    print("ok", flush=True)
    sys.stdin.read()


def pixels(png: bytes) -> tuple:
    """(幅, 高さ, RGB)。書き手は2つとも、行の下ごしらえ無し(0)の RGB 8ビット。"""
    at, body, size = 8, b"", None
    while at < len(png):
        length, name = struct.unpack(">I4s", png[at:at + 8])
        data = png[at + 8:at + 8 + length]
        assert struct.unpack(">I", png[at + 8 + length:at + 12 + length])[0] == zlib.crc32(name + data), name
        if name == b"IHDR":
            size = struct.unpack(">IIBBBBB", data)
        elif name == b"IDAT":
            body += data
        at += 12 + length
    return size, zlib.decompress(body)


def same(source: str, png: str) -> None:
    want, meta = ci.read_image_png() if source == "clip" else ci.emf_to_png(Path(source).read_bytes())
    a, b = pixels(want), pixels(Path(png).read_bytes())
    assert a[0] == b[0], (a[0], b[0], meta)
    differ = sum(x != y for x, y in zip(a[1], b[1]))
    assert len(a[1]) == len(b[1]) and differ == 0, (len(a[1]), len(b[1]), differ)
    assert len(set(a[1])) > 2, "白いだけの絵"
    print("同じ", a[0][:2], meta["format"])


if __name__ == "__main__":
    {"put": put, "same": same}[sys.argv[1]](*sys.argv[2:])
