//! Brisk — native OpenStreetMap editor.
//!
//! Usage:
//!   brisk [--at lon,lat,zoom] [--server N] [--fresh] [--demo] [--fullscreen] [--bench [--vsync]] [--shot out.png]
//!
//! Without --at (and with no saved session) Brisk opens on the whole
//! world at lon 0, lat 0; pan, search or use Show my location from there.
//!
//! --demo shows only OpenStreetMap and the local test server: nothing a
//! plugin adds. The Map data pane turns it off again.
//!
//! Brisk reopens where you left off (server, view, window, imagery,
//! overlays, map features), saved in session.json in the settings folder (~/.config/brisk).
//! --fresh ignores it for one run; --shot and --bench never use it.
//!   brisk selftest --at lon,lat   (edit → upload → read back, local server only)
//!   brisk sign-in [--server N] [--no-browser]   (sign in from the terminal)
//!   brisk sign-out [--server N]
//!   brisk seed --bbox min_lon,min_lat,max_lon,max_lat [--from URL]
//!
//! `seed` copies a real area (read-only from --from, default live OSM) into
//! the first non-live server in servers.json (in the settings folder).

use anyhow::{anyhow, bail, Result};
use eframe::egui;
use eframe::egui_wgpu::{self, wgpu};
use crate::app::{App, Options};
use crate::osm::api::{load_servers, Api, Server};
use crate::plugin::{arg_value, floats, Plugin};


/// A Windows build has no console of its own (so no black window opens
/// beside the app). Started from a terminal, it joins that terminal, so
/// the subcommands can print.
fn attach_parent_console() {
    #[cfg(windows)]
    // SAFETY: a plain Win32 call with no pointers; it fails harmlessly
    // when there is no parent console.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
}

/// Runs Brisk: the app, or one of its subcommands, depending on the
/// command line. `plugins` are installed before anything reads servers.json.
pub fn run(plugins: Vec<Box<dyn Plugin>>) -> Result<()> {
    attach_parent_console();
    let mut plugins = plugins;
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The plugins' server kinds are registered before anything reads
    // servers.json, the built-in subcommands included, so `--server N`
    // means the same server everywhere.
    crate::plugin::install(&plugins);
    if args.first().map(|s| s.as_str()) == Some("seed") {
        return run_seed(&args);
    }
    if args.first().map(|s| s.as_str()) == Some("sign-out") {
        return run_sign_out(&args);
    }
    if args.first().map(|s| s.as_str()) == Some("sign-in") {
        return run_sign_in(&args);
    }
    if let Some(name) = args.first() {
        for p in plugins.iter_mut() {
            if let Some(result) = p.cli_command(name, &args) {
                return result;
            }
        }
    }
    if args.first().map(|s| s.as_str()) == Some("selftest") {
        return crate::selftest::run(&args);
    }

    // Last time's server, view, window and layers (session.json), unless
    // this is a screenshot or benchmark run, or --fresh. Command-line
    // options win over it.
    let bench = args.iter().any(|a| a == "--bench");
    let shot = arg_value(&args, "--shot");
    let session = (!bench && shot.is_none() && !args.iter().any(|a| a == "--fresh")).then(crate::app::SavedSession::load);
    // --demo: OpenStreetMap and the local test server only, nothing from
    // plugins. It stays on (session.json) until turned off in Map data.
    crate::demo::set(args.iter().any(|a| a == "--demo") || session.as_ref().and_then(|s| s.demo) == Some(true));
    // Default view: last time's, else the whole world (the lowest zoom).
    let start = match arg_value(&args, "--at") {
        Some(s) => {
            let v = floats(&s, 3)?;
            (v[0], v[1], v[2])
        }
        None => session
            .as_ref()
            .and_then(|s| s.view)
            .filter(|v| v.iter().all(|x| x.is_finite()))
            .map_or((0.0, 0.0, 2.0), |v| (v[0], v[1], v[2].clamp(2.0, 22.0))),
    };
    for p in plugins.iter_mut() {
        p.parse_args(&args, session.as_ref())?;
    }
    let server = match arg_value(&args, "--server") {
        Some(s) => s.parse()?,
        None => session.as_ref().and_then(|s| s.server_index(&load_servers())).unwrap_or(0),
    };
    let select = arg_value(&args, "--select");
    let search = arg_value(&args, "--search");
    let pane = arg_value(&args, "--pane");
    let check_all = args.iter().any(|a| a == "--check-all");
    let combo = arg_value(&args, "--combo");
    let scroll = arg_value(&args, "--scroll").map(|s| s.parse::<f32>()).transpose()?;
    let turn_from = arg_value(&args, "--turn-from").map(|s| s.parse()).transpose()?;
    let turn_via = arg_value(&args, "--turn-via").map(|s| s.parse()).transpose()?.unwrap_or(0);
    let pick = match arg_value(&args, "--pick") {
        Some(s) => {
            let v = floats(&s, 2)?;
            Some([v[0], v[1]])
        }
        None => None,
    };
    // --data FILE (or URL): show custom map data, as the Map data pane's "Open file…".
    let custom_data = arg_value(&args, "--data");
    // --photos: show the street-level photo layers (OSM servers only).
    let photos = args.iter().any(|a| a == "--photos");
    let features: Vec<String> = arg_value(&args, "--features").map(|s| s.split(',').map(str::to_string).collect()).unwrap_or_default();

    // --size WIDTH,HEIGHT: the window's size in points (e.g. to check the
    // side panel at other widths).
    let size = match arg_value(&args, "--size") {
        Some(s) => {
            let v = floats(&s, 2)?;
            [v[0] as f32, v[1] as f32]
        }
        None => session.as_ref().and_then(|s| s.window_size).unwrap_or([1440.0, 920.0]),
    };
    let window_pos = if arg_value(&args, "--size").is_none() { session.as_ref().and_then(|s| s.window_pos) } else { None };
    let mut native = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: {
            let mut v = egui::ViewportBuilder::default().with_inner_size(size).with_title("Brisk");
            if let Some(p) = window_pos {
                v = v.with_position(p);
            }
            if args.iter().any(|a| a == "--fullscreen") {
                v = v.with_fullscreen(true);
            }
            // The Dock/taskbar icon (made by scripts/make_icon.py).
            match eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
                Ok(icon) => v.with_icon(std::sync::Arc::new(icon)),
                Err(_) => v,
            }
        },
        ..Default::default()
    };
    let vsync = args.iter().any(|a| a == "--vsync");
    if bench && !vsync {
        // Measure what the app can do, not the display's refresh rate.
        native.wgpu_options = egui_wgpu::WgpuConfiguration {
            present_mode: wgpu::PresentMode::AutoNoVsync,
            ..Default::default()
        };
    }
    let mut opts = Options { start, server, bench, vsync, shot, select, search, pane, check_all, combo, scroll, turn_from, turn_via, pick, features, custom_data, photos, session, ..Default::default() };
    for p in plugins.iter_mut() {
        p.start_options(&mut opts);
    }
    opts.plugins = plugins;
    eframe::run_native(
        "brisk",
        native,
        Box::new(move |cc| {
            bring_on_screen(cc);
            Ok(Box::new(App::new(cc, opts)))
        }),
    )
    .map_err(|e| anyhow!("{e}"))
}

/// The saved window position may be on a screen that is no longer attached.
/// macOS moves such a window back by itself; Windows leaves it where it
/// can't be seen, so it is moved to the main screen.
#[allow(unused_variables)]
fn bring_on_screen(cc: &eframe::CreationContext<'_>) {
    #[cfg(windows)]
    {
        use eframe::wgpu::rwh::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
        let Ok(handle) = cc.window_handle() else { return };
        let RawWindowHandle::Win32(window) = handle.as_raw() else { return };
        // SAFETY: the handle is of the window eframe has just made.
        let monitor = unsafe { MonitorFromWindow(window.hwnd.get() as _, MONITOR_DEFAULTTONULL) };
        if monitor.is_null() {
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(40.0, 40.0)));
        }
    }
}

/// Signs in to a server and saves the sign-in, like the app's button.
/// With --no-browser it prints the sign-in link instead of opening it.
fn run_sign_in(args: &[String]) -> Result<()> {
    use crate::osm::oauth;
    let servers = load_servers();
    let i: usize = arg_value(args, "--server").map(|s| s.parse()).transpose()?.unwrap_or(0);
    let server = servers.get(i).ok_or_else(|| anyhow!("no server {i}"))?.clone();
    let no_browser = args.iter().any(|a| a == "--no-browser");
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let token = oauth::sign_in(&server, cancel, |url| {
        println!("Sign in at:\n{url}");
        use std::io::Write;
        std::io::stdout().flush()?;
        if no_browser { Ok(()) } else { oauth::open_browser(url) }
    })?;
    let mut s = server.clone();
    s.token = Some(token.clone());
    let name = Api::new(s).whoami()?;
    oauth::store_token(&server.url, Some(&token))?;
    println!("Signed in to {} as {name}", server.name);
    Ok(())
}

fn run_sign_out(args: &[String]) -> Result<()> {
    use crate::osm::oauth;
    let servers = load_servers();
    let i: usize = arg_value(args, "--server").map(|s| s.parse()).transpose()?.unwrap_or(0);
    let server = servers.get(i).ok_or_else(|| anyhow!("no server {i}"))?;
    if !server.token_from_brisk {
        bail!("{} has no saved sign-in (a token in servers.json is left alone)", server.name);
    }
    if let Some(t) = &server.token {
        oauth::revoke(server, t);
    }
    oauth::store_token(&server.url, None)?;
    println!("Signed out of {}", server.name);
    Ok(())
}

fn run_seed(args: &[String]) -> Result<()> {
    let bbox = arg_value(args, "--bbox").ok_or_else(|| anyhow!("seed needs --bbox min_lon,min_lat,max_lon,max_lat"))?;
    let b = floats(&bbox, 4)?;
    let from = arg_value(args, "--from").unwrap_or_else(|| "https://api.openstreetmap.org".into());
    let src = Api::new(Server { name: "source".into(), url: from, token: None, live: true, ..Default::default() });
    let dst = load_servers()
        .into_iter()
        .find(|s| !s.live)
        .ok_or_else(|| anyhow!("no non-live server in {}", crate::config_file_text("servers.json")))?;
    println!("Seeding {} from {}", dst.url, src.server.url);
    let dst = Api::new(dst);
    crate::seed::seed(&src, &dst, (b[0], b[1], b[2], b[3]), &mut |m| println!("{m}"))
}

