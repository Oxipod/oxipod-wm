use crate::error::{Result, WmError};
use crate::layers::{WindowLayer, WindowStack, classify_window};
use crate::shortcut::{
    ShortcutSpec, clean_modifiers, grab_global_shortcut, parse_shortcut,
    spawn_gamepad_guide_listeners,
};
use oxipod_core::theme::metrics::OVERLAY_WIDTH;
use oxipod_core::{
    IpcClient, IpcServer, OverlayRequest, OverlayResponse, SocketKind, WmConfig, WmRequest,
    WmResponse,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;
use tracing::{debug, info, warn};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, EventMask,
    InputFocus, PropMode, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

enum WmCommand {
    Request(WmRequest, Sender<WmResponse>),
    ToggleShortcut,
}

/// Non-blocking pipe pair used to wake the `poll()` X11 event loop when IPC commands arrive.
struct WakePipe {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
}

impl WakePipe {
    fn new() -> Result<Self> {
        let mut fds = [0 as RawFd; 2];
        // SAFETY: `fds` is a valid 2-element stack array passed to POSIX `pipe`.
        let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
        if rc != 0 {
            return Err(WmError::Io(std::io::Error::last_os_error()));
        }
        // SAFETY: Both descriptors were just created by `pipe(2)` and are uniquely owned.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: Same as above for the write end.
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

        set_nonblocking(read_fd.as_raw_fd())?;
        set_nonblocking(write_fd.as_raw_fd())?;
        Ok(Self { read_fd, write_fd })
    }

    fn wake(&self) {
        let byte = [1u8; 1];
        // SAFETY: `write_fd` is a valid open non-blocking pipe descriptor.
        let _ = unsafe { libc::write(self.write_fd.as_raw_fd(), byte.as_ptr().cast(), 1) };
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: `read_fd` is a valid open non-blocking pipe descriptor and `buf` is valid memory.
            let n =
                unsafe { libc::read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

fn set_nonblocking(fd: RawFd) -> Result<()> {
    // SAFETY: `fd` is an open file descriptor owned by `WakePipe`.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(WmError::Io(std::io::Error::last_os_error()));
    }
    // SAFETY: Setting `O_NONBLOCK` on an open pipe fd.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc != 0 {
        return Err(WmError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

struct Atoms {
    wm_name: u32,
    net_wm_name: u32,
    net_active_window: u32,
    net_supported: u32,
    net_wm_state: u32,
    net_wm_state_fullscreen: u32,
    net_supporting_wm_check: u32,
    utf8_string: u32,
}

impl Atoms {
    fn intern_all(conn: &RustConnection) -> Result<Self> {
        let wm_name = u32::from(AtomEnum::WM_NAME);
        let net_wm_name = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
        let net_active_window = conn
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
            .reply()?
            .atom;
        let net_supported = conn.intern_atom(false, b"_NET_SUPPORTED")?.reply()?.atom;
        let net_wm_state = conn.intern_atom(false, b"_NET_WM_STATE")?.reply()?.atom;
        let net_wm_state_fullscreen = conn
            .intern_atom(false, b"_NET_WM_STATE_FULLSCREEN")?
            .reply()?
            .atom;
        let net_supporting_wm_check = conn
            .intern_atom(false, b"_NET_SUPPORTING_WM_CHECK")?
            .reply()?
            .atom;
        let utf8_string = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
        Ok(Self {
            wm_name,
            net_wm_name,
            net_active_window,
            net_supported,
            net_wm_state,
            net_wm_state_fullscreen,
            net_supporting_wm_check,
            utf8_string,
        })
    }
}

/// Custom pure-Rust X11 Window Manager tailored for Oxipod Gaming Mode.
pub struct OxipodWm {
    conn: RustConnection,
    root: Window,
    screen_w: u16,
    screen_h: u16,
    atoms: Atoms,
    config: WmConfig,
    stack: WindowStack,
    shortcut_spec: ShortcutSpec,
    shortcut_keycode: Option<u8>,
    cmd_tx: Sender<WmCommand>,
    cmd_rx: Receiver<WmCommand>,
    wake_pipe: std::sync::Arc<WakePipe>,
}

impl OxipodWm {
    /// Connects to the X11 display (`DISPLAY`) and claims Window Manager ownership.
    pub fn connect(config: WmConfig) -> Result<Self> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let screen_w = screen.width_in_pixels;
        let screen_h = screen.height_in_pixels;

        let mask = EventMask::SUBSTRUCTURE_REDIRECT
            | EventMask::SUBSTRUCTURE_NOTIFY
            | EventMask::PROPERTY_CHANGE
            | EventMask::KEY_PRESS;
        if let Err(err) = conn
            .change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(mask))?
            .check()
        {
            return match err {
                x11rb::errors::ReplyError::X11Error(_) => Err(WmError::AnotherWmRunning),
                other => Err(WmError::X11Reply(other)),
            };
        }

        let atoms = Atoms::intern_all(&conn)?;
        let shortcut_spec = parse_shortcut(&config.overlay_shortcut)?;
        let shortcut_keycode = grab_global_shortcut(&conn, root, shortcut_spec)?;

        let mut wm = Self {
            conn,
            root,
            screen_w,
            screen_h,
            atoms,
            config,
            stack: WindowStack::new(),
            shortcut_spec,
            shortcut_keycode,
            cmd_tx: mpsc::channel().0,
            cmd_rx: mpsc::channel().1,
            wake_pipe: std::sync::Arc::new(WakePipe::new()?),
        };
        let (cmd_tx, cmd_rx) = mpsc::channel();
        wm.cmd_tx = cmd_tx;
        wm.cmd_rx = cmd_rx;

        wm.publish_ewmh_support()?;
        wm.adopt_existing_windows()?;
        wm.conn.flush()?;
        Ok(wm)
    }

    /// Runs the X11 event loop, global shortcut/gamepad listeners, and `wm.sock` IPC server.
    pub fn run(&mut self) -> Result<()> {
        let server = IpcServer::bind(SocketKind::Wm)?;
        info!(
            "oxipod-wm active on {}x{} (ipc: {})",
            self.screen_w,
            self.screen_h,
            server.path().display()
        );

        let tx_ipc = self.cmd_tx.clone();
        let wake_ipc = std::sync::Arc::clone(&self.wake_pipe);
        thread::spawn(move || {
            loop {
                let res = server.handle_next(|req: WmRequest| {
                    let (resp_tx, resp_rx) = mpsc::channel();
                    if tx_ipc.send(WmCommand::Request(req, resp_tx)).is_err() {
                        return WmResponse::Error("wm event loop stopped".to_string());
                    }
                    wake_ipc.wake();
                    resp_rx
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap_or_else(|_| WmResponse::Error("wm response timeout".to_string()))
                });
                if let Err(err) = res {
                    warn!("IPC error on wm.sock: {err}");
                }
            }
        });

        let tx_pad = self.cmd_tx.clone();
        let wake_pad = std::sync::Arc::clone(&self.wake_pipe);
        spawn_gamepad_guide_listeners(move || {
            let _ = tx_pad.send(WmCommand::ToggleShortcut);
            wake_pad.wake();
        });

        let x11_fd = self.conn.stream().as_raw_fd();
        let wake_fd = self.wake_pipe.read_fd.as_raw_fd();

        loop {
            while let Some(event) = self.conn.poll_for_event()? {
                self.handle_x11_event(event)?;
            }
            self.conn.flush()?;

            while let Ok(cmd) = self.cmd_rx.try_recv() {
                match cmd {
                    WmCommand::Request(req, reply_tx) => {
                        let resp = self.handle_wm_request(req);
                        let _ = reply_tx.send(resp);
                    }
                    WmCommand::ToggleShortcut => {
                        let _ = self.toggle_overlay();
                    }
                }
            }
            self.conn.flush()?;

            let mut fds = [
                libc::pollfd {
                    fd: x11_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: `fds` points to a valid 2-element `pollfd` array with valid open file descriptors.
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(WmError::Io(err));
            }
            if (fds[1].revents & libc::POLLIN) != 0 {
                self.wake_pipe.drain();
            }
        }
    }

    fn publish_ewmh_support(&self) -> Result<()> {
        let supported = [
            self.atoms.net_supported,
            self.atoms.net_active_window,
            self.atoms.net_wm_name,
            self.atoms.net_wm_state,
            self.atoms.net_wm_state_fullscreen,
            self.atoms.net_supporting_wm_check,
        ];
        self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms.net_supported,
            AtomEnum::ATOM,
            &supported,
        )?;
        self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms.net_supporting_wm_check,
            AtomEnum::WINDOW,
            &[self.root],
        )?;
        self.conn.change_property8(
            PropMode::REPLACE,
            self.root,
            self.atoms.net_wm_name,
            self.atoms.utf8_string,
            b"oxipod-wm",
        )?;
        Ok(())
    }

    fn adopt_existing_windows(&mut self) -> Result<()> {
        let tree = self.conn.query_tree(self.root)?.reply()?;
        for win in tree.children {
            let attrs = self.conn.get_window_attributes(win)?.reply()?;
            if attrs.override_redirect {
                continue;
            }
            let mapped = attrs.map_state == x11rb::protocol::xproto::MapState::VIEWABLE;
            if mapped {
                self.register_window(win, true)?;
                self.configure_window_geometry(win)?;
            }
        }
        self.sync_stack_and_focus()?;
        Ok(())
    }

    fn handle_x11_event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::MapRequest(ev) => {
                debug!("X11 MapRequest for window 0x{:x}", ev.window);
                let attrs = self.conn.get_window_attributes(ev.window)?.reply()?;
                if attrs.override_redirect {
                    self.conn.map_window(ev.window)?;
                    return Ok(());
                }
                self.register_window(ev.window, true)?;
                self.configure_window_geometry(ev.window)?;
                self.conn.map_window(ev.window)?;
                self.sync_stack_and_focus()?;
            }
            Event::ConfigureRequest(ev) => {
                let win = ev.window;
                if let Some(managed) = self.stack.get(win) {
                    let layer = managed.layer;
                    self.apply_layer_geometry(win, layer)?;
                } else {
                    let aux = ConfigureWindowAux::new()
                        .x(i32::from(ev.x))
                        .y(i32::from(ev.y))
                        .width(u32::from(ev.width))
                        .height(u32::from(ev.height))
                        .border_width(0);
                    self.conn.configure_window(win, &aux)?;
                }
            }
            Event::PropertyNotify(ev) => {
                if ev.atom == self.atoms.wm_name
                    || ev.atom == self.atoms.net_wm_name
                    || ev.atom == u32::from(AtomEnum::WM_CLASS)
                {
                    let was_mapped = self.stack.get(ev.window).is_some_and(|w| w.mapped);
                    if was_mapped {
                        self.register_window(ev.window, true)?;
                        self.configure_window_geometry(ev.window)?;
                        self.sync_stack_and_focus()?;
                    }
                }
            }
            Event::UnmapNotify(ev) => {
                if self.stack.get(ev.window).is_some() {
                    self.stack.set_mapped(ev.window, false);
                    self.sync_stack_and_focus()?;
                }
            }
            Event::DestroyNotify(ev) => {
                if self.stack.get(ev.window).is_some() {
                    self.stack.remove(ev.window);
                    self.sync_stack_and_focus()?;
                }
            }
            Event::KeyPress(ev) => {
                if Some(ev.detail) == self.shortcut_keycode
                    && clean_modifiers(ev.state) == self.shortcut_spec.modifiers
                {
                    let _ = self.toggle_overlay();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn register_window(&mut self, win: Window, mapped: bool) -> Result<()> {
        let (wm_class, wm_name) = self.read_window_identity(win);
        let layer = classify_window(&wm_class, &wm_name);
        self.stack.upsert(win, layer, wm_name, mapped);
        Ok(())
    }

    fn configure_window_geometry(&self, win: Window) -> Result<()> {
        let Some(managed) = self.stack.get(win) else {
            return Ok(());
        };
        self.apply_layer_geometry(win, managed.layer)
    }

    fn apply_layer_geometry(&self, win: Window, layer: WindowLayer) -> Result<()> {
        let (x, y, width, height) = match layer {
            WindowLayer::Overlay => {
                let drawer_w = (OVERLAY_WIDTH as u32).min(u32::from(self.screen_w));
                let x = i32::from(self.screen_w) - drawer_w as i32;
                (x, 0, drawer_w.max(1), u32::from(self.screen_h).max(1))
            }
            WindowLayer::Launcher | WindowLayer::Application => {
                if self.config.borderless_fullscreen {
                    (
                        0,
                        0,
                        u32::from(self.screen_w).max(1),
                        u32::from(self.screen_h).max(1),
                    )
                } else {
                    return Ok(());
                }
            }
        };

        let aux = ConfigureWindowAux::new()
            .x(x)
            .y(y)
            .width(width)
            .height(height)
            .border_width(0);
        self.conn.configure_window(win, &aux)?;

        if layer != WindowLayer::Overlay && self.config.borderless_fullscreen {
            self.conn.change_property32(
                PropMode::REPLACE,
                win,
                self.atoms.net_wm_state,
                AtomEnum::ATOM,
                &[self.atoms.net_wm_state_fullscreen],
            )?;
        }

        Ok(())
    }

    fn sync_stack_and_focus(&self) -> Result<()> {
        for win in self.stack.stacking_order() {
            let aux = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            let _ = self.conn.configure_window(win, &aux);
        }

        if let Some(target) = self.stack.focus_target() {
            let _ =
                self.conn
                    .set_input_focus(InputFocus::POINTER_ROOT, target, x11rb::CURRENT_TIME);
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                self.root,
                self.atoms.net_active_window,
                AtomEnum::WINDOW,
                &[target],
            );
        }
        Ok(())
    }

    fn handle_wm_request(&mut self, request: WmRequest) -> WmResponse {
        match request {
            WmRequest::ToggleOverlay => match self.toggle_overlay() {
                Ok(visible) => WmResponse::OverlayVisible(visible),
                Err(err) => WmResponse::Error(err.to_string()),
            },
            WmRequest::ShowOverlay => match self.set_overlay_visible(true) {
                Ok(visible) => WmResponse::OverlayVisible(visible),
                Err(err) => WmResponse::Error(err.to_string()),
            },
            WmRequest::HideOverlay => match self.set_overlay_visible(false) {
                Ok(visible) => WmResponse::OverlayVisible(visible),
                Err(err) => WmResponse::Error(err.to_string()),
            },
            WmRequest::GetOverlayState => WmResponse::OverlayVisible(self.stack.overlay_visible()),
            WmRequest::FocusLauncher => {
                self.stack.set_overlay_visible(false);
                if let Some(win) = self.stack.launcher_window() {
                    let _ = self.conn.configure_window(
                        win,
                        &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
                    );
                    let _ = self.conn.set_input_focus(
                        InputFocus::POINTER_ROOT,
                        win,
                        x11rb::CURRENT_TIME,
                    );
                }
                WmResponse::Ok
            }
            WmRequest::FocusActiveGame => {
                self.stack.set_overlay_visible(false);
                let _ = self.stack.focus_application(None);
                if let Err(err) = self.sync_stack_and_focus() {
                    return WmResponse::Error(err.to_string());
                }
                WmResponse::Ok
            }
        }
    }

    fn toggle_overlay(&mut self) -> Result<bool> {
        let next = !self.stack.overlay_visible();
        self.set_overlay_visible(next)
    }

    fn set_overlay_visible(&mut self, visible: bool) -> Result<bool> {
        self.stack.set_overlay_visible(visible);

        if let Some(overlay_win) = self.stack.overlay_window() {
            if visible {
                self.conn.map_window(overlay_win)?;
                self.apply_layer_geometry(overlay_win, WindowLayer::Overlay)?;
            } else {
                self.conn.unmap_window(overlay_win)?;
            }
        }

        // Notify `oxipod-overlayd` if running; ignore connection errors so WM stays usable standalone.
        let overlay_req = if visible {
            OverlayRequest::Show
        } else {
            OverlayRequest::Hide
        };
        if let Ok(mut client) = IpcClient::connect(SocketKind::Overlay) {
            let _ = client.set_timeout(Some(Duration::from_millis(500)));
            let _ = client.request::<_, OverlayResponse>(&overlay_req);
        }

        self.sync_stack_and_focus()?;
        Ok(visible)
    }

    fn read_window_identity(&self, win: Window) -> (String, String) {
        let wm_class = self
            .read_text_property(win, u32::from(AtomEnum::WM_CLASS))
            .unwrap_or_default();
        let wm_name = self
            .read_text_property(win, self.atoms.net_wm_name)
            .or_else(|| self.read_text_property(win, self.atoms.wm_name))
            .unwrap_or_default();
        (wm_class, wm_name)
    }

    fn read_text_property(&self, win: Window, atom: u32) -> Option<String> {
        let reply = self
            .conn
            .get_property(false, win, atom, AtomEnum::ANY, 0, 256)
            .ok()?
            .reply()
            .ok()?;
        if reply.value.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(&reply.value)
            .replace('\0', " ")
            .trim()
            .to_string();
        if text.is_empty() { None } else { Some(text) }
    }
}
