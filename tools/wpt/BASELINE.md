# WPT baseline, 2026-12-23

The first run of the Web Platform Tests (`README.md` here), with the release binary that lay in
`cargo-target/leanium/release` at 09:43 (main was at 94794f8; the file has been rebuilt since). The results and that
binary are in `/Volumes/Predator/Caches/leanium-wpt/2026-12-23`. 14,863 tests outside `encoding` have 154,820 subtests, of which
95,397 pass (**61.6 %**). `encoding` alone has 792,341 subtests, most of them one character each, and hides
everything else in the sum; two causes (4 and 5 below) fail nearly all of them. 1,533 tests ran a second time: no result differed.
The run took 2 h 21 min with 3 jobs, more than half of it for the 585 `encode-form` pages, which wait for 30 s each.

## What to do first

Reproduced with a small page or a second run, or named by the message of the tests; else it says "by correlation".

1. **XHTML is parsed as HTML.** `<![CDATA[` in a `<style>` swallows the first rule and in a `<script>` is a syntax error;
   `<div/>` stays open; `<svg:svg>` fails too (44 of 47 tests, by correlation). With the CDATA marks removed from the test files, **2,944 more reftests pass**:
   CSS2 2,560 of 3,672 failures, css-flexbox 184, css-grid 180, css-cascade 20 (64 others pass no
   more, probably because test and reference had broken alike). In scripts: 197 tests end with a syntax error. Self-closing tags: 40 of 40 such css-flexbox reftests still fail then.
2. **`contentWindow` and `contentDocument` of frames are always `null`** (a stub in `prelude_html.js`): 685 tests, 6034 subtests
   at least, in html/syntax, encoding (385 of the 394 `*-decode-*` pages), dom and shadow-dom.
3. **`offsetParent` is always `<body>`, and `offsetLeft`/`offsetTop` are measured from the page** (`prelude_dom.js`):
   365 tests, 4003 subtests, mostly css-grid and css-flexbox; part of them have wrong layout besides.
4. **Forms are not submitted headless** ("form submission is not supported yet"): 585 tests, 550,082 subtests in `encoding`.
5. **The query of a link is not encoded in the encoding of the document**: it is always
   UTF-8, and `document.characterSet` says so too: 230 `encode-href` tests, 216,479 subtests in `encoding`.
6. **`getComputedStyle` gives an empty string for every `grid-*` property**: 126 tests, 2490 subtests.
7. **An absolutely positioned child of a grid ignores its `grid-area`** and gets the whole grid as containing block:
   106 of 153 reftests in `css-grid/abspos` fail, and most likely many of the wrong widths and offsets below come from it.
8. **`display: grid-lanes` is laid out as a block**, though `CSS.supports` says yes: 921 of 1,039 reftests in `grid-lanes/`
   fail. A draft; saying no would be honest. `flex-wrap: balance` is announced as well, and 37 of 40 of its
   reftests fail.
9. **`::first-letter` does nothing**: 366 of 372 CSS2 tests that use it fail, by correlation, after CDATA is out of the way.
10. **Selectors**: `:dir()`, `:lang("…")` with a string, `:has-slotted`, `:heading()`, `:host-context()` are refused; styles for
    `:focus` set by `element.focus()` are matched by `matches()` but not drawn (18 of 20 `focus-within` reftests);
    `insertRule` accepts invalid selectors such as `[disabled`; a `cssRules` list taken before `deleteRule` keeps the rule (47 tests).
11. **Constructors and interfaces**: `new Text()`, `new StaticRange()` and others are an "Illegal constructor" (64 tests, 231 subtests);
    `Observable` (45 tests, 477 subtests), `moveBefore`, `CSSScopeRule`, `CaretPosition`, `WebSocketStream` are missing.
12. **A crash**: setters of `URL` panic in `url-2.5.9/src/lib.rs:2880`, "byte range starts at 6 but ends at 4"
    (3 tests, `url/url-setters*`; most of their subtests are never reached).

Not the engine's fault: 143 tests, 146 subtests need `testdriver.js` (real clicks and keys), for which there is no hook.

## Results

2026-12-23 12:06:11, WPT 146d8da759, Leanium binary bb46da298a166426, macOS 27.2.1.
A page whose harness did not end well counts as one more failed subtest; a reftest or crash test is one subtest.

| Directory | Tests | all passed | Subtests | passed | % | Timeouts | Crashes | not run |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| dom | 892 | 299 | 11728 | 5517 | 47.0 | 42 | 0 | 10 |
| html/syntax | 440 | 132 | 8865 | 3237 | 36.5 | 2 | 0 | 3 |
| html/dom | 398 | 107 | 66469 | 46528 | 70.0 | 20 | 0 | 6 |
| css/CSS2 | 6376 | 2664 | 8874 | 3678 | 41.4 | 0 | 0 | 2915 |
| css/css-flexbox | 1449 | 777 | 5992 | 2180 | 36.4 | 0 | 0 | 40 |
| css/css-grid | 2724 | 667 | 17996 | 6050 | 33.6 | 0 | 0 | 4 |
| css/css-cascade | 167 | 75 | 976 | 585 | 59.9 | 7 | 0 | 8 |
| css/selectors | 867 | 351 | 5794 | 3863 | 66.7 | 21 | 0 | 9 |
| css/css-shadow | 220 | 145 | 536 | 263 | 49.1 | 0 | 0 | 0 |
| shadow-dom | 449 | 153 | 10133 | 9033 | 89.1 | 142 | 0 | 2 |
| fetch/api/basic | 66 | 31 | 756 | 591 | 78.2 | 0 | 0 | 55 |
| url | 79 | 34 | 12553 | 10294 | 82.0 | 1 | 3 | 0 |
| encoding | 1317 | 26 | 792341 | 7873 | 1.0 | 586 | 0 | 34 |
| IndexedDB | 453 | 377 | 3190 | 2833 | 88.8 | 13 | 0 | 378 |
| websockets | 283 | 230 | 958 | 745 | 77.8 | 12 | 0 | 696 |
| **all** | 16180 | 6068 | 947161 | 103270 | 10.9 | 846 | 3 | 4160 |

### Not run

- 690: needs HTTPS, WSS, HTTP/2 or HTTP/3 with WPT's certificate
- 9: needs subdomains
- 243: runs in a sharedworker, which the engine does not have
- 241: runs in a serviceworker, which the engine does not have
- 2922: to be judged by eye or by hand
- 55: print

## The five most frequent messages of each directory

By the number of tests. A reftest has no message, so its failures are listed by topic. Numbers and strings that differ are one cause; the text is that of its first test.

### dom

1. 66 tests, 76 subtests: `rejected: Error: action_sequence() is not implemented by testdriver-vendor.js`, as in `dom/events/click-on-absolute-pseudo.html`
2. 46 tests, 62 subtests: `TIMEOUT of a subtest`, as in `dom/events/Event-dispatch-click.html`
3. 36 tests, 36 subtests: `TIMEOUT: a test of the page did not end`, as in `dom/events/Event-dispatch-click.html`
4. 30 tests, 30 subtests: `ERROR: TypeError: Illegal constructor`, as in `dom/nodes/Node-compareDocumentPosition.html`
5. 28 tests, 190 subtests: `rejected: ReferenceError: Observable is not defined`, as in `dom/observable/tentative/crashtests/observable-gc.any.html`

Reftests that fail, by topic: `nodes/` 3 of 4.

### html/syntax

1. 117 tests, 3512 subtests: `Cannot read properties of null (reading 'open')`, as in `html/syntax/parsing-html-fragments/fragment-parse-form-owner-001.html`
2. 58 tests, 58 subtests: `Unhandled rejection: assert_not_equals: speculative case did not fetch got disallowed value ""`, as in `html/syntax/speculative-parsing/generated/document-write/image-src.tentative.sub.html`
3. 56 tests, 1739 subtests: `Cannot read properties of null (reading 'normalize')`, as in `html/syntax/parsing/html5lib_url.html?file=adoption01`
4. 15 tests, 37 subtests: `assert_equals: expected "¢\n" but got "\ufffd\n"`, as in `html/syntax/charset/inheritance-bogus-meta.html`
5. 14 tests, 61 subtests: `Cannot read properties of null (reading 'document')`, as in `html/syntax/charset/with-inheritance.html`

Reftests that fail, by topic: `charset/` 4 of 24.

### html/dom

1. 39 tests, 886 subtests: `assert_equals: expected "string" but got "object"`, as in `html/dom/aria-attribute-reflection-enumerated.tentative.html`
2. 36 tests, 58 subtests: `assert_false: expected false got true`, as in `html/dom/elements/global-attributes/dataset-get-invalid-names.html`
3. 20 tests, 20 subtests: `TIMEOUT: a test of the page did not end`, as in `html/dom/documents/dom-tree-accessors/Document.currentScript.html`
4. 19 tests, 19 subtests: `TIMEOUT of a subtest`, as in `html/dom/documents/dom-tree-accessors/nameditem-sandboxed-iframe.html`
5. 16 tests, 159 subtests: `assert_equals: expected (string) "" but got (undefined) undefined`, as in `html/dom/access-key-label.html`

Reftests that fail, by topic: `elements/` 104 of 126, `directionality/` 1 of 1.

### css/CSS2

1. 11 tests, 629 subtests: `assert_equals: expected "none " but got "dotted "`, as in `css/CSS2/borders/discrete-no-interpolation.html`
2. 7 tests, 13 subtests: `assert_equals: expected 100 but got 0`, as in `css/CSS2/abspos/abspos-in-block-in-inline-in-relpos-inline-002.html`
3. 5 tests, 9 subtests: `assert_equals: offsetLeft expected 100 but got 108`, as in `css/CSS2/floats/zero-space-between-floats-001.html`
4. 2 tests, 8 subtests: `assert_equals: margin-left expected "15" but got "au"`, as in `css/CSS2/normal-flow/auto-margins-used-values-with-floats.tentative.html`
5. 2 tests, 4 subtests: `assert_equals: margin-right expected "50" but got "au"`, as in `css/CSS2/normal-flow/auto-margins-used-values-with-floats.tentative.html`

Reftests that fail, by topic: `margin-padding-clear/` 665 of 683, `positioning/` 458 of 520, `selectors/` 390 of 479, `normal-flow/` 301 of 794, `borders/` 299 of 506, `tables/` 220 of 373, `backgrounds/` 189 of 336, `floats-clear/` 175 of 214, `linebox/` 165 of 194, `text/` 134 of 410.

### css/css-flexbox

1. 81 tests, 1476 subtests: `assert_equals: offsetLeft expected 2 but got 11`, as in `css/css-flexbox/abspos/flex-abspos-staticpos-align-content-001.html`
2. 53 tests, 635 subtests: `assert_equals: expected "row " but got "column "`, as in `css/css-flexbox/animation/discrete-no-interpolation.html`
3. 39 tests, 233 subtests: `assert_equals: width expected 10 but got 5`, as in `css/css-flexbox/balance/balance-negative-margin-002.html`
4. 31 tests, 291 subtests: `assert_equals: offsetTop expected 0 but got 34`, as in `css/css-flexbox/abspos/position-absolute-001.html`
5. 25 tests, 203 subtests: `assert_equals: offsetLeft expected -2 but got 7`, as in `css/css-flexbox/abspos/flex-abspos-staticpos-align-self-003.html`

Reftests that fail, by topic: `balance/` 37 of 40, `intrinsic-size/` 28 of 28, `flex-minimum-*` 27 of 41, `flex-aspect-*` 24 of 38, `abspos/` 17 of 32, `table-as-*` 17 of 29, `flexbox-align-*` 16 of 28, `percentage-heights-*` 16 of 19, `aspect-ratio-*` 15 of 16, `flexbox-justify-*` 15 of 15.

### css/css-grid

1. 229 tests, 3143 subtests: `assert_equals: width expected 315 but got 530`, as in `css/css-grid/abspos/absolute-positioning-grid-container-containing-block-001.html`
2. 196 tests, 1496 subtests: `assert_equals: offsetLeft expected 0 but got 58`, as in `css/css-grid/abspos/absolute-positioning-grid-container-containing-block-001.html`
3. 159 tests, 1825 subtests: `assert_equals: height expected 50 but got 36`, as in `css/css-grid/abspos/orthogonal-positioned-grid-descendants-001.html`
4. 107 tests, 1296 subtests: `assert_equals: expected "30px 250px" but got ""`, as in `css/css-grid/animation/grid-template-columns-neutral-keyframe-001.html`
5. 61 tests, 465 subtests: `assert_equals: offsetTop expected 40 but got 124`, as in `css/css-grid/abspos/grid-container-min-max-height-abspos-descendant-001.html`

Reftests that fail, by topic: `grid-lanes/` 921 of 1039, `abspos/` 106 of 153, `grid-items/` 101 of 203, `subgrid/` 86 of 103, `alignment/` 69 of 164, `layout-algorithm/` 27 of 46, `grid-model/` 17 of 57, `grid-definition/` 11 of 42, `placement/` 10 of 17, `grid-container-*` 7 of 11.

### css/css-cascade

1. 34 tests, 104 subtests: `assert_equals: expected "@scope (.a) {\n}" but got "@scope (.a){}"`, as in `css/css-cascade/at-scope-parsing.html`
2. 7 tests, 7 subtests: `TIMEOUT: a test of the page did not end`, as in `css/css-cascade/all-prop-revert-layer.html`
3. 6 tests, 6 subtests: `TIMEOUT of a subtest`, as in `css/css-cascade/import-conditions.html`
4. 5 tests, 65 subtests: `NOTRUN of a subtest`, as in `css/css-cascade/import-conditions.html`
5. 4 tests, 34 subtests: `assert_equals: expected 0 but got 1`, as in `css/css-cascade/at-scope-parsing.html`

Reftests that fail, by topic: `revert-layer-*` 12 of 14, `all-prop-*` 3 of 9, `import-conditional-*` 2 of 2, `revert-val-*` 2 of 2, `scope*` 2 of 5, `unset-val-*` 2 of 2, `important*` 1 of 1, `layer-media-*` 1 of 1, `layer-slotted-*` 1 of 1, `scope-shadow-*` 1 of 1.

### css/selectors

1. 177 tests, 177 subtests: `ERROR: Uncaught SyntaxError: Unexpected token '<'`, as in `css/selectors/attribute-selectors/attribute-case/xhtml-mixed-case-attribute-ancestor.xhtml`
2. 47 tests, 120 subtests: `assert_equals: Sheet should have no rule expected 0 but got 1`, as in `css/selectors/focus-visible-017-2.html`
3. 40 tests, 54 subtests: `TIMEOUT of a subtest`, as in `css/selectors/focus-visible-001.html`
4. 33 tests, 255 subtests: `assert_equals: expected "[foo=\"bar\"]" but got "[foo=\"bar\"] /* sanity check */"`, as in `css/selectors/attribute-selectors/attribute-case/cssom.html`
5. 20 tests, 20 subtests: `ERROR: Unhandled rejection: element click intercepted error`, as in `css/selectors/focus-visible-003.html`

Reftests that fail, by topic: `old-tests/` 80 of 112, `focus-within-*` 18 of 20, `invalidation/` 11 of 61, `selectors-4/` 8 of 29, `dir-selector-*` 7 of 10, `nth-child-*` 6 of 20, `dir-style-*` 4 of 7, `first-line-*` 2 of 2, `is-default-*` 2 of 3, `not-default-*` 2 of 3.

### css/css-shadow

1. 13 tests, 46 subtests: `assert_equals: expected "rgb(0, 255, 0)" but got "rgb(0, 0, 255)"`, as in `css/css-shadow/has-slotted-changing-001.html`
2. 12 tests, 15 subtests: `assert_equals: expected 160 but got 80`, as in `css/css-shadow/font-face-001.html`
3. 5 tests, 48 subtests: `assert_throws_dom: ":host-context" should throw in insertRule function "() => sheet.insertRule(selector + "{}")" did not throw`, as in `css/css-shadow/host-context-parsing.html`
4. 3 tests, 3 subtests: `assert_equals: initial ::slotted(details)::details-content style applies expected "rgb(255, 0, 0)" but got ""`, as in `css/css-shadow/slotted-details-content-ruleset-invalidation.html`
5. 2 tests, 12 subtests: `':has-slotted' is not a valid or supported selector`, as in `css/css-shadow/has-slotted-manual-assignment.html`

Reftests that fail, by topic: `has-slotted-*` 11 of 20, `host-has-*` 5 of 7, `part/` 3 of 6, `scoped-reference-*` 2 of 2, `slotted-details-*` 2 of 2, `css-scoping-*` 1 of 18, `host-multiple-*` 1 of 5, `shadow-disabled-*` 1 of 1, `svg-id-*` 1 of 1.

### shadow-dom

1. 147 tests, 212 subtests: `TIMEOUT of a subtest`, as in `shadow-dom/declarative/declarative-shadow-dom-opt-in.html`
2. 81 tests, 81 subtests: `TIMEOUT: a test of the page did not end`, as in `shadow-dom/declarative/declarative-shadow-dom-opt-in.html`
3. 61 tests, 61 subtests: `TIMEOUT: the page ended before its tests`, as in `shadow-dom/focus-navigation/focus-navigation-slot-nested-2levels.html`
4. 32 tests, 48 subtests: `Cannot read properties of null (reading 'document')`, as in `shadow-dom/untriaged/elements-and-dom-objects/extensions-to-element-interface/methods/test-002.html`
5. 11 tests, 18 subtests: `rejected: Error: action_sequence() is not implemented by testdriver-vendor.js`, as in `shadow-dom/accesskey.tentative.html`

Reftests that fail, by topic: `focus/` 3 of 3, `nested-hover-*` 1 of 1.

### fetch/api/basic

1. 12 tests, 30 subtests: `rejected: TypeError: Failed to fetch: network error`, as in `fetch/api/basic/error-after-response.any.html`
2. 2 tests, 20 subtests: `assert_equals: the body should be null expected null but got object "[object ReadableStream]"`, as in `fetch/api/basic/response-null-body.any.html`
3. 2 tests, 14 subtests: `assert_equals: HTTP statusText is OK expected "OK" but got ""`, as in `fetch/api/basic/scheme-data.any.html`
4. 2 tests, 12 subtests: `assert_unreached: Should have rejected: undefined Reached unreachable code`, as in `fetch/api/basic/request-upload.any.html`
5. 2 tests, 8 subtests: `rejected: TypeError: Cannot read properties of null (reading 'text')`, as in `fetch/api/basic/gc.any.html`

### url

1. 14 tests, 147 subtests: `assert_equals: expected "xn--a" but got "x"`, as in `url/toascii.window.html`
2. 8 tests, 822 subtests: `Failed to construct 'URL': Invalid URL`, as in `url/IdnaTestV2.any.html`
3. 8 tests, 614 subtests: `assert_unreached: Expected URL to fail parsing Reached unreachable code`, as in `url/a-element-xhtml.xhtml?exclude=(file¦javascript¦mailto)`
4. 8 tests, 202 subtests: `assert_equals: href expected "non-special:opaque %20?hi" but got "non-special:opaque  ?hi"`, as in `url/a-element-xhtml.xhtml?exclude=(file¦javascript¦mailto)`
5. 6 tests, 16 subtests: `assert_array_equals: expected property 0 to be "﻿test" but got "test" (expected array ["﻿test", "﻿"] got ["test", "﻿"])`, as in `url/urlencoded-parser.any.html`

### encoding

1. 587 tests, 550057 subtests: `TIMEOUT of a subtest`, as in `encoding/json-document-utf8.html`
2. 582 tests, 582 subtests: `TIMEOUT: the page ended before its tests`, as in `encoding/legacy-mb-japanese/euc-jp/eucjp-encode-form-cseucpkdfmtjapanese.html?1-1000`
3. 385 tests, 385 subtests: `ERROR: Uncaught TypeError: Cannot read properties of null (reading 'querySelectorAll')`, as in `encoding/legacy-mb-japanese/euc-jp/eucjp-decode-cseucpkdfmtjapanese.html?1-1000`
4. 239 tests, 216820 subtests: `assert_equals: expected "X%26%2340614%3BX" but got "X%E9%BA%A6X"`, as in `encoding/big5-encoder.html`
5. 14 tests, 42 subtests: `the encoding 'utf-16be' is not supported`, as in `encoding/api-basics.any.html`

### IndexedDB

1. 11 tests, 13 subtests: `TIMEOUT of a subtest`, as in `IndexedDB/back-forward-cache-open-connection.window.html`
2. 9 tests, 9 subtests: `TIMEOUT: a test of the page did not end`, as in `IndexedDB/file_support.sub.html`
3. 8 tests, 8 subtests: `assert_throws_dom: An invalid Date(NaN) key must throw an exception. function "() => {         queryTarget[getAllFunctionName](argument);       }" did not throw`, as in `IndexedDB/idbindex_getAll.any.html`
4. 6 tests, 14 subtests: `assert_throws_dom: function "function () { cursor.update(record); }" threw object "DataCloneError: #<Window> could not be cloned." that is not a DOMException DataCloneError: property "code" is equal to 0, expected 25`, as in `IndexedDB/idbcursor_update_index.any.html`
5. 6 tests, 8 subtests: `assert_throws_dom: function "function() {           e.target.result.createObjectStore('store', params);         }" threw object "InvalidAccessError: numbers cannot be stored at this key path" that is not a DOMException I`, as in `IndexedDB/idbdatabase_createObjectStore.any.html`

### websockets

1. 12 tests, 12 subtests: `TIMEOUT of a subtest`, as in `websockets/back-forward-cache-closes-open-websocket-connection.tentative.window.html?default`
2. 8 tests, 80 subtests: `rejected: ReferenceError: WebSocketStream is not defined`, as in `websockets/stream/tentative/close.any.html?default`
3. 8 tests, 8 subtests: `TIMEOUT: a test of the page did not end`, as in `websockets/back-forward-cache-closes-open-websocket-connection.tentative.window.html?default`
4. 4 tests, 10 subtests: `the protocols are not valid or not unique`, as in `websockets/constructor/option-bag.any.html?default`
5. 4 tests, 4 subtests: `ev.initUIEvent is not a function`, as in `websockets/interfaces/WebSocket/events/003.html?default`
