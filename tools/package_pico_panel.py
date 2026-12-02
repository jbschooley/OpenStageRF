#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Build-only: resident loader + relocated UI + active manifest for first USB install.
The .osp package contains only a fixed-target header and the UI app, never a loader.
"""
import argparse, hashlib, struct, zlib
from pathlib import Path
APP=0x10000
SLOT=0xc0000
ACTIVE=0x1f0000
PENDING=0x1f1000
BASE=0x10000000

def package(app:bytes,board:int)->bytes:
    if not 256<=len(app)<=SLOT: raise ValueError('app does not fit its 768 KiB slot')
    sp,pc=struct.unpack_from('<II',app)
    ram_end=0x20042000 if board==1 else 0x20080000
    if not (0x20000000<sp<=ram_end and sp%8==0 and pc&1 and BASE+APP<=pc<BASE+APP+len(app)):
        raise ValueError('wrong vector table / app was not linked at 0x10010000')
    header=bytearray(64)
    struct.pack_into('<8sBBHII',header,0,b'OSPUI001',board,1,0,BASE+APP,len(app))
    header[20:52]=hashlib.sha256(app).digest()
    struct.pack_into('<I',header,52,zlib.crc32(app))
    struct.pack_into('<I',header,60,zlib.crc32(header[:60]))
    return bytes(header)+app

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--board',choices=['pico','pico2'],required=True)
    p.add_argument('--app',type=Path,required=True)
    p.add_argument('--loader',type=Path,required=True)
    p.add_argument('--out',type=Path,required=True)
    a=p.parse_args()
    app=a.app.read_bytes();loader=a.loader.read_bytes()
    if len(loader)>APP: raise ValueError('resident loader exceeds 64 KiB')
    blob=package(app,1 if a.board=='pico' else 2)
    # Include erased staging/pending space so a USB reinstall cannot revive an old pending image.
    initial=bytearray(b'\xff'*(PENDING+4096))
    initial[:len(loader)]=loader
    initial[APP:APP+len(app)]=app
    initial[ACTIVE:ACTIVE+64]=blob[:64]
    a.out.mkdir(parents=True,exist_ok=True)
    (a.out/'panel.osp').write_bytes(blob)
    (a.out/'initial.bin').write_bytes(initial)
    print(f'Prepared {len(app)}-byte {a.board} app; SHA256 {hashlib.sha256(app).hexdigest()}')
if __name__=='__main__': main()
