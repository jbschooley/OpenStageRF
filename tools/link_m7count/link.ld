/* linkcount: code at 0 ("ITCM"), data and stack at 0x2000_0000 ("DTCM"), as the pcm count
   (`codec_m7count/link_pcm.ld` on `pcm-cost`): the RT1176 bench image's layout, both single-cycle.
   The code osrf-crypto places in RAM on bare-metal targets goes with the rest of the code, where
   the counter sees it. */
MEMORY {
  ITCM (rx)  : ORIGIN = 0x00000000, LENGTH = 1M
  DTCM (rwx) : ORIGIN = 0x20000000, LENGTH = 4M
}
ENTRY(lc_init);
EXTERN(LC_ENTRIES);
SECTIONS {
  .text : { *(.text .text.*) *(.data.osrf_crypto_*) } > ITCM
  .rodata : { *(.rodata .rodata.*) } > DTCM
  .data : { *(.data .data.*) } > DTCM
  .bss (NOLOAD) : { *(.bss .bss.*) *(COMMON) } > DTCM
  /DISCARD/ : { *(.ARM.exidx .ARM.exidx.*) }
}
