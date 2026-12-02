/* The i.MX RT1176's Cortex-M4 in its own map: the image runs from its code TCM (the M7 copies it
 * there, to 0x2020_0000 in the system map, and boots the M4 from that address), data and stack
 * in its system TCM.  NXP SDK MCUX_2.14.0 evkmimxrt1170 multicore hello_world,
 * cm4/armgcc/MIMXRT1176xxxxx_cm4_ram.ld: m_interrupts/m_text at 0x1FFE0000 (128 KiB), m_data at
 * 0x20000000 (128 KiB).
 *
 * Bus masters (the USB controller's DMA) see the M4's TCMs at other addresses (the system map,
 * +0x220000: the SDK's CM4 fsl_memory.h, FSL_MEM_M4_TCM_OFFSET), so what they read or write
 * lives in .ocram, in the M4's slice of OCRAM (osrf-rt1176-ipc M4_OCRAM_ADDR), initialised from
 * the image by main. */
MEMORY
{
  FLASH : ORIGIN = 0x1FFE0000, LENGTH = 128K
  RAM   : ORIGIN = 0x20000000, LENGTH = 128K
  OCRAM : ORIGIN = 0x20290000, LENGTH = 128K
}

SECTIONS
{
  .ocram : ALIGN(4)
  {
    __socram = .;
    *(.ocram .ocram.*);
    . = ALIGN(4);
    __eocram = .;
  } > OCRAM AT > FLASH
  __siocram = LOADADDR(.ocram);
} INSERT AFTER .uninit;
/* not after .bss: cortex-m-rt's `__ebss = .` follows what is inserted there, and its reset
 * handler then zeroed from 0x2000_0000 up to the end of .ocram, faulting past the TCM before
 * main [measured 2026-10-15: the M4 never ran] */
ASSERT(__ebss <= ORIGIN(RAM) + LENGTH(RAM), "the M4's .bss runs out of its system TCM");
