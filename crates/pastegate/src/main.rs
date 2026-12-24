//! `PasteGate`, the menu bar app, and `pastegate`, its command. One binary.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    pastegate::cli::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("PasteGate runs on macOS only.");
}
