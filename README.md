# reika-comp

The Wayland compositor of [Reika DE](https://github.com/ReikaDE), built on
Smithay (the `ReikaDE/smithay` fork at the revision pinned in
`reika-epoch/pins.env`).

## Status

Phase 1, milestone 1 (nested window manager), in progress:

- winit (nested) and headless backends; KMS comes later in Phase 1
- `xdg-shell` toplevels and popups; placement, focus and activation,
  move, resize, maximize, minimize, fullscreen
- decoration negotiation (`xdg-decoration` and KDE server decoration);
  frames are placeholders until the shader-drawn frames land
- `wl_shm`, `linux-dmabuf` (nested), viewporter, fractional scale,
  clipboard, primary selection, drag and drop

## Building

Requires [`just`](https://github.com/casey/just), Rust (edition 2024), and the
development files for Wayland, libxkbcommon, Mesa (EGL/GLES), libdrm, and
Pixman.

```sh
just build
just test
```

## Running

Inside another Wayland or X11 session the compositor opens a window:

```sh
cargo run -- -c alacritty
```

| Option | Meaning |
| --- | --- |
| `--backend winit\|headless` | Backend (default: winit inside another session) |
| `--output WxH[@HZ][*SCALE][+X,Y]` | Headless output; repeatable |
| `--socket NAME` | Wayland socket name |
| `--theme ID` | Theme from `reika-theme` (default `night`) |
| `-c`, `--command CMD` | Start a program once the compositor is ready; repeatable |
| `--screenshot SECONDS:PATH` | Save the frame after SECONDS as PNG (development) |

Environment: `REIKA_SCALE` (nested output scale), `REIKA_XKB_LAYOUT` and
`REIKA_XKB_MODEL` (for example `jp` and `jp106`), `REIKA_THEME_DIR`, `RUST_LOG`.

Logs go to stderr and to `$XDG_STATE_HOME/reika/comp.log` (the previous run's
log is kept as `comp.log.old`).

Key bindings so far: Alt+Tab and Alt+Shift+Tab (every window, minimized ones
included), Alt+F4 (close), Ctrl+Alt+Backspace (quit).

## Tests

`cargo test` runs the compositor headless with scripted Wayland clients in the
same thread (`tests/common`), including a regression test for each earlier bug
that can be reproduced without hardware.

See `CONTRIBUTING.md` for the rules every Reika repository follows.

## License

`GPL-3.0-or-later`, see `LICENSES/`. `resources/fallback-theme.toml` is a copy
of `reika-theme` output under MIT.
