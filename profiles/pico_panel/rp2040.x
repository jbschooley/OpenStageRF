/* SPDX-License-Identifier: AGPL-3.0-or-later */
MEMORY {
    FLASH : ORIGIN = 0x10010000, LENGTH = 768K
    RAM : ORIGIN = 0x20000000, LENGTH = 264K
}
SECTIONS { /DISCARD/ : { *(.boot2) } }
ASSERT(_stack_start - _stack_end >= 16384, "Panel requires at least 16 KB stack");
