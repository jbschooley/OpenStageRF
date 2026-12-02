/* The RAM flasher's image: one blob in ITCM from 0x0 (code, constants, data, zeroed .bss), which
   tools/flash_rt1176.py writes as is.  The mailbox and the stack are in DTCM, outside the image
   (src/main.rs). */
MEMORY
{
  ITCM (rwx) : ORIGIN = 0x00000000, LENGTH = 64K
}
ENTRY(flasher_entry)
SECTIONS
{
  .image :
  {
    KEEP(*(.vectors));
    KEEP(*(.entry));
    *(.text .text.*);
    *(.rodata .rodata.*);
    . = ALIGN(4);
    *(.data .data.*);
    . = ALIGN(4);
    __sbss = .;
    *(.bss .bss.*);
    *(COMMON);
    . = ALIGN(4);
    __ebss = .;
    /* make objcopy emit the zeroed .bss as part of the blob */
    LONG(0);
  } > ITCM
  /DISCARD/ : { *(.ARM.exidx .ARM.exidx.*) *(.ARM.extab .ARM.extab.*) }
}
