//! A host that can be exchanged while its document lives: an empty document that
//! script of the page around it has filled gets a session, see
//! [`Frames::adopt`](super::Frames::adopt).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use lean_dom::{Document, NodeId};
use lean_js::{
    AnimationClock, AnimationComposite, AnimationInfo, AnimationKeyframe, AnimationNumber, AnimationRequest, AnimationTiming, BlobData, BroadcastGroup, CanvasCommand, CanvasFont, CanvasId, CanvasTextMetrics, GlAnswer, GlAttributes, GlData, ChosenFile, ClipArea, CodeCache, CodeCacheKey, ContentCheck, FontOrder, FoundFont, CssValue, Databases, DialogKind, DomView, ElementLayout, FetchOptions, FetchRequest, FieldEdit, FrameId, FrameInit, HostArg, ImageRequest, ImageState, InputFile, JsError, JsHost, JsValue, LinkSheet, LogLevel, MediaId, MediaRequest, MediaSessionInfo, MediaSupport, NavigationRequest, Permission, PermissionAsk, ResponseInfo, ScrollBehavior, ScrollBox, ScrollIntoView, ServiceNote, SocketMessage, SocketRequest, SourceAnswer, SourceOrder, TopLayerKind, TrustedTypes, UserState, Waker, WindowMessage, WorkerRequest, WriteOutcome
};

/// Passes everything on to the host that it has at the moment.
pub(crate) struct Relay(pub Rc<RefCell<Box<dyn JsHost>>>);

#[rustfmt::skip]
impl JsHost for Relay {
    fn fetch(&mut self, request: FetchRequest) -> Result<(), String> {
        self.0.borrow_mut().fetch(request)
    }

    fn fetch_with(&mut self, request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        self.0.borrow_mut().fetch_with(request, options)
    }

    fn fetch_sync(&mut self, request: FetchRequest, options: FetchOptions, timeout: std::time::Duration) -> Result<lean_js::FetchResponse, &'static str> {
        self.0.borrow_mut().fetch_sync(request, options, timeout)
    }

    fn abort_fetch(&mut self, id: u32) {
        self.0.borrow_mut().abort_fetch(id)
    }

    fn response_info(&mut self, id: u32) -> Option<ResponseInfo> {
        self.0.borrow_mut().response_info(id)
    }

    fn knows_worker_origins(&mut self) -> bool {
        self.0.borrow_mut().knows_worker_origins()
    }

    fn open_socket(&mut self, request: SocketRequest) -> Result<(), String> {
        self.0.borrow_mut().open_socket(request)
    }

    fn send_socket(&mut self, id: u32, message: SocketMessage) {
        self.0.borrow_mut().send_socket(id, message)
    }

    fn close_socket(&mut self, id: u32, code: Option<u16>, reason: &str) {
        self.0.borrow_mut().close_socket(id, code, reason)
    }

    fn drop_socket(&mut self, id: u32) {
        self.0.borrow_mut().drop_socket(id)
    }

    fn has_content_policy(&mut self) -> bool {
        self.0.borrow_mut().has_content_policy()
    }

    fn meta_changed(&mut self, document: &Document) {
        self.0.borrow_mut().meta_changed(document)
    }

    fn allows(&mut self, check: &ContentCheck) -> bool {
        self.0.borrow_mut().allows(check)
    }

    fn trusted_types(&mut self) -> TrustedTypes {
        self.0.borrow_mut().trusted_types()
    }

    fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool {
        self.0.borrow_mut().allows_trusted_policy(name, again)
    }

    fn trusted_types_violated(&mut self, sink: &str, text: &str) {
        self.0.borrow_mut().trusted_types_violated(sink, text)
    }

    fn worker_trusted_types(&mut self, worker: u32, url: &str) -> Option<TrustedTypes> {
        self.0.borrow_mut().worker_trusted_types(worker, url)
    }

    fn worker_types_violated(&mut self, worker: u32, sink: &str, text: &str) {
        self.0.borrow_mut().worker_types_violated(worker, sink, text)
    }

    fn worker_allows_policy(&mut self, worker: u32, name: &str, again: bool) -> bool {
        self.0.borrow_mut().worker_allows_policy(worker, name, again)
    }

    fn element_nonce(&mut self, node: NodeId, nonce: &str) {
        self.0.borrow_mut().element_nonce(node, nonce)
    }

    fn document_cookie(&mut self, url: &str) -> Option<String> {
        self.0.borrow_mut().document_cookie(url)
    }

    fn set_document_cookie(&mut self, url: &str, cookie: &str) {
        self.0.borrow_mut().set_document_cookie(url, cookie)
    }

    fn mutes_errors(&mut self, url: &str) -> bool {
        self.0.borrow_mut().mutes_errors(url)
    }

    fn styles_shadow_trees(&mut self) -> bool {
        self.0.borrow_mut().styles_shadow_trees()
    }

    fn module_integrity(&mut self, url: &str, integrity: &str) {
        self.0.borrow_mut().module_integrity(url, integrity)
    }

    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        self.0.borrow_mut().worker_script(request)
    }

    fn waker(&mut self) -> Option<Waker> {
        self.0.borrow_mut().waker()
    }

    fn broadcast_group(&mut self) -> Option<BroadcastGroup> {
        self.0.borrow_mut().broadcast_group()
    }

    fn keeps_code_cache(&mut self) -> bool {
        self.0.borrow_mut().keeps_code_cache()
    }

    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        self.0.borrow_mut().code_cache(key)
    }

    fn store_code_cache(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        self.0.borrow_mut().store_code_cache(key, bytes)
    }

    fn told(&mut self, view: &DomView, name: &str, values: &[HostArg]) -> JsValue {
        self.0.borrow_mut().told(view, name, values)
    }

    fn offers_services(&mut self) -> bool {
        self.0.borrow_mut().offers_services()
    }

    fn service(&mut self, note: ServiceNote) -> Result<String, String> {
        self.0.borrow_mut().service(note)
    }

    fn service_transfer(&mut self, note: ServiceNote, transfer: lean_js::ServiceTransfer<'_>) -> Result<String, String> {
        self.0.borrow_mut().service_transfer(note, transfer)
    }

    fn chosen_files(&mut self, view: &DomView, input: NodeId) -> Option<Vec<ChosenFile>> {
        self.0.borrow_mut().chosen_files(view, input)
    }

    fn read_file(&mut self, id: u64, start: u64, into: &mut [u8]) -> bool {
        self.0.borrow_mut().read_file(id, start, into)
    }

    fn files_set(&mut self, view: &DomView, input: NodeId, files: Vec<InputFile>) {
        self.0.borrow_mut().files_set(view, input, files)
    }

    fn post_files(&mut self, files: Vec<InputFile>) -> bool {
        self.0.borrow_mut().post_files(files)
    }

    fn log(&mut self, level: LogLevel, message: &str) {
        self.0.borrow_mut().log(level, message)
    }

    fn uncaught(&mut self, error: &JsError) {
        self.0.borrow_mut().uncaught(error)
    }

    fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.0.borrow_mut().layout_rect(view, node)
    }

    fn flat_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.0.borrow_mut().flat_rect(view, node)
    }

    fn is_skipped(&mut self, view: &DomView, node: NodeId) -> bool {
        self.0.borrow_mut().is_skipped(view, node)
    }

    fn range_rects(&mut self, view: &DomView, range: &lean_dom::StaticRange) -> Option<Vec<[f64; 4]>> {
        self.0.borrow_mut().range_rects(view, range)
    }

    fn observes_layout(&mut self) -> bool {
        self.0.borrow_mut().observes_layout()
    }

    fn element_layout(&mut self, view: &DomView, node: NodeId) -> Option<ElementLayout> {
        self.0.borrow_mut().element_layout(view, node)
    }

    fn highlights(&mut self, any: bool) {
        self.0.borrow_mut().highlights(any);
    }

    fn zoom(&mut self, view: &DomView, node: NodeId) -> f64 {
        self.0.borrow_mut().zoom(view, node)
    }

    fn clipping_ancestor(&mut self, view: &DomView, node: NodeId) -> Option<NodeId> {
        self.0.borrow_mut().clipping_ancestor(view, node)
    }

    fn elements_at(&mut self, view: &DomView, x: f64, y: f64) -> Option<Vec<NodeId>> {
        self.0.borrow_mut().elements_at(view, x, y)
    }

    fn element_at(&mut self, view: &DomView, x: f64, y: f64) -> Option<Vec<NodeId>> {
        self.0.borrow_mut().element_at(view, x, y)
    }

    fn clip_area(&mut self, view: &DomView, node: NodeId) -> Option<ClipArea> {
        self.0.borrow_mut().clip_area(view, node)
    }

    fn scroll_box(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.0.borrow_mut().scroll_box(view, node)
    }

    fn scroll_frame(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        self.0.borrow_mut().scroll_frame(view, node)
    }

    fn scroll_to(&mut self, view: &DomView, node: Option<NodeId>, to: [f64; 2], behavior: ScrollBehavior) {
        self.0.borrow_mut().scroll_to(view, node, to, behavior)
    }

    fn scroll_into_view(&mut self, view: &DomView, node: NodeId, how: ScrollIntoView) {
        self.0.borrow_mut().scroll_into_view(view, node, how)
    }

    fn link_sheet(&mut self, view: &DomView, link: NodeId, known: u32) -> LinkSheet {
        self.0.borrow_mut().link_sheet(view, link, known)
    }

    fn set_link_sheet(&mut self, view: &DomView, link: NodeId, text: String) -> u32 {
        self.0.borrow_mut().set_link_sheet(view, link, text)
    }

    fn script_font(&mut self, view: &DomView, number: u32, order: FontOrder) -> Option<bool> {
        self.0.borrow_mut().script_font(view, number, order)
    }

    fn sheet_fonts(&mut self, view: &DomView, load: Option<usize>) -> Vec<lean_js::SheetFont> {
        self.0.borrow_mut().sheet_fonts(view, load)
    }
    fn fonts_for(&mut self, view: &DomView, font: &CanvasFont, text: &str, load: Option<u32>) -> Option<Vec<FoundFont>> {
        self.0.borrow_mut().fonts_for(view, font, text, load)
    }

    fn view_transition(&mut self, view: &DomView, phase: &str, elapsed: f64) -> Option<bool> {
        self.0.borrow_mut().view_transition(view, phase, elapsed)
    }

    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        self.0.borrow_mut().computed_style(view, node, property)
    }

    fn user_state(&mut self, node: NodeId) -> UserState {
        self.0.borrow_mut().user_state(node)
    }

    fn allows_fullscreen(&mut self) -> bool {
        self.0.borrow_mut().allows_fullscreen()
    }

    fn request_fullscreen(&mut self, view: &DomView, element: Option<NodeId>) -> bool {
        self.0.borrow_mut().request_fullscreen(view, element)
    }

    fn show_picker(&mut self, view: &DomView, element: NodeId) {
        self.0.borrow_mut().show_picker(view, element)
    }

    fn css_value(&mut self, property: &str, value: &str) -> CssValue {
        self.0.borrow_mut().css_value(property, value)
    }

    fn register_property(&mut self, name: &str, syntax: &str, inherits: bool, initial: Option<&str>) -> bool {
        self.0.borrow_mut().register_property(name, syntax, inherits, initial)
    }

    fn animates(&mut self) -> bool {
        self.0.borrow_mut().animates()
    }

    fn scroll_timeline(&mut self, dom: &DomView, node: NodeId, text: &str, id: AnimationNumber, start: f64) -> Option<f64> {
        self.0.borrow_mut().scroll_timeline(dom, node, text, id, start)
    }

    fn view_source(&mut self, dom: &DomView, node: NodeId) -> Option<NodeId> {
        self.0.borrow_mut().view_source(dom, node)
    }

    fn animate(&mut self, view: &DomView, request: AnimationRequest) -> Option<AnimationNumber> {
        self.0.borrow_mut().animate(view, request)
    }

    fn set_animation_clock(&mut self, view: &DomView, id: AnimationNumber, clock: AnimationClock) {
        self.0.borrow_mut().set_animation_clock(view, id, clock)
    }

    fn set_animation_timing(&mut self, view: &DomView, id: AnimationNumber, timing: AnimationTiming) {
        self.0.borrow_mut().set_animation_timing(view, id, timing)
    }

    fn set_animation_keyframes(&mut self, view: &DomView, id: AnimationNumber, keyframes: Vec<AnimationKeyframe>, composite: AnimationComposite) {
        self.0.borrow_mut().set_animation_keyframes(view, id, keyframes, composite)
    }

    fn animation_keyframes(&mut self, view: &DomView, id: AnimationNumber) -> Vec<AnimationKeyframe> {
        self.0.borrow_mut().animation_keyframes(view, id)
    }

    fn animation(&mut self, view: &DomView, id: AnimationNumber) -> Option<AnimationInfo> {
        self.0.borrow_mut().animation(view, id)
    }

    fn animations(&mut self, view: &DomView, node: Option<NodeId>, below: bool) -> Vec<AnimationNumber> {
        self.0.borrow_mut().animations(view, node, below)
    }

    fn animation_styles(&mut self, view: &DomView, id: AnimationNumber) -> Option<Vec<(String, String)>> {
        self.0.borrow_mut().animation_styles(view, id)
    }

    fn persist_animation(&mut self, view: &DomView, id: AnimationNumber) {
        self.0.borrow_mut().persist_animation(view, id)
    }

    fn drop_animation(&mut self, id: AnimationNumber) {
        self.0.borrow_mut().drop_animation(id)
    }

    fn document_write(&mut self, document: &mut Document, markup: &str) -> WriteOutcome {
        self.0.borrow_mut().document_write(document, markup)
    }

    fn match_media(&mut self, query: &str) -> bool {
        self.0.borrow_mut().match_media(query)
    }

    fn image_size(&mut self, node: NodeId) -> Option<(u32, u32)> {
        self.0.borrow_mut().image_size(node)
    }

    fn nodes_freed(&mut self, nodes: &[NodeId]) {
        self.0.borrow_mut().nodes_freed(nodes);
    }

    fn load_image(&mut self, view: &DomView, request: ImageRequest) -> bool {
        self.0.borrow_mut().load_image(view, request)
    }

    fn image_state(&mut self, view: &DomView, node: NodeId) -> Option<ImageState> {
        self.0.borrow_mut().image_state(view, node)
    }

    fn image_source(&mut self, node: NodeId) -> Option<String> {
        self.0.borrow_mut().image_source(node)
    }

    fn frame_source_set(&mut self, view: &DomView, element: NodeId) {
        self.0.borrow_mut().frame_source_set(view, element)
    }

    fn referrer(&mut self) -> Option<String> {
        self.0.borrow_mut().referrer()
    }

    fn can_play_type(&mut self, mime: &str) -> MediaSupport {
        self.0.borrow_mut().can_play_type(mime)
    }

    fn media_may_play(&mut self, view: &DomView, element: NodeId, silent: bool, gesture: bool) -> bool {
        self.0.borrow_mut().media_may_play(view, element, silent, gesture)
    }

    fn media_open(&mut self, view: &DomView, request: MediaRequest) -> bool {
        self.0.borrow_mut().media_open(view, request)
    }

    fn media_source_supports(&mut self, mime: &str) -> bool {
        self.0.borrow_mut().media_source_supports(mime)
    }

    fn media_source(&mut self, id: MediaId, order: SourceOrder) -> SourceAnswer {
        self.0.borrow_mut().media_source(id, order)
    }

    fn media_play(&mut self, id: MediaId) {
        self.0.borrow_mut().media_play(id)
    }

    fn media_pause(&mut self, id: MediaId) {
        self.0.borrow_mut().media_pause(id)
    }

    fn media_seek(&mut self, id: MediaId, seconds: f64) {
        self.0.borrow_mut().media_seek(id, seconds)
    }

    fn media_rate(&mut self, id: MediaId, rate: f64, keeps_pitch: bool) {
        self.0.borrow_mut().media_rate(id, rate, keeps_pitch)
    }

    fn media_volume(&mut self, id: MediaId, volume: f64) {
        self.0.borrow_mut().media_volume(id, volume)
    }

    fn media_close(&mut self, id: MediaId) {
        self.0.borrow_mut().media_close(id)
    }

    fn audio_host(&mut self) -> Option<std::sync::Arc<dyn lean_js::AudioHost>> {
        self.0.borrow_mut().audio_host()
    }

    fn track_host(&mut self) -> Option<std::sync::Arc<dyn lean_js::TrackHost>> {
        self.0.borrow_mut().track_host()
    }

    fn call_host(&mut self) -> Option<std::sync::Arc<dyn lean_js::CallHost>> {
        self.0.borrow_mut().call_host()
    }

    fn media_tap(&mut self, id: MediaId) -> Option<std::sync::Arc<dyn lean_js::AudioTap>> {
        self.0.borrow_mut().media_tap(id)
    }

    fn media_session(&mut self, info: &MediaSessionInfo) {
        self.0.borrow_mut().media_session(info)
    }

    fn idle_time(&mut self) -> f64 {
        self.0.borrow_mut().idle_time()
    }

    fn reports_performance(&mut self) -> bool {
        self.0.borrow_mut().reports_performance()
    }

    fn image_is_readable(&mut self, node: NodeId) -> bool {
        self.0.borrow_mut().image_is_readable(node)
    }

    fn draws_canvas(&mut self) -> bool {
        self.0.borrow_mut().draws_canvas()
    }

    fn canvas_open(&mut self, id: CanvasId, node: Option<NodeId>, width: u32, height: u32) -> bool {
        self.0.borrow_mut().canvas_open(id, node, width, height)
    }

    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>) {
        self.0.borrow_mut().canvas_draw(id, commands)
    }

    fn canvas_close(&mut self, id: CanvasId) {
        self.0.borrow_mut().canvas_close(id)
    }

    fn canvas_read(&mut self, id: CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        self.0.borrow_mut().canvas_read(id, area)
    }

    fn canvas_write(&mut self, id: CanvasId, area: [u32; 4], pixels: &[u8]) {
        self.0.borrow_mut().canvas_write(id, area, pixels)
    }

    fn canvas_encode(&mut self, id: CanvasId, kind: &str, quality: Option<f64>) -> Option<(String, Vec<u8>)> {
        self.0.borrow_mut().canvas_encode(id, kind, quality)
    }

    fn canvas_decode(&mut self, id: CanvasId, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        self.0.borrow_mut().canvas_decode(id, file, max_pixels)
    }

    fn worker_canvases(&mut self) -> Option<lean_js::WorkerCanvases> {
        self.0.borrow_mut().worker_canvases()
    }

    fn draws_webgl(&mut self) -> bool {
        self.0.borrow_mut().draws_webgl()
    }

    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, attributes: GlAttributes) -> Option<[u32; 2]> {
        self.0.borrow_mut().webgl_open(id, width, height, attributes)
    }

    fn webgl(&mut self, id: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        self.0.borrow_mut().webgl(id, call, numbers, data)
    }

    fn webgl_show(&mut self, id: CanvasId) -> bool {
        self.0.borrow_mut().webgl_show(id)
    }

    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        self.0.borrow_mut().measure_text(text, font)
    }

    fn focus_changed(&mut self, view: &DomView, element: Option<NodeId>) {
        self.0.borrow_mut().focus_changed(view, element)
    }

    fn top_layer_changed(&mut self, view: &DomView, top: &[(NodeId, TopLayerKind)]) {
        self.0.borrow_mut().top_layer_changed(view, top)
    }

    fn databases(&mut self) -> Option<Arc<Databases>> {
        self.0.borrow_mut().databases()
    }

    fn open_frame(&mut self, view: &DomView, element: NodeId) -> Option<FrameInit> {
        self.0.borrow_mut().open_frame(view, element)
    }

    fn document_opened(&mut self) {
        self.0.borrow_mut().document_opened()
    }

    fn empty_frame_inserted(&mut self, view: &DomView, element: NodeId) -> bool {
        self.0.borrow_mut().empty_frame_inserted(view, element)
    }

    fn navigate(&mut self, request: &NavigationRequest) -> bool {
        self.0.borrow_mut().navigate(request)
    }

    fn post_to_remote(&mut self, frame: FrameId, message: WindowMessage) {
        self.0.borrow_mut().post_to_remote(frame, message)
    }

    fn navigate_remote(&mut self, frame: FrameId, request: &NavigationRequest) -> bool {
        self.0.borrow_mut().navigate_remote(frame, request)
    }

    fn history_go(&mut self, delta: i32) -> bool {
        self.0.borrow_mut().history_go(delta)
    }

    fn push_history(&mut self, url: &str, replace: bool, state: &[u8]) {
        self.0.borrow_mut().push_history(url, replace, state)
    }

    fn push_fragment(&mut self, url: &str, replace: bool, state: &[u8]) {
        self.0.borrow_mut().push_fragment(url, replace, state)
    }

    fn fragment_directive(&mut self, directive: &str) {
        self.0.borrow_mut().fragment_directive(directive)
    }

    fn history_length(&mut self) -> Option<u32> {
        self.0.borrow_mut().history_length()
    }

    fn notifications(&mut self) -> Permission {
        self.0.borrow_mut().notifications()
    }

    fn ask_permission(&mut self, number: u32, ask: PermissionAsk) -> bool {
        self.0.borrow_mut().ask_permission(number, ask)
    }

    fn desktop_visible(&mut self) -> bool {
        self.0.borrow_mut().desktop_visible()
    }

    fn protocol_handler(&mut self, scheme: &str, template: &str, remove: bool) {
        self.0.borrow_mut().protocol_handler(scheme, template, remove);
    }

    fn dialog(&mut self, kind: DialogKind, message: &str, default: &str) -> Option<Option<String>> {
        self.0.borrow_mut().dialog(kind, message, default)
    }

    fn window_contact(&mut self, action: &str, key: &str, target: &str, data: &str) -> Option<String> {
        self.0.borrow_mut().window_contact(action, key, target, data)
    }

    fn open_window(&mut self, url: &str, name: &str, features: &str) -> bool {
        self.0.borrow_mut().open_window(url, name, features)
    }

    fn open_made(&mut self, url: &str, name: &str, features: &str, blob: &BlobData) -> bool {
        self.0.borrow_mut().open_made(url, name, features, blob)
    }

    fn submit_form(&mut self, view: &DomView, form: NodeId, submitter: Option<NodeId>) -> bool {
        self.0.borrow_mut().submit_form(view, form, submitter)
    }

    fn field_edited(&mut self, field: NodeId, edit: FieldEdit) -> bool {
        self.0.borrow_mut().field_edited(field, edit)
    }

    fn now(&mut self) -> f64 {
        self.0.borrow_mut().now()
    }

    fn unix_time_origin(&mut self) -> Option<f64> {
        self.0.borrow_mut().unix_time_origin()
    }
}

#[cfg(test)]
mod tests {
    /// A question that is not passed on would get the answer of nobody.
    #[test]
    fn everything_is_passed_on() {
        let asked = |text: &str, from: &str| -> Vec<String> {
            let text = &text[text.find(from).unwrap()..];
            let text = &text[..text.find("\n}\n").unwrap()];
            let name = |l: &str| l.strip_prefix("    fn ").map(|l| l.split(['(', '<']).next().unwrap().to_owned());
            text.lines().filter_map(name).collect()
        };
        let known = asked(include_str!("../../../lean_js/src/host.rs"), "pub trait JsHost");
        assert!(known.len() > 80);
        assert_eq!(asked(include_str!("relay.rs"), "impl JsHost for Relay"), known);
    }
}
