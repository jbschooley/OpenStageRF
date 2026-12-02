#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Audit a native rack link: generated control polls cached, audio hot, startup copies valid.
Read-only; never opens hardware. Pass the matching LLD map and ELF from the same build.
"""
import argparse
import json
import subprocess
from pathlib import Path


def audit(map_file: Path, elf: Path, hq: bool = False):
    sections = {}
    for line in map_file.read_text().splitlines():
        fields = line.split(None, 4)
        if len(fields) != 5 or fields[4] not in {'.boot', '.vector_table', '.xip', '.text', '.rodata', '.data', '.bss', '.stack', '.uninit', '.heap'}:
            continue
        vma, lma, size = (int(v, 16) for v in fields[:3])
        sections[fields[4]] = (vma, lma, size)
    symbols = {}
    functions = []
    function_addresses = set()
    for line in subprocess.check_output(['arm-none-eabi-readelf', '--wide', '--syms', str(elf)], text=True).splitlines():
        fields = line.split()
        if len(fields) >= 8 and fields[3] == 'FUNC':
            function_addresses.add(int(fields[1], 16) & ~1)
    nm = subprocess.check_output(['arm-none-eabi-nm', '-S', '--defined-only', '--demangle', str(elf)], text=True)
    for line in nm.splitlines():
        f = line.split(None, 3)
        if len(f) == 3:
            addr, kind, name = f
        elif len(f) == 4:
            addr, _, kind, name = f
        else:
            continue
        address = int(addr, 16)
        symbols[name] = address
        if kind in {'t', 'T'} and address in function_addresses:
            functions.append((address, name))
    for section in ['text', 'rodata', 'data']:
        vma, lma, size = sections['.' + section]
        assert symbols['__s' + section] == vma, section
        assert symbols['__e' + section] == vma + size, section
        assert symbols['__si' + section] == lma, section
        assert 0x60000000 <= lma < lma + size <= 0x60200000, section
    text = sections['.text']
    rodata = sections['.rodata']
    assert text[0] == 0 and text[2] <= 8 * 32768, text
    assert rodata[0] == 0x20200000 and rodata[0] + rodata[2] <= 0x20280000, rodata
    assert sections['.stack'][2] == 88 * 1024
    # imxrt-rt's boot-data length excludes .data; retain and audit its existing formula.
    assert symbols['__image_size'] == sum(sections.get(n, (0, 0, 0))[2] for n in ['.boot', '.vector_table', '.xip', '.text', '.rodata'])
    control = [(a, n) for a, n in functions if any(p in n for p in [
        'audio_teensy::panel_host', 'audio_teensy::panel_layouts',
        'audio_teensy::rack_names', 'osrf_panel::', 'osrf_mix_layout::',
        'osrf_app_audio_link::layout::', 'osrf_link_mode::LinkMode::unit_capacity',
    ])]
    assert control, 'no control symbols in ELF'
    for address, name in control:
        assert rodata[0] <= address < rodata[0] + rodata[2], (hex(address), name)
    hot = []
    codec_module = 'osrf_codec::hq::fx' if hq else 'osrf_codec::fx'
    for prefix in ['osrf_app_audio_link::run_rack_with', 'osrf_audio::Transmitter::put_group', codec_module + '::BandShaper::code']:
        found = [(a, n) for a, n in functions if n.startswith(prefix)]
        assert found, prefix
        for address, name in found:
            assert text[0] <= address < text[0] + text[2], (hex(address), name)
        hot.extend(found)
    if hq:
        storage = [(a, n) for n, a in symbols.items() if n.endswith('::RACK_CODECS')]
        assert len(storage) == 1, storage
        assert symbols['__suninit'] <= storage[0][0] < symbols['__euninit']
        assert 0x20200000 <= symbols['__suninit'] < symbols['__euninit'] <= symbols['__eheap'] <= 0x20280000
        assert symbols['__ebss'] <= 0x20040000
    return {'hq': hq, 'text_bytes': text[2], 'itcm_free_bytes': 262144 - text[2],
            'cached_control_functions': len(control), 'audited_hot_functions': len(hot),
            'startup_copy_symbols': 'match VMA/LMA/size', 'image_bytes': symbols['__image_size']}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('map', type=Path)
    parser.add_argument('elf', type=Path)
    parser.add_argument('--hq', action='store_true', help='require the ten-bit hot path and cached codec storage')
    args = parser.parse_args()
    print(json.dumps(audit(args.map, args.elf, args.hq), indent=2))
