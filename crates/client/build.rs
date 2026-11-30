use std::{env, fs, path::PathBuf};

/// Embed the product identity and icon in the Windows client without replacing GPUI's manifest.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/app-icon.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = env::var("CARGO_PKG_VERSION").expect("Cargo package version");
    let numeric_version = format!("{},0", version.replace('.', ","));
    let icon = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("assets/app-icon.ico")
        .to_string_lossy()
        .replace('\\', "/");
    let resource = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("branding.rc");
    // GPUI loads icon resource 1; Explorer uses the same group for the EXE and shortcuts.
    fs::write(&resource, format!(r#"
#pragma code_page(65001)
#include <windows.h>
1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numeric_version}
PRODUCTVERSION {numeric_version}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
FILESUBTYPE 0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "080404b0"
        BEGIN
            VALUE "CompanyName", "NN远程\0"
            VALUE "FileDescription", "NN远程\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "InternalName", "desk-client\0"
            VALUE "OriginalFilename", "desk-client.exe\0"
            VALUE "ProductName", "NN远程\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0804, 1200
    END
END
"#)).expect("write Windows product resources");
    embed_resource::compile_for(resource, ["desk-client"], embed_resource::NONE)
        .manifest_required()
        .expect("compile Windows product resources");
}
