/* Served in place of WPT's own (empty) file: the part of testdriver.js that a browser has to bring. Real input,
 * through `window.leaniumTestInput` of `leanium --test-input`, which only the top page has (tools/lt wpt passes
 * the option to tests that load testdriver.js). Everything else stays as testdriver.js has it: it rejects at
 * once ("... is not implemented by testdriver-vendor.js"), so a test fails fast instead of waiting for a person. */
(function () {
    "use strict";
    const internal = window.test_driver_internal;
    if (!internal) return;
    // testdriver.js then fails what is not implemented at once, instead of waiting for a click of a person
    internal.in_automation = true;

    // The input of the top page; frames of the same origin go through it. Not there: no input.
    const input = () => {
        let api;
        try { api = window.top.leaniumTestInput; } catch (e) { throw new Error("input from a page of another origin is not possible"); }
        if (!api) throw new Error("no input here: leanium was not started with --test-input");
        return api;
    };
    // The window a `context` stands for: the one of the call, or a frame of the same page. Others (popups) have no input.
    const view = (context) => {
        if (context === null || context === undefined || context === window) return window;
        let same = false;
        try { same = context.top === window.top; } catch (e) {}
        if (!same) throw new Error("input into another window is not possible");
        return context;
    };
    const wrap = (f) => async (...args) => f(...args);

    internal.click = wrap((element) => input().click(element));
    internal.send_keys = wrap((element, keys) => input().sendKeys(element, keys));
    internal.action_sequence = wrap((actions, context) => input().actions(actions, view(context)));
})();
