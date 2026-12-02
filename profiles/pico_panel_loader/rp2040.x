/* SPDX-License-Identifier: AGPL-3.0-or-later */
MEMORY {
 BOOT2 : ORIGIN = 0x10000000, LENGTH = 0x100
 FLASH : ORIGIN = 0x10000100, LENGTH = 64K - 0x100
 RAM : ORIGIN = 0x20000000, LENGTH = 264K
}
SECTIONS { .boot2 : { KEEP(*(.boot2)); } > BOOT2 } INSERT BEFORE .text;
ASSERT(_stack_start - _stack_end >= 16384, "Loader requires at least 16 KB stack");
