use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=DESKSTREAM_NATIVE_STL_DIR");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && let Some(path) = env::var_os("DESKSTREAM_NATIVE_STL_DIR")
    {
        let dir = PathBuf::from(path);
        assert!(
            dir.join("libcpmt.lib").is_file(),
            "Expected the x64 MSVC static C++ library in {}",
            dir.display()
        );
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    println!("cargo:rerun-if-env-changed=DESKSTREAM_CODEC_SDK");
    let sdk = env::var_os("DESKSTREAM_CODEC_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tools/native-codecs/sdk")
        });
    assert!(
        sdk.join("include/libavcodec/avcodec.h").is_file(),
        "Build the native codec SDK with packaging/codecs first"
    );
    println!(
        "cargo:rustc-link-search=native={}",
        sdk.join("lib").display()
    );
    for name in [
        "avcodec", "avutil", "swscale", "d3d11", "dxgi", "ole32", "uuid",
    ] {
        println!("cargo:rustc-link-lib={name}");
    }
    println!("cargo:rerun-if-changed=src/codecs");
    cc::Build::new()
        .cpp(true)
        .static_crt(true)
        .std("c++17")
        .define("NOMINMAX", None)
        .include(sdk.join("include"))
        .files([
            "src/codecs/encoder.cpp",
            "src/codecs/decoder.cpp",
            "src/codecs/wasapi.cpp",
        ])
        .compile("desk_windows_media");
}
