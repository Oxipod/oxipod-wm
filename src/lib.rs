//! Custom ultra-lightweight X11 Window Manager (`x11rb`) for Oxipod.

pub mod error;
pub mod layers;
pub mod shortcut;
pub mod wm;

pub use error::{Result, WmError};
pub use layers::{ManagedWindow, WindowLayer, WindowStack, classify_window};
pub use shortcut::{ShortcutSpec, clean_modifiers, grab_global_shortcut, parse_shortcut};
pub use wm::OxipodWm;
