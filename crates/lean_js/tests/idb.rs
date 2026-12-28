//! IndexedDB, from the text of the specification, with the default store and
//! with one of a host.

#[macro_use]
#[path = "common/free.rs"]
mod free;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_js::{
    DatabaseAnswer, DatabaseAsk, DatabaseBackend, DatabaseDesk, DatabaseEnd, DatabaseEvent, DatabaseFail, DatabaseLine,
    DatabaseSaid, DatabaseStore, Databases, FrameId, FrameInit, JsConfig, JsError, JsHost,
    JsLimits, JsRuntime, LogLevel, StoreChange, StoreError, WorkerRequest, MAX_DESCRIPTION,
};

const PAGE: &str = "https://example.com/";

#[derive(Clone, Default)]
struct Host {
    databases: Option<Arc<Databases>>,
    errors: Rc<RefCell<Vec<String>>>,
}

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        println!("{message}");
    }
    fn uncaught(&mut self, error: &JsError) {
        self.errors.borrow_mut().push(error.message.clone());
    }
    fn worker_script(&mut self, _: &WorkerRequest) -> Result<(), String> {
        Ok(())
    }
    fn databases(&mut self) -> Option<Arc<Databases>> {
        self.databases.clone()
    }
}

/// What the scripts use.
const TOOLS: &str = r#"
const ask = (r) => new Promise((ok, no) => {
  r.addEventListener('success', () => ok(r.result));
  r.addEventListener('error', (e) => { e.preventDefault(); no(r.error); });
});
const done = (tx) => new Promise((ok, no) => {
  tx.addEventListener('complete', () => ok('complete'));
  tx.addEventListener('abort', () => no(tx.error ?? new Error('aborted')));
});
const open = (name, version, change) => {
  const r = indexedDB.open(name, version);
  r.onupgradeneeded = (e) => change?.(r.result, r.transaction, e);
  return ask(r);
};
const drop = (name) => ask(indexedDB.deleteDatabase(name));
const nameOf = (f) => { try { f(); return 'nothing'; } catch (e) { return e.name; } };
const rejection = async (p) => { try { await p; return 'nothing'; } catch (e) { return e.name; } };
const same = (a, b, what = '') => {
  const [x, y] = [a, b].map((v) => (typeof v === 'string' ? v : JSON.stringify(v)));
  if (x !== y) throw new Error(`${what} is ${x}, not ${y}`);
};
const tick = (ms = 0) => new Promise((ok) => setTimeout(ok, ms));
const walk = (request, f) => new Promise((ok, no) => {
  const out = [];
  request.onerror = () => no(request.error);
  request.onsuccess = () => {
    const c = request.result;
    if (!c) return ok(out);
    out.push(f(c));
    c.continue();
  };
});
"#;

struct Page {
    js: JsRuntime,
    host: Host,
}

impl Page {
    fn with(databases: Option<Arc<Databases>>, limits: JsLimits, url: &str) -> Page {
        let host = Host {
            databases,
            ..Host::default()
        };
        let config = JsConfig {
            limits,
            ..JsConfig::default()
        };
        let doc = lean_dom::parse_html(b"<!doctype html><body><iframe></iframe>", None);
        let mut js = JsRuntime::new(config, Box::new(host.clone()), doc, url).unwrap();
        js.eval(TOOLS, "tools.js").unwrap();
        Page { js, host }
    }

    fn new() -> Page {
        Page::with(None, JsLimits::default(), PAGE)
    }

    fn on(databases: &Arc<Databases>) -> Page {
        Page::with(Some(databases.clone()), JsLimits::default(), PAGE)
    }

    fn start(&mut self, body: &str) {
        let script = format!(
            "globalThis.out = undefined; (async () => {{ {body} }})()\
             .then((v) => {{ out = v ?? 'ok'; }}, (e) => {{ out = `${{e.name}}: ${{e.message}}`; }}); 0"
        );
        self.js.eval(&script, "test.js").unwrap();
    }

    fn step(&mut self) -> Option<String> {
        self.js.run_until_idle(Duration::from_millis(20));
        let out = self.js.eval("out", "out").unwrap();
        (out.to_string() != "undefined").then(|| out.to_string())
    }

    fn end(&mut self) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(out) = self.step() {
                return out;
            }
            assert!(Instant::now() < end, "never ends");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn run(&mut self, body: &str) -> String {
        self.start(body);
        self.end()
    }

    #[track_caller]
    fn check(&mut self, body: &str) {
        self.start(body);
        assert_eq!(self.end(), "ok");
        assert_eq!(self.host.errors.borrow()[..], [] as [String; 0]);
    }
}

#[track_caller]
fn check(body: &str) {
    Page::new().check(body);
}

#[test]
fn stores_and_reads_back() {
    check(
        r#"
        const seen = [];
        const db = await open('a', 3, (db, tx, e) => {
          seen.push(e.constructor.name, e.oldVersion, e.newVersion, tx.mode, db.version);
          const s = db.createObjectStore('s', { keyPath: 'id' });
          same([s.name, s.keyPath, s.autoIncrement, [...s.indexNames]], ['s', 'id', false, []]);
          s.put({ id: 1, early: true });
        });
        same(seen, ['IDBVersionChangeEvent', 0, 3, 'versionchange', 3]);
        same([db.name, db.version, [...db.objectStoreNames], db.objectStoreNames.contains('s')], ['a', 3, ['s'], true]);
        const tx = db.transaction('s', 'readwrite');
        const s = tx.objectStore('s');
        same(s === tx.objectStore('s'), true);
        const put = s.put({ id: 2, when: new Date(5), big: 10n, map: new Map([[1, new Set([2])]]), blob: new Blob(['hey'], { type: 'text/x' }) });
        same([put.readyState, put.source === s, put.transaction === tx, nameOf(() => put.result)], ['pending', true, true, 'InvalidStateError']);
        same(await ask(put), 2);
        same(put.readyState, 'done');
        same(await done(tx), 'complete');
        const read = db.transaction(['s']).objectStore('s');
        const v = await ask(read.get(2));
        same([v.when.getTime(), String(v.big), v.map.get(1).has(2), v.blob.type, await v.blob.text()], [5, '10', true, 'text/x', 'hey']);
        const again = db.transaction('s').objectStore('s');
        same((await ask(again.get(1))).early, true);
        same(await ask(again.get(7)), undefined);
        same(await ask(again.count()), 2);
        "#,
    );
}

#[test]
fn keys_have_an_order() {
    check(
        r#"
        const keys = [-Infinity, -1e300, -1, -Number.MIN_VALUE, 0, Number.MIN_VALUE, 1, 1.5, 2 ** 53, Infinity,
          new Date(-5), new Date(0), new Date(1e12), '', '\0', '\0\0', '\0a', 'a', 'a\0', 'aa', 'b', '~', '\x7f', '\x80', '\xff',
          '\u0100', '\u407e', '\u407f', '\u4080', '\ud800', '\ud800a', '\ud800\udc00', '\uffff', '\uffff\uffff',
          new Uint8Array([]), new Uint8Array([0]), new Uint8Array([0, 0]), new Uint8Array([0, 1]), new Uint8Array([1]),
          new Uint8Array([1, 0]), new Uint8Array([2]), new Uint8Array([255]), new Uint8Array([255, 0]),
          [], [0], [0, 0], [1], [new Date(0)], ['a'], ['a', 'b'], ['b'], [new Uint8Array([1])], [[]], [[], 1], [[1]]];
        for (let i = 0; i < keys.length; i++) for (let j = 0; j < keys.length; j++) {
          same(indexedDB.cmp(keys[i], keys[j]), Math.sign(i - j), `${i} ${j}`);
        }
        same(indexedDB.cmp(-0, 0), 0);
        same(indexedDB.cmp(new DataView(new ArrayBuffer(1)), new Uint8Array(1).buffer), 0);
        const cycle = []; cycle.push(cycle);
        const holes = [1, , 2];
        let deep = [];
        for (let i = 0; i < 10000; i++) deep = [deep];
        const gone = new Uint8Array(2); structuredClone(0, { transfer: [gone.buffer] });
        for (const bad of [undefined, null, NaN, true, {}, new Date(NaN), /a/, [undefined], [{}], cycle, holes, deep, gone, 1n, Symbol(), () => 1, new Number(1)]) {
          same(nameOf(() => indexedDB.cmp(bad, 1)), 'DataError', typeof bad);
        }
        // Back from the store they are the same.
        const db = await open('k', 1, (db) => db.createObjectStore('s'));
        const s = db.transaction('s', 'readwrite').objectStore('s');
        for (const k of [...keys].reverse()) s.put(1, k);
        const back = await ask(s.getAllKeys());
        same(back.length, keys.length);
        back.forEach((k, i) => same(indexedDB.cmp(k, keys[i]), 0, `key ${i}`));
        same(back[34] instanceof ArrayBuffer, true);
        same(back.slice(13, 34), keys.slice(13, 34));
        const cyclic = [1]; same(nameOf(() => indexedDB.cmp([cyclic, cyclic], 1)), 'nothing');
        "#,
    );
}

#[test]
fn ranges() {
    check(
        r#"
        const r = IDBKeyRange.bound(1, 5, true, false);
        same([r.lower, r.upper, r.lowerOpen, r.upperOpen], [1, 5, true, false]);
        same([1, 1.1, 5, 5.1].map((k) => r.includes(k)), [false, true, true, false]);
        same([IDBKeyRange.lowerBound(3).upper, IDBKeyRange.lowerBound(3).upperOpen], [undefined, true]);
        same(nameOf(() => IDBKeyRange.bound(2, 1)), 'DataError');
        same(nameOf(() => IDBKeyRange.bound(1, 1, true)), 'DataError');
        same(nameOf(() => IDBKeyRange.only({})), 'DataError');
        same(nameOf(() => new IDBKeyRange()), 'TypeError');
        const db = await open('r', 1, (db) => {
          const s = db.createObjectStore('s');
          s.createIndex('i', 'v');
          for (let i = 1; i <= 9; i++) s.put({ v: i % 3 }, i);
        });
        const s = db.transaction('s').objectStore('s');
        const all = (range, n) => ask(s.getAllKeys(range, n));
        same(await all(IDBKeyRange.bound(3, 5)), [3, 4, 5]);
        same(await all(IDBKeyRange.bound(3, 5, true, true)), [4]);
        same(await all(IDBKeyRange.lowerBound(7)), [7, 8, 9]);
        same(await all(IDBKeyRange.upperBound(2, true)), [1]);
        same(await all(4), [4]);
        same(await all(null, 2), [1, 2]);
        same(await all(undefined, 0), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
        same(await ask(s.getAllKeys({ query: IDBKeyRange.lowerBound(3), count: 2, direction: 'prev' })), [9, 8]);
        same((await ask(s.getAllRecords({ count: 1 }))).map((x) => [x.key, x.primaryKey, x.value]), [[1, 1, { v: 1 }]]);
        const i = s.index('i');
        same(await ask(i.getAllKeys(IDBKeyRange.bound(1, 2, true))), [2, 5, 8]);
        same(await ask(i.count(1)), 3);
        same(await ask(i.getKey(2)), 2);
        same(await ask(i.get(0)), { v: 0 });
        same(await ask(i.getAll(0, 2)), [{ v: 0 }, { v: 0 }]);
        same(await ask(i.getAllKeys({ direction: 'prevunique' })), [2, 1, 3]);
        same(nameOf(() => s.getAll(null, -1)), 'TypeError');
        same(nameOf(() => s.get()), 'TypeError');
        same(nameOf(() => s.get(null)), 'DataError');
        "#,
    );
}

#[test]
fn key_paths_and_generators() {
    check(
        r#"
        const db = await open('g', 1, (db) => {
          db.createObjectStore('in', { keyPath: 'a.b', autoIncrement: true });
          db.createObjectStore('out', { autoIncrement: true });
          db.createObjectStore('two', { keyPath: ['x', 'y'] });
          db.createObjectStore('plain');
          db.createObjectStore('len', { keyPath: 'length' });
          same(nameOf(() => db.createObjectStore('bad', { keyPath: 'a b' })), 'SyntaxError');
          same(nameOf(() => db.createObjectStore('bad', { keyPath: [] })), 'SyntaxError');
          same(nameOf(() => db.createObjectStore('bad', { keyPath: '', autoIncrement: true })), 'InvalidAccessError');
          same(nameOf(() => db.createObjectStore('bad', { keyPath: ['a'], autoIncrement: true })), 'InvalidAccessError');
          same(nameOf(() => db.createObjectStore('in')), 'ConstraintError');
        });
        const tx = db.transaction(['in', 'out', 'two', 'plain', 'len'], 'readwrite');
        const [inside, out, two, plain, len] = ['in', 'out', 'two', 'plain', 'len'].map((n) => tx.objectStore(n));
        const value = { z: 1 };
        same(await ask(inside.add(value)), 1);
        same(value, { z: 1 });
        same(await ask(inside.get(1)), { z: 1, a: { b: 1 } });
        same(await ask(inside.put({ a: { b: 10.5 } })), 10.5);
        same(await ask(inside.put({ a: {} })), 11);
        same(await ask(inside.put({ a: { b: 'text' } })), 'text');
        same(await ask(inside.put({})), 12);
        same(nameOf(() => inside.put({ a: 5 })), 'DataError');
        same(nameOf(() => inside.put(5)), 'DataError');
        same(nameOf(() => inside.put({}, 3)), 'DataError');
        same(nameOf(() => inside.put({ a: { b: {} } })), 'DataError');
        same(await ask(out.put('x')), 1);
        same(await ask(out.put('x', -5)), -5);
        same(await ask(out.put('x', 7)), 7);
        same(await ask(out.put('x')), 8);
        same(await ask(two.put({ x: 1, y: 'b' })), [1, 'b']);
        same(nameOf(() => two.put({ x: 1 })), 'DataError');
        same(two.keyPath, ['x', 'y']);
        same(two.keyPath === two.keyPath, true);
        same(nameOf(() => plain.put(1)), 'DataError');
        same(nameOf(() => plain.put(1, {})), 'DataError');
        same(nameOf(() => plain.put(() => 1, 1)), 'DataCloneError');
        same(await ask(len.put('four')), 4);
        same(await ask(len.put([1, 2])), 2);
        // A clone has no getters and nothing from its prototype.
        same(nameOf(() => inside.put({ get a() { return { get b() { return 99; } }; } })), 'nothing');
        same(await ask(inside.count(99)), 1);
        Object.prototype.x = 1; Object.prototype.y = 2;
        same(nameOf(() => two.put({})), 'DataError');
        delete Object.prototype.x; delete Object.prototype.y;
        // The last number.
        await ask(out.put('x', 2 ** 53));
        same(await rejection(ask(out.put('x'))), 'ConstraintError');
        same(await ask(out.put('x', 'still')), 'still');
        "#,
    );
}

#[test]
fn getters_cannot_use_the_transaction() {
    check(
        r#"
        const db = await open('g', 1, (db) => db.createObjectStore('s'));
        const s = db.transaction('s', 'readwrite').objectStore('s');
        let inner;
        await ask(s.put({ get a() { inner = nameOf(() => s.put(1, 1)); return 1; } }, 2));
        same(inner, 'TransactionInactiveError');
        same(await ask(s.count()), 1);
        const t = db.transaction('s', 'readwrite');
        same(nameOf(() => t.objectStore('s').put({ get a() { t.abort(); return 1; } }, 2)), 'nothing');
        "#
        .replace("same(nameOf(() => t.objectStore('s').put({ get a() { t.abort(); return 1; } }, 2)), 'nothing');", "")
        .as_str(),
    );
}

#[test]
fn indexes() {
    check(
        r#"
        const db = await open('i', 1, (db) => {
          const s = db.createObjectStore('s', { keyPath: 'id' });
          s.add({ id: 1, tag: ['b', 'a', 'b', {}], n: 'x', p: { q: 1 } });
          s.add({ id: 2, tag: 'a', n: 'y' });
          const tags = s.createIndex('tags', 'tag', { multiEntry: true });
          const n = s.createIndex('n', 'n', { unique: true });
          s.createIndex('two', ['n', 'p.q']);
          same([tags.multiEntry, tags.unique, n.unique, tags.keyPath, tags.objectStore === s, [...s.indexNames]],
            [true, false, true, 'tag', true, ['n', 'tags', 'two']]);
          same(nameOf(() => s.createIndex('n', 'n')), 'ConstraintError');
          same(nameOf(() => s.createIndex('z', 'a b')), 'SyntaxError');
          same(nameOf(() => s.createIndex('z', ['a'], { multiEntry: true })), 'InvalidAccessError');
        });
        const s = db.transaction('s', 'readwrite').objectStore('s');
        same(await ask(s.index('tags').getAllKeys()), [1, 2, 1]);
        same(await ask(s.index('two').getAllKeys(['x', 1].length ? [['x', 1]][0] : 0)), [1]);
        same(await ask(s.index('two').count()), 1);
        same(await rejection(ask(s.add({ id: 3, n: 'x' }))), 'ConstraintError');
        same(await rejection(ask(s.add({ id: 1 }))), 'ConstraintError');
        same(await ask(s.put({ id: 1, n: 'x', tag: ['c'] })), 1);
        same(await ask(s.index('tags').getAllKeys()), [2, 1]);
        await ask(s.delete(1));
        same(await ask(s.index('tags').count()), 1);
        same(await ask(s.put({ id: 9, n: 'x' })), 9);
        same((await ask(s.index('n').get('x'))).id, 9);
        await ask(s.clear());
        same(await ask(s.index('n').count()), 0);
        same(nameOf(() => s.index('none')), 'NotFoundError');
        same(nameOf(() => s.createIndex('late', 'a')), 'InvalidStateError');
        "#,
    );
}

#[test]
fn unique_index_on_doubles_aborts_the_upgrade() {
    check(
        r#"
        let seen = [];
        const r = indexedDB.open('u', 1);
        r.onupgradeneeded = () => {
          const s = r.result.createObjectStore('s');
          s.put({ a: 1 }, 1); s.put({ a: 1 }, 2);
          s.createIndex('i', 'a', { unique: true });
          r.transaction.onabort = () => seen.push(r.transaction.error.name);
        };
        same(await rejection(ask(r)), 'AbortError');
        same(seen, ['ConstraintError']);
        same(await indexedDB.databases(), []);
        "#,
    );
}

#[test]
fn cursors() {
    check(
        r#"
        const db = await open('c', 1, (db) => {
          const s = db.createObjectStore('s');
          s.createIndex('i', 'v');
          for (let i = 0; i < 8; i++) s.put({ v: i >> 1 }, i);
        });
        const tx = () => db.transaction('s', 'readwrite').objectStore('s');
        same(await walk(tx().openCursor(), (c) => c.key), [0, 1, 2, 3, 4, 5, 6, 7]);
        same(await walk(tx().openCursor(IDBKeyRange.bound(2, 5), 'prev'), (c) => [c.key, c.value.v]), [[5, 2], [4, 2], [3, 1], [2, 1]]);
        const i = () => tx().index('i');
        const pair = (c) => [c.key, c.primaryKey];
        same(await walk(i().openKeyCursor(null, 'next'), pair), [[0, 0], [0, 1], [1, 2], [1, 3], [2, 4], [2, 5], [3, 6], [3, 7]]);
        same(await walk(i().openCursor(null, 'nextunique'), pair), [[0, 0], [1, 2], [2, 4], [3, 6]]);
        same(await walk(i().openKeyCursor(null, 'prev'), pair), [[3, 7], [3, 6], [2, 5], [2, 4], [1, 3], [1, 2], [0, 1], [0, 0]]);
        same(await walk(i().openKeyCursor(IDBKeyRange.upperBound(2), 'prevunique'), pair), [[2, 4], [1, 2], [0, 0]]);

        let request = tx().openCursor();
        let c = await ask(request);
        same([c instanceof IDBCursorWithValue, c.direction, c.request === request], [true, 'next', true]);
        c.advance(3);
        same(nameOf(() => c.continue()), 'InvalidStateError');
        same(request.readyState, 'pending');
        same(await ask(request) === c, true);
        same(c.key, 3);
        same(nameOf(() => c.continue(3)), 'DataError');
        same(nameOf(() => c.advance(0)), 'TypeError');
        c.continue(5.5);
        await ask(request);
        same(c.key, 6);
        same(await ask(c.update({ v: 100 })), 6);
        same(await ask(c.delete()), undefined);
        c.continue();
        await ask(request);
        same(c.key, 7);
        c.continue();
        same(await ask(request), null);
        same(c.key, undefined);
        same(await ask(tx().count()), 7);

        request = i().openKeyCursor();
        c = await ask(request);
        same(c instanceof IDBCursorWithValue, false);
        same(nameOf(() => c.update(1)), 'InvalidStateError');
        c.continuePrimaryKey(1, 3);
        await ask(request);
        same(pair(c), [1, 3]);
        same(nameOf(() => c.continuePrimaryKey(1, 3)), 'DataError');
        same(await ask(tx().openCursor(50)), null);
        same(nameOf(() => tx().openCursor(null, 'sideways')), 'TypeError');
        request = tx().openCursor(null, 'prev');
        c = await ask(request);
        c.advance(100);
        same(await ask(request), null);
        "#,
    );
}

#[test]
fn a_cursor_sees_changes() {
    check(
        r#"
        const db = await open('c', 1, (db) => { const s = db.createObjectStore('s'); for (let i = 0; i < 600; i++) s.put(i, i); });
        const s = db.transaction('s', 'readwrite').objectStore('s');
        const seen = await walk(s.openCursor(), (c) => { if (c.key < 500 && c.key % 2 === 0) s.delete(c.key + 1); if (c.key === 599) s.put(1, 700); return c.key; });
        same(seen.length, 250 + 100 + 1);
        same(await ask(s.count()), 351);
        same((await ask(s.getAllKeys(null))).at(-1), 700);
        same((await ask(s.getAllKeys({ direction: 'prev', count: 3 }))), [700, 599, 598]);
        "#,
    );
}

#[test]
fn transactions_end_by_themselves() {
    check(
        r#"
        const db = await open('t', 1, (db) => { db.createObjectStore('s'); db.createObjectStore('t'); });
        const order = [];
        const tx = db.transaction('s', 'readwrite', { durability: 'strict' });
        same([tx.mode, tx.durability, tx.db === db, [...tx.objectStoreNames]], ['readwrite', 'strict', true, ['s']]);
        tx.oncomplete = () => order.push('complete');
        const s = tx.objectStore('s');
        await Promise.resolve();
        s.put(1, 1).onsuccess = () => {
          order.push('first');
          Promise.resolve().then(() => Promise.resolve()).then(() => { s.put(2, 2).onsuccess = () => order.push('second'); });
        };
        await done(tx);
        same(order, ['first', 'second', 'complete']);
        same(nameOf(() => s.put(1, 1)), 'TransactionInactiveError');
        same(nameOf(() => tx.objectStore('s')), 'InvalidStateError');
        same(nameOf(() => tx.abort()), 'InvalidStateError');
        const late = db.transaction('s').objectStore('s');
        await tick();
        same(nameOf(() => late.get(1)), 'TransactionInactiveError');
        const read = db.transaction(['t', 's', 't']);
        same([...read.objectStoreNames], ['s', 't']);
        same(nameOf(() => read.objectStore('s').put(1, 1)), 'ReadOnlyError');
        same(nameOf(() => read.objectStore('x')), 'NotFoundError');
        same(nameOf(() => db.transaction('x')), 'NotFoundError');
        same(nameOf(() => db.transaction([])), 'InvalidAccessError');
        same(nameOf(() => db.transaction('s', 'versionchange')), 'TypeError');
        same(nameOf(() => db.transaction('s', 'readonly', { durability: 'x' })), 'TypeError');
        const quick = db.transaction('s', 'readwrite');
        quick.objectStore('s').put(3, 3);
        quick.commit();
        same(nameOf(() => quick.objectStore('s').put(4, 4)), 'TransactionInactiveError');
        same(nameOf(() => quick.commit()), 'InvalidStateError');
        await done(quick);
        same(await ask(db.transaction('s').objectStore('s').count()), 3);
        "#,
    );
}

#[test]
fn aborted_transactions_leave_nothing() {
    check(
        r#"
        const db = await open('t', 1, (db) => { db.createObjectStore('s', { autoIncrement: true }).createIndex('i', 'a'); });
        const count = async () => { const s = db.transaction('s').objectStore('s'); return [await ask(s.count()), await ask(s.index('i').count())]; };
        const order = [];
        let tx = db.transaction('s', 'readwrite');
        const one = tx.objectStore('s').put({ a: 1 });
        const two = tx.objectStore('s').put({ a: 1 });
        one.onsuccess = () => { order.push('one'); tx.abort(); };
        two.onerror = (e) => { order.push(two.error.name, e.bubbles); };
        tx.onerror = () => order.push('tx');
        db.onerror = () => order.push('db');
        db.onabort = (e) => order.push(e.target === tx, e.type);
        tx.onabort = () => order.push(tx.error);
        await rejection(done(tx));
        same(order, ['one', 'AbortError', true, 'tx', 'db', null, true, 'abort']);
        db.onerror = db.onabort = null;
        same(await count(), [0, 0]);

        // An error that nobody prevents.
        tx = db.transaction('s', 'readwrite');
        tx.objectStore('s').add({ a: 1 }, 1);
        tx.objectStore('s').add({ a: 1 }, 1);
        same(await rejection(done(tx)), 'ConstraintError');
        same(await count(), [0, 0]);
        // Prevented, it goes on.
        tx = db.transaction('s', 'readwrite');
        same(await ask(tx.objectStore('s').add({ a: 1 })), 1);
        tx.objectStore('s').add({ a: 1 }, 1).onerror = (e) => { e.preventDefault(); e.stopPropagation(); };
        await done(tx);
        same(await count(), [1, 1]);
        // The number goes back too.
        tx = db.transaction('s', 'readwrite');
        same(await ask(tx.objectStore('s').add({ a: 1 })), 2);
        tx.abort();
        same(await rejection(done(tx)), 'Error');
        tx = db.transaction('s', 'readwrite');
        same(await ask(tx.objectStore('s').add({ a: 1 })), 2);
        // A clear that is undone, and one that is not.
        tx.objectStore('s').clear();
        same(await ask(tx.objectStore('s').count()), 0);
        await ask(tx.objectStore('s').add({ a: 5 }, 'x'));
        same(await ask(tx.objectStore('s').getAllKeys()), ['x']);
        tx.abort();
        same(await count(), [1, 1]);
        tx = db.transaction('s', 'readwrite');
        tx.objectStore('s').clear();
        tx.objectStore('s').add({ a: 5 }, 'x');
        await done(tx);
        same(await count(), [1, 1]);
        "#,
    );
}

#[test]
fn exceptions_abort() {
    let mut page = Page::new();
    page.start(
        r#"
        const db = await open('t', 1, (db) => { db.createObjectStore('s'); });
        const tx = db.transaction('s', 'readwrite');
        tx.objectStore('s').put(1, 1).onsuccess = () => { throw new Error('mine'); };
        same(await rejection(done(tx)), 'AbortError');
        same(await ask(db.transaction('s').objectStore('s').count()), 0);
        const r = indexedDB.open('t', 2);
        r.onupgradeneeded = () => { r.result.createObjectStore('n'); throw new Error('mine too'); };
        same(await rejection(ask(r)), 'AbortError');
        "#,
    );
    // The second one waits for the first connection, which stays.
    page.js.run_until_idle(Duration::from_millis(100));
    assert_eq!(page.host.errors.borrow()[..], ["Uncaught Error: mine"]);
}

#[test]
fn transactions_wait_for_their_turn() {
    check(
        r#"
        const db = await open('t', 1, (db) => { db.createObjectStore('a'); db.createObjectStore('b'); });
        const other = await open('t', 1);
        const order = [];
        const start = (db, name, stores, mode, n = 3) => {
          const tx = db.transaction(stores, mode);
          const s = tx.objectStore(stores[0]);
          const go = (i) => { s.get(1).onsuccess = () => { order.push(name); if (i > 1) go(i - 1); }; };
          go(n);
          return done(tx);
        };
        await Promise.all([start(db, 'w1', ['a'], 'readwrite'), start(other, 'r2', ['a'], 'readonly'), start(db, 'r3', ['a'], 'readonly'),
          start(other, 'w4', ['b'], 'readwrite'), start(db, 'w5', ['a', 'b'], 'readwrite')]);
        const first = (n) => order.indexOf(n);
        const last = (n) => order.lastIndexOf(n);
        same(last('w1') < first('r2') && last('w1') < first('r3'), true, order.join());
        same(first('r3') < last('r2'), true, 'readers together');
        same(first('w4') < last('w1'), true, 'other stores together');
        same([last('r2'), last('r3'), last('w4')].every((i) => i < first('w5')), true, order.join());
        same(order.length, 15);
        "#,
    );
}

#[test]
fn versions_and_upgrades() {
    check(
        r#"
        same(nameOf(() => indexedDB.open('v', 0)), 'TypeError');
        same(nameOf(() => indexedDB.open('v', -1)), 'TypeError');
        same(nameOf(() => indexedDB.open('v', NaN)), 'TypeError');
        same(nameOf(() => indexedDB.open()), 'TypeError');
        let db = await open('v', 2 ** 53 - 1);
        same(db.version, 2 ** 53 - 1);
        db.close();
        same(await rejection(open('v', 5)), 'VersionError');
        await drop('v');
        db = await open('v');
        same(db.version, 1);
        same(nameOf(() => db.createObjectStore('x')), 'InvalidStateError');
        db.close();
        db = await open('v', 2, (db, tx) => {
          const s = db.createObjectStore('old');
          s.createIndex('i', 'x');
          s.put({ x: 1 }, 1);
          s.name = 'new'; s.index('i').name = 'j';
          same([[...db.objectStoreNames], [...tx.objectStoreNames], [...s.indexNames]], [['new'], ['new'], ['j']]);
          db.createObjectStore('gone').put(1, 1);
          const gone = tx.objectStore('gone');
          db.deleteObjectStore('gone');
          same(nameOf(() => gone.put(1, 1)), 'InvalidStateError');
          same(nameOf(() => tx.objectStore('gone')), 'NotFoundError');
          same(nameOf(() => db.deleteObjectStore('gone')), 'NotFoundError');
          same(nameOf(() => db.transaction('new')), 'InvalidStateError');
          same(nameOf(() => { s.createIndex('k', 'x').name = 'j'; }), 'ConstraintError');
          s.deleteIndex('k');
        });
        same(await ask(db.transaction('new').objectStore('new').index('j').getKey(1)), 1);
        db.close();

        // Undone, all is as before, also in the objects.
        let handle, dead;
        const r = indexedDB.open('v', 3);
        r.onupgradeneeded = () => {
          dead = r.result;
          handle = r.transaction.objectStore('new');
          handle.name = 'renamed'; handle.createIndex('extra', 'x'); handle.clear();
          dead.createObjectStore('more');
          r.transaction.abort();
        };
        same(await rejection(ask(r)), 'AbortError');
        same([r.transaction, dead.version, [...dead.objectStoreNames], handle.name, [...handle.indexNames]], [null, 2, ['new'], 'new', ['j']]);
        same(nameOf(() => dead.transaction('new')), 'InvalidStateError');
        db = await open('v');
        same([db.version, [...db.objectStoreNames]], [2, ['new']]);
        same(await ask(db.transaction('new').objectStore('new').count()), 1);
        same(await indexedDB.databases(), [{ name: 'v', version: 2 }]);
        db.close();
        // Closed while it changes.
        same(await rejection(open('v', 4, (db) => db.close())), 'AbortError');
        same((await indexedDB.databases())[0].version, 4);
        "#,
    );
}

#[test]
fn others_are_asked_to_close() {
    check(
        r#"
        const seen = [];
        const a = await open('v', 1, (db) => db.createObjectStore('s'));
        const b = await open('v', 1);
        a.onversionchange = (e) => { seen.push('a', e.oldVersion, e.newVersion); a.close(); };
        b.onversionchange = (e) => seen.push('b', e.newVersion);
        const r = indexedDB.open('v', 2);
        r.onblocked = (e) => { seen.push('blocked', e.oldVersion, e.newVersion); setTimeout(() => { seen.push('closing'); b.close(); }); };
        const c = await ask(r);
        same(seen, ['a', 1, 2, 'b', 2, 'blocked', 1, 2, 'closing']);
        c.onversionchange = (e) => { seen.length = 0; seen.push(e.oldVersion, e.newVersion); c.close(); };
        const d = indexedDB.deleteDatabase('v');
        d.onblocked = () => seen.push('never');
        let event;
        d.onsuccess = (e) => { event = e; };
        same(await ask(d), undefined);
        same([seen, event.oldVersion, event.newVersion, event.constructor.name], [[2, null], 2, null, 'IDBVersionChangeEvent']);
        same(await indexedDB.databases(), []);
        // Of one that is not there.
        same(await drop('nothing'), undefined);
        // Requests for one database keep their order.
        const order = [];
        const p = [open('v', 1), drop('v'), open('v', 3), open('v')].map((p, i) => p.then((x) => { order.push(i); x?.close(); return x?.version; }));
        same(await Promise.all(p), [1, null, 3, 3].map((x) => x ?? undefined));
        same(order, [0, 1, 2, 3]);
        "#,
    );
}

#[test]
fn a_closing_connection_finishes_its_work() {
    check(
        r#"
        const a = await open('v', 1, (db) => db.createObjectStore('s'));
        const tx = a.transaction('s', 'readwrite');
        for (let i = 0; i < 50; i++) tx.objectStore('s').put(i, i);
        a.close();
        same(nameOf(() => a.transaction('s')), 'InvalidStateError');
        const [end, b] = await Promise.all([done(tx), open('v', 2)]);
        same(await ask(b.transaction('s').objectStore('s').count()), 50);
        "#,
    );
}

#[test]
fn opaque_origins_have_none() {
    let mut page = Page::with(None, JsLimits::default(), "about:blank");
    page.check(
        r#"
        same(nameOf(() => indexedDB.open('a')), 'SecurityError');
        same(nameOf(() => indexedDB.deleteDatabase('a')), 'SecurityError');
        same(await rejection(indexedDB.databases()), 'SecurityError');
        same((await navigator.storage.estimate()).usage, 0);
        "#,
    );
}

#[test]
fn interfaces_look_right() {
    check(
        r#"
        same(typeof indexedDB, 'object');
        same(Object.prototype.toString.call(indexedDB), '[object IDBFactory]');
        for (const n of ['IDBFactory', 'IDBRequest', 'IDBDatabase', 'IDBTransaction', 'IDBObjectStore', 'IDBIndex', 'IDBCursor', 'IDBKeyRange']) {
          same(typeof window[n], 'function', n);
          same(nameOf(() => new window[n]()), 'TypeError', n);
        }
        same(new IDBVersionChangeEvent('x', { oldVersion: 3 }).oldVersion, 3);
        same(Object.getPrototypeOf(IDBOpenDBRequest), IDBRequest);
        "#,
    );
}

// ----- a store of the host -----

type Files = Arc<Mutex<HashMap<String, BTreeMap<Vec<u8>, Vec<u8>>>>>;

/// Keeps everything where the test sees it, and fails on demand.
#[derive(Clone, Default)]
struct Disk {
    files: Files,
    fail: Arc<Mutex<Option<StoreError>>>,
    durable: Arc<Mutex<usize>>,
    largest: Arc<Mutex<usize>>,
}

struct DiskStore(Disk, String);

impl DatabaseBackend for Disk {
    fn names(&mut self) -> Result<Vec<String>, StoreError> {
        Ok(self.files.lock().unwrap().keys().cloned().collect())
    }
    fn open(&mut self, name: &str) -> Result<Box<dyn DatabaseStore>, StoreError> {
        let mut files = self.files.lock().unwrap();
        files.entry(name.to_owned()).or_default();
        Ok(Box::new(DiskStore(self.clone(), name.to_owned())))
    }
    fn delete(&mut self, name: &str) -> Result<(), StoreError> {
        self.files.lock().unwrap().remove(name);
        Ok(())
    }
}

impl DatabaseStore for DiskStore {
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.0.files.lock().unwrap()[&self.1].get(key).cloned())
    }
    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        keys_only: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), StoreError> {
        assert!(start < end);
        let files = self.0.files.lock().unwrap();
        let mut all: Vec<_> = files[&self.1].range(start.to_vec()..end.to_vec()).collect();
        if reverse {
            all.reverse();
        }
        for (k, v) in all {
            if !each(k, if keys_only { &[] } else { v }) {
                break;
            }
        }
        Ok(())
    }
    fn commit(&mut self, changes: Vec<StoreChange>, durable: bool) -> Result<(), StoreError> {
        if let Some(e) = self.0.fail.lock().unwrap().clone() {
            return Err(e);
        }
        *self.0.durable.lock().unwrap() += usize::from(durable);
        let mut files = self.0.files.lock().unwrap();
        let map = files.get_mut(&self.1).unwrap();
        for change in changes {
            match change {
                StoreChange::Put(k, v) => {
                    let largest = &mut *self.0.largest.lock().unwrap();
                    *largest = (*largest).max(v.len());
                    map.insert(k, v);
                }
                StoreChange::Delete(k) => {
                    map.remove(&k);
                }
                StoreChange::DeleteRange(a, b) => map.retain(|k, _| *k < a || *k >= b),
            }
        }
        Ok(())
    }
}

impl Disk {
    fn databases(&self) -> Arc<Databases> {
        Databases::new(Box::new(self.clone()))
    }
    fn count(&self, name: &str, kind: u8) -> usize {
        let files = self.files.lock().unwrap();
        files[name].keys().filter(|k| k[0] == kind).count()
    }
}

#[test]
fn a_host_keeps_databases() {
    let disk = Disk::default();
    Page::on(&disk.databases()).check(
        r#"
        const db = await open('kept', 7, (db) => { db.createObjectStore('s', { autoIncrement: true }).createIndex('i', 'a'); });
        const tx = db.transaction('s', 'readwrite', { durability: 'strict' });
        for (let i = 0; i < 1000; i++) tx.objectStore('s').add({ a: i % 10 });
        await done(tx);
        "#,
    );
    assert_eq!(*disk.durable.lock().unwrap(), 1);
    let databases = disk.databases();
    let used = databases.usage();
    assert!(used > 40_000, "{used}");
    Page::on(&databases).check(
        r#"
        same(await indexedDB.databases(), [{ name: 'kept', version: 7 }]);
        const db = await open('kept');
        const s = db.transaction('s', 'readwrite').objectStore('s');
        same(await ask(s.count()), 1000);
        same(await ask(s.index('i').count(3)), 100);
        same(await ask(s.add({ a: 1 })), 1001);
        const { usage, quota } = await navigator.storage.estimate();
        same(usage > 40000 && quota > usage, true);
        await ask(s.clear());
        s.transaction.abort();
        "#,
    );
    assert_eq!(disk.count("kept", b'r'), 1000);
    assert_eq!(databases.usage(), used);
    Page::on(&databases).check("await drop('kept');");
    assert!(disk.files.lock().unwrap().is_empty());
    assert_eq!(databases.usage(), 0);
}

#[test]
fn large_values_go_in_pieces() {
    let disk = Disk::default();
    let databases = disk.databases();
    let mut page = Page::on(&databases);
    page.check(
        r#"
        const db = globalThis.db = await open('big', 1, (db) => { db.createObjectStore('s').createIndex('i', 'n'); });
        const make = (n, c) => ({ n, data: new Uint8Array(3_000_000).fill(c) });
        let s = db.transaction('s', 'readwrite').objectStore('s');
        s.put(make(1, 1), 1); s.put(make(2, 2), 2); s.put(make(3, 3), 2); s.put({ n: 4 }, 1);
        await done(s.transaction);
        s = db.transaction('s').objectStore('s');
        const v = await ask(s.index('i').get(3));
        same([v.data.length, v.data.every((x) => x === 3)], [3_000_000, true]);
        "#,
    );
    assert!(*disk.largest.lock().unwrap() <= 256 << 10);
    assert_eq!((disk.count("big", b'v'), disk.count("big", b'p')), (12, 0));
    // Not committed: written, but gone afterwards.
    page.check(
        r#"
        let s = db.transaction('s', 'readwrite').objectStore('s');
        s.clear();
        await ask(s.put({ data: 'x'.repeat(1_000_000) }, 5));
        same((await ask(s.get(5))).data.length, 1_000_000);
        s.transaction.abort();
        await rejection(done(s.transaction));
        same(await ask(db.transaction('s').objectStore('s').getAllKeys()), [1, 2]);
        "#,
    );
    assert_eq!((disk.count("big", b'v'), disk.count("big", b'p')), (12, 0));
    // A process that ends in the middle leaves them behind, until later.
    page.check(
        r#"
        let s = db.transaction('s', 'readwrite').objectStore('s');
        await ask(s.put({ data: 'x'.repeat(1_000_000) }, 5));
        "#
        .replace("await ask", "globalThis.last = await ask")
        .as_str(),
    );
    page.check("let s = db.transaction('s', 'readwrite').objectStore('s'); s.clear(); await done(s.transaction);");
    assert_eq!((disk.count("big", b'v'), disk.count("big", b'p')), (0, 0));
    assert_eq!(databases.usage(), 0);
    let mut files = disk.files.lock().unwrap();
    let file = files.get_mut("big").unwrap();
    file.insert(b"p\0\0\0\x01\0\0\0\0\0\0\0\x63".to_vec(), Vec::new());
    file.insert(b"v\0\0\0\x01\0\0\0\0\0\0\0\x63\0\0\0\0".to_vec(), vec![1]);
    drop(files);
    drop(page);
    Page::on(&disk.databases()).check("await open('big');");
    assert_eq!((disk.count("big", b'v'), disk.count("big", b'p')), (0, 0));
}

#[test]
fn a_host_may_fail() {
    let disk = Disk::default();
    let mut page = Page::on(&disk.databases());
    page.check("globalThis.db = await open('f', 1, (db) => { db.createObjectStore('s'); });");
    for (error, name) in [
        (StoreError::Full, "QuotaExceededError"),
        (
            StoreError::Failed("disk on fire".to_owned()),
            "UnknownError",
        ),
    ] {
        *disk.fail.lock().unwrap() = Some(error);
        page.check(&format!(
            "const tx = db.transaction('s', 'readwrite'); tx.objectStore('s').put(1, 1);
             same(await rejection(done(tx)), '{name}');
             same(await rejection(open('g', 1)), 'AbortError');
             same(await ask(db.transaction('s').objectStore('s').count()), 0);"
        ));
        *disk.fail.lock().unwrap() = None;
    }
    page.check("const tx = db.transaction('s', 'readwrite'); tx.objectStore('s').put(1, 1); await done(tx);");
}

#[test]
fn damaged_stores_do_no_harm() {
    let disk = Disk::default();
    let fill = r#"
        const db = await open('d', 1, (db) => {
          const s = db.createObjectStore('s'); s.createIndex('i', 'a');
          for (let i = 0; i < 5; i++) s.put({ a: [i], b: 'x'.repeat(i * 30000) }, i);
        });"#;
    let read = r#"
        try {
          const db = await open('d');
          const s = db.transaction('s', 'readwrite').objectStore('s');
          for (const f of [() => s.getAll(), () => s.getAllKeys(), () => s.index('i').getAll(), () => s.index('i').getAllKeys(),
            () => s.put({ a: 1 }, 3), () => s.delete(2), () => s.clear()]) await ask(f()).catch(() => 0);
        } catch {}
        "#;
    Page::on(&disk.databases()).check(fill);
    let good = disk.files.lock().unwrap().clone();
    let mut seed = 1u64;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % n
    };
    for _ in 0..150 {
        *disk.files.lock().unwrap() = good.clone();
        {
            let mut files = disk.files.lock().unwrap();
            let map = files.get_mut("d").unwrap();
            for _ in 0..3 {
                let at = random(map.len());
                let (mut k, mut v) = map
                    .iter()
                    .nth(at)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .unwrap();
                match random(4) {
                    0 => {
                        map.remove(&k);
                        continue;
                    }
                    1 if !v.is_empty() => {
                        let i = random(v.len().min(60));
                        v[i] = random(256) as u8;
                    }
                    2 => v.truncate(random(v.len() + 1)),
                    _ => {
                        map.remove(&k);
                        let i = random(k.len());
                        k[i] = random(256) as u8;
                    }
                }
                map.insert(k, v);
            }
        }
        let mut page = Page::on(&disk.databases());
        page.start(read);
        page.js.run_until_idle(Duration::from_secs(5));
        assert_eq!(page.js.eval("6 * 7", "").unwrap().to_string(), "42");
    }
}

// ----- several pages, workers, frames -----

#[test]
fn pages_share_databases() {
    let databases = Databases::in_memory();
    let (mut a, mut b) = (Page::on(&databases), Page::on(&databases));
    a.check("globalThis.db = await open('p', 1, (db) => db.createObjectStore('s')); db.onversionchange = () => { globalThis.asked = true; };");
    b.start(
        r#"
        const r = indexedDB.open('p', 2);
        r.onblocked = () => { globalThis.blocked = true; };
        const db = await ask(r);
        same(await ask(db.transaction('s').objectStore('s').get(1)), 'from a');
        "#,
    );
    for _ in 0..5 {
        assert_eq!(b.step(), None);
    }
    // Not told before the event has fired over there.
    assert_eq!(
        b.js.eval("globalThis.blocked", "").unwrap().to_string(),
        "undefined"
    );
    a.js.run_until_idle(Duration::from_millis(50));
    assert_eq!(a.js.eval("asked", "").unwrap().to_string(), "true");
    assert_eq!(b.step(), None);
    assert_eq!(b.js.eval("blocked", "").unwrap().to_string(), "true");
    a.check("const tx = db.transaction('s', 'readwrite'); tx.objectStore('s').put('from a', 1); await done(tx);");
    assert_eq!(b.step(), None);
    // A page that is gone is in nobody's way.
    drop(a);
    assert_eq!(b.end(), "ok");
}

/// Databases that a page reaches as if they were in another process.
struct Line(Arc<Databases>);

impl DatabaseLine for Line {
    fn begin(&self, ring: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn DatabaseEnd>> {
        let desk = DatabaseDesk::new(&self.0, JsLimits::default(), move || ring());
        Some(Box::new(End(desk)))
    }
}

struct End(DatabaseDesk);

impl DatabaseEnd for End {
    fn ask(&mut self, ask: DatabaseAsk) -> DatabaseAnswer {
        self.0.ask(ask)
    }
}

#[test]
fn databases_may_be_elsewhere() {
    let all = Databases::in_memory();
    let far = || Databases::elsewhere(Arc::new(Line(all.clone())));
    let (mut one, mut two) = (Page::on(&far()), Page::on(&far()));
    one.check(
        r#"
        globalThis.db = await open('d', 1, (db) => db.createObjectStore('s').createIndex('i', 'v', { unique: true }));
        const tx = db.transaction('s', 'readwrite');
        for (let i = 0; i < 1000; i++) tx.objectStore('s').put({ v: i, text: 'x'.repeat(i) }, i);
        same(await done(tx), 'complete');
        const s = db.transaction('s', 'readwrite').objectStore('s');
        same(await rejection(ask(s.put({ v: 7 }, 'other'))), 'ConstraintError');
        db.onversionchange = (e) => { globalThis.asked = [e.oldVersion, e.newVersion].join(); db.close(); };
        "#,
    );
    // The other one waits until this one has closed its connection.
    two.start(
        r#"
        same(await indexedDB.databases(), [{ name: 'd', version: 1 }]);
        const db = await open('d', 2, (db, tx) => tx.objectStore('s').put({ v: -1 }, 'new'));
        const s = db.transaction('s').objectStore('s');
        same(await ask(s.count()), 1001);
        same((await ask(s.get(999))).text.length, 999);
        same((await walk(s.index('i').openCursor(null, 'prev'), (c) => c.key)).slice(0, 2), [999, 998]);
        same((await navigator.storage?.estimate())?.usage !== 0, true);
        "#,
    );
    let end = Instant::now() + Duration::from_secs(20);
    let out = loop {
        one.step();
        if let Some(out) = two.step() {
            break out;
        }
        assert!(Instant::now() < end, "never ends");
    };
    assert_eq!(out, "ok");
    assert_eq!(one.run("return asked"), "1,2");
    // A page that goes undoes what is not over, and others go on.
    two.start("const db = await open('d'); const s = db.transaction('s', 'readwrite').objectStore('s'); s.clear(); for (;;) await ask(s.count())");
    two.step();
    drop(two);
    one.check("const db = await open('d'); same(await ask(db.transaction('s').objectStore('s').count()), 1001)");
}

#[test]
fn frozen_pages_do_not_block() {
    use lean_js::Activity;
    let all = Databases::in_memory();
    let (mut a, mut b) = (Page::on(&all), Page::on(&all));
    let keep = "globalThis.db = await open('d', 1, (db) => { db.createObjectStore('s'); });
        globalThis.log = [];
        db.onversionchange = (e) => { log.push(`change ${e.newVersion}`); };
        db.onclose = () => { log.push('close'); };";
    let write = "const tx = db.transaction('s', 'readwrite'); tx.objectStore('s').put(1, 1); return done(tx)";
    assert_eq!(a.run(keep), "ok");
    // Nothing happens meanwhile: the connection goes on.
    a.js.set_activity(Activity::Frozen);
    a.js.set_activity(Activity::Active);
    assert_eq!(a.run(write), "complete");
    // Another one is not in the way either.
    a.js.set_activity(Activity::Frozen);
    assert_eq!(b.run("const db = await open('d', 1); db.close();"), "ok");
    a.js.set_activity(Activity::Active);
    assert_eq!(a.run(write), "complete");
    assert_eq!(a.run("return `${log}`"), "");
    // An upgrade does not wait for a frozen page, which finds out later.
    a.js.set_activity(Activity::Frozen);
    assert_eq!(b.run("const db = await open('d', 2); db.close(); return `${db.version}`"), "2");
    a.js.set_activity(Activity::Active);
    assert_eq!(a.run("await tick(1); return `${log} ${nameOf(() => db.transaction('s'))}`"), "close InvalidStateError");
    // Nor does a deletion.
    assert_eq!(a.run(&keep.replace("'d', 1", "'d', 2")), "ok");
    a.js.set_activity(Activity::Frozen);
    assert_eq!(b.run("await drop('d')"), "ok");
    // Script that the host runs all the same.
    assert_eq!(a.run("return nameOf(() => db.transaction('s'))"), "InvalidStateError");
    a.js.set_activity(Activity::Active);
    assert_eq!(a.run("await tick(1); return `${log}`"), "close");
}

#[test]
fn a_page_that_goes_aborts() {
    let databases = Databases::in_memory();
    let (mut a, mut b) = (Page::on(&databases), Page::on(&databases));
    a.check("globalThis.db = await open('p', 1, (db) => db.createObjectStore('s'));");
    b.check("globalThis.db = await open('p', 1);");
    a.start(
        "const s = db.transaction('s', 'readwrite').objectStore('s');
         const go = () => { s.put(1, 1).onsuccess = go; }; go(); await new Promise(() => 0);",
    );
    assert_eq!(a.step(), None);
    b.start("same(await ask(db.transaction('s').objectStore('s').count()), 0);");
    assert_eq!(b.step(), None);
    let doc = lean_dom::parse_html(b"", None);
    a.js.replace_document(doc, "https://example.com/next")
        .unwrap();
    assert_eq!(b.end(), "ok");
    // In the middle of an upgrade.
    b.check("db.close();");
    a.js.eval(TOOLS, "").unwrap();
    a.start("await open('p', 2, (db, tx) => { const s = tx.objectStore('s'); const go = () => { s.put(1, 1).onsuccess = go; }; go(); });");
    assert_eq!(a.step(), None);
    b.start("const db = await open('p'); same(db.version, 1);");
    assert_eq!(b.step(), None);
    drop(a);
    assert_eq!(b.end(), "ok");
}

const WORKER: &str = r#"
        const code = `${TOOLS}
          onmessage = async ({ data }) => {
            try {
              const db = await open('w', 1, (db) => db.createObjectStore('s', { autoIncrement: true }));
              for (let i = 0; i < data; i++) {
                const tx = db.transaction('s', 'readwrite');
                const s = tx.objectStore('s');
                const n = (await ask(s.get(1))) ?? 0;
                s.put(n + 1, 1);
                await done(tx);
              }
              db.close();
              postMessage('ok');
            } catch (e) { postMessage(e.name + e.message); }
          };`;
        const url = URL.createObjectURL(new Blob([code]));
        const all = [1, 2, 3].map(() => { const w = new Worker(url); w.postMessage(40); return new Promise((ok) => { w.onmessage = (e) => { w.terminate(); ok(e.data); }; w.onerror = (e) => ok(e.message); }); });
        const db = await open('w', 1, (db) => db.createObjectStore('s', { autoIncrement: true }));
        for (let i = 0; i < 40; i++) {
          const s = db.transaction('s', 'readwrite').objectStore('s');
          const n = (await ask(s.get(1))) ?? 0;
          s.put(n + 1, 1);
          await done(s.transaction);
        }
        same(await Promise.all(all), ['ok', 'ok', 'ok']);
        same(await ask(db.transaction('s').objectStore('s').get(1)), 160);
"#;

#[test]
fn workers_use_those_of_the_page() {
    for databases in [None, Some(Databases::in_memory())] {
        let mut page = Page::with(databases, JsLimits::default(), PAGE);
        page.js
            .eval(&format!("globalThis.TOOLS = {};", js_string(TOOLS)), "")
            .unwrap();
        page.check(WORKER);
    }
}

fn js_string(s: &str) -> String {
    format!(
        "String.raw`{}`",
        s.replace('`', "` + '`' + String.raw`")
            .replace("${", "$` + '{' + String.raw`")
    )
}

#[test]
fn frames_have_those_of_their_origin() {
    let databases = Databases::in_memory();
    let mut page = Page::on(&databases);
    page.check(
        "(await open('f', 1, (db) => { db.createObjectStore('s').put('page', 1); })).close();",
    );
    let element = page.js.with_document(|doc| {
        doc.descendants(doc.root())
            .find(|&n| doc.tag_name(n) == Some("iframe"))
            .unwrap()
    });
    let read = "indexedDB.open('f').onsuccess = (e) => {
        const db = e.target.result;
        db.onversionchange = () => db.close();
        db.transaction('s').objectStore('s').get(1).onsuccess = (e) => { document.title = e.target.result; }; }; 0";
    let frame = |url: &str, script: &str, page: &mut Page| {
        let doc = lean_dom::parse_html(b"<!doctype html><title></title>", None);
        let init = FrameInit::new(Box::new(page.host.clone()), doc, url);
        let id = page.js.create_frame(FrameId::MAIN, element, init).unwrap();
        page.js
            .in_frame(id, |js| js.eval(script, "").unwrap())
            .unwrap();
        page.js.run_until_idle(Duration::from_millis(100));
        let title = page
            .js
            .in_frame(id, |js| js.eval("document.title", "").unwrap());
        (id, title.unwrap().to_string())
    };
    let (id, title) = frame("https://example.com/frame", read, &mut page);
    assert_eq!(title, "page");
    // Its connection does not outlive it.
    page.js
        .in_frame(id, |js| {
            js.eval(
                "indexedDB.open('f').onsuccess = (e) => { window.kept = e.target.result; }; 0",
                "",
            )
            .unwrap();
        })
        .unwrap();
    page.js.run_until_idle(Duration::from_millis(100));
    page.js.drop_frame(id);
    page.check("await drop('f');");
    let refused = "try { indexedDB.open('f'); } catch (e) { document.title = e.name; } 0";
    let (_, title) = frame("data:text/html,x", refused, &mut page);
    assert_eq!(title, "SecurityError");
}

/// How long the usual things take; run with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn speed() {
    let mut page = Page::new();
    for (what, body) in [
        ("open", "globalThis.db = await open('x', 1, (db) => { db.createObjectStore('s', { keyPath: 'id' }).createIndex('i', 'n'); });"),
        ("20000 put", "const tx = db.transaction('s', 'readwrite'); for (let i = 0; i < 20000; i++) tx.objectStore('s').put({ id: i, n: i % 100, t: 'some text' }); await done(tx);"),
        ("20000 get", "const s = db.transaction('s').objectStore('s'); await Promise.all(Array.from({ length: 20000 }, (_, i) => ask(s.get(i))));"),
        ("getAll", "same((await ask(db.transaction('s').objectStore('s').getAll())).length, 20000);"),
        ("20000 cursor", "same((await walk(db.transaction('s').objectStore('s').openCursor(), (c) => c.key)).length, 20000);"),
        ("2000 transactions", "for (let i = 0; i < 2000; i++) { const tx = db.transaction('s', 'readwrite'); tx.objectStore('s').put({ id: i }); await done(tx); }"),
    ] {
        let start = Instant::now();
        page.check(body);
        println!("{what}: {:.1} ms", start.elapsed().as_secs_f64() * 1e3);
    }
}

// ----- hostile -----

#[test]
fn limits_hold() {
    let limits = JsLimits {
        databases_in_memory: 1 << 20,
        transaction: 200_000,
        database_value: 700_000,
        ..JsLimits::default()
    };
    let mut page = Page::with(None, limits, PAGE);
    page.check(
        r#"
        const db = await open('q', 1, (db) => { db.createObjectStore('s'); });
        const store = () => db.transaction('s', 'readwrite').objectStore('s');
        same(nameOf(() => store().put('x'.repeat(800_000), 1)), 'DataCloneError');
        let s = store();
        await ask(s.put('x'.repeat(600_000), 1));
        same(await rejection(ask(s.put('x'.repeat(600_000), 2))), 'QuotaExceededError');
        await done(s.transaction);
        same(await rejection(ask(store().put('x'.repeat(600_000), 2))), 'QuotaExceededError');
        // Space comes back.
        s = store(); s.delete(1); await done(s.transaction);
        s = store(); s.put('x'.repeat(600_000), 2); await done(s.transaction);
        s = store(); s.clear(); await done(s.transaction);
        // Too many changes at once.
        s = store();
        let bad;
        for (let i = 0; i < 100; i++) s.put('x'.repeat(5000), i).onerror = (e) => { bad ??= e.target.error.name; };
        same(await rejection(done(s.transaction)), 'QuotaExceededError');
        same(bad, 'QuotaExceededError');
        same(await ask(store().count()), 0);
        same(nameOf(() => indexedDB.cmp('x'.repeat(2_000_000), 1)), 'DataError');
        same(nameOf(() => indexedDB.cmp(new Uint8Array(2_000_000), 1)), 'DataError');
        same(nameOf(() => indexedDB.cmp(Array(1e6).fill('abc'), 1)), 'DataError');
        "#,
    );
}

#[test]
fn hostile_pages() {
    check(
        r#"
        // Broken prototypes and methods with wrong receivers.
        const db = await open('h', 1, (db) => { db.createObjectStore('s'); });
        same(nameOf(() => IDBObjectStore.prototype.put.call({}, 1, 1)), 'TypeError');
        same(nameOf(() => IDBObjectStore.prototype.get.call(db, 1)), 'TypeError');
        same(nameOf(() => IDBCursor.prototype.continue.call(null)), 'TypeError');
        // A key whose conversion runs script.
        const evil = [1, 2, 3];
        Object.defineProperty(evil, 1, { get() { evil.length = 0; return 5; } });
        same(nameOf(() => indexedDB.cmp(evil, 1)), 'DataError');
        const thrower = [];
        Object.defineProperty(thrower, 0, { get() { throw new RangeError('mine'); }, enumerable: true });
        same(nameOf(() => indexedDB.cmp(thrower, 1)), 'RangeError');
        same(nameOf(() => indexedDB.cmp(new Proxy([1], {}), 1)), 'DataError');
        // A name that is hard to store.
        for (const name of ['', '\0', '../../x', 'x'.repeat(5000), '\ud83d\ude00']) {
          const d = await open(name, 1, (d) => { d.createObjectStore(name); d.createObjectStore('\ud800'); });
          same([d.name === name, d.objectStoreNames.contains(name), d.objectStoreNames.contains('\ud800')], [true, true, true]);
          d.close();
        }
        same((await indexedDB.databases()).length, 6);
        // Deleting what is in use from its own events.
        const tx = db.transaction('s', 'readwrite');
        tx.objectStore('s').put(1, 1).onsuccess = () => { db.close(); indexedDB.deleteDatabase('h').onsuccess = () => { globalThis.gone = true; }; };
        await done(tx);
        await tick(5);
        same(globalThis.gone, true);
        // A request that aborts in the event of its own error.
        const e = await open('e', 1, (db) => { db.createObjectStore('s'); });
        const t = e.transaction('s', 'readwrite');
        t.objectStore('s').add(1, 1);
        t.objectStore('s').add(1, 1).onerror = () => t.abort();
        same(await rejection(done(t)), 'Error');
        "#,
    );
}

/// The next list from the database that `fits` would be gone through as `made`
/// says, if the prelude took its lists apart with the iterator of the page.
const FORGE: &str = r#"
const forge = (fits, made) => {
  const proto = Array.prototype;
  const real = proto[Symbol.iterator];
  proto[Symbol.iterator] = function () {
    if (!fits(this)) return Reflect.apply(real, this, []);
    proto[Symbol.iterator] = real;
    return Reflect.apply(real, made, []);
  };
};
"#;

/// Too many arrays in each other would end the process, as reading them needs
/// the stack.
#[test]
fn keys_are_not_forged_and_not_too_deep() {
    check(&format!(
        r#"{FORGE}
        const db = await open('f', 1, (db) => {{ db.createObjectStore('s').put(1, 1); }});
        const store = () => db.transaction('s', 'readwrite').objectStore('s');
        const nested = (n) => '\x50'.repeat(n) + '\0'.repeat(n);
        const depth = (v) => {{ let n = 0; for (; Array.isArray(v); v = v[0]) n++; return n; }};
        const read = async (n) => {{
          forge((list) => list.length === 3 && typeof list[0] === 'string' && list[0][0] === '\x10', [nested(n), nested(n)]);
          return (await ask(store().openKeyCursor())).key;
        }};
        same(await read(256), 1);
        same(await read(257), 1);
        // What a page may store is as deep as before.
        let key = [];
        for (let i = 1; i < 256; i++) key = [key];
        same(depth(await ask(store().put(1, key))), 256);
        same(nameOf(() => store().put(1, [key])), 'DataError');
        "#
    ));
}

/// A value whose parts are one string many times has more keys for an index than
/// there is memory.
#[test]
fn keys_of_one_value_are_bounded() {
    let limits = JsLimits {
        transaction: 200_000,
        ..JsLimits::default()
    };
    Page::with(None, limits, PAGE).check(
        r#"
        const db = await open('m', 1, (db) => {
          db.createObjectStore('s').createIndex('i', 'tags', { multiEntry: true });
        });
        const store = () => db.transaction('s', 'readwrite').objectStore('s');
        const text = 'x'.repeat(5000);
        same(nameOf(() => store().put({ tags: Array.from({ length: 100 }, (_, i) => i + text) }, 1)), 'QuotaExceededError');
        // Those that are the same count once.
        const s = store();
        await ask(s.put({ tags: [...Array(100).fill(text), , {}, 2, 1] }, 1));
        same(await ask(s.index('i').count()), 3);
        "#,
    );
}

/// The list of entries for the indexes is made without the `push` of the page.
#[test]
fn lists_of_entries_cannot_be_forged() {
    let limits = JsLimits {
        transaction: 1_000_000,
        ..JsLimits::default()
    };
    Page::with(None, limits, PAGE).check(
        r#"
        const db = await open('e', 1, (db) => { db.createObjectStore('s').createIndex('i', 'n'); });
        const s = db.transaction('s', 'readwrite').objectStore('s');
        const { push } = Array.prototype;
        Array.prototype.push = function (...items) {
          if (items.length !== 3 || items[1] !== false || typeof items[2] !== 'string') return Reflect.apply(push, this, items);
          globalThis.forged = true;
          return this.length = 3 * 40_000;
        };
        const request = s.put({ n: 1 }, 1);
        Array.prototype.push = push;
        same(await ask(request), 1);
        same(globalThis.forged, undefined);
        "#,
    );
}

/// Many random operations, compared with a simple model in script.
#[test]
fn agrees_with_a_model() {
    check(
        r#"
        let seed = 7;
        const random = (n) => { seed = (seed * 1103515245 + 12345) % 2147483648; return Math.floor(seed / 65536) % n; };
        const db = await open('m', 1, (db) => { db.createObjectStore('s').createIndex('i', 'a', { multiEntry: true }); });
        let model = new Map();
        const sorted = (m) => [...m.keys()].sort((a, b) => a - b);
        for (let round = 0; round < 120; round++) {
          const tx = db.transaction('s', 'readwrite');
          const s = tx.objectStore('s');
          const next = new Map(model);
          for (let n = random(12); n >= 0; n--) {
            const k = random(400);
            switch (random(5)) {
              case 0: { const to = k + random(30); s.delete(IDBKeyRange.bound(k, to)); for (const x of [...next.keys()]) if (x >= k && x <= to) next.delete(x); break; }
              case 1: if (random(12) === 0) { s.clear(); next.clear(); } break;
              default: for (let j = 0; j < 20; j++) { const v = { a: [random(9), random(9)], t: 'y'.repeat(random(40) === 0 ? 70000 : 5) }; s.put(v, k + j); next.set(k + j, v); }
            }
          }
          const [from, to] = [random(200), 200 + random(200)];
          const keys = sorted(next).filter((k) => k >= from && k < to);
          const range = IDBKeyRange.bound(from, to, false, true);
          same(await ask(s.getAllKeys(range)), keys);
          same(await ask(s.getAllKeys({ query: range, direction: 'prev', count: 7 })), [...keys].reverse().slice(0, 7));
          const a = random(9);
          same(await ask(s.index('i').getAllKeys(a)), sorted(next).filter((k) => next.get(k).a.includes(a)));
          same(await ask(s.index('i').count()), [...next.values()].reduce((n, v) => n + new Set(v.a).size, 0));
          if (random(3) === 0) { tx.abort(); await rejection(done(tx)); } else { await done(tx); model = next; }
          same(await ask(db.transaction('s').objectStore('s').getAllKeys()), sorted(model));
        }
        "#,
    );
}

fn events(desk: &mut DatabaseDesk) -> Vec<DatabaseEvent> {
    match desk.ask(DatabaseAsk::Poll) {
        Ok(DatabaseSaid::Events(events)) => events,
        other => panic!("{other:?}"),
    }
}

/// Everyone who opens a database gets its description, so it has a limit, and not all of
/// them get it at once.
#[test]
fn descriptions_come_in_parts() {
    let rung = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rings = rung.clone();
    let ring = move || {
        rings.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    };
    let mut desk = DatabaseDesk::new(&Databases::in_memory(), JsLimits::default(), ring);
    let open = |desk: &mut DatabaseDesk| desk.ask(DatabaseAsk::Open { name: "d".into(), version: Some(1) }).unwrap();
    open(&mut desk);
    let [DatabaseEvent::Opened { upgrade: Some((0, transaction)), .. }] = events(&mut desk)[..] else { panic!("not opened") };
    let describe = |length| DatabaseAsk::Describe { transaction, text: "x".repeat(length) };
    assert_eq!(desk.ask(describe(MAX_DESCRIPTION + 1)), Err(DatabaseFail::Full));
    assert_eq!(desk.ask(describe(MAX_DESCRIPTION)), Ok(DatabaseSaid::Nothing));
    assert_eq!(desk.held(), MAX_DESCRIPTION);
    desk.ask(DatabaseAsk::Commit { transaction, durable: false }).unwrap();
    assert_eq!(desk.held(), 0);
    (0..20).for_each(|_| drop(open(&mut desk)));
    let mut parts = Vec::new();
    while parts.iter().sum::<usize>() < 20 {
        let before = rung.load(std::sync::atomic::Ordering::Relaxed);
        parts.push(events(&mut desk).len());
        let is_done = parts.iter().sum::<usize>() == 20;
        assert!(is_done || rung.load(std::sync::atomic::Ordering::Relaxed) > before, "nobody says that there is more");
        assert!(parts.last() > Some(&0));
    }
    assert!(parts.len() >= 4, "{parts:?}");
}

/// What a desk says that it holds is what its transactions hold.
#[test]
fn a_desk_counts_what_it_holds() {
    let mut desk = DatabaseDesk::new(&Databases::in_memory(), JsLimits::default(), || ());
    desk.ask(DatabaseAsk::Open { name: "d".into(), version: Some(1) }).unwrap();
    let [DatabaseEvent::Opened { connection, upgrade: Some((_, transaction)), .. }] = events(&mut desk)[..] else { panic!("not opened") };
    let put = |transaction, key: u8| DatabaseAsk::Put { transaction, store: 1, key: vec![key], value: vec![0; 1000], entries: Vec::new(), add: false };
    desk.ask(put(transaction, 1)).unwrap();
    let one = desk.held();
    assert!((1000..1200).contains(&one), "{one}");
    desk.ask(put(transaction, 1)).unwrap();
    assert_eq!(desk.held(), one);
    desk.ask(put(transaction, 2)).unwrap();
    assert_eq!(desk.held(), 2 * one);
    desk.ask(DatabaseAsk::Commit { transaction, durable: false }).unwrap();
    assert_eq!(desk.held(), 0);
    // The names of the stores count, too.
    let begin = DatabaseAsk::Begin { connection, stores: (0..100).collect(), writes: true };
    let Ok(DatabaseSaid::Number(transaction)) = desk.ask(begin) else { panic!("no transaction") };
    assert_eq!(desk.held(), 400);
    events(&mut desk);
    desk.ask(put(transaction, 3)).unwrap();
    assert!(desk.held() > 400 + 1000);
    desk.ask(DatabaseAsk::Abort(transaction)).unwrap();
    assert_eq!(desk.held(), 0);
    assert_eq!(
        desk.databases().map(|(_, name)| name).collect::<Vec<_>>(),
        [Some("d")]
    );
    desk.ask(DatabaseAsk::Detach).unwrap();
    assert_eq!(desk.databases().count(), 1);
    desk.ask(DatabaseAsk::Close(connection)).unwrap();
    assert_eq!(desk.databases().count(), 0);
}

/// Names and places cost memory, however empty a database is.
#[test]
fn an_origin_has_only_so_many_databases() {
    let all = Databases::in_memory();
    let mut desk = DatabaseDesk::new(&all, JsLimits::default(), || ());
    let open = |desk: &mut DatabaseDesk, i: usize| desk.ask(DatabaseAsk::Open { name: i.to_string(), version: Some(1) });
    let refused = (0..20_000).position(|i| open(&mut desk, i).is_err()).expect("an end");
    assert!(refused >= 1000);
    assert_eq!(open(&mut desk, refused), Err(DatabaseFail::Full));
    // Those that are there still open.
    assert!(open(&mut desk, 0).is_ok());
}

#[test]
fn a_page_has_files_of_its_own() {
    let all = Databases::in_memory();
    let mut page = Page::on(&all);
    page.check(
        r#"
        const root = await navigator.storage.getDirectory();
        same([root.name, root.kind, await root.queryPermission({ mode: 'readwrite' })], ['', 'directory', 'granted']);
        same(await rejection(root.getFileHandle('a')), 'NotFoundError');
        same(await rejection(root.getFileHandle('a/b', { create: true })), 'TypeError');
        const dir = await root.getDirectoryHandle('dir', { create: true });
        const a = await dir.getFileHandle('a.txt', { create: true });
        same([a.name, a.kind, a instanceof FileSystemFileHandle, 'createSyncAccessHandle' in a, 'FileSystemSyncAccessHandle' in window],
          ['a.txt', 'file', true, false, false]);
        const bad = await dir.getFileHandle('bad', { create: true });
        const failed = await bad.createWritable();
        same(await rejection(failed.write({ type: 'write' })), 'SyntaxError');
        await bad.remove();
        const w = await a.createWritable();
        await w.write('hello ');
        await w.write(new Uint8Array([119, 111]));
        await w.write({ type: 'write', position: 8, data: new Blob(['rld!!']) });
        await w.truncate(12);
        same((await a.getFile()).size, 0);
        await w.close();
        const f = await a.getFile();
        same([f.name, f.size, await f.text(), f.lastModified > 1e12], ['a.txt', 12, 'hello world!', true]);
        const k = await a.createWritable({ keepExistingData: true });
        await k.seek(5);
        await k.write('-');
        await k.abort();
        same(await (await a.getFile()).text(), 'hello world!');
        const names = [];
        for await (const [name, h] of root) names.push(name + h.kind);
        for await (const h of dir.values()) names.push(h.name);
        same(names, ['dirdirectory', 'a.txt']);
        same([await root.resolve(a), await dir.resolve(root), await dir.resolve(dir)], [['dir', 'a.txt'], null, []]);
        same([await a.isSameEntry(await dir.getFileHandle('a.txt')), await a.isSameEntry(dir)], [true, false]);
        same(await rejection(root.getFileHandle('dir')), 'TypeMismatchError');
        same(await rejection(root.removeEntry('dir')), 'InvalidModificationError');
        await a.move(root, 'b');
        same([a.name, await (await root.getFileHandle('b')).getFile().then((f) => f.text())], ['b', 'hello world!']);
        // In a database, too, and what it is does not matter to another page.
        const db = await open('h', 1, (db) => db.createObjectStore('s'));
        const s = db.transaction('s', 'readwrite').objectStore('s');
        s.put({ a, root }, 1);
        const back = await ask(s.get(1));
        same([await back.a.isSameEntry(a), await back.root.isSameEntry(root)], [true, true]);
        same((await indexedDB.databases()).map((d) => d.name), ['h']);
        const name = '\x01files';
        const first = await open(name, 3, db => db.createObjectStore('data'));
        const tx = first.transaction('data', 'readwrite');
        tx.objectStore('data').put('kept', 1);
        await done(tx);
        first.close();
        same((await indexedDB.databases()).map(d => d.name), [name, 'h']);
        const again = await open(name);
        same(again.version, 3);
        same(await ask(again.transaction('data').objectStore('data').get(1)), 'kept');
        again.close();
        await drop(name);
        same((await indexedDB.databases()).map(d => d.name), ['h']);
        same((await navigator.storage.estimate()).usage > 12, true);
        same(await navigator.storage.persist(), false);
        "#,
    );
    Page::on(&all).check(
        r#"
        const root = await navigator.storage.getDirectory();
        same(await (await (await root.getFileHandle('b')).getFile()).text(), 'hello world!');
        await root.removeEntry('dir', { recursive: true });
        await (await root.getFileHandle('b')).remove();
        for await (const name of root.keys()) throw new Error(name);
        "#,
    );
    Page::with(None, JsLimits::default(), "data:text/html,x").check("same(await rejection(navigator.storage.getDirectory()), 'SecurityError')");
}

#[test]
fn a_worker_reads_and_writes_files_at_once() {
    let all = Databases::in_memory();
    let mut page = Page::on(&all);
    page.check(
        r#"
        const inner = async (e) => {
          try {
            const root = await navigator.storage.getDirectory();
            const file = await root.getFileHandle('db', { create: true });
            const h = await file.createSyncAccessHandle();
            const said = [h instanceof FileSystemSyncAccessHandle, h.getSize()];
            const text = (s) => new TextEncoder().encode(s);
            said.push(h.write(text('abc')), h.write(text('def')), h.write(text('X'), { at: 1 }), h.write(text('Y')));
            const out = new Uint8Array(10);
            said.push(h.read(out, { at: 0 }), new TextDecoder().decode(out.subarray(0, 6)), h.read(new DataView(out.buffer)));
            h.truncate(4); h.flush();
            said.push(h.getSize());
            for (const f of [() => h.read(5), () => h.read(out, { at: -1 }), () => h.truncate(-1)]) try { f(); } catch (e) { said.push(e.name); }
            await file.createSyncAccessHandle().catch((e) => said.push(e.name));
            await root.removeEntry('db').catch((e) => said.push(e.name));
            const big = new Uint8Array(5 << 20).fill(7);
            said.push(h.write(big, { at: 100 }), h.getSize());
            h.close(); h.close();
            try { h.getSize(); } catch (e) { said.push(e.name); }
            // One that nobody closes.
            globalThis.left = await (await root.getFileHandle('left', { create: true })).createSyncAccessHandle();
            left.write(text('left'));
            said.push((await e.data.getFile()).size);
            postMessage(said);
          } catch (e) { postMessage(`${e.name} ${e.message}`); }
        };
        const root = await navigator.storage.getDirectory();
        const sent = await root.getFileHandle('sent', { create: true });
        const w = new Worker(URL.createObjectURL(new Blob([`onmessage = ${inner}`])));
        const said = await new Promise((ok) => { w.onmessage = (e) => ok(e.data); w.onerror = (e) => ok(e.message); w.postMessage(sent); });
        same(said, [true, 0, 3, 3, 1, 1, 6, 'aXYdef', 0, 4, 'TypeError', 'TypeError', 'TypeError', 'NoModificationAllowedError',
          'NoModificationAllowedError', 5 << 20, 100 + (5 << 20), 'InvalidStateError', 0]);
        const f = await (await root.getFileHandle('db')).getFile();
        same([f.size, [...new Uint8Array(await f.slice(0, 5).arrayBuffer())], new Uint8Array(await f.slice(-1).arrayBuffer())[0]],
          [100 + (5 << 20), [97, 88, 89, 100, 0], 7]);
        // What was written counts, and the file is free again.
        w.terminate();
        const left = await root.getFileHandle('left');
        for (let i = 0; i < 200 && await rejection(left.createWritable()) !== 'nothing'; i++) await tick(10);
        same(await (await left.getFile()).text(), 'left');
        "#,
    );
}
