use oxipod_core::{IpcClient, SocketKind, WmRequest, WmResponse};
use oxipod_wm::{WindowLayer, WindowStack, classify_window, parse_shortcut};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time before unix epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "oxipod-wm-test-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn window_stack_maintains_three_layers_and_restores_focus() {
    assert_eq!(
        classify_window("oxipod-launcher", "Oxipod"),
        WindowLayer::Launcher
    );
    assert_eq!(
        classify_window("steam_app_400", "Portal"),
        WindowLayer::Application
    );
    assert_eq!(
        classify_window("oxipod-overlay", "Quick Access"),
        WindowLayer::Overlay
    );

    let mut stack = WindowStack::new();
    stack.upsert(1, WindowLayer::Launcher, "oxipod-launcher".into(), true);
    assert_eq!(stack.focus_target(), Some(1));
    assert_eq!(stack.stacking_order(), vec![1]);

    stack.upsert(2, WindowLayer::Application, "Portal".into(), true);
    assert_eq!(stack.focus_target(), Some(2));
    assert_eq!(stack.stacking_order(), vec![1, 2]);

    stack.upsert(3, WindowLayer::Overlay, "oxipod-overlay".into(), true);
    assert!(stack.overlay_visible());
    assert_eq!(stack.focus_target(), Some(3));
    assert_eq!(stack.stacking_order(), vec![1, 2, 3]);

    // Closing overlay restores exact focus to the underlying active game.
    stack.remove(3);
    assert!(!stack.overlay_visible());
    assert_eq!(stack.focus_target(), Some(2));
    assert_eq!(stack.stacking_order(), vec![1, 2]);

    // Closing game falls back to the launcher base layer.
    stack.remove(2);
    assert_eq!(stack.focus_target(), Some(1));
}

#[test]
fn shortcut_parser_validates_modifiers_and_keys() {
    let spec = parse_shortcut("Super+O").expect("parse Super+O");
    assert_ne!(spec.modifiers, 0);
    assert_eq!(spec.keysym, b'o' as u32);

    let f12 = parse_shortcut("Ctrl+Alt+F12").expect("parse Ctrl+Alt+F12");
    assert_ne!(f12.modifiers, 0);
    assert_eq!(f12.keysym, 0xffc9);

    assert!(parse_shortcut("").is_err());
    assert!(parse_shortcut("UnknownMod+O").is_err());
}

#[test]
fn live_xvfb_borderless_fullscreen_and_wm_sock_controls() {
    let Ok(xvfb_check) = Command::new("which").arg("Xvfb").output() else {
        return;
    };
    if !xvfb_check.status.success() {
        eprintln!("Xvfb not installed; skipping live X11 WM test");
        return;
    }

    let display_num = 90 + (std::process::id() % 80);
    let display = format!(":{display_num}");
    let runtime_dir = unique_temp_dir("xvfb");

    let xvfb = ChildGuard(
        Command::new("Xvfb")
            .args([&display, "-screen", "0", "1280x720x24"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn Xvfb"),
    );

    // Wait for Xvfb socket readiness.
    let mut x11_conn = None;
    for _ in 0..40 {
        if let Ok((conn, _)) = x11rb::rust_connection::RustConnection::connect(Some(&display)) {
            x11_conn = Some(conn);
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let conn = x11_conn.expect("connect to Xvfb display");

    let wm_bin = env!("CARGO_BIN_EXE_oxipod-wm");
    let _wm = ChildGuard(
        Command::new(wm_bin)
            .env("DISPLAY", &display)
            .env("OXIPOD_RUNTIME_DIR", &runtime_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn oxipod-wm"),
    );

    let wm_sock = runtime_dir.join(SocketKind::Wm.file_name());
    for _ in 0..40 {
        if wm_sock.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(wm_sock.exists(), "wm.sock should be bound by oxipod-wm");

    // Map a simulated launcher window and a simulated game window.
    let root = conn.setup().roots[0].root;
    let launcher_win = conn.generate_id().unwrap();
    conn.create_window(
        0,
        launcher_win,
        root,
        10,
        10,
        400,
        300,
        2,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        launcher_win,
        u32::from(AtomEnum::WM_CLASS),
        u32::from(AtomEnum::STRING),
        b"oxipod-launcher\0oxipod-launcher\0",
    )
    .unwrap();
    conn.map_window(launcher_win).unwrap();

    let game_win = conn.generate_id().unwrap();
    conn.create_window(
        0,
        game_win,
        root,
        50,
        50,
        640,
        480,
        4,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        game_win,
        u32::from(AtomEnum::WM_NAME),
        u32::from(AtomEnum::STRING),
        b"Test Game",
    )
    .unwrap();
    conn.map_window(game_win).unwrap();
    conn.flush().unwrap();

    // Give oxipod-wm a moment to resize both windows to borderless fullscreen.
    let mut geom_ok = false;
    for _ in 0..30 {
        let geom = conn.get_geometry(game_win).unwrap().reply().unwrap();
        if geom.x == 0 && geom.y == 0 && geom.width == 1280 && geom.height == 720 {
            geom_ok = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        geom_ok,
        "game window should be forced to 1280x720 borderless fullscreen"
    );

    // Verify wm.sock IPC controls.
    let mut c1 = IpcClient::connect_path(&wm_sock).unwrap();
    assert_eq!(
        c1.request::<_, WmResponse>(&WmRequest::GetOverlayState)
            .unwrap(),
        WmResponse::OverlayVisible(false)
    );

    let mut c2 = IpcClient::connect_path(&wm_sock).unwrap();
    assert_eq!(
        c2.request::<_, WmResponse>(&WmRequest::ToggleOverlay)
            .unwrap(),
        WmResponse::OverlayVisible(true)
    );

    let mut c3 = IpcClient::connect_path(&wm_sock).unwrap();
    assert_eq!(
        c3.request::<_, WmResponse>(&WmRequest::FocusActiveGame)
            .unwrap(),
        WmResponse::Ok
    );

    let mut c4 = IpcClient::connect_path(&wm_sock).unwrap();
    assert_eq!(
        c4.request::<_, WmResponse>(&WmRequest::GetOverlayState)
            .unwrap(),
        WmResponse::OverlayVisible(false)
    );

    drop(xvfb);
    let _ = fs::remove_dir_all(&runtime_dir);
}
