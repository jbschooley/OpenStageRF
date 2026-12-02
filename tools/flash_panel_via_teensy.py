#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Relay a prepared panel update through the rack USB, then restore its normal image.
No Pico USB movement after the first resident-loader install. Audio pauses while
this explicit maintenance image runs. Defaults to validation only; --flash runs it.
"""
import argparse, hashlib, queue, shutil, subprocess, sys, threading, time
from pathlib import Path
import serial
from serial.tools import list_ports

def validate(directory):
    directory=directory.resolve()
    hashes={}
    for line in (directory/'SHA256SUMS').read_text().splitlines():
        digest,name=line.split(maxsplit=1)
        hashes[Path(name.strip()).name]=digest
    for name in ('normal.elf','normal.hex','updater.elf','updater.hex'):
        p=directory/name
        if hashlib.sha256(p.read_bytes()).hexdigest()!=hashes.get(name):
            raise ValueError(f'Unverified artifact: {p}')
    return directory

def identity(port,location):
    found=[p for p in list_ports.comports() if p.device==port]
    if len(found)!=1 or (found[0].vid,found[0].pid)!=(0x5824,0x27dd) or found[0].location!=location:
        raise ValueError(f'Rack USB identity/location mismatch for {port}; no reset sent')
    return found[0].serial_number

def wait_port(port,location,expected,seconds=12):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        try:
            if identity(port,location)==expected: return
        except ValueError: pass
        time.sleep(.1)
    raise TimeoutError('Rack CDC port did not return with the expected identity')

def flash(port,location,expected,image,loader):
    if identity(port,location)!=expected: raise ValueError('Rack serial identity changed')
    with serial.Serial(port,134,timeout=.2,exclusive=True): time.sleep(.5)
    subprocess.run([loader,'--mcu=TEENSY41','-w','-v',str(image)],check=True,timeout=35)
    wait_port(port,location,expected)

def monitor(port,elf,directory,timeout):
    decoder=shutil.which('defmt-print')
    if not decoder: raise RuntimeError('defmt-print is required')
    result=queue.Queue()
    raw_path=directory/'upload.raw';text_path=directory/'upload.txt'
    with text_path.open('w') as text_log:
        process=subprocess.Popen([decoder,'-e',str(elf)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=False)
        def reader():
            for line in process.stdout:
                text=line.decode(errors='replace');text_log.write(text);text_log.flush();print(text,end='',flush=True)
                if 'panel updater: VERIFIED;' in text: result.put(True)
                elif 'panel updater: FAILED' in text: result.put(False)
        thread=threading.Thread(target=reader,daemon=True);thread.start()
        try:
            with raw_path.open('wb') as raw, serial.Serial(port,115200,timeout=.1,exclusive=True) as connection:
                end=time.monotonic()+timeout
                while time.monotonic()<end:
                    try: return result.get_nowait()
                    except queue.Empty: pass
                    data=connection.read(4096)
                    if data:
                        raw.write(data);raw.flush();process.stdin.write(data);process.stdin.flush()
                raise TimeoutError(f'No verified result within {timeout}s; raw/decoded logs retained')
        finally:
            process.stdin.close()
            try: process.wait(timeout=3)
            except subprocess.TimeoutExpired: process.terminate();process.wait(timeout=3)
            thread.join(timeout=3)

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--directory',type=Path,required=True)
    p.add_argument('--port',required=True)
    p.add_argument('--expected-location',required=True,help='Exact rack location from serial.tools.list_ports; never the pack')
    p.add_argument('--timeout',type=int,default=300)
    p.add_argument('--flash',action='store_true')
    a=p.parse_args();directory=validate(a.directory)
    print(f'Artifacts validated in {directory}')
    if not a.flash: print('Validation only; no USB port opened. Add --flash to update.');return
    loader=shutil.which('teensy_loader_cli')
    if not loader or not shutil.which('defmt-print'): raise RuntimeError('teensy_loader_cli and defmt-print must be in PATH')
    expected=identity(a.port,a.expected_location)
    attempted=False;verified=False
    try:
        attempted=True
        flash(a.port,a.expected_location,expected,directory/'updater.hex',loader)
        verified=monitor(a.port,directory/'updater.elf',directory,a.timeout)
    finally:
        if attempted:
            print('Restoring normal rack firmware...',flush=True)
            flash(a.port,a.expected_location,expected,directory/'normal.hex',loader)
    if not verified: raise RuntimeError('Panel update did not verify; normal rack restored; inspect upload.txt')
    print('Panel update verified; normal rack firmware restored. Physical UI/audio check still required.')
if __name__=='__main__':
    try: main()
    except Exception as e: print(f'ERROR: {e}',file=sys.stderr);sys.exit(1)
