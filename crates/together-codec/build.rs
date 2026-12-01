// SPDX-License-Identifier: GPL-3.0-only

fn main() {
    println!("cargo:rerun-if-changed=native/vt_encoder.m");
    println!("cargo:rerun-if-changed=native/vt_decoder.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("native/vt_encoder.m")
            .file("native/vt_decoder.m")
            .flag("-fobjc-arc")
            .flag("-std=c11")
            .flag("-mmacosx-version-min=14.2")
            .warnings(true)
            .compile("together_codec_vt");

        println!("cargo:rustc-link-lib=framework=VideoToolbox");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=Foundation");
    }
}
