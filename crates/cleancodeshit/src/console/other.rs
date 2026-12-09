//! Console support away from Windows. Terminals there speak ANSI already, and
//! the Ctrl+C default (exit through the shell as 130) is what the preview
//! scan needs. The cleaner itself refuses to run here.

use std::path::PathBuf;

use ccs_core::run::CancellationToken;

pub struct Vt {
    pub enabled: bool,
    pub native_console: bool,
}

pub fn enable_vt() -> Vt {
    Vt {
        enabled: true,
        native_console: false,
    }
}

pub fn columns() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|text| text.parse().ok())
        .filter(|columns| *columns > 20)
        .unwrap_or(80)
}

/// Always true: the default Ctrl+C behaviour is what the read-only scan wants.
pub fn install_ctrl_handler(_cancel: CancellationToken) -> bool {
    true
}

pub fn local_app_data() -> Option<PathBuf> {
    None
}
