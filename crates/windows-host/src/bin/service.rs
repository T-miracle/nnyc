#[cfg(windows)]
#[path = "service/presence.rs"]
mod presence;
#[cfg(windows)]
#[path = "service/windows.rs"]
mod windows;

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    windows::dispatch()
}
#[cfg(not(windows))]
fn main() {
    eprintln!("DeskStreamHost requires Windows 10 or 11");
}
