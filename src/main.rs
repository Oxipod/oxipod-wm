use oxipod_core::{OxipodConfig, init_logging};
use oxipod_wm::OxipodWm;
use std::process::ExitCode;
use tracing::error;

fn main() -> ExitCode {
    init_logging("oxipod_wm=info");

    let config = match OxipodConfig::load_default() {
        Ok(cfg) => cfg.wm,
        Err(err) => {
            error!("failed to load wm configuration: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut wm = match OxipodWm::connect(config) {
        Ok(wm) => wm,
        Err(err) => {
            error!("failed to initialize X11 window manager: {err}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = wm.run() {
        error!("oxipod-wm exited with error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
