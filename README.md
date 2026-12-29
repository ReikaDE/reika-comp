# reika-comp

The Wayland compositor of [Reika DE](https://github.com/ReikaDE), built on
Smithay (the `ReikaDE/smithay` fork at the revision pinned in
`reika-epoch/pins.env`).

## Status

Phase 1, milestones 1 (nested window manager), 2 (clients), and 3
(behavior):

- winit (nested), headless, and KMS backends; KMS runs from a text console
  (libseat, udev, libinput), drives the primary GPU's monitors at their
  preferred resolution and highest refresh rate, follows hot-plugging, and
  switches terminals with Ctrl+Alt+F1 to F12
- output settings (`[[outputs]]`): mode, scale, position, VRR policy, and
  turning monitors off, per monitor and per hardware setup, applied on save;
  clients are told their output's fractional scale
- input methods: `text-input-v3`, `input-method-v2` with the candidate popup
  drawn at the caret above every layer, and `virtual-keyboard-v1`; programs
  started by the compositor get `XMODIFIERS=@im=fcitx` for XIM; fcitx5 is
  started by the session (until Phase 2: `-c "fcitx5 -d"`)
- tearing control (`wp_tearing_control_v1`): a fullscreen program that asks
  to tear (games; Vulkan's immediate mode) is shown with async page flips
- `xdg-shell` toplevels and popups; placement, focus and activation,
  move, resize, maximize (also by double-clicking the title bar),
  minimize, fullscreen
- decoration negotiation (`xdg-decoration` and KDE server decoration);
  frames drawn by one GLES pixel shader (chamfer, outline, glow, shadow)
  with the title in the theme's UI font and line-icon controls
- `wl_shm`, `linux-dmabuf` (nested), viewporter, fractional scale,
  clipboard, primary selection, drag and drop, also with a window that
  follows the pointer (`xdg-toplevel-drag`: browser tabs)
- `wlr-layer-shell`: exclusive zones shrink the usable area, `on_demand` and
  `exclusive` keyboard interactivity, popups kept on their output and closed
  by a press outside them; fullscreen windows cover panels but not overlays
- `xdg_popup` grabs
- cursors: `cursor-shape-v1`, XCursor themes, resize cursors over frames, and
  a built-in arrow when no theme is installed; the compositor draws the
  cursor in every backend
- `xdg-activation`: focus moves only with a token made from a recent user
  input; other requests mark the window as wanting attention
- XWayland: started at launch (programs from `-c` start once it is ready,
  or after 5 seconds without it), its output in the log; frames by Motif
  hints; menus and tooltips where the X server put them; fullscreen,
  including undecorated output-sized windows and
  `_NET_WM_FULLSCREEN_MONITORS`; clipboard and primary selection both ways
- `ext-data-control-v1`, for programs with the `clipboard` privilege only: the
  shell keeps what was copied lately (Meta+V)
- settings in layered TOML files, applied when saved (theme, cursor,
  keyboard layout and repeat, desktops, key bindings)
- virtual desktops (one to six, named, shared by every screen); windows on
  other desktops keep their place and stacking; activating one shows its
  desktop; `ext-workspace-v1` for pagers such as Waybar's `ext/workspaces`
- snapping: drag to a screen edge for a half, a corner for a quarter, the top
  for maximized, with a preview; Meta+arrows; any other part of the screen, such
  as a third, by a key or a window rule; 8 px gaps; tiled states for
  client-drawn decorations; dragging a snapped window out restores its size
- window rules by app ID and title (desktop, position, size, maximized,
  fullscreen, snapped), applied when a window first shows
- moves, snaps, and desktop switches animate (140 and 160 ms)
- night light: warmer colors from sunset to sunrise, at set times, or always,
  in the GPU's color curve, so captures keep their true colors

## Building

Requires [`just`](https://github.com/casey/just), Rust (edition 2024), and the
development files for Wayland, libxkbcommon, Mesa (EGL/GLES, GBM), libdrm,
libinput, libudev, libseat, and libdisplay-info.

```sh
just build
just test
```

## Running

From a text console (Ctrl+Alt+F3, log in), Reika takes the screens and input
devices through logind:

```sh
cargo build --release
./target/release/reika-comp -c alacritty
```

It drives the monitors of the GPU that showed the boot console
(`REIKA_DRM_DEVICE=/dev/dri/cardN` picks another), each at its preferred
resolution and highest refresh rate, with a scale from its pixel density,
left to right. Ctrl+Alt+F*n* switches terminals; Ctrl+Alt+Backspace quits
(or logs out, if `reika-session` started it). With `reika-session`, programs
that `spawn` starts end at logout.
Without a layout in the settings, the keyboard is the system's (as set
with `localectl`). A console login sets no cursor theme: set it under
`[cursor]` in the settings. It refuses to start inside a
running graphical session.

Inside another Wayland or X11 session the compositor opens a window:

```sh
cargo run -- -c alacritty
```

| Option | Meaning |
| --- | --- |
| `--backend winit\|headless\|kms` | Backend (default: winit inside another session, KMS on a console) |
| `--output WxH[@HZ][*SCALE][+X,Y]` | Headless output; repeatable |
| `--socket NAME` | Wayland socket name |
| `--theme ID` | Theme from `reika-theme`, over the settings |
| `-c`, `--command CMD` | Start a program once the compositor is ready; repeatable |
| `--screenshot SECONDS:PATH` | Save the frame after SECONDS as PNG (development) |
| `--no-xwayland` | Do not start Xwayland |
| `--privilege-all` | Give every program outside a sandbox every privilege (development; see `[privileged]` in `resources/config.toml`) |
| `--script FILE` | Drive input and log window geometry (development; commands in `src/script.rs`) |

Environment: `XCURSOR_THEME` and `XCURSOR_SIZE` (also passed to started
programs), `REIKA_SCALE` (nested output scale), `REIKA_XKB_LAYOUT` and
`REIKA_XKB_MODEL` (over the settings), `REIKA_CONFIG_DIR` (settings from
`DIR/comp/config.toml`), `REIKA_THEME_DIR`,
`REIKA_DRM_DEVICE` (the GPU for KMS), `REIKA_DRM_NO_CURSOR_PLANE=1` (draw
the cursor into the frame instead of on the hardware cursor plane),
`REIKA_HEADLESS_GPU=1` (headless on a hardware EGL device instead of Mesa's
software one), `RUST_LOG`.

Logs go to stderr and to `$XDG_STATE_HOME/reika/comp.log` (the previous run's
log is kept as `comp.log.old`).

## Settings

Settings are read from the built-in defaults, then
`/usr/share/reika/comp/config.toml`, then `~/.config/reika/comp/config.toml`
(or under `$XDG_CONFIG_HOME`), each overriding the one before key by key.
Write only the keys you change. Saved changes apply at once; a file with a
mistake is reported in the log with its line and column, and the settings in
effect stay. [`resources/config.toml`](resources/config.toml) is the defaults
file, with every setting explained, including the key binding syntax and
actions.

Default key bindings: Alt+Tab and Alt+Shift+Tab (every window on every desktop,
minimized ones included), Alt+\` and Alt+Shift+\` (windows of the focused app;
Reika's shell shows the switcher once the keys are held a moment, Esc cancels),
Alt+F4 (close), Meta+W (Reika's shell shows the overview), Ctrl+Alt+Left/Right
(desktop to the left or right), Ctrl+Meta+Shift+Left/Right (take the focused
window there), Ctrl+F1 to F6 (desktop *n*), Ctrl+Shift+F1 to F6 (send the
focused window to desktop *n*), Meta+Left/Right (snap to a half), Meta+Up
(maximize), Meta+Down (restore), Meta+Z (Reika's shell shows the menu of snap
layouts, as when the pointer rests on a maximize button), Ctrl+Alt+L (lock,
with reika-shell's `reika-lock`, else swaylock, unless the `[session]` settings
name another locker), Ctrl+Alt+Backspace (quit), and volume, brightness, and
playback keys (through `wpctl`, `brightnessctl`, and `playerctl`). Only these
last ones also work while the session is locked. For example:

```toml
[keyboard]
layout = "jp"
model = "jp106"

[desktops]
names = ["Ops", "Net", "Media"]

[windows]
gaps = 0

[[outputs]]
match = "eDP-1"
scale = 1.5

[[outputs]]
match = "Microstep MPG271QX OLED"
vrr = "fullscreen"

[[rules]]
app-id = "org.kde.kcalc"
desktop = 2
position = [40, 40]

[bindings]
"Meta" = "spawn fuzzel"
"Meta+Return" = "spawn alacritty"
"Ctrl+Alt+BackSpace" = "none"
```

The settings are read with
[`reika-config`](https://github.com/ReikaDE/reika-config), which other Reika
components share.

Window titles use the theme's UI font (Chakra Petch, from `reika-fonts`) with
the system's Japanese fallback; without it installed they use a system sans.

## Tests

XWayland tests (`tests/x11.rs`) need the `Xwayland` binary.

`cargo test` runs the compositor headless with scripted Wayland clients in the
same thread (`tests/common`), including a regression test for each earlier bug
that can be reproduced without hardware. Rendering uses Mesa's software
rasterizer, so frames are compared with golden images in `tests/golden`
(titles left empty, so installed fonts do not matter). After a deliberate
change, regenerate and look at them:

```sh
REIKA_UPDATE_GOLDEN=1 cargo test --test frames
```

See `CONTRIBUTING.md` for the rules every Reika repository follows.

## License

`GPL-3.0-or-later`, see `LICENSES/`. `resources/fallback-theme.toml` and
`tests/data/theme/` are copies of `reika-theme` output under MIT.
