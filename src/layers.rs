/// Logical window layers maintained by `oxipod-wm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowLayer {
    /// Base layer (`oxipod-launcher`).
    Launcher,
    /// Active game, emulator, or application window.
    Application,
    /// Top-most Quick Access drawer (`oxipod-overlay`).
    Overlay,
}

/// Metadata tracked for each managed X11 window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedWindow {
    pub id: u32,
    pub layer: WindowLayer,
    pub title: String,
    pub mapped: bool,
}

/// Classifies an X11 window into its [`WindowLayer`] from `WM_CLASS` or `WM_NAME`.
pub fn classify_window(wm_class: &str, wm_name: &str) -> WindowLayer {
    let class_lower = wm_class.to_ascii_lowercase();
    let name_lower = wm_name.to_ascii_lowercase();

    if class_lower.contains("oxipod-overlay") || name_lower.contains("oxipod-overlay") {
        WindowLayer::Overlay
    } else if class_lower.contains("oxipod-launcher") || name_lower.contains("oxipod-launcher") {
        WindowLayer::Launcher
    } else {
        WindowLayer::Application
    }
}

/// Deterministic 3-layer X11 window stack (`Launcher` -> `Application` -> `Overlay`).
#[derive(Debug, Default)]
pub struct WindowStack {
    windows: Vec<ManagedWindow>,
    active_app: Option<u32>,
    overlay_visible: bool,
}

impl WindowStack {
    /// Creates an empty window stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or updates a window in the stack.
    pub fn upsert(&mut self, id: u32, layer: WindowLayer, title: String, mapped: bool) {
        if let Some(existing) = self.windows.iter_mut().find(|w| w.id == id) {
            existing.layer = layer;
            existing.title = title;
            existing.mapped = mapped;
        } else {
            self.windows.push(ManagedWindow {
                id,
                layer,
                title,
                mapped,
            });
        }

        if mapped && layer == WindowLayer::Application {
            self.active_app = Some(id);
        } else if mapped && layer == WindowLayer::Overlay {
            self.overlay_visible = true;
        }
    }

    /// Marks a window unmapped without forgetting it unless destroyed.
    pub fn set_mapped(&mut self, id: u32, mapped: bool) {
        if let Some(win) = self.windows.iter_mut().find(|w| w.id == id) {
            win.mapped = mapped;
            if !mapped && win.layer == WindowLayer::Overlay {
                self.overlay_visible = false;
            }
        }
        if !mapped && self.active_app == Some(id) {
            self.active_app = self
                .windows
                .iter()
                .rev()
                .find(|w| w.mapped && w.layer == WindowLayer::Application)
                .map(|w| w.id);
        }
    }

    /// Removes a destroyed window from tracking.
    pub fn remove(&mut self, id: u32) {
        let was_overlay = self
            .windows
            .iter()
            .any(|w| w.id == id && w.layer == WindowLayer::Overlay);
        self.windows.retain(|w| w.id != id);
        if was_overlay && !self.has_mapped_layer(WindowLayer::Overlay) {
            self.overlay_visible = false;
        }
        if self.active_app == Some(id) {
            self.active_app = self
                .windows
                .iter()
                .rev()
                .find(|w| w.mapped && w.layer == WindowLayer::Application)
                .map(|w| w.id);
        }
    }

    /// Returns whether the overlay is logically visible.
    pub fn overlay_visible(&self) -> bool {
        self.overlay_visible
    }

    /// Updates logical overlay visibility.
    pub fn set_overlay_visible(&mut self, visible: bool) {
        self.overlay_visible = visible;
    }

    /// Explicitly marks an application window as active if present.
    pub fn focus_application(&mut self, id: Option<u32>) -> Option<u32> {
        if let Some(target) = id
            && self
                .windows
                .iter()
                .any(|w| w.id == target && w.mapped && w.layer == WindowLayer::Application)
        {
            self.active_app = Some(target);
            return Some(target);
        }
        self.active_app = self
            .windows
            .iter()
            .rev()
            .find(|w| w.mapped && w.layer == WindowLayer::Application)
            .map(|w| w.id);
        self.active_app
    }

    /// Returns the window ID of a mapped launcher window, if any.
    pub fn launcher_window(&self) -> Option<u32> {
        self.windows
            .iter()
            .rev()
            .find(|w| w.mapped && w.layer == WindowLayer::Launcher)
            .map(|w| w.id)
    }

    /// Returns the currently active mapped application window, if any.
    pub fn active_application(&self) -> Option<u32> {
        self.active_app.filter(|id| {
            self.windows
                .iter()
                .any(|w| w.id == *id && w.mapped && w.layer == WindowLayer::Application)
        })
    }

    /// Returns the mapped overlay window ID, if any.
    pub fn overlay_window(&self) -> Option<u32> {
        self.windows
            .iter()
            .rev()
            .find(|w| w.mapped && w.layer == WindowLayer::Overlay)
            .map(|w| w.id)
    }

    /// Looks up a managed window by X11 window ID.
    pub fn get(&self, id: u32) -> Option<&ManagedWindow> {
        self.windows.iter().find(|w| w.id == id)
    }

    /// Returns the ordered list of mapped window IDs from bottom to top.
    pub fn stacking_order(&self) -> Vec<u32> {
        let mut order = Vec::with_capacity(self.windows.len());
        for layer in [WindowLayer::Launcher, WindowLayer::Application] {
            for win in &self.windows {
                if win.mapped && win.layer == layer && Some(win.id) != self.active_app {
                    order.push(win.id);
                }
            }
        }
        if let Some(active) = self.active_application() {
            order.push(active);
        }
        if self.overlay_visible {
            for win in &self.windows {
                if win.mapped && win.layer == WindowLayer::Overlay {
                    order.push(win.id);
                }
            }
        }
        order
    }

    /// Determines which window ID should hold X11 input focus right now.
    pub fn focus_target(&self) -> Option<u32> {
        if self.overlay_visible
            && let Some(overlay) = self.overlay_window()
        {
            return Some(overlay);
        }
        if let Some(app) = self.active_application() {
            return Some(app);
        }
        self.launcher_window()
    }

    fn has_mapped_layer(&self, layer: WindowLayer) -> bool {
        self.windows.iter().any(|w| w.mapped && w.layer == layer)
    }
}
