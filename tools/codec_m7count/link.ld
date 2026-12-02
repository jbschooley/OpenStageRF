/* Code at 0 ("ITCM"), data and stack at 0x2000_0000 ("DTCM"): the RT1176 bench image's
   layout, both single-cycle.  m7count.py maps both. */
MEMORY {
  ITCM (rx)  : ORIGIN = 0x00000000, LENGTH = 1M
  DTCM (rwx) : ORIGIN = 0x20000000, LENGTH = 4M
}
ENTRY(m7_init);
EXTERN(m7_block);
EXTERN(m7_decode);
EXTERN(m7_selftest);
SECTIONS {
  .text : { *(.text .text.*) } > ITCM
  .rodata : { *(.rodata .rodata.*) } > DTCM
  .data : { *(.data .data.*) } > DTCM
  .bss (NOLOAD) : { *(.bss .bss.*) *(COMMON) } > DTCM
  /DISCARD/ : { *(.ARM.exidx .ARM.exidx.*) }
}
