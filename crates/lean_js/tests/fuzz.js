// Calls everything the window offers with hostile receivers and arguments.
// `fuzz(seed, steps)` returns how many calls were made and how many threw.
const ES = new Set(`Object Function Array Number parseFloat parseInt Infinity NaN undefined Boolean String Symbol
  Date Promise RegExp Error AggregateError EvalError RangeError ReferenceError SyntaxError TypeError URIError
  JSON Math Intl ArrayBuffer Atomics Uint8Array Int8Array Uint16Array Int16Array Uint32Array Int32Array Float16Array
  Float32Array Float64Array Uint8ClampedArray BigUint64Array BigInt64Array DataView Map BigInt Set Iterator WeakMap
  WeakSet WeakRef Proxy Reflect FinalizationRegistry SuppressedError DisposableStack AsyncDisposableStack
  decodeURI decodeURIComponent encodeURI encodeURIComponent escape unescape eval isFinite isNaN globalThis
  WebAssembly Temporal fuzz`.split(/\s+/));

const { get, ownKeys, getOwnPropertyDescriptor: describe, apply, construct } = Reflect;
const own = [];
const seen = new Set();
const collect = (path, object, depth) => {
  if ((typeof object !== 'object' && typeof object !== 'function') || object === null || seen.has(object)) return;
  seen.add(object);
  for (const key of ownKeys(object)) {
    if (depth === 0 && ES.has(key)) continue;
    const d = describe(object, key);
    const name = `${path}.${String(key)}`;
    if (typeof d?.get === 'function') own.push([name, d.get, object, false]);
    if (typeof d?.set === 'function') own.push([name, d.set, object, false]);
    if (typeof d?.value === 'function') {
      own.push([name, d.value, object, key === 'constructor' || /^[A-Z]/.test(String(key))]);
    }
    if (d && 'value' in d && depth < 4 && key !== 'constructor') collect(name, d.value, depth + 1);
    if (d?.get && depth === 0) {
      let value;
      try { value = apply(d.get, object, []); } catch {}
      collect(name, value, depth + 1);
      if (value) collect(`${name}.__proto__`, Object.getPrototypeOf(value), depth + 1);
    }
  }
};
collect('window', window, 0);
// Interfaces that `ownKeys` found as lazy getters were touched above.

let state = 1;
const random = (n) => {
  state = (Math.imul(state, 1103515245) + 12345) >>> 0;
  return (state >>> 8) % n;
};
const pick = (list) => list[random(list.length)];

const tags = ['div', 'p', 'template', 'table', 'select', 'script', 'style', 'link', 'base', 'input', 'form', 'svg',
  'iframe', 'img', 'canvas', 'x-fuzz', 'a', 'slot', 'textarea', 'option', 'title', 'body', 'html', 'head', '\u{1F600}'];
const html = ['<p>a<b>b<i>c</p>d', '<script>window.ran=1</script>', '<table><tr><td>', '<template><p>', '<!--', '</div>',
  '<style>p{}</style>', '<base href=/z/>', '<x-fuzz a=1>', '<svg><foreignObject><p>', '<select><option>', '\0<a\0>',
  '<div style="x:y" onclick="1" nonce=n id=i class="a b">', '<slot name=s>', '<b><i><b><i>'.repeat(5),
  '<div><template shadowrootmode=open shadowrootclonable shadowrootserializable><slot></slot><p><slot name=s></template><i slot=s>x'];
const names = ['id', 'class', 'style', 'href', 'src', 'onclick', 'nonce', 'name', 'a:b', '\0', '', ' ', 'A', 'slot'];
const urls = ['wss://e.x/', 'javascript:1', 'file:///', '#x', '//', 'http://[', 'blob:x', 'https://example.com:8080/x', 'data:,'];
const selectors = ['*', 'p > a', ':not(', '[a^=b]', ':has(p)', '#i', 'x|y', ':nth-child(2n+1)', ','];
const big = 'x'.repeat(1 << 20);
const elements = [];
const any = () => {
  if (elements.length < 40 || random(4) === 0) {
    const e = document.createElement(pick(tags));
    if (elements.length < 400) elements.push(e);
    else elements[random(400)] = e;
    return e;
  }
  return pick(elements);
};

// Changes the tree under the feet of whoever asked. That may ask again: once
// elements have a hostile prototype, each change causes several, without end.
let nested = 0;
const inShadow = (host) => {
  const mode = pick(['open', 'closed']);
  const root = host.shadowRoot ?? host.attachShadow({ mode, slotAssignment: pick(['named', 'manual']), clonable: random(2),
    delegatesFocus: random(2), serializable: random(2) });
  harvest(root);
  for (const e of root.children) if (elements.length < 400) elements.push(e);
  return root;
};
const disturb = () => {
  if (nested > 3) return;
  nested++;
  try {
    switch (random(13)) {
      case 0: document.body?.replaceChildren(); break;
      case 1: any().remove(); break;
      case 2: any().append(any()); break;
      case 3: (document.body ?? document.documentElement ?? document).append(any()); break;
      case 4: any().innerHTML = pick(html); break;
      case 5: any().setAttribute(pick(names), pick(names)); break;
      case 6: any().before(any(), 'text'); break;
      case 7: document.documentElement?.replaceWith(any()); break;
      case 8: inShadow(any()).append(any(), document.createElement('slot')); break;
      case 9: inShadow(any()).innerHTML = pick(html); break;
      case 10: any().setHTMLUnsafe(pick(html)); break;
      case 11: inShadow(any()).querySelector('slot')?.assign(any(), any()); break;
      default: any().textContent = '';
    }
  } catch {} finally { nested--; }
};
const evil = {
  toString() { disturb(); return pick(names); },
  valueOf() { disturb(); return random(5); },
  get length() { disturb(); return random(4); },
  get 0() { disturb(); return any(); },
  get nodeType() { disturb(); return 1; },
  handleEvent() { disturb(); },
  *[Symbol.iterator]() { disturb(); yield any(); disturb(); yield evil; },
};
const nosy = new Proxy(function () {}, {
  get(t, k) { disturb(); return k === Symbol.toPrimitive ? () => pick(html) : pick([evil, undefined, any(), nosy]); },
  has() { disturb(); return true; },
  getPrototypeOf() { disturb(); return pick([HTMLElement.prototype, null]); },
  ownKeys() { disturb(); return []; },
  apply() { disturb(); return pick([evil, any()]); },
  construct() { disturb(); return any(); },
});
const throwing = new Proxy({}, new Proxy({}, { get() { return () => { throw new Error('trap'); }; } }));
const revoked = Proxy.revocable(() => {}, {});
revoked.revoke();
const bag = {
  get childList() { disturb(); return true; }, get attributes() { disturb(); return true; }, subtree: true,
  get body() { disturb(); return pick(['x', evil]); }, get method() { disturb(); return pick(['POST', '\n', evil]); },
  get detail() { disturb(); return evil; }, get bubbles() { disturb(); return true; }, type: 'text/plain',
};

const value = () => {
  switch (random(34)) {
    case 0: return undefined;
    case 1: return null;
    case 2: return pick([0, -1, 1, 3, 255, 1e10, 2 ** 32, -(2 ** 31), NaN, Infinity, -0, 0.5]);
    case 3: return pick(['', 'a', '\ud800', '\0', 'beforeend', 'afterbegin', 'click', 'x-fuzz', 'text/html']);
    case 4: return random(20) ? 'b' : big;
    case 5: return Symbol('s');
    case 6: return 10n ** 30n;
    case 7: return {};
    case 8: return [any(), evil];
    case 9: return () => { disturb(); return any(); };
    case 10: return evil;
    case 11: return nosy;
    case 12: return throwing;
    case 13: return revoked.proxy;
    case 14: return document;
    case 15: return window;
    case 16: return document.createTextNode('t');
    case 17: return document.createComment('c');
    case 18: { const f = document.createDocumentFragment(); f.append(any()); return f; }
    case 19: return Object.create(HTMLElement.prototype);
    case 20: return Object.create(any());
    case 21: return pick(html);
    case 22: return pick(names);
    case 23: return pick(urls);
    case 24: return pick(selectors);
    case 25: return bag;
    case 26: return new Uint8Array(random(9));
    case 27: return new MessageChannel().port1;
    case 28: return pick([{ mode: 'open', flatten: true, composed: true, shadowRoots: [evil, any()], relatedTarget: any() }, [new ArrayBuffer(8)], { transfer: [new MessageChannel().port2] }, [evil, evil], { transfer: evil }]);
    case 29: return pick([new Blob(['postMessage(1)']), new Map([[evil, bag]]), new Error('e', { cause: bag }), new Date(NaN)]);
    case 30: return pick([new Uint8Array(random(9)).buffer, new DataView(new ArrayBuffer(3)), new Float64Array(2)]);
    default: return any();
  }
};

let instances = [];
const harvest = (v) => {
  if ((typeof v === 'object' && v !== null) && v !== window) {
    if (instances.length < 500) instances.push(v);
    else instances[random(500)] = v;
  }
};

// Things that would only stop the test itself.
const skip = /\.(?:stop|debug|log|info|warn|error|dir|table|trace|assert)$/;
// `Symbol.species` of some lists leads to `Array.prototype`. Its members count up to the `length` of
// what they are called on, all inside of V8: for ever in a window whose `length` a call has made very
// large. They get another object then.
const counting = new Set(ownKeys(Array.prototype).map((key) => Array.prototype[key]));
const countable = (f, self) => {
  if (!counting.has(f)) return self;
  try { return Number(self.length) > 1 << 20 ? [any(), evil] : self; } catch { return self; }
};
const all = own.filter(([name]) => !skip.test(name));

// The page that the calls find, however little the last ones left of it.
const rebuild = () => {
  try {
    while (document.lastChild) document.lastChild.remove();
    const root = document.createElement('html');
    document.append(root);
    root.append(document.createElement('head'), document.createElement('body'));
    for (const text of html) document.body.insertAdjacentHTML('beforeend', text);
    const part = document.createElement('div');
    document.body.append(part);
    part.setHTMLUnsafe(html.at(-1));
    for (const e of part.firstChild.shadowRoot.querySelectorAll('*')) harvest(e);
    harvest(part.firstChild.shadowRoot);
    for (const e of document.querySelectorAll('*')) harvest(e);
  } catch {}
  if (!('OffscreenCanvas' in window)) return;
  try {
    const canvas = document.querySelector('canvas') ?? document.createElement('canvas');
    const c = canvas.getContext('2d');
    const o = new OffscreenCanvas(9, 9);
    for (const v of [canvas, c, o, o.getContext('2d'), o.transferToImageBitmap(), new Path2D('M0 0L9 9'),
      c.createLinearGradient(0, 0, 9, 9), c.createPattern(o, ''), c.getImageData(0, 0, 2, 2)]) harvest(v);
  } catch {}
};
// Something a member of `home` is meant for, if there is any.
const fitting = (home) => {
  const start = random(instances.length || 1);
  for (let i = 0; i < instances.length; i++) {
    const o = instances[(start + i) % instances.length];
    try { if (Object.prototype.isPrototypeOf.call(home, o)) return o; } catch {}
  }
  return home;
};

// The first call goes through all functions in order, later ones pick.
let next = 0;
window.fuzz = (seed, steps) => {
  state = seed;
  rebuild();
  let calls = 0, threw = 0;
  window.fuzzed = '';
  for (let i = 0; i < steps; i++) {
    const [name, f, home, isClass] = next < all.length * 3 ? all[next++ % all.length] : pick(all);
    window.fuzzed = name;
    calls++;
    try {
      const args = Array.from({ length: random(5) }, value);
      const fit = fitting(home);
      const receivers = [fit, fit, fit, fit, home, any(), value()];
      const self = countable(f, pick(receivers));
      const result = isClass && random(3) ? construct(f, args, random(4) ? f : nosy) : apply(f, self, args);
      if (random(2)) harvest(result);
      if (typeof result?.catch === 'function') result.catch(() => {});
      if (typeof result?.next === 'function') result.next();
    } catch {
      threw++;
    }
  }
  return `${calls} ${threw} ${all.length}`;
};
