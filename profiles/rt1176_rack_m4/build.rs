fn main() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    // the code that goes to the OCRAM only where the M7 copies that section (`http-api`; the
    // TCM image is full)
    let memory = std::fs::read_to_string("memory.x").unwrap();
    let extra = if std::env::var_os("CARGO_FEATURE_HTTP_API").is_some() {
        // the ADC health check (twice a second) and the M7 wire's packets (ten a second; the RF
        // switch's v4 put the TCM 160 bytes over, 2026-10-26)
        "*(.text._ZN7rack_m410adc_health* .text.*rack_m4..adc_health..*); *(.text._ZN7rack_m44wire* .text.*rack_m4..wire..*);"
    } else {
        ""
    };
    std::fs::write(out.join("memory.x"), memory.replace("/* OSRF_OCRAM_HTTP_ONLY */", extra)).unwrap();
    let config =
        std::env::var_os("OSRF_M4_CONFIG").expect("M4 must be built with its paired M7 config");
    std::fs::copy(&config, out.join("config.rs")).unwrap();
    println!(
        "cargo:rerun-if-changed={}",
        std::path::Path::new(&config).display()
    );
    println!("cargo:rerun-if-env-changed=OSRF_M4_CONFIG");
    // the network's static address instead of DHCP (src/net, feature `http-api`)
    println!("cargo:rerun-if-env-changed=OSRF_RACK_NET_STATIC");
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rerun-if-changed=memory.x");
    println!("cargo:rustc-check-cfg=cfg(osrf_input_pcm1863)");
    println!("cargo:rustc-cfg=osrf_input_pcm1863");
    println!(r#"cargo:rustc-check-cfg=cfg(feature,values("panel-cold-ocram","pico-panel"))"#);
}
