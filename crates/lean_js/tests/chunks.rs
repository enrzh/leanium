//! Bytes, text and what carries them: encodings, streams, blobs and readers.

mod common;

use std::time::Duration;

use common::{check, page};
use lean_js::JsRuntime;

/// Runs an expression that logs what it finds, with all that it waits for.
#[track_caller]
fn logs(js: &mut JsRuntime, code: &str, wanted: &str) {
    let code = format!("log = []; (async () => {{ {code} }})().catch((e) => log.push('! ' + e)); 0");
    js.eval(&code, "test").expect(&code);
    js.run_until_idle(Duration::from_secs(2));
    check(js, &[("log.join()", wanted)]);
}

#[test]
fn text_in_all_encodings() {
    let (mut js, _) = page("");
    check(
        &mut js,
        &[
            ("['latin1', ' UTF8 ', 'sjis', 'x-gbk', 'ks_c_5601-1987', 'utf-16', 'koi8-ru', 'cp1251'].map((l) => new TextDecoder(l).encoding).join()", "windows-1252,utf-8,shift_jis,gbk,euc-kr,utf-16le,koi8-u,windows-1251"),
            ("try { new TextDecoder('iso-2022-kr') } catch (e) { e.name }", "RangeError"),
            ("try { new TextDecoder('no') } catch (e) { e.name }", "RangeError"),
            // Bytes one at a time give the same text.
            ("bytewise = (label, bytes) => { const d = new TextDecoder(label); let s = ''; for (const b of bytes) s += d.decode(new Uint8Array([b]), { stream: true }); s += d.decode(); return s === new TextDecoder(label).decode(new Uint8Array(bytes)) ? s : 'other ' + s }; bytewise('utf-8', [0xf0, 0x9f, 0x98, 0x80, 0x41, 0xc3, 0xa4, 0xe2, 0x82])", "\u{1f600}A\u{e4}\u{fffd}"),
            ("bytewise('gb18030', [0x81, 0x30, 0x81, 0x30, 0x41, 0xc4, 0xe3])", "\u{80}A\u{4f60}"),
            ("bytewise('utf-16le', [0x3d, 0xd8, 0, 0xde, 0x41, 0])", "\u{1f600}A"),
            ("bytewise('euc-jp', [0x8f, 0xb0, 0xa1, 0xa4, 0xa2])", "\u{4e02}\u{3042}"),
            ("bytewise('iso-2022-jp', [0x41, 0x1b, 0x24, 0x42, 0x24, 0x22, 0x24, 0x24, 0x1b, 0x28, 0x42, 0x42])", "A\u{3042}\u{3044}B"),
            ("bytewise('shift_jis', [0x82, 0xa0, 0x41])", "\u{3042}A"),
            // The mark is only taken away once, and only from Unicode.
            ("const b = new Uint8Array([0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf]); [new TextDecoder().decode(b).length, new TextDecoder('utf-8', { ignoreBOM: true }).decode(b).length, bytewise('utf-8', [0xef, 0xbb, 0xbf, 0x41])].join()", "1,2,A"),
            ("const f = new TextDecoder('utf-8', { fatal: true }); let r = []; try { f.decode(new Uint8Array([0xff])) } catch (e) { r.push(e.name) } r.push(f.decode(new Uint8Array([0x41]))); r.join()", "TypeError,A"),
            ("const t = new Uint8Array(4); JSON.stringify(new TextEncoder().encodeInto('a\u{20ac}\u{20ac}', t)) + t.join()", "{\"read\":2,\"written\":4}97,226,130,172"),
            ("try { new TextEncoder().encodeInto('a', new Uint16Array(1)) } catch (e) { e.name }", "TypeError"),
        ],
    );
}

/// Whatever the bytes are and wherever they are cut, the text is the same.
#[test]
fn text_in_parts() {
    let (mut js, _) = page("");
    check(
        &mut js,
        &[
            (r#"{
      let seed = 7; const rnd = (n) => (seed = (seed * 1103515245 + 12345) & 0x7fffffff, (seed >> 8) % n);
      const pools = { 'utf-8': [0x41,0xe2,0x82,0xac,0xf0,0x9f,0x98,0x80,0xef,0xbb,0xbf,0xc0,0xed,0xa0], 'utf-16le': [0x3d,0xd8,0,0xde,0x41,0xff,0xfe,0xdc], 'utf-16be': [0x3d,0xd8,0,0xde,0x41,0xff,0xfe,0xdc],
        'iso-2022-jp': [0x1b,0x28,0x24,0x42,0x4a,0x49,0x40,0x41,0x30,0x21,0x0e,0x80,0x5c], 'gb18030': [0x81,0x30,0x84,0x31,0x41,0xff,0x80,0xfe,0xa1], gbk: [0x81,0x30,0x84,0x31,0x41,0xff,0x80,0xfe,0xa1], big5: [0x88,0x62,0x64,0xa3,0xa5,0x41,0xff,0x80,0x81],
        'euc-jp': [0x8f,0x8e,0xa1,0xb0,0xfe,0x41,0xff,0xdf], 'shift_jis': [0x81,0x40,0xa0,0xf0,0xfc,0x41,0xb1,0x9f], 'euc-kr': [0x81,0x41,0xb0,0xa1,0xfe,0xff,0x5b,0xc9], 'x-user-defined': [1,0x80,0xff], 'windows-1252': [1,0x80,0xff], 'koi8-u':[1,0x80,0xff] };
      const bad = {};
      for (const name in pools) for (let k = 0; k < 4000; k++) for (const fatal of [false, true]) {
        const pool = pools[name], b = Uint8Array.from({ length: 1 + rnd(12) }, () => pool[rnd(pool.length)]);
        const one = new TextDecoder(name, { fatal }), two = new TextDecoder(name, { fatal });
        let x, y; try { x = one.decode(b) } catch (e) { x = e.name }
        const cuts = []; try { y = ''; for (let i = 0; i < b.length;) { const n = 1 + rnd(4); cuts.push(n); y += two.decode(b.subarray(i, i + n), { stream: true }); i += n } y += two.decode() } catch (e) { y = e.name }
        if (x !== y) { bad[name] ??= [0, [...b].map(v => v.toString(16)).join(' ') + ' cut ' + cuts + ' fatal ' + fatal + ' whole ' + JSON.stringify(x) + ' parts ' + JSON.stringify(y)]; bad[name][0]++ }
      }
      JSON.stringify(bad)
    }"#, "{}"),
            (r#"{
      let seed = 7; const rnd = (n) => (seed = (seed * 1103515245 + 12345) & 0x7fffffff, (seed >> 8) % n);
      const J = [[0x1b,0x28,0x42],[0x1b,0x28,0x42,0x41,0x5c],[0x1b,0x28,0x4a,0x5c,0x7e],[0x1b,0x28,0x49,0x31,0x32],[0x1b,0x24,0x42,0x30,0x21,0x24,0x22],[0x1b,0x24,0x40,0x30,0x21]];
      const pools = { 'utf-16le': [[0x41,0],[0x3d,0xd8,0,0xde],[0xac,0x20],[0xff,0xfe]], 'utf-16be': [[0,0x41],[0xd8,0x3d,0xde,0],[0xfe,0xff]], 'iso-2022-jp': J.slice(1),
        'utf-8': [[0x41],[0xe2,0x82,0xac],[0xf0,0x9f,0x98,0x80],[0xef,0xbb,0xbf]], gb18030: [[0x41],[0x81,0x30,0x84,0x36],[0xb0,0xa1]], big5: [[0x41],[0x88,0x62],[0xa4,0x40]], 'euc-jp': [[0x41],[0x8e,0xb1],[0xb0,0xa1],[0x8f,0xb0,0xa1]] };
      const bad = {};
      for (const name in pools) for (let k = 0; k < 5000; k++) {
        const pool = pools[name], b = Uint8Array.from([].concat(...Array.from({ length: 1 + rnd(5) }, () => pool[rnd(pool.length)])));
        const x = new TextDecoder(name).decode(b), two = new TextDecoder(name); let y = ''; const cuts = [];
        for (let i = 0; i < b.length;) { const n = 1 + rnd(4); cuts.push(n); y += two.decode(b.subarray(i, i + n), { stream: true }); i += n } y += two.decode();
        if (x !== y) { bad[name] ??= [0, [...b].map(v => v.toString(16)).join(' ') + ' cut ' + cuts + JSON.stringify([x, y])]; bad[name][0]++ }
      }
      JSON.stringify(bad)
    }"#, "{}"),
            ("const u = new Uint8Array(new Uint16Array([0xd83d, 0xd83d, 0x3c, 0x61]).buffer), d = new TextDecoder('utf-16le'); d.decode(u.subarray(0, 4), { stream: true }) + d.decode(u.subarray(4), { stream: true }) + d.decode()", "\u{fffd}\u{fffd}<a"),
            ("let s = ''; const j = new TextDecoder('iso-2022-jp'); for (const b of [0x41, 0x1b, 0x41, 0x42]) s += j.decode(new Uint8Array([b]), { stream: true }); s + j.decode()", "A\u{fffd}AB"),
            // A text that is given up costs nothing for others.
            ("for (let i = 0; i < 3000; i++) new TextDecoder().decode(new Uint8Array([0xe2]), { stream: true }); const k = new TextDecoder(); k.decode(new Uint8Array([0xe2, 0x82]), { stream: true }) + k.decode(new Uint8Array([0xac]))", "\u{20ac}"),
            // The time grows with the text.
            ("const time = (n) => { const d = new TextDecoder('iso-2022-jp'), c = new Uint8Array(1024).fill(65), t = performance.now(); for (let i = 0; i < n; i++) d.decode(c, { stream: true }); return performance.now() - t }; time(100); const small = time(500); time(4000) < 40 * small + 200", "true"),
        ],
    );
}

#[test]
fn streams() {
    let (mut js, _) = page("");
    logs(&mut js, "const s = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); } }); for await (const x of s) log.push(x); log.push(s.locked);", "a,b,false");
    logs(&mut js, "const [a, b] = ReadableStream.from([1, 2]).tee(); for await (const x of a) log.push(x); for await (const x of b) log.push(x);", "1,2,1,2");
    logs(&mut js, "const s = new ReadableStream({ type: 'bytes', pull(c) { const v = c.byobRequest.view; v[0] = 7; c.byobRequest.respond(1); } }); const r = s.getReader({ mode: 'byob' }); const { value, done } = await r.read(new Uint8Array(3)); log.push(value.length, value[0], value.buffer.byteLength, done); await r.cancel(); log.push((await r.read(new Uint8Array(1))).done);", "1,7,3,false,true");
    logs(&mut js, "const t = new TransformStream({ transform(x, c) { c.enqueue(x * 2); }, flush(c) { c.enqueue('end'); } }); for await (const x of ReadableStream.from([1, 2]).pipeThrough(t)) log.push(x);", "2,4,end");
    logs(&mut js, "const w = new WritableStream({ write(x) { log.push(x); }, close() { log.push('closed'); } }, new CountQueuingStrategy({ highWaterMark: 2 })); const k = w.getWriter(); log.push(k.desiredSize); k.write(1); k.write(2); log.push(k.desiredSize); await k.close(); log.push(k.desiredSize);", "2,0,1,2,closed,0");
    logs(&mut js, "const w = new WritableStream({ write() { throw new Error('full'); } }); await ReadableStream.from([1]).pipeTo(w).catch((e) => log.push(e.message)); const e = new ReadableStream({ start(c) { c.error('bad'); } }); await e.getReader().closed.catch((x) => log.push(x));", "full,bad");
    logs(&mut js, "const c = new AbortController(); const s = new ReadableStream({ cancel(r) { log.push('cancelled ' + r); } }); const p = s.pipeTo(new WritableStream({ abort(r) { log.push('aborted ' + r); } }), { signal: c.signal }); c.abort('x'); await p.catch((e) => log.push(e));", "aborted x,cancelled x,x");
    logs(&mut js, "const s = ReadableStream.from(['a\\ud83d', '\\ude00b']).pipeThrough(new TextEncoderStream()).pipeThrough(new TextDecoderStream()); let t = ''; for await (const x of s) t += x; log.push(t);", "a\u{1f600}b");
    logs(&mut js, "const r = new Response('abc'); const k = r.body.getReader(); log.push(r.bodyUsed); log.push((await k.read()).value.join('/'), (await k.read()).done, r.bodyUsed);", "false,97/98/99,true,true");
    logs(&mut js, "log.push(await new Response(ReadableStream.from([new Uint8Array([104]), new Uint8Array([105])])).text());", "hi");
    check(
        &mut js,
        &[
            ("['ReadableStream', 'ReadableStreamDefaultReader', 'WritableStreamDefaultWriter', 'TransformStream'].map((n) => window[n].length).join()", "0,1,1,0"),
            ("Object.getPrototypeOf(ReadableStreamDefaultReader) === Function.prototype && Object.getPrototypeOf(ReadableStreamDefaultReader.prototype) === Object.prototype", "true"),
            ("const r = new ReadableStream().getReader(); r instanceof ReadableStreamDefaultReader && String(r)", "[object ReadableStreamDefaultReader]"),
        ],
    );
}

#[test]
fn blobs_and_readers() {
    let (mut js, _) = page("");
    logs(&mut js, "const b = new Blob(['\\ufeffa\\r\\nb', new Uint8Array([99])], { type: 'Text/Plain', endings: 'native' }); log.push(b.size, b.type, JSON.stringify(await b.text())); let n = 0; for await (const x of b.stream()) n += x.length; log.push(n, (await b.slice(-1).text()), b.slice(0, 2, 'a\\u00e4').type === '');", "7,text/plain,\"a\\nbc\",7,c,true");
    logs(&mut js, "for (const f of [() => new Blob(null), () => new Blob('x'), () => new Blob([], 1), () => new Blob([], { endings: 'x' }), () => new File([]), () => new FileReader().readAsText('x')]) try { f(); log.push('none'); } catch (e) { log.push(e.name); }", "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError");
    logs(&mut js, "const f = new File(['x'], 'n', { lastModified: 5.7, type: 'a/b' }); log.push(f.name, f.lastModified, f.type, f instanceof Blob, File.length);", "n,5,a/b,true,2");
    logs(
        &mut js,
        "const r = new FileReader(); for (const t of ['loadstart', 'progress', 'load', 'abort', 'loadend']) r['on' + t] = (e) => log.push(t + r.readyState + (r.result === null)); \
         r.readAsDataURL(new Blob(['ab'], { type: 'x/y' })); try { r.readAsText(new Blob()); } catch (e) { log.push(e.name); } await new Promise((d) => r.addEventListener('loadend', d, { once: true })); log.push(r.result); \
         r.readAsText(new Blob(['a'])); r.abort(); log.push(r.error.name);",
        "InvalidStateError,loadstart1true,progress1true,load2false,loadend2false,data:x/y;base64\u{2c}YWI=,abort2true,loadend2true,AbortError",
    );
    logs(&mut js, "const r = new FileReader(); try { r.readAsText(new Blob(['a']), Symbol()); } catch (e) { log.push(e.name, r.readyState); } r.readAsArrayBuffer(new Blob(['a']), Symbol()); log.push(r.readyState);", "TypeError,0,1");
    logs(&mut js, "const s = (value) => ReadableStream.from({ [Symbol.iterator]: () => ({ next: () => ({ value: 1 }), return: () => value }) }); for (const v of [{ done: true, value: Promise.reject(new RangeError()) }, { done: true, value: Promise.resolve(1) }, 1]) await s(v).cancel().then(() => log.push('ok'), (e) => log.push(e.name));", "RangeError,ok,TypeError");
    logs(&mut js, "const read = (b, l) => new Promise((d) => { const r = new FileReader(); r.onload = () => d(r.result); r.readAsText(b, l); }); log.push(await read(new Blob([new Uint8Array([0x82, 0xa0])]), 'sjis'), await read(new Blob([new Uint8Array([0xfe, 0xff, 0, 0x41])]), 'sjis'), await read(new Blob([new Uint8Array([0xe4])], { type: 'text/plain;charset=latin1' })));", "\u{3042},A,\u{e4}");
}
