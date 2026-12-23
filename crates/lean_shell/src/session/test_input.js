// Input for tests, as a user would make it: see `driver.rs`. Only a page that
// `leanium --test-input` shows has this, for the file `testdriver-vendor.js` of
// a test suite. Each function returns a promise that is kept once the page has
// had the input. Positions are in the viewport of the window that `element` is
// in, or of `view`, which may be a frame of the same origin.
(function () {
  'use strict';
  const window = globalThis;
  const { Promise, Error, setTimeout, getComputedStyle } = window;
  const waits = new Map();
  let last = 0;
  // `done` answers.
  const send = (kind, a, b, c, d, e) => new Promise((kept, broken) => {
    waits.set(++last, { kept, broken });
    tellHost('test input', last, kind, a, b, c, d, e);
  });
  const rest = (ms) => new Promise((kept) => setTimeout(kept, ms));

  const at = { x: 0, y: 0 };
  // Shift 1, Control 2, Alt 4, Meta 8.
  let mods = 0;
  const modifiers = {
    '\ue008': 1, '\ue009': 2, '\ue00a': 4, '\ue03d': 8, '\ue050': 1, '\ue051': 2, '\ue052': 4, '\ue053': 8,
  };

  // From the viewport of a frame to that of the page.
  const outside = (view, x, y) => {
    for (let w = view; w !== window; w = w.parent) {
      const frame = w.frameElement;
      if (!frame) throw new Error('the frame is out of reach');
      const r = frame.getBoundingClientRect();
      const style = getComputedStyle(frame);
      x += r.left + frame.clientLeft + parseFloat(style.paddingLeft);
      y += r.top + frame.clientTop + parseFloat(style.paddingTop);
    }
    return { x, y };
  };
  // The middle of what is in the viewport.
  const middle = (element) => {
    const view = element.ownerDocument.defaultView;
    const r = element.getClientRects()[0];
    if (!r) throw new Error('the element has no box');
    const mid = (from, to, size) => (Math.max(0, Math.min(from, to)) + Math.min(size, Math.max(from, to))) / 2;
    return { view, x: mid(r.left, r.right, view.innerWidth), y: mid(r.top, r.bottom, view.innerHeight) };
  };
  const place = (origin, x, y, view) => {
    if (origin === 'pointer') return { x: at.x + x, y: at.y + y };
    if (origin === undefined || origin === null || origin === 'viewport') return outside(view, x, y);
    const m = middle(origin);
    return outside(m.view, m.x + x, m.y + y);
  };
  const move = (to) => {
    at.x = to.x;
    at.y = to.y;
    return send('move', to.x, to.y, mods);
  };
  const key = (value, down) => {
    const modifier = modifiers[value];
    if (modifier) {
      mods = down ? mods | modifier : mods & ~modifier;
      return Promise.resolve();
    }
    return send('key', value, down ? 1 : 0, mods);
  };

  const act = async (action, view) => {
    switch (action.type) {
      case 'pointerMove': return move(place(action.origin, action.x, action.y, view));
      case 'pointerDown': return send('down', at.x, at.y, mods, action.button ?? 0);
      case 'pointerUp': return send('up', at.x, at.y, mods, action.button ?? 0);
      case 'keyDown': return key(action.value, true);
      case 'keyUp': return key(action.value, false);
      case 'scroll': {
        const to = place(action.origin, action.x, action.y, view);
        // A wheel turns where the mouse is.
        if (to.x !== at.x || to.y !== at.y) await move(to);
        return send('wheel', to.x, to.y, mods, action.deltaX ?? 0, action.deltaY ?? 0);
      }
      case 'pause': return undefined;
      default: throw new Error(`there is no input '${action.type}'`);
    }
  };

  const api = {
    async click(element) {
      const m = middle(element);
      await move(outside(m.view, m.x, m.y));
      await send('down', at.x, at.y, mods, 0);
      await send('up', at.x, at.y, mods, 0);
    },
    async sendKeys(element, keys) {
      if (element.localName === 'input' && element.type === 'file') throw new Error('files cannot be chosen');
      if (element.getRootNode().activeElement !== element) {
        element.focus();
        // Refused for what is no text field.
        try { element.setSelectionRange(element.value.length, element.value.length); } catch {}
      }
      const held = [];
      for (const k of keys) {
        if (k === '\ue000') {
          while (held.length) await key(held.pop(), false);
        } else if (modifiers[k]) {
          held.push(k);
          await key(k, true);
        } else {
          await key(k, true);
          await key(k, false);
        }
      }
      while (held.length) await key(held.pop(), false);
    },
    // Lists of actions as WebDriver has them, one for each device; the ones at
    // the same place in the lists happen together. An `origin` may be an element.
    async actions(sources, view = window) {
      for (const s of sources) {
        const kind = s.parameters?.pointerType ?? 'mouse';
        if (kind !== 'mouse') throw new Error(`there is no input by ${kind}`);
      }
      const ticks = Math.max(0, ...sources.map((s) => s.actions.length));
      for (let i = 0; i < ticks; i++) {
        const start = performance.now();
        let time = 0;
        for (const s of sources) {
          const action = s.actions[i];
          if (!action) continue;
          await act(action, view);
          time = Math.max(time, action.duration ?? 0);
        }
        const left = time - (performance.now() - start);
        if (left > 0) await rest(left);
      }
    },
    done(id, error) {
      const wait = waits.get(id);
      waits.delete(id);
      if (error === undefined) wait?.kept();
      else wait?.broken(new Error(error));
    },
  };
  Object.defineProperty(window, 'leaniumTestInput', { value: Object.freeze(api) });
})
