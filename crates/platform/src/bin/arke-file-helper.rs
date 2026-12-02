//! File operations only: the portable build embeds this ELF so an AppImage need not run
//! its GUI or load its display libraries as root.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    arke_platform::linux::elevate::helper_cli(std::env::args_os().skip(1))
        .unwrap_or_else(|| std::process::ExitCode::from(2))
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), std::io::Error> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the AppImage file helper requires Linux",
    ))
}
