//! `leanium`: the headless command line.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use lean_paint::{Color, FontContext};
use lean_shell::{
    capture, default_renderer, stats_json, style, sys, CaptureOptions, LoadOptions, PageLoader,
    ProcessMemory, ScriptOptions, StatsInput, Viewport,
};

const USAGE: &str =
    "usage: leanium --headless --screenshot OUT.png [--width N] [--height N] [--scale F]
               [--full-page] [--stats] [--timeout SECONDS] [--no-images]
               [--no-js] [--jitless] [--js-budget-ms N] [--js-console] <url>
  <url> is an http(s) URL, a file path, or a file: or data: URL.
  --no-js         do not run scripts
  --jitless       run scripts without generating machine code
  --js-budget-ms  time for scripts and what they wait for (default 3000)
  --js-console    print the console, script errors and security decisions to stderr";

struct Args {
    screenshot: Option<String>,
    width: f32,
    height: f32,
    scale: f32,
    full_page: bool,
    stats: bool,
    timeout: Option<f64>,
    no_images: bool,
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
    Ok(a)
}

fn main() -> ExitCode {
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
    run(&args)
}

fn run(args: &Args) -> ExitCode {
    let started = Instant::now();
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

    let loader = PageLoader::new();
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
    let styles = style(&page, viewport);
    let style_call = t.elapsed();

    let mut fonts = FontContext::new();
    let cap = match capture(
        &page,
        &styles,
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
                net_cache_bytes: loader.client().memory_usage(),
                process,
                total: started.elapsed(),
            })
        );
    }
    ExitCode::SUCCESS
}
