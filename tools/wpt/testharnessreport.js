/* Served in place of WPT's own file (which says it is meant for this): tells `tools/lt wpt` the results
 * through the console, one line each. The engine cuts a console message after 2000 characters.
 * serve.py puts the port of its silent server in for @HOLD_PORT@. */
(function () {
    "use strict";
    // a test inside a frame or a popup reports to the page that opened it
    try { if (self !== top || opener) return; } catch (e) { return; }
    const log = console.log.bind(console), json = JSON.stringify, started = new Set(), told = new Set();
    const cut = (text, n) => {
        text = text === null || text === undefined ? "" : String(text);
        // check-layout-th.js quotes the markup first and says what is wrong in the last line
        if (text.length > n) text = text.slice(0, n >> 2) + " ... " + text.slice(-(n >> 1));
        // escapes make a text longer: what counts is its length as JSON
        while (json(text).length > n) text = text.slice(0, Math.floor(text.length * n / json(text).length) - 1);
        return text;
    };
    const say = (kind, ...rest) => log("@wpt " + json([kind, ...rest]));
    const name = test => cut(test.name, 700);
    // Headless Leanium draws the page once nothing has changed for 300 ms, and waits for timers of up to
    // 500 ms only, unless a request younger than 1500 ms is under way. So a chain of requests that are
    // never answered keeps a test alive that is not finished with the `load` event.
    const ask = window.fetch, later = window.setTimeout, Abort = window.AbortController;
    let ended = false, held = null;
    const hold = () => {
        const last = held;
        held = null;
        if (!ended) {
            held = new Abort();
            ask("http://127.0.0.1:@HOLD_PORT@/", { signal: held.signal }).catch(() => {});
            later(hold, 1000);
        }
        if (last) last.abort();
    };
    addEventListener("load", () => later(hold));
    setup({ output: false });
    add_start_callback(() => say("begin"));
    add_test_state_callback(test => {
        if (started.has(test.index)) return;
        started.add(test.index);
        say("start", test.index, name(test));
    });
    const result = test => {
        told.add(test.index);
        say("result", test.index, test.status, name(test), cut(test.message, 1000));
    };
    add_result_callback(result);
    add_completion_callback((tests, status) => {
        // those that never ended had no callback
        for (const test of tests) if (!told.has(test.index)) result(test);
        say("end", status.status, cut(status.message, 1500), tests.length);
        ended = true;
        if (held) held.abort();
    });
})();
