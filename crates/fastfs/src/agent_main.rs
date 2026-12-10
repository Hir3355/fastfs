#![cfg_attr(windows, windows_subsystem = "windows")]
fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    if fastfs::resident::serve().is_ok() {
        return 0.into();
    }
    2.into()
}
