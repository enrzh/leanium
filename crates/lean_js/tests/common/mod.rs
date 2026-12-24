//! Shared helpers: a host with virtual time that records what it is told.
#![allow(dead_code)]

#[macro_use]
mod free;

use std::cell::RefCell;
use std::rc::Rc;

use lean_js::{
    CanvasCommand, CanvasId, ContentCheck, FetchRequest, JsConfig, JsError, JsHost, JsRuntime, LogLevel, SocketRequest,
    WorkerRequest,
};

#[derive(Default)]
pub struct Record {
    pub now: f64,
    pub log: Vec<(LogLevel, String)>,
    pub errors: Vec<JsError>,
    pub fetches: Vec<FetchRequest>,
    pub online: bool,
    /// Whether new documents have a content policy: one without any sense.
    pub policy: bool,
    pub unix_origin: Option<f64>,
    /// Whether there may be workers, and what they asked for.
    pub workers: bool,
    pub scripts: Vec<WorkerRequest>,
    /// WebSockets that were asked for; `None` if there are none to be had.
    pub sockets: Option<Vec<u32>>,
    /// Whether new documents have canvases, and those that are open.
    pub draws: bool,
    pub canvases: Vec<CanvasId>,
}

#[derive(Clone, Default)]
pub struct TestHost(pub Rc<RefCell<Record>>);

impl JsHost for TestHost {
    no_trusted_types!();
    fn draws_canvas(&mut self) -> bool {
        self.0.borrow().draws
    }
    fn reports_performance(&mut self) -> bool {
        self.0.borrow().draws
    }
    fn canvas_open(&mut self, id: CanvasId, _: Option<lean_dom::NodeId>, _: u32, _: u32) -> bool {
        self.0.borrow_mut().canvases.push(id);
        true
    }
    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>) {
        assert!(!commands.is_empty() && self.0.borrow().canvases.contains(&id));
    }
    fn canvas_close(&mut self, id: CanvasId) {
        let open = &mut self.0.borrow_mut().canvases;
        let at = open.iter().position(|&c| c == id);
        open.swap_remove(at.expect("an open canvas"));
    }
    fn canvas_read(&mut self, _: CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        Some(vec![1; (area[2] * area[3] * 4) as usize])
    }
    fn log(&mut self, level: LogLevel, message: &str) {
        self.0.borrow_mut().log.push((level, message.to_owned()));
    }
    fn uncaught(&mut self, error: &JsError) {
        self.0.borrow_mut().errors.push(error.clone());
    }
    fn now(&mut self) -> f64 {
        self.0.borrow().now
    }
    fn unix_time_origin(&mut self) -> Option<f64> {
        self.0.borrow().unix_origin
    }
    fn has_content_policy(&mut self) -> bool {
        self.0.borrow().policy
    }
    fn allows(&mut self, check: &ContentCheck) -> bool {
        check.text.len() % 2 == 0
    }
    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        let mut r = self.0.borrow_mut();
        if !r.workers {
            return Err("workers are not supported".to_owned());
        }
        r.scripts.push(request.clone());
        Ok(())
    }
    fn open_socket(&mut self, request: SocketRequest) -> Result<(), String> {
        let mut r = self.0.borrow_mut();
        let sockets = r.sockets.as_mut().ok_or("offline")?;
        sockets.push(request.id);
        Ok(())
    }
    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        let mut r = self.0.borrow_mut();
        if !r.online {
            return Err("offline".to_owned());
        }
        r.fetches.push(request);
        Ok(())
    }
}

pub fn page_with(config: JsConfig, html: &str) -> (JsRuntime, TestHost) {
    let host = TestHost::default();
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let js = JsRuntime::new(
        config,
        Box::new(host.clone()),
        doc,
        "https://example.com:8080/a/b?q=1#top",
    )
    .unwrap();
    (js, host)
}

pub fn page(html: &str) -> (JsRuntime, TestHost) {
    page_with(JsConfig::default(), html)
}

/// Evaluates and formats the result; errors become their message.
pub fn run(js: &mut JsRuntime, source: &str) -> String {
    match js.eval(source, "test.js") {
        Ok(v) => v.to_string(),
        Err(e) => format!("!{}", e.message),
    }
}

/// Checks a list of `(expression, expected result)`.
pub fn check(js: &mut JsRuntime, cases: &[(&str, &str)]) {
    for (source, want) in cases {
        assert_eq!(run(js, source), *want, "{source}");
    }
}
