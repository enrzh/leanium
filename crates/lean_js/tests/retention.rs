//! Memory of a live page after a response or a collection.
mod common;

use common::{page, run};
use lean_js::{FetchResponse, MemoryPressure};
use std::time::Duration;

#[test]
fn cached_responses_survive_without_the_original_body() {
    let (mut js, host) = page("<body></body>");
    host.0.borrow_mut().online = true;
    run(
        &mut js,
        "
        var x = new XMLHttpRequest(), y = new XMLHttpRequest();
        x.open('GET', '/data'); x.responseType = 'arraybuffer'; x.send();
        y.open('GET', '/xml'); y.send();
    ",
    );
    let requests = std::mem::take(&mut host.0.borrow_mut().fetches);
    assert_eq!(requests.len(), 2);
    const SIZE: usize = 2 << 20;
    for request in requests {
        let body = if request.url.ends_with("/data") {
            vec![1; SIZE]
        } else {
            b"<a/>".to_vec()
        };
        js.complete_fetch(
            request.id,
            Ok(FetchResponse {
                status: 200,
                url: request.url.clone(),
                headers: vec![("content-type".into(), "text/xml".into())],
                body,
            }),
        );
    }
    js.run_until_idle(Duration::from_secs(5));
    js.collect_garbage();
    let before = js.memory_usage().external;
    assert_eq!(run(&mut js, "x.response.byteLength"), SIZE.to_string());
    js.collect_garbage();
    assert!(js.memory_usage().external < before + SIZE / 2);
    assert_eq!(
        run(
            &mut js,
            "x.response === x.response && new Uint8Array(x.response)[0]"
        ),
        "1"
    );
    assert_eq!(
        run(
            &mut js,
            "y.responseText + y.responseXML.documentElement.tagName"
        ),
        "<a/>a"
    );
    assert_eq!(run(&mut js, "y.responseText"), "<a/>");
    run(&mut js, "x.open('GET', '/next'); y.abort()");
    js.collect_garbage();
    assert!(js.memory_usage().external + SIZE / 2 < before);
    assert_eq!(
        run(&mut js, "x.response === null && y.responseText === ''"),
        "true"
    );
}

#[test]
fn attribute_caches_repopulate_after_pressure() {
    let (mut js, _) = page("<p title='a longer attribute value'>");
    run(&mut js, "var p = document.querySelector('p')");
    for pressure in [MemoryPressure::Moderate, MemoryPressure::Critical] {
        for _ in 0..3 {
            assert_eq!(
                run(&mut js, "p.getAttribute('title')"),
                "a longer attribute value"
            );
        }
        js.low_memory(pressure);
        assert_eq!(
            run(&mut js, "p.getAttribute('title')"),
            "a longer attribute value"
        );
    }
}

#[test]
fn xhr_headers_handler_can_stop_completion() {
    let (mut js, _) = page("<body>");
    run(
        &mut js,
        "var url = URL.createObjectURL(new Blob(['old'])), loads = 0;
         var requests = ['abort', 'open'].map(action => {
           const x = new XMLHttpRequest();
           x.onload = () => loads++;
           x.onreadystatechange = () => {
             if (x.readyState === 2) {
               if (action === 'abort') x.abort();
               else x.open('GET', url);
             }
           };
           x.open('GET', url); x.send();
           return x;
         });",
    );
    js.run_until_idle(Duration::from_secs(5));
    assert_eq!(
        run(
            &mut js,
            "[loads, ...requests.map(x => x.readyState + x.responseText)].join(',')"
        ),
        "0,0,1"
    );
}

#[test]
fn xhr_reentrant_decoding_cannot_seed_either_cache() {
    let (mut js, _) = page("<body>");
    assert_eq!(
        run(
            &mut js,
            "var url = URL.createObjectURL(new Blob(['<a/>'], {type:'text/xml'}));
             ['responseText', 'responseXML'].map(key => {
               const x = new XMLHttpRequest();
               const send = () => { x.open('GET', url, false); x.send(); };
               send();
               const decode = TextDecoder.prototype.decode;
               TextDecoder.prototype.decode = function() {
                 TextDecoder.prototype.decode = decode;
                 send();
                 return '<stale/>';
               };
               void x[key];
               return x.responseText + x.responseXML.documentElement.tagName;
             }).join(',')"
        ),
        "<a/>a,<a/>a"
    );
}
