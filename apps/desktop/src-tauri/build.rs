#![deny(unsafe_code)]

fn main() {
    #[cfg(feature = "desktop-runtime")]
    if let Err(error) = tauri_build::try_build(tauri_build::Attributes::new()) {
        eprintln!("Could not configure the desktop build: {error:#}");
        std::process::exit(1);
    }
}
