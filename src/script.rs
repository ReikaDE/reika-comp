// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Development script (`--script FILE`): drives the pointer and keyboard
//! and logs window geometry, so milestones can be checked without clicking
//! by hand. One command per line; `#` starts a comment.
//!
//! ```text
//! wait MS                  pause
//! wait-windows N [MS]      until N windows are mapped (default timeout 10 s)
//! move X Y                 pointer to a logical position
//! move-by DX DY            pointer relative to where it is
//! down / up                left button
//! click X Y                move, press, release
//! double-click X Y
//! right-click X Y          move, press and release the right button
//! middle-click X Y         the same with the middle button
//! key NAME down|up|tap     alt, ctrl, shift, super, tab, f4, esc, return, or an evdev code
//! focus N                  focus the Nth mapped window (0 = bottom)
//! attention N              mark window N as asking for attention
//! title N                  move to the title bar of window N (20 px in)
//! button N NAME            click minimize, maximize, or close of window N
//! corner N                 move to the bottom-right resize handle of window N
//! windows                  log every window's frame and state
//! screenshot PATH          save the next frame as PNG
//! plug SPEC [NAME]         plug in a new headless output (`--output`'s form)
//! unplug NAME              unplug a headless output for good
//! outputs                  log every output and its layer surfaces
//! exec COMMAND...          start a program in the session
//! quit
//! ```
//!
//! Window numbers count mapped windows from the bottom of the stack.

use std::{path::PathBuf, time::Duration};

use smithay::{
    backend::input::{ButtonState, InputTime, KeyState, Keycode},
    desktop::space::SpaceElement,
    reexports::calloop::{
        LoopHandle,
        timer::{TimeoutAction, Timer},
    },
};

use crate::{input::BTN_LEFT, state::Reika};

const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Wait(u64),
    WaitWindows(usize, u64),
    Move(f64, f64),
    MoveBy(f64, f64),
    Down,
    Up,
    Click(f64, f64),
    DoubleClick(f64, f64),
    /// A click of another button: its evdev code.
    OtherClick(f64, f64, u32),
    Key(u32, KeyAction),
    Focus(usize),
    /// Marks a window as asking for attention, as a program that is not
    /// allowed to take the focus does.
    Attention(usize),
    Title(usize),
    Button(usize, crate::shell::FramePart),
    Corner(usize),
    Windows,
    Screenshot(PathBuf),
    Plug(crate::backend::headless::OutputSpec, Option<String>),
    Unplug(String),
    Outputs,
    Exec(String),
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Down,
    Up,
    Tap,
}

fn key_code(name: &str) -> Option<u32> {
    let evdev = match name.to_ascii_lowercase().as_str() {
        "esc" => 1,
        "backspace" => 14,
        "tab" => 15,
        "return" | "enter" => 28,
        "ctrl" => 29,
        "shift" => 42,
        "alt" => 56,
        "space" => 57,
        "f4" => 62,
        "f11" => 87,
        "super" | "meta" => 125,
        "left" => 105,
        "right" => 106,
        "up" => 103,
        "down" => 108,
        other => other.parse().ok()?,
    };
    Some(evdev)
}

pub fn parse(text: &str) -> Result<Vec<Command>, String> {
    let mut commands = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let bad = || format!("line {}: {line:?}", n + 1);
        let num = |i: usize| words.get(i).and_then(|w| w.parse::<f64>().ok()).ok_or_else(bad);
        let command = match words[0] {
            "wait" => Command::Wait(num(1)? as u64),
            "wait-windows" => Command::WaitWindows(num(1)? as usize, num(2).unwrap_or(10_000.0) as u64),
            "move" => Command::Move(num(1)?, num(2)?),
            "move-by" => Command::MoveBy(num(1)?, num(2)?),
            "down" => Command::Down,
            "up" => Command::Up,
            "click" => Command::Click(num(1)?, num(2)?),
            "double-click" => Command::DoubleClick(num(1)?, num(2)?),
            "right-click" => Command::OtherClick(num(1)?, num(2)?, BTN_RIGHT),
            "middle-click" => Command::OtherClick(num(1)?, num(2)?, BTN_MIDDLE),
            "key" => {
                let code = words.get(1).and_then(|w| key_code(w)).ok_or_else(bad)?;
                let action = match words.get(2).copied() {
                    Some("down") => KeyAction::Down,
                    Some("up") => KeyAction::Up,
                    Some("tap") | None => KeyAction::Tap,
                    _ => return Err(bad()),
                };
                Command::Key(code, action)
            }
            "focus" => Command::Focus(num(1)? as usize),
            "attention" => Command::Attention(num(1)? as usize),
            "title" => Command::Title(num(1)? as usize),
            "button" => {
                use crate::shell::FramePart;
                let part = match words.get(2).copied() {
                    Some("minimize") => FramePart::Minimize,
                    Some("maximize") => FramePart::Maximize,
                    Some("close") => FramePart::Close,
                    Some("screens") => FramePart::Screens,
                    _ => return Err(bad()),
                };
                Command::Button(num(1)? as usize, part)
            }
            "corner" => Command::Corner(num(1)? as usize),
            "windows" => Command::Windows,
            "screenshot" => Command::Screenshot(words.get(1).ok_or_else(bad)?.into()),
            "plug" => Command::Plug(
                words
                    .get(1)
                    .ok_or_else(bad)?
                    .parse()
                    .map_err(|e| format!("line {}: {e}", n + 1))?,
                words.get(2).map(|w| w.to_string()),
            ),
            "unplug" => Command::Unplug(words.get(1).ok_or_else(bad)?.to_string()),
            "outputs" => Command::Outputs,
            "quit" => Command::Quit,
            "exec" => Command::Exec(line.strip_prefix("exec").unwrap_or("").trim().to_string()),
            _ => return Err(bad()),
        };
        commands.push(command);
    }
    Ok(commands)
}

/// Runs the commands from the event loop, one step every 10 ms or after a wait.
pub fn run(handle: &LoopHandle<'static, Reika>, commands: Vec<Command>) {
    let mut queue: std::collections::VecDeque<Command> = commands.into();
    let mut waiting_since: Option<std::time::Instant> = None;
    handle
        .insert_source(
            Timer::from_duration(Duration::from_millis(500)),
            move |_, _, state| {
                if let Some(command) = queue.front().cloned() {
                    match command {
                        Command::Wait(ms) => {
                            queue.pop_front();
                            return TimeoutAction::ToDuration(Duration::from_millis(ms));
                        }
                        Command::WaitWindows(n, ms) => {
                            let since = *waiting_since.get_or_insert_with(std::time::Instant::now);
                            if state.space.elements().count() < n
                                && since.elapsed() < Duration::from_millis(ms)
                            {
                                return TimeoutAction::ToDuration(Duration::from_millis(50));
                            }
                            if state.space.elements().count() < n {
                                tracing::warn!(n, "script: timed out waiting for windows");
                            }
                            waiting_since = None;
                        }
                        Command::Quit => {
                            tracing::info!("script: quit");
                            state.loop_signal.stop();
                            return TimeoutAction::Drop;
                        }
                        other => state.script_step(&other),
                    }
                    queue.pop_front();
                    state.after_round();
                    // Let clients answer between input events.
                    return TimeoutAction::ToDuration(Duration::from_millis(10));
                }
                tracing::info!("script: done");
                TimeoutAction::Drop
            },
        )
        .expect("script timer");
}

impl Reika {
    fn script_step(&mut self, command: &Command) {
        let now = InputTime::now;
        tracing::info!(?command, "script");
        match *command {
            // Like a mouse: the compositor also moves the pointer itself,
            // which is not activity.
            Command::Move(x, y) => {
                self.activity(true);
                self.pointer_motion_to((x, y).into(), now());
            }
            Command::MoveBy(dx, dy) => {
                self.activity(true);
                let p = self.seat.get_pointer().expect("pointer").current_location();
                self.pointer_motion_to((p.x + dx, p.y + dy).into(), now());
            }
            Command::Down => self.pointer_button(BTN_LEFT, ButtonState::Pressed, now()),
            Command::Up => self.pointer_button(BTN_LEFT, ButtonState::Released, now()),
            Command::Click(x, y) => {
                self.pointer_motion_to((x, y).into(), now());
                self.pointer_button(BTN_LEFT, ButtonState::Pressed, now());
                self.pointer_button(BTN_LEFT, ButtonState::Released, now());
            }
            Command::OtherClick(x, y, button) => {
                self.pointer_motion_to((x, y).into(), now());
                self.pointer_button(button, ButtonState::Pressed, now());
                self.pointer_button(button, ButtonState::Released, now());
            }
            Command::DoubleClick(x, y) => {
                self.pointer_motion_to((x, y).into(), now());
                for _ in 0..2 {
                    self.pointer_button(BTN_LEFT, ButtonState::Pressed, now());
                    self.pointer_button(BTN_LEFT, ButtonState::Released, now());
                }
            }
            Command::Key(code, action) => {
                let code = Keycode::new(code + 8);
                if action != KeyAction::Up {
                    self.keyboard_key(code, KeyState::Pressed, now());
                }
                if action != KeyAction::Down {
                    self.keyboard_key(code, KeyState::Released, now());
                }
            }
            Command::Focus(n) => {
                let window = self.space.elements().nth(n).cloned();
                if let Some(window) = window {
                    self.activate(&window);
                }
            }
            Command::Attention(n) => {
                if let Some(window) = self.space.elements().nth(n) {
                    window.data().urgent = true;
                }
            }
            Command::Title(n) => {
                let geo = self
                    .space
                    .elements()
                    .nth(n)
                    .and_then(|w| self.space.element_geometry(w));
                if let Some(geo) = geo {
                    self.pointer_motion_to((geo.loc.x as f64 + 20.0, geo.loc.y as f64 + 15.0).into(), now());
                }
            }
            Command::Button(n, part) => {
                let geo = self
                    .space
                    .elements()
                    .nth(n)
                    .and_then(|w| self.space.element_geometry(w));
                let window = self.space.elements().nth(n).cloned();
                if let (Some(geo), Some(window)) = (geo, window) {
                    let screens = window.data().screens_button;
                    let buttons = crate::decoration::controls(
                        geo.size.w,
                        crate::shell::BORDER,
                        |v| v.round() as i32,
                        screens,
                    );
                    let Some(&((x, y, w, h), _)) = buttons.iter().find(|(_, p)| *p == part) else {
                        tracing::warn!(?part, "script: the window has no such button");
                        return;
                    };
                    let at = (
                        geo.loc.x as f64 + x as f64 + w as f64 / 2.0,
                        geo.loc.y as f64 + y as f64 + h as f64 / 2.0,
                    );
                    self.pointer_motion_to(at.into(), now());
                    self.pointer_button(BTN_LEFT, ButtonState::Pressed, now());
                    self.pointer_button(BTN_LEFT, ButtonState::Released, now());
                }
            }
            Command::Corner(n) => {
                let geo = self
                    .space
                    .elements()
                    .nth(n)
                    .and_then(|w| self.space.element_geometry(w));
                if let Some(geo) = geo {
                    let at = (
                        (geo.loc.x + geo.size.w + 2) as f64,
                        (geo.loc.y + geo.size.h + 2) as f64,
                    );
                    self.pointer_motion_to(at.into(), now());
                }
            }
            Command::Windows => {
                for (i, window) in self.space.elements().enumerate() {
                    let loc = self.space.element_location(window).unwrap_or_default();
                    let size = SpaceElement::geometry(window).size;
                    tracing::info!(
                        window = i,
                        title = window.title(),
                        x = loc.x,
                        y = loc.y,
                        w = size.w,
                        h = size.h,
                        client_w = window.client_geometry().size.w,
                        client_h = window.client_geometry().size.h,
                        framed = window.has_frame(),
                        active = window.is_activated(),
                        maximized = window.is_maximized(),
                        fullscreen = window.is_fullscreen(),
                        "script: window"
                    );
                }
                let focus = self.keyboard_focus();
                let focus = match &focus {
                    None => "nothing".to_string(),
                    Some(crate::focus::KeyboardFocus::X11(x)) => format!("X11 window {:?}", x.title()),
                    Some(crate::focus::KeyboardFocus::Surface(s)) => self
                        .find_window(s)
                        .map(|w| format!("window {:?}", w.title()))
                        .or_else(|| {
                            self.layer_for_surface(s)
                                .map(|(_, l)| format!("layer {}", l.namespace()))
                        })
                        .unwrap_or_else(|| "another surface".into()),
                };
                tracing::info!(focus, "script: keyboard focus");
                for window in &self.minimized {
                    tracing::info!(title = window.title(), "script: minimized window");
                }
            }
            Command::Plug(ref spec, ref name) => {
                if let Err(e) = crate::backend::headless::add_output(self, spec, name.as_deref()) {
                    tracing::warn!("script: plug: {e}");
                }
            }
            Command::Unplug(ref name) => {
                if !crate::backend::headless::remove_output(self, name) {
                    tracing::warn!(name, "script: unplug: no such headless output");
                }
            }
            Command::Outputs => {
                for output in self.space.outputs() {
                    let geo = self.space.output_geometry(output).unwrap_or_default();
                    tracing::info!(
                        output = output.name(),
                        x = geo.loc.x,
                        y = geo.loc.y,
                        w = geo.size.w,
                        h = geo.size.h,
                        scale = output.current_scale().fractional_scale(),
                        "script: output"
                    );
                    let map = smithay::desktop::layer_map_for_output(output);
                    for layer in map.layers() {
                        let g = map.layer_geometry(layer).unwrap_or_default();
                        tracing::info!(
                            output = output.name(),
                            namespace = layer.namespace(),
                            layer = ?layer.layer(),
                            x = g.loc.x,
                            y = g.loc.y,
                            w = g.size.w,
                            h = g.size.h,
                            "script: layer"
                        );
                    }
                }
            }
            Command::Exec(ref command) => self.spawn_program(command),
            Command::Screenshot(ref path) => {
                self.screenshot = Some(path.clone());
                self.needs_redraw = true;
            }
            Command::Wait(_) | Command::WaitWindows(..) | Command::Quit => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let script =
            "# comment\nwait 100\nclick 10 20\nkey alt down\nkey 15\nwindows\nscreenshot /tmp/a.png\nquit\n";
        assert_eq!(
            parse(script).unwrap(),
            vec![
                Command::Wait(100),
                Command::Click(10.0, 20.0),
                Command::Key(56, KeyAction::Down),
                Command::Key(15, KeyAction::Tap),
                Command::Windows,
                Command::Screenshot("/tmp/a.png".into()),
                Command::Quit,
            ]
        );
        assert_eq!(
            parse("right-click 1 2\nmiddle-click 3 4\n").unwrap(),
            vec![
                Command::OtherClick(1.0, 2.0, BTN_RIGHT),
                Command::OtherClick(3.0, 4.0, BTN_MIDDLE)
            ]
        );
        assert_eq!(parse("attention 1\n").unwrap(), vec![Command::Attention(1)]);
        assert!(parse("click 1").is_err());
        assert!(parse("key alt sideways").is_err());
        assert!(parse("dance").is_err());
    }

    #[test]
    fn parses_hot_plug() {
        let spec = |s: &str| s.parse::<crate::backend::headless::OutputSpec>().unwrap();
        assert_eq!(
            parse("plug 1920x1080*1.5\nplug 640x400 DP-3\nunplug HEADLESS-2\noutputs\n").unwrap(),
            vec![
                Command::Plug(spec("1920x1080*1.5"), None),
                Command::Plug(spec("640x400"), Some("DP-3".into())),
                Command::Unplug("HEADLESS-2".into()),
                Command::Outputs,
            ]
        );
        assert!(parse("plug").is_err());
        assert!(parse("plug big").is_err());
        assert!(parse("unplug").is_err());
    }
}
