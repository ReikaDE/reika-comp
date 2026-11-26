// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{process::Command, time::Duration};

use reika_comp::{
    Options, Reika,
    backend::{self, headless::OutputSpec},
    logging,
};
use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

const USAGE: &str = "\
Usage: reika-comp [OPTIONS]

Options:
  --backend winit|headless   Backend (default: winit inside another session)
  --output SPEC              Headless output, WIDTHxHEIGHT[@HZ][*SCALE][+X,Y]; repeatable
  --socket NAME              Wayland socket name (default: first free wayland-N)
  --theme ID                 Theme ID (default: night)
  -c, --command CMD          Run CMD in the session once the compositor is ready; repeatable
  --screenshot SECONDS:PATH  Development: save the frame after SECONDS as PNG
  --no-xwayland              Do not start Xwayland
  --script FILE              Development: run a script of input and checks (see src/script.rs)
  -h, --help                 Show this help

Environment:
  REIKA_SCALE                Nested output scale (default 1)
  REIKA_XKB_LAYOUT, REIKA_XKB_MODEL   Keyboard layout and model (for example jp, jp106)
  RUST_LOG                   Log filter (default info)
";

struct Args {
    backend: Option<String>,
    outputs: Vec<OutputSpec>,
    commands: Vec<String>,
    screenshot: Option<(Duration, std::path::PathBuf)>,
    script: Option<std::path::PathBuf>,
    xwayland: bool,
    options: Options,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        backend: None,
        outputs: Vec::new(),
        commands: Vec::new(),
        screenshot: None,
        script: None,
        xwayland: true,
        options: Options::default(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--backend" => args.backend = Some(value()?),
            "--output" => args.outputs.push(value()?.parse()?),
            "--socket" => args.options.socket = Some(value()?),
            "--theme" => args.options.theme = Some(value()?),
            "-c" | "--command" => args.commands.push(value()?),
            "--script" => args.script = Some(value()?.into()),
            "--no-xwayland" => args.xwayland = false,
            "--screenshot" => {
                let v = value()?;
                let (secs, path) = v.split_once(':').ok_or("--screenshot needs SECONDS:PATH")?;
                let secs: f64 = secs.parse().map_err(|_| format!("bad delay {secs:?}"))?;
                args.screenshot = Some((Duration::from_secs_f64(secs), path.into()));
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            _ => return Err(format!("unknown argument {arg:?}")),
        }
    }
    args.options.xkb_layout = std::env::var("REIKA_XKB_LAYOUT").unwrap_or_default();
    args.options.xkb_model = std::env::var("REIKA_XKB_MODEL").unwrap_or_default();
    Ok(args)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("reika-comp: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    let log = logging::init();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log = ?log, "reika-comp starting");

    let mut event_loop: EventLoop<'static, Reika> = EventLoop::try_new()?;
    let display: Display<Reika> = Display::new()?;
    let mut state = Reika::new(
        display,
        event_loop.handle(),
        event_loop.get_signal(),
        &args.options,
    );

    let nested = std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
    let backend = args
        .backend
        .as_deref()
        .unwrap_or(if nested { "winit" } else { "kms" });
    match backend {
        "winit" => {
            let scale = std::env::var("REIKA_SCALE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1.0);
            backend::winit::init(&mut event_loop, &mut state, scale)?;
        }
        "headless" => {
            let outputs = if args.outputs.is_empty() {
                vec![OutputSpec::default()]
            } else {
                args.outputs
            };
            backend::headless::init(&mut state, &outputs)?;
            backend::headless::run_timer(&event_loop.handle(), &outputs);
        }
        "kms" => return Err(
            "the KMS backend arrives in Phase 1 M4; run inside another session or pass --backend headless"
                .into(),
        ),
        other => return Err(format!("unknown backend {other:?}").into()),
    }

    let socket = state.socket_name.clone().unwrap_or_default();
    tracing::info!(socket = ?socket, backend, theme = state.theme.id, "ready");
    if let Some(path) = &args.script {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        reika_comp::script::run(&event_loop.handle(), reika_comp::script::parse(&text)?);
    }
    if let Some((delay, path)) = args.screenshot.clone() {
        reika_comp::screenshot::schedule(&event_loop.handle(), delay, path);
    }
    // Programs start once Xwayland is ready, or after a bounded wait without
    // it (previous attempt: no clients at all when Xwayland failed).
    let commands = args.commands.clone();
    let start_programs = move |state: &mut Reika, display: Option<u32>| {
        let cursors = state.cursors.borrow();
        for command in &commands {
            spawn(command, &socket, display, &cursors.theme, cursors.size);
        }
    };
    if args.xwayland {
        reika_comp::xwayland::start(&mut state, start_programs);
    } else {
        start_programs(&mut state, None);
    }

    event_loop.run(Some(Duration::from_secs(1)), &mut state, Reika::after_round)?;
    tracing::info!("reika-comp exiting");
    Ok(())
}

/// Starts a program in the session, connected to this compositor.
/// Programs get the cursor theme and size: on a console login nothing else
/// sets them (previous attempt: wrong cursor theme in started programs).
fn spawn(
    command: &str,
    socket: &std::ffi::OsStr,
    display: Option<u32>,
    cursor_theme: &str,
    cursor_size: u32,
) {
    let mut child = Command::new("/bin/sh");
    match display {
        Some(n) => child.env("DISPLAY", format!(":{n}")),
        None => child.env_remove("DISPLAY"),
    };
    let child = child
        .arg("-c")
        .arg(command)
        .env("WAYLAND_DISPLAY", socket)
        .env("XCURSOR_THEME", cursor_theme)
        .env("XCURSOR_SIZE", cursor_size.to_string())
        .env_remove("WAYLAND_SOCKET")
        .env("XDG_SESSION_TYPE", "wayland")
        .spawn();
    match child {
        Ok(mut child) => {
            tracing::info!(command, pid = child.id(), "started");
            std::thread::spawn(move || child.wait());
        }
        Err(e) => tracing::warn!(command, "could not start: {e}"),
    }
}
