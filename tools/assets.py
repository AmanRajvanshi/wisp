#!/usr/bin/env python3
"""Regenerates assets/wisp.icns and assets/wisp.res (Windows icon + manifest). Standard library only.
Run on macOS (needs iconutil). The outputs are committed, so normal builds never need this."""
import math, os, struct, subprocess, tempfile, zlib

def render(n):
    out = bytearray()
    m, r = n * .06, n * .22                     # margin, corner radius
    aa = max(1.0, n / 256)
    for y in range(n):
        out.append(0)
        for x in range(n):
            px, py = x + .5, y + .5
            qx = abs(px - n / 2) - (n / 2 - m - r); qy = abs(py - n / 2) - (n / 2 - m - r)
            d = math.hypot(max(qx, 0), max(qy, 0)) + min(max(qx, qy), 0) - r
            a = min(max(.5 - d / aa, 0), 1)
            t = (px + py) / (2 * n)
            c = [28 + 40 * t, 40 + 130 * t, 92 + 120 * t]
            for i, amp in enumerate((.055, .07, .055)):       # three drifting lines
                mid = n * (.34 + .16 * i) + math.sin(px / n * 2 * math.pi + i * .9) * n * amp
                inside = n * .19 + i * n * .03 < px < n * .81 - (2 - i) * n * .03
                k = min(max(.5 - (abs(py - mid) - n * .028) / aa, 0), 1) if inside else 0
                c = [v + (255 - v) * k for v in c]
            out += bytes((*(int(v) for v in c), int(a * 255)))
    def chunk(k, d): return struct.pack('>I', len(d)) + k + d + struct.pack('>I', zlib.crc32(k + d))
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', n, n, 8, 6, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(bytes(out), 9)) + chunk(b'IEND', b''))

MANIFEST = b'''<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>
<compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application><supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/></application></compatibility>
<application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings><dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness></windowsSettings></application>
<dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
</assembly>'''

def res(kind, ident, data, flags=0x1030):
    head = struct.pack('<HHHH', 0xFFFF, kind, 0xFFFF, ident) + struct.pack('<IHHII', 0, flags, 1033, 0, 0)
    return struct.pack('<II', len(data), len(head) + 8) + head + data + b'\0' * (-len(data) % 4)

os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'assets'))
png = {n: render(n) for n in (16, 32, 48, 128, 256)}

blob = struct.pack('<IIHHHHIHHII', 0, 32, 0xFFFF, 0, 0xFFFF, 0, 0, 0, 0, 0, 0)
group = struct.pack('<HHH', 0, 1, 4)
for i, n in enumerate((16, 32, 48, 256), 1):
    blob += res(3, i, png[n])
    group += struct.pack('<BBBBHHIH', n & 255, n & 255, 0, 0, 1, 32, len(png[n]), i)
blob += res(14, 1, group) + res(24, 1, MANIFEST)
open('wisp.res', 'wb').write(blob)

with tempfile.TemporaryDirectory(suffix='.iconset') as d:
    for name, n in (('16x16', 16), ('16x16@2x', 32), ('32x32', 32), ('128x128', 128), ('128x128@2x', 256), ('256x256', 256)):
        open(f'{d}/icon_{name}.png', 'wb').write(png[n])
    subprocess.run(['iconutil', '-c', 'icns', '-o', 'wisp.icns', d], check=True)
