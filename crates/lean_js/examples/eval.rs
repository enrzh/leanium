//! Runs scripts against a page: `eval [--html <markup>] <expression>...`.
//! Prints each result, uncaught errors and the console.

#[macro_use]
#[path = "../tests/common/free.rs"]
mod free;

use lean_js::{FetchRequest, JsConfig, JsError, JsHost, JsRuntime, LogLevel};

struct Host(std::time::Instant);

impl JsHost for Host {
    no_trusted_types!();
    fn fetch(&mut self, _: FetchRequest) -> Result<(), String> {
        Err("no network here".to_owned())
    }
    fn log(&mut self, level: LogLevel, message: &str) {
        eprintln!("[{level:?}] {message}");
    }
    fn uncaught(&mut self, error: &JsError) {
        eprintln!("[uncaught] {error}");
    }
    fn now(&mut self) -> f64 {
        self.0.elapsed().as_secs_f64() * 1000.0
    }
}

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let mut html = "<!DOCTYPE html><title>t</title><body>".to_owned();
    if args.peek().is_some_and(|a| a == "--html") {
        args.next();
        html = args.next().unwrap_or_default();
    }
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let host = Box::new(Host(std::time::Instant::now()));
    let mut js = match JsRuntime::new(JsConfig::default(), host, doc, "https://example.com/a/b") {
        Ok(js) => js,
        Err(e) => return eprintln!("{e}"),
    };
    for source in args {
        match js.eval(&source, "eval.js") {
            Ok(value) => println!("{value}"),
            Err(error) => println!("! {error}"),
        }
        js.run_until_idle(std::time::Duration::from_secs(1));
    }
}
