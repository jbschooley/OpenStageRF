/* Raspberry Pi Pico 2: RP2350A, 4 MB QSPI flash, 520 KB SRAM.
 *
 * The RP2350 boot ROM looks for an IMAGE_DEF block at the start of the
 * image (embassy-rp emits it into `.start_block`) and for the optional
 * binary-info entries; the sections below place them where the ROM and
 * picotool expect.  Layout follows embassy's rp235x example.
 */
MEMORY {
    FLASH : ORIGIN = 0x10000000, LENGTH = 4096K
    RAM   : ORIGIN = 0x20000000, LENGTH = 512K
    SRAM4 : ORIGIN = 0x20080000, LENGTH = 4K
    SRAM5 : ORIGIN = 0x20081000, LENGTH = 4K
}

SECTIONS {
    .start_block : ALIGN(4)
    {
        __start_block_addr = .;
        KEEP(*(.start_block));
        KEEP(*(.boot_info));
    } > FLASH
} INSERT AFTER .vector_table;

/* move .text to start /after/ the boot info */
_stext = ADDR(.start_block) + SIZEOF(.start_block);

SECTIONS {
    .bi_entries : ALIGN(4)
    {
        __bi_entries_start = .;
        KEEP(*(.bi_entries));
        . = ALIGN(4);
        __bi_entries_end = .;
    } > FLASH
} INSERT AFTER .text;

SECTIONS {
    .end_block : ALIGN(4)
    {
        __end_block_addr = .;
        KEEP(*(.end_block));
    } > FLASH
} INSERT AFTER .uninit;

PROVIDE(start_to_end = __end_block_addr - __start_block_addr);
PROVIDE(end_to_start = __start_block_addr - __end_block_addr);

/* The per-block hot code runs from RAM.  The 16 KB XIP cache does not hold the
 * pack's per-block working set: at 580 flash misses a block (~60 cycles each at
 * clk_sys / 2) the misses were most of the pack's "machinery" (2026-09-28).
 * Input sections are matched by mangled crate name; the first match in the
 * script wins, and this file is included before link.x's .text.  Copied into
 * place by the profile's `copy_ram_text`, first thing in `main`: nothing that
 * runs before it (Reset, embassy-rp's pre-init) may be matched here: the copy itself
 * is a word loop, not memcpy, and the mem functions are matched below on that basis. */
SECTIONS {
    .ramtext : ALIGN(4)
    {
        __sramtext = .;
        *(.text.*embassy_executor*)
        *(.text.*osrf_app_audio_link*)
        *(.text.*osrf_audio_runtime*)
        *(.text.*osrf_audio*)
        *(.text.*osrf_stream*)
        *(.text.*osrf_board_pico25audio* .text.*osrf_board_pico26direct*)
        /* 2026-10-02: what the streaming pack's per-block path still fetched from flash
         * (87 XIP misses a block in standard mode): the stream key's ChaCha/Poly, the radio
         * adapter and its phy wrappers, the channels, joins, timers and critical sections
         * every task polls through, and the mem functions (~10 % of core 0's samples). */
        *(.text.*osrf_crypto* .text.*osrf_phy_si446x_stream* .text.*osrf_phy_api*)
        *(.text.*embassy_sync* .text.*embassy_futures* .text.*embassy_time*)
        *(.text.*critical_section*)
        *(.text.*defmt*)
        *(.text.memcpy .text.memmove .text.memset .text.memcmp .text.__aeabi_mem* .text.*compiler_builtins3mem*)
        . = ALIGN(4);
        __eramtext = .;
    } > RAM AT > FLASH
    __siramtext = LOADADDR(.ramtext);
} INSERT AFTER .data;

/* The stream port's 16 KB receive ring (`osrf_board_pico2::direct::RxRing`, a profile places
 * it with `#[link_section = ".osrf_rxring"]`) at the start of RAM, before .data.  Its DMA ring
 * wrap needs it 16 KB aligned; in .bss that alignment went to the whole section, and the pad
 * between .ramtext and .bss (up to 16 KB) came out of the core-0 stack (2026-10-17: 12 KB of
 * the candidate's 43 KB).  NOLOAD: not zeroed at boot (`DirectRx::start_ring` clears it). */
SECTIONS {
    .osrf_rxring (NOLOAD) : ALIGN(16384)
    {
        KEEP(*(.osrf_rxring .osrf_rxring.*));
        . = ALIGN(4);
    } > RAM
} INSERT BEFORE .data;

/* The core-0 stack is what is left between the statics (_stack_end, after .uninit) and the
 * top of RAM, and it fails silently when it is too small: a profile sets the floor with
 * `--defsym=__osrf_stack_min=<bytes>` (the audio app's build.rs does, per role). */
ASSERT(_stack_start - _stack_end >= (DEFINED(__osrf_stack_min) ? __osrf_stack_min : 0), "
ERROR(osrf-board-pico2): the core-0 stack (_stack_start - _stack_end) is under __osrf_stack_min:
the statics (.data, .ramtext, .bss, .uninit) grew into it. Move tables that are not touched
every block out of RAM, or shrink the statics.");
