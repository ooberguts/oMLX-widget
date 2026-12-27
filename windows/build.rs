//! The version is the repository's VERSION file, so Mac and Windows match.
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=../VERSION");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let version = std::fs::read_to_string("../VERSION").expect("cannot read ../VERSION");
    let version = version.trim();
    let parts: Vec<&str> = version.split('.').collect();
    assert!(
        parts.len() == 3 && parts.iter().all(|p| p.parse::<u16>().is_ok()),
        "VERSION must look like 1.2.3, not {version:?}"
    );
    println!("cargo:rustc-env=APP_VERSION={version}");

    // The icon and version resource need the Windows resource compiler, so they
    // are only added when building on Windows (not for `cargo check` elsewhere).
    let windows_target = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    if windows_target && cfg!(windows) && Path::new("assets/icon.ico").exists() {
        let mut number = 0u64;
        for p in &parts {
            number = (number << 16) | u64::from(p.parse::<u16>().unwrap());
        }
        number <<= 16;
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico")
            .set("ProductName", "oMLX Client")
            .set("FileDescription", "oMLX Client")
            .set("FileVersion", version)
            .set("ProductVersion", version)
            .set_version_info(winresource::VersionInfo::FILEVERSION, number)
            .set_version_info(winresource::VersionInfo::PRODUCTVERSION, number);
        res.compile().expect("could not embed the icon");
    }
}
