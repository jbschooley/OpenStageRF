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
  /* osrf-rt1176-ipc RACK_M4_OCRAM_ADDR / _BYTES: the M4_OCRAM_ADDR slice grown 76 KiB down for
   * the control API and the rack UI (http-api); without it only the top of it is used (.ocram,
   * empty) */
  OCRAM : ORIGIN = 0x2027D000, LENGTH = 204K
  /* osrf-rt1176-ipc RACK_M4_UI_SDRAM_ADDR / RACK_M4_NOR_BYTES: the web UI's files in the
   * SDRAM, where the M7 copies them from its image in the NOR (.m4_nor below) */
  UI    : ORIGIN = 0x80100000, LENGTH = 64K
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

/* The network and control-API code (feature `http-api`, docs/control/VISIONCB_HTTP_API.md §5 and
 * Q9): it does not fit the code TCM beside the panel host, so it runs from the M4's OCRAM slice,
 * through the LMEM system bus cache (on, write-through: src/main.rs `cache`, src/net/lmem.rs).
 * Selected by mangled name: smoltcp, osrf-control, and this crate's `net` (with `net::lmem`),
 * `http` and `api` modules (functions only; their anonymous constants stay in the
 * TCM).  No load address in the TCM: the M7's build.rs cuts it out of the TCM image
 * (objcopy --only-section) and the M7 copies it to its address before releasing the M4
 * (rt1176_audio_app/src/m4.rs).  Before .text, so these input sections are claimed here first.
 * Empty (and absent from the ELF) without the feature. */
SECTIONS
{
  .ocram_text : ALIGN(8)
  {
    __socram_text = .;
    *(.text._ZN7smoltcp* .text.*smoltcp*);
    *(.text._ZN12osrf_control* .text.*osrf_control*);
    *(.text._ZN7rack_m43net* .text.*rack_m4..net..*);
    *(.text._ZN7rack_m44http* .text.*rack_m4..http..*);
    *(.text._ZN7rack_m43api* .text.*rack_m4..api..*);
    /* the ADC health check (src/adc_health.rs, twice a second; build.rs puts its pattern here
     * with `http-api` only, the one build that copies this section) */
    /* OSRF_OCRAM_HTTP_ONLY */
    /* the API password's hash (osrf_control::settings), and a preset's decoder (its other
     * functions stay in the code TCM, osrf_control::preset): the TCM ran out first */
    *(.text._ZN4sha2* .text.*sha2*);
    *(.text.osrf_tcm.preset_decode);
    /* the panel's system-settings registers (osrf_panel::system; the panel host's side is in
     * this crate's `http` module above) */
    *(.text._ZN10osrf_panel6system* .text.*osrf_panel..system..*);
    /* a panel job's hold for the panel's Updating screen (src/main.rs, fw-update) */
    *(.text.*hold_for_the_updating_screen*);
    *(.rodata._ZN10osrf_panel6system* .rodata.*osrf_panel..system..*);
    *(.rodata._ZN7smoltcp* .rodata.*smoltcp*);
    *(.rodata._ZN12osrf_control* .rodata.*osrf_control*);
    /* core's float formatting (the API's JSON numbers; ~10 KB with its tables; core's symbols
     * are v0-mangled) */
    *(.text._R*4core3fmt5float* .text._R*4core3num7flt2dec*);
    *(.rodata._R*4core3num7flt2dec*);
    . = ALIGN(8);
    __eocram_text = .;
  } > OCRAM
} INSERT BEFORE .text;

/* The web UI's gzipped files (src/main.rs `http`, osrf-web-ui): stored in the M7's image in
 * the NOR (its build.rs cuts this section out, objcopy --only-section, and its linker script
 * places it at RACK_M4_NOR_ADDR, the start of its .xip), linked and read here at
 * RACK_M4_UI_SDRAM_ADDR: the M7 copies them into the SDRAM and checks their CRC before it
 * releases this core (rt1176_audio_app/src/m4.rs), so the file server never reads the NOR and
 * never waits on the NOR gate.  No load address in the TCM.  Before .text (claimed first);
 * empty without `http-api`. */
SECTIONS
{
  .m4_nor : ALIGN(4)
  {
    __sm4_nor = .;
    *(.m4_nor .m4_nor.*);
    . = ALIGN(4);
    __em4_nor = .;
  } > UI
} INSERT BEFORE .text;

/* The ENET's descriptor rings and frame buffers (bus masters do not see the M4's TCMs at its
 * addresses): not loaded, set up by the driver. */
SECTIONS
{
  .ocram_bss (NOLOAD) : ALIGN(64)
  {
    *(.ocram_bss .ocram_bss.*);
    . = ALIGN(64);
  } > OCRAM
} INSERT AFTER .ocram;
ASSERT(SIZEOF(.ocram_text) == 0 || ADDR(.ocram_text) == ORIGIN(OCRAM), "the M7 copies the M4's OCRAM code to the slice's start");
ASSERT(SIZEOF(.m4_nor) == 0 || ADDR(.m4_nor) == ORIGIN(UI), "the M7 copies the M4's web UI files to RACK_M4_UI_SDRAM_ADDR");
