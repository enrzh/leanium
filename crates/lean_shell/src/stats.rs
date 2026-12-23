//! The `--stats` report.

use std::time::Duration;

use lean_net::{Client, ProfileMode};
use lean_style::StyleMap;

use crate::json::JsonObject;
use crate::page::LoadedPage;
use crate::pipeline::Capture;

/// Process-level memory figures.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessMemory {
    /// Peak resident set size, if the OS reports it.
    pub peak_rss_bytes: Option<u64>,
    /// Resident set size when the report was made.
    pub rss_bytes: Option<u64>,
    /// Whether freed heap pages were handed back to the OS first.
    pub released_to_os: bool,
}

/// What the report is made from.
pub struct StatsInput<'a> {
    /// The loaded page.
    pub page: &'a LoadedPage,
    /// Its styles.
    pub styles: &'a StyleMap,
    /// The rendering.
    pub capture: &'a Capture,
    /// Time spent in the `style` call (near zero when the load's styles were reused).
    pub style_call: Duration,
    /// The network client that loaded the page.
    pub client: &'a Client,
    /// Process memory.
    pub process: ProcessMemory,
    /// Wall time of the whole run.
    pub total: Duration,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// One JSON object with per-stage times (ms), counts and memory (bytes).
pub fn stats_json(s: &StatsInput) -> String {
    let p = s.page;
    let c = s.capture;
    let t = &p.timings;
    let mem = &c.memory;
    let style_mem = s.styles.memory_usage();
    let times = JsonObject::new()
        .float("fetch_document", ms(t.fetch_document))
        .float("parse", ms(t.parse))
        .float("fetch_css", ms(t.fetch_css))
        .float("scripts", ms(t.scripts))
        .float("style", ms(t.style + s.style_call))
        .float("fetch_images", ms(t.fetch_images))
        .float("layout", ms(c.timings.layout))
        .float("paint", ms(c.timings.paint))
        .float("encode", ms(c.timings.encode))
        .float("total", ms(s.total))
        .float("to_load", ms(t.to_load))
        .float("to_first_paint_ready", ms(t.to_first_paint_ready));
    let counts = JsonObject::new()
        .uint("nodes", p.document.node_count() as u64)
        .uint("elements", style_mem.elements as u64)
        .uint("stylesheets", p.counts.stylesheets as u64)
        .uint("rules", p.counts.rules as u64)
        .uint("images", p.counts.images as u64)
        .uint("distinct_styles", style_mem.distinct_styles as u64)
        .uint(
            "sub_resources_requested",
            p.counts.resources_requested as u64,
        )
        .uint("shadow_roots", p.scoped.count().0 as u64)
        .uint("scopes", p.scoped.count().1 as u64)
        .uint("css_late_fetches", p.counts.css_late_fetches as u64)
        .uint("resource_errors", p.errors.len() as u64)
        .uint("security_warnings", p.security.warnings().len() as u64);
    let memory = JsonObject::new()
        .object(
            "dom",
            JsonObject::new()
                .uint("nodes", mem.dom.nodes as u64)
                .uint("elements", mem.dom.elements as u64)
                .uint("attributes", mem.dom.attributes as u64)
                .uint("text", mem.dom.text as u64)
                .uint("interner", mem.dom.interner as u64)
                .uint("rare", mem.dom.rare as u64)
                .uint("total", mem.dom.total() as u64),
        )
        .object(
            "style",
            JsonObject::new()
                .uint("index", style_mem.index_bytes as u64)
                .uint("styles", style_mem.style_bytes as u64)
                .uint("groups", style_mem.group_bytes as u64)
                .uint("custom", style_mem.custom_bytes as u64)
                .uint("other", style_mem.other_bytes as u64)
                .uint("total", style_mem.total() as u64),
        )
        .object(
            "images",
            JsonObject::new()
                .uint("encoded", mem.images.encoded_bytes as u64)
                .uint("decoded", mem.images.decoded_bytes as u64)
                .uint("raw", mem.images.raw_bytes as u64),
        )
        .object(
            "fonts",
            JsonObject::new()
                .uint("mapped_files", mem.fonts.mapped_font_bytes as u64)
                .uint("registered", mem.fonts.registered_font_bytes as u64)
                .uint("glyph_cache", mem.fonts.glyph_cache_bytes as u64)
                .uint("lookup", mem.fonts.lookup_bytes as u64),
        )
        .uint("sheets", (p.sheets.memory_usage() + p.scoped.total_memory()) as u64)
        .uint("display_list", mem.display_list as u64)
        .uint("net_cache", s.client.memory_usage() as u64)
        .opt_uint("rss", s.process.rss_bytes)
        .opt_uint("peak_rss", s.process.peak_rss_bytes)
        .boolean("released_to_os", s.process.released_to_os);
    // Counted since the client was made, which for the command line is one page.
    let (net, disk) = (s.client.stats(), s.client.profile().stats());
    let (code_bytes, code_files) = crate::codestore::usage(s.client.profile());
    let network = JsonObject::new()
        .uint("requests", net.requests)
        .uint("cache_hits", net.cache_hits)
        .uint("revalidated", net.cache_revalidated)
        .uint("wire_bytes", net.wire_bytes)
        .string(
            "profile",
            match s.client.profile().mode() {
                ProfileMode::ReadWrite => "read-write",
                ProfileMode::ReadOnly => "read-only",
                ProfileMode::Ephemeral => "ephemeral",
            },
        )
        .uint("disk_hits", disk.disk_hits)
        .uint("disk_stores", disk.disk_stores)
        .uint("code_cache_files", code_files as u64)
        .uint("code_cache_bytes", code_bytes);
    let report = p.document.parse_report();
    let stopped = report.stopped.map(|limit| format!("{limit:?}"));
    let parse = JsonObject::new()
        .string("stopped_by", stopped.as_deref().unwrap_or(""))
        .boolean("attributes_dropped", report.attributes_dropped)
        .uint("work", report.work);
    let mut out = JsonObject::new()
        .string("url", p.url.as_str())
        .uint("http_status", u64::from(p.status))
        .uint("bytes_downloaded", p.counts.bytes_downloaded)
        .uint("png_bytes", c.png.len() as u64)
        .uint("width", u64::from(c.width))
        .uint("height", u64::from(c.height))
        .float("content_height", f64::from(c.content_height))
        .object("time_ms", times)
        .object("parse", parse)
        .object("counts", counts)
        .object("network", network)
        .object("memory_bytes", memory);
    if let Some(js) = &p.scripts {
        let s = &js.settle;
        let settle = JsonObject::new()
            .float("script_ms", ms(s.script))
            .float("restyle_ms", ms(s.cost.restyle))
            .float("layout_ms", ms(s.cost.layout))
            .float("containers_ms", ms(s.cost.containers))
            .uint("layouts", s.layouts as u64)
            .float("fetch_wait_ms", ms(s.fetch_wait))
            .float("timer_wait_ms", ms(s.timer_wait))
            .float("frame_wait_ms", ms(s.frame_wait));
        let mut requests = JsonObject::new();
        for (i, r) in s.requests.iter().enumerate() {
            let one = JsonObject::new()
                .string("url", &r.url)
                .string("what", r.what)
                .float("sent_ms", ms(r.sent))
                .float("answered_ms", r.answered.map_or(f64::NAN, ms))
                .boolean("awaited", r.awaited);
            requests = requests.object(&i.to_string(), one);
        }
        let settle = settle.object("requests", requests);
        let mut errors = JsonObject::new();
        for (message, count) in js.errors.iter().take(20) {
            errors = errors.uint(message, *count as u64);
        }
        out = out.object(
            "scripts",
            JsonObject::new()
                .uint("fetched", js.fetched as u64)
                .uint("executed", js.executed as u64)
                .uint("requests", js.requests as u64)
                .float("script_ms", ms(js.script_time))
                .float("execute_ms", ms(js.script_time.saturating_sub(js.layout_time)))
                .float("fetch_wait_ms", ms(js.fetch_wait))
                .float("timer_wait_ms", ms(js.timer_wait))
                .float("frame_wait_ms", ms(js.frame_wait))
                .float("settle_ms", ms(js.settle_time))
                .float("skipped_ms", ms(js.skipped))
                .uint("frames", u64::from(js.frames))
                .uint("exceptions", js.exceptions as u64)
                .uint("heap_used", js.heap_used as u64)
                .uint("heap_total", js.heap_total as u64)
                .uint("mutations", js.mutations as u64)
                .uint("layouts_for_script", js.layouts as u64)
                .float("layout_for_script_ms", ms(js.layout_time))
                .float("restyle_for_script_ms", ms(js.layout_cost.restyle))
                .float("containers_for_script_ms", ms(js.layout_cost.containers))
                .object("rebuilt", js.rebuilt.iter().fold(JsonObject::new(), |o, (why, n)| o.uint(why, *n as u64)))
                .object(
                    "scopes",
                    JsonObject::new()
                        .uint("collects", js.scopes.collects as u64)
                        .uint("updates", js.scopes.updates as u64)
                        .uint("changed", js.scopes.changed as u64),
                )
                .object("settle", settle)
                .uint("restyles", js.restyles as u64)
                .boolean("timed_out", js.timed_out)
                .boolean("out_of_memory", js.out_of_memory)
                .uint("workers", js.workers as u64)
                .uint("workers_stopped", js.workers_stopped as u64)
                .uint("code_cache_hits", js.code_cache_hits as u64)
                .uint("code_cache_stored", js.code_cache_stored as u64)
                .object("errors", errors),
        );
    }
    if !c.notes.is_empty() {
        out = out.string("notes", &c.notes.join("; "));
    }
    out.finish()
}
