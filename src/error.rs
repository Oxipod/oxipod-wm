use thiserror::Error;

/// Errors returned by `oxipod-wm`.
#[derive(Debug, Error)]
pub enum WmError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("core error: {0}")]
    Core(#[from] oxipod_core::CoreError),

    #[error("X11 connection error: {0}")]
    X11Connect(#[from] x11rb::errors::ConnectError),

    #[error("X11 connection runtime error: {0}")]
    X11Connection(#[from] x11rb::errors::ConnectionError),

    #[error("X11 protocol reply error: {0}")]
    X11Reply(#[from] x11rb::errors::ReplyError),

    #[error("X11 ID allocation error: {0}")]
    X11Id(#[from] x11rb::errors::ReplyOrIdError),

    #[error("invalid shortcut '{0}': {1}")]
    InvalidShortcut(String, String),

    #[error("another window manager is already running on this X11 display")]
    AnotherWmRunning,
}

pub type Result<T> = std::result::Result<T, WmError>;
