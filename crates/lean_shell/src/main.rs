//! `leanium`: the headless command line.

use std::net::IpAddr;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use base64::Engine;
use lean_net::{ClientConfig, Profile, ProfileMode};
use lean_paint::Color;
use lean_shell::{
    capture, default_renderer, resolver, stats_json, style, sys, CaptureOptions, LoadOptions, PageLoader,
    ProcessMemory, ScriptOptions, StatsInput, Until, Viewport,
};

const USAGE: &str =
    "usage: leanium --headless --screenshot OUT.png [--width N] [--height N] [--scale F]
               [--full-page] [--stats] [--timeout SECONDS] [--no-images]
               [--no-js] [--jitless] [--js-budget-ms N] [--js-console]
               [--screenshot-at load|settled] [--local-only]
               [--until-console TEXT] [--host-map NAME=IP]... [--ca-file PEM]
               [--profile DIR] [--test-input] [--webgl|--no-webgl] <url>
  <url> is an http(s) URL, a file path, or a file: or data: URL.
  --no-js         do not run scripts
  --jitless       run scripts without generating machine code
  --js-budget-ms  time for scripts and what they wait for (default 3000)
  --js-console    print the console, script errors and security decisions to stderr
  --screenshot-at load     take the picture as soon as the load event has been
                  handled; settled (the default) runs timers, animation
                  frames and requests that follow it first, within limits
  --local-only    contact this machine only; no other host is found (for
                  benchmarks and tests on saved pages)
  --until-console TEXT     take the picture when the console has shown something
                  with this text, or when the time for scripts is up
  --host-map NAME=IP       find the host NAME at this address; may be repeated
  --ca-file PEM   also trust the certificates in this file, for this run only
  --profile DIR   keep cookies and the HTTP cache in this directory, which is
                  made if it is not there; by default nothing is kept
  --test-input    for test suites only: show the page as a window does, and let
                  its scripts click, type and scroll as its user could
  --webgl         allow WebGL (default on Apple silicon), overriding the profile
  --no-webgl      disable WebGL for this run";

struct Args {
    screenshot: Option<String>,
    width: f32,
    height: f32,
    scale: f32,
    full_page: bool,
    stats: bool,
    timeout: Option<f64>,
    no_images: bool,
    local_only: bool,
    hosts: Vec<(String, IpAddr)>,
    ca_file: Option<String>,
    profile: Option<String>,
    test_input: bool,
    webgl: Option<bool>,
    scripts: ScriptOptions,
    url: String,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        screenshot: None,
        width: 1280.0,
        height: 720.0,
        scale: 1.0,
        full_page: false,
        stats: false,
        timeout: None,
        no_images: false,
        local_only: false,
        hosts: Vec::new(),
        ca_file: None,
        profile: None,
        test_input: false,
        webgl: None,
        scripts: ScriptOptions::default(),
        url: String::new(),
    };
    let mut args = args;
    let mut url: Option<String> = None;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        fn number(name: &str, v: String) -> Result<f64, String> {
            v.parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n > 0.0)
                .ok_or_else(|| format!("{name} needs a positive number, got '{v}'"))
        }
        match arg.as_str() {
            "--headless" => {}
            "--screenshot" => a.screenshot = Some(value("--screenshot")?),
            "--width" => a.width = number("--width", value("--width")?)? as f32,
            "--height" => a.height = number("--height", value("--height")?)? as f32,
            "--scale" => a.scale = number("--scale", value("--scale")?)? as f32,
            "--timeout" => a.timeout = Some(number("--timeout", value("--timeout")?)?),
            "--full-page" => a.full_page = true,
            "--stats" => a.stats = true,
            "--no-images" => a.no_images = true,
            "--screenshot-at" => {
                a.scripts.until = match value("--screenshot-at")?.as_str() {
                    "load" => Until::Load,
                    "settled" => Until::Settled,
                    v => return Err(format!("--screenshot-at is load or settled, not '{v}'")),
                }
            }
            "--until-console" => a.scripts.until = Until::Console(value("--until-console")?),
            "--host-map" => {
                let v = value("--host-map")?;
                let found = v.split_once('=').and_then(|(name, ip)| Some((name.to_ascii_lowercase(), ip.parse().ok()?)));
                a.hosts.push(found.filter(|f| !f.0.is_empty()).ok_or_else(|| format!("--host-map needs NAME=IP, not '{v}'"))?);
            }
            "--ca-file" => a.ca_file = Some(value("--ca-file")?),
            "--local-only" => a.local_only = true,
            "--profile" => a.profile = Some(value("--profile")?),
            "--test-input" => a.test_input = true,
            "--webgl" | "--no-webgl" => a.webgl = Some(arg == "--webgl"),
            "--no-js" => a.scripts.enabled = false,
            "--jitless" => a.scripts.jitless = true,
            "--js-console" => a.scripts.console = true,
            "--js-budget-ms" => {
                let ms = number("--js-budget-ms", value("--js-budget-ms")?)?;
                a.scripts.budget = Duration::from_secs_f64(ms.min(86_400_000.0) / 1000.0);
            }
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s => {
                if url.replace(s.to_owned()).is_some() {
                    return Err("only one URL is allowed".into());
                }
            }
        }
    }
    a.url = url.ok_or("missing <url>")?;
    if a.test_input && (a.full_page || a.stats || a.profile.is_some()) {
        return Err("--test-input goes with none of --full-page, --stats and --profile".into());
    }
    Ok(a)
}

/// The certificates in a PEM file.
fn certificates(path: &str) -> Result<Vec<Vec<u8>>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let blocks = text.split("-----BEGIN CERTIFICATE-----").skip(1);
    let all: Option<Vec<_>> = blocks
        .map(|b| {
            let body: String = b.split_once("-----END CERTIFICATE-----")?.0.split_whitespace().collect();
            base64::engine::general_purpose::STANDARD.decode(body).ok()
        })
        .collect();
    all.filter(|a| !a.is_empty()).ok_or_else(|| format!("{path} has no certificate, or a broken one"))
}

fn loader(args: &Args) -> Result<PageLoader, String> {
    let profile = match &args.profile {
        Some(dir) => Profile::open(dir).map_err(|e| format!("cannot open the profile {dir}: {e}"))?,
        None => Profile::ephemeral(),
    };
    if profile.mode() == ProfileMode::ReadOnly {
        eprintln!("leanium: note: another process uses the profile, so nothing is written to it");
    }
    let bytes = lean_shell::settings::read(&profile).unwrap_or_default();
    let saved = String::from_utf8_lossy(&bytes);
    if args
        .webgl
        .or_else(|| lean_shell::settings::webgl(&saved))
        .unwrap_or(lean_shell::WEBGL_SUPPORTED)
    {
        lean_shell::allow_webgl();
    }
    let cookies = profile.cookie_jar();
    if args.local_only {
        lean_shell::calls_stay_home();
    }
    let config = ClientConfig {
        // Each URL is fetched once per page, see `PageLoader::new`.
        cache_budget_bytes: 0,
        cookie_jar: Some(cookies.clone()),
        test_resolver: (args.local_only || !args.hosts.is_empty()).then(|| resolver(args.hosts.clone(), args.local_only)),
        test_root_certs: args.ca_file.as_deref().map(certificates).transpose()?.unwrap_or_default(),
        // Else hardly a page of some sites is kept. The cookies are not.
        cache_set_cookie_responses: args.profile.is_some(),
        profile: Some(profile),
        user_agent: lean_shell::settings::user_agent(&saved).header(),
        // Not those of whoever takes the picture: it is to look the same everywhere.
        languages: vec!["en-US".into()],
        ..ClientConfig::default()
    };
    Ok(PageLoader::with_config(config).with_script_cookies(cookies))
}

fn main() -> ExitCode {
    lean_sys::configure_allocator();
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("leanium: {msg}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let started = Instant::now();
    // It takes a moment, which nothing has to wait for this way.
    lean_paint::find_fonts();
    let loader = match loader(&args) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("leanium: {e}");
            return ExitCode::from(2);
        }
    };
    let code = run(&args, &loader, started);
    // Also after a failure: cookies and files have arrived all the same.
    loader.client().profile().flush_within(std::time::Duration::from_millis(50));
    code
}

fn run(args: &Args, loader: &PageLoader, started: Instant) -> ExitCode {
    let viewport = Viewport {
        width: args.width,
        height: args.height,
        device_pixel_ratio: args.scale,
    };
    let mut opts = LoadOptions {
        viewport,
        load_images: !args.no_images,
        scripts: args.scripts.clone(),
        lazy_margin: if args.full_page { f32::INFINITY } else { LoadOptions::default().lazy_margin },
        ..LoadOptions::default()
    };
    if let Some(secs) = args.timeout {
        let limit = Duration::from_secs_f64(secs.min(86_400.0));
        opts.overall_deadline = limit;
        opts.request_timeout = opts.request_timeout.min(limit);
    }

    if args.test_input {
        let done = loader.drive(&args.url, &opts).map_err(|e| (e, 1)).and_then(|png| match &args.screenshot {
            Some(path) => std::fs::write(path, png).map_err(|e| (format!("cannot write {path}: {e}"), 3)),
            None => Ok(()),
        });
        return match done {
            Ok(()) => ExitCode::SUCCESS,
            Err((e, code)) => {
                eprintln!("leanium: {e}");
                ExitCode::from(code)
            }
        };
    }

    let page = match loader.load(&args.url, &opts) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("leanium: {e}");
            return ExitCode::from(1);
        }
    };
    for e in page.errors.iter().take(20) {
        eprintln!("leanium: warning: {e}");
    }
    if page.errors.len() > 20 {
        eprintln!(
            "leanium: warning: and {} more resource errors",
            page.errors.len() - 20
        );
    }

    if args.scripts.console {
        for warning in page.security.warnings() {
            eprintln!("leanium: security: {warning}");
        }
    }

    let t = Instant::now();
    let mut styles = style(&page, viewport);
    let style_call = t.elapsed();

    let mut fonts = page.take_fonts();
    let cap = match capture(
        &page,
        &mut styles,
        default_renderer(),
        &mut fonts,
        &CaptureOptions {
            viewport,
            full_page: args.full_page,
            background: Color::WHITE,
        },
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("leanium: {e}");
            return ExitCode::from(3);
        }
    };
    for note in &cap.notes {
        eprintln!("leanium: note: {note}");
    }
    if let Some(path) = &args.screenshot {
        if let Err(e) = std::fs::write(path, &cap.png) {
            eprintln!("leanium: cannot write {path}: {e}");
            return ExitCode::from(3);
        }
    }

    if args.stats {
        let released = sys::release_free_memory();
        let process = ProcessMemory {
            peak_rss_bytes: sys::peak_rss_bytes(),
            rss_bytes: sys::current_rss_bytes(),
            released_to_os: released,
        };
        println!(
            "{}",
            stats_json(&StatsInput {
                page: &page,
                styles: &styles,
                capture: &cap,
                style_call,
                client: loader.client(),
                process,
                total: started.elapsed(),
            })
        );
    }
    ExitCode::SUCCESS
}
