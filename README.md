# oxipod-wm

Ultra-lightweight pure-Rust X11 Window Manager (`x11rb`) tailored for fullscreen gaming and top-most Quick Access overlay stacking in the **Oxipod** ecosystem.

## Responsibilities

- Claims X11 Window Manager ownership (`SubstructureRedirect`).
- Enforces automatic borderless fullscreen geometry for `oxipod-launcher` and game/emulator windows.
- Maintains a deterministic 3-layer window stack:
  1. **Base layer**: `oxipod-launcher`
  2. **Application layer**: Active game or emulator (exclusive focus)
  3. **Overlay layer**: `oxipod-overlay` (`360px` right-edge drawer, top-most when visible)
- Grabs global keyboard shortcuts (`GrabKey`) and listens for gamepad Guide/Home (`BTN_MODE`) events via `oxipod-sys`.
- Exposes window, focus, and overlay toggle controls over `wm.sock`.

## Internal Dependencies

- `oxipod-core`
- `oxipod-sys`

## Build & Test

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

`GPL-3.0-only` — see [LICENSE](LICENSE).
