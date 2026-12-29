// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use reika_comp::{
    Options, Reika,
    backend::{self, headless::OutputSpec},
    limits, logging, priority, session, signals,
};
use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

const USAGE: &str = "\
Usage: reika-comp [OPTIONS]

Options:
  --backend winit|headless|kms  Backend (default: winit inside another session, kms on a console)
  --output SPEC              Headless output, WIDTHxHEIGHT[@HZ][*SCALE][+X,Y]; repeatable
  --socket NAME              Wayland socket name (default: first free wayland-N)
  --theme ID                 Theme ID, over the settings
  -c, --command CMD          Run CMD in the session once the compositor is ready; repeatable
  --screenshot SECONDS:PATH  Development: save the frame after SECONDS as PNG
  --no-xwayland              Do not start Xwayland
  --privilege-all            Development: give every program outside a sandbox every privilege
  --script FILE              Development: run a script of input and checks (see src/script.rs)
  -h, --help                 Show this help

Settings:
  Built-in defaults, then /usr/share/reika/comp/config.toml, then
  ~/.config/reika/comp/config.toml, key by key; saved changes apply at once.
  The defaults, with every setting explained, are resources/config.toml.

Environment:
  REIKA_CONFIG_DIR           Use DIR/comp/config.toml instead of ~/.config/reika/...
  REIKA_SCALE                Nested output scale (default 1)
  REIKA_XKB_LAYOUT, REIKA_XKB_MODEL   Keyboard layout and model, over the settings
  REIKA_SESSION_FD           Set by reika-session: its connection to the compositor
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
        options: Options {
            system_keyboard: true,
            ..Options::default()
        },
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
            "--privilege-all" => args.options.privilege_all = true,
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
    // Safety: nothing else runs yet.
    let session = unsafe { session::inherit() };
    let mut args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("reika-comp: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    let log = logging::init();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log = ?log, "reika-comp starting");
    limits::raise();

    let nested = std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
    let backend = args
        .backend
        .clone()
        .unwrap_or_else(|| if nested { "winit" } else { "kms" }.into());
    // Only for real monitors.
    if backend == "kms" {
        args.options.displays = reika_comp::displays::default_path();
    }

    let mut event_loop: EventLoop<'static, Reika> = EventLoop::try_new()?;
    signals::init(&event_loop.handle())?;
    let display: Display<Reika> = Display::new()?;
    let mut state = Reika::new(
        display,
        event_loop.handle(),
        event_loop.get_signal(),
        &args.options,
    );
    match session {
        Some(Ok(socket)) => session::init(&event_loop.handle(), &mut state, socket)?,
        Some(Err(e)) => tracing::error!("{}: {e}; going on without the session", session::VARIABLE),
        None => {}
    }

    match backend.as_str() {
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
        "kms" => {
            // Never take the hardware from a running desktop.
            if nested {
                return Err(
                    "another graphical session is running here (WAYLAND_DISPLAY or DISPLAY is set); \
                     run Reika from a text console (Ctrl+Alt+F3)"
                        .into(),
                );
            }
            backend::kms::init(&mut event_loop, &mut state)?
        }
        other => return Err(format!("unknown backend {other:?}").into()),
    }
    // The GPU is set up, and no program is started yet.
    priority::give_up();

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
    let start_programs = move |state: &mut Reika, _display: Option<u32>| {
        state.report_ready();
        for command in &commands {
            state.spawn(command);
        }
    };
    if args.xwayland {
        reika_comp::xwayland::start(&mut state, start_programs);
    } else {
        start_programs(&mut state, None);
    }

    event_loop.run(Some(Duration::from_secs(1)), &mut state, Reika::after_round)?;
    tracing::info!("reika-comp exiting");
    let handle = event_loop.handle();
    state.backend.shutdown(&handle);
    Ok(())
}
