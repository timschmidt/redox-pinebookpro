fn main() {
    // The target's OS, not the host's: cfg!(target_os) in a build script is
    // the OS the script runs on, so cross builds from Linux looked for
    // libsystemd too.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        #[cfg(target_os = "linux")]
        pkg_config::find_library("libsystemd").unwrap();
    }
}
