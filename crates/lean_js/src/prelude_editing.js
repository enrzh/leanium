  // ===== prelude_editing.js: `document.execCommand`, and what events say of editing =====

  // What is done to the document is in editing.rs. Here are the events, which are
  // over when a command returns, and the controls, which edit themselves.
  {
    // An event -> its `getTargetRanges()`.
    const targets = new WeakMap();
    internals.keepRanges = (event, ends) => {
      const list = [];
      for (let i = 0; i + 3 < ends.length; i += 4) {
        if (ends[i] === null || ends[i + 2] === null) continue;
        listAdd(list, new (the('StaticRange'))({
          __proto__: null, startContainer: ends[i], startOffset: ends[i + 1], endContainer: ends[i + 2], endOffset: ends[i + 3],
        }));
      }
      targets.set(event, list);
    };
    internals.targetRanges = (event) => {
      const list = targets.get(event);
      return list && [...each(list)];
    };

    const { charCodeAt } = String.prototype;
    const lower = (text) => apply(toLowerCase, text, []);
    const isControl = (e, name) => e instanceof HTMLElement && e.localName === name;
    // The control with the focus, if it has text that can be selected.
    const field = () => {
      const e = native.focused(0);
      return e !== null && (isControl(e, 'textarea') || isControl(e, 'input')) && e.selectionStart !== null ? e : null;
    };
    const told = (target, inputType, data) => dispatch(target, new (the('InputEvent'))('input', {
      bubbles: true, composed: true, inputType, data,
    }), true);
    const replaceIn = (e, from, to, text, inputType, data) => {
      if (e.readOnly || e.disabled || (from === to && text === '')) return false;
      const was = e.value;
      e.setRangeText(text, from, to, 'end');
      if (!isSecret(e)) {
        // The user can take it back. The field may have made other ends of lines of it.
        const now = e.value;
        const end = now.length - was.length + to;
        rare(7).edit(12, e, inputType, apply(cut, was, [0, from]), apply(cut, was, [from, to]), apply(cut, now, [from, end]));
      }
      told(e, inputType, data);
      return true;
    };
    const inField = (e, name, value) => {
      let from = e.selectionStart;
      let to = e.selectionEnd;
      if (name === 'inserttext') return replaceIn(e, from, to, value, 'insertText', value);
      if (name === 'selectall') return void e.select() === undefined;
      // The events come with the change, later.
      if (name === 'undo' || name === 'redo') return !e.readOnly && !e.disabled && rare(7).edit(13, e, name === 'redo') === true;
      const text = e.value;
      const unit = (i) => apply(charCodeAt, text, [i]) >> 10;
      const pair = (i) => unit(i) === 0x36 && unit(i + 1) === 0x37;
      if (name === 'delete') {
        if (from === to && from > 0) from -= from > 1 && pair(from - 2) ? 2 : 1;
        return replaceIn(e, from, to, '', 'deleteContentBackward', null);
      }
      if (from === to && to < text.length) to += pair(to) ? 2 : 1;
      return replaceIn(e, from, to, '', 'deleteContentForward', null);
    };
    const forFields = { __proto__: null, inserttext: true, selectall: true, delete: true, forwarddelete: true, undo: true, redo: true };

    // What is in there is never copied.
    const isSecret = (e) => isControl(e, 'input') && lower(ownAttr(e, 'type') ?? '') === 'password';
    const chosenText = () => {
      const e = field();
      if (e !== null) return apply(cut, e.value, [e.selectionStart, e.selectionEnd]);
      return rare(7).edit(11);
    };
    const isActive = () => rare(8).activation(0) > 1;
    // Only while the user has just done something, as with `navigator.clipboard`.
    const clip = (cuts) => {
      if (!isActive()) return false;
      const e = field();
      if (e !== null && isSecret(e)) return false;
      const text = chosenText();
      const now = rare(7).selection();
      const start = e ?? (now === undefined ? null : rare(7).rangeGet(now[0], 0));
      const target = start === null ? document.body : start.nodeType === 1 ? start : parentOf(start);
      the('DataTransfer');
      const transfer = internals.makeTransfer([2, 'uninitialized', 'none', 0]);
      const go = dispatch(target ?? document, new (the('ClipboardEvent'))(cuts ? 'cut' : 'copy', {
        bubbles: true, cancelable: true, composed: true, clipboardData: transfer,
      }), true);
      const all = internals.endTransfer(transfer);
      let own = go ? text : undefined;
      if (!go) for (let i = 5; i + 1 < all.length; i += 2) if (all[i] === 'text/plain') own = `${all[i + 1]}`;
      if (own === undefined) return true;
      if (own === '') return false;
      permissions().ask(4, own);
      if (go && cuts) {
        // The page has had its say, and may have moved everything.
        const f = field();
        if (f !== null) return !isSecret(f) && replaceIn(f, f.selectionStart, f.selectionEnd, '', 'deleteByCut', null);
        return rare(7).edit(1, 'cut') === true && change('delete', '', 'deleteByCut');
      }
      return true;
    };

    const change = (name, value, as) => {
      const done = rare(7).edit(0, name, value);
      if (done === undefined) return false;
      const { 0: host, 1: kind, 2: changed } = done;
      the('Selection');
      internals.selectionMoved();
      if (changed && host !== null) told(host, as ?? kind, name === 'inserttext' ? value : null);
      return true;
    };

    // Puts the caret into an element that can be edited, if it is not there yet.
    // With `itself`, not into one around it.
    internals.enterHost = (to, itself) => {
      if (rare(7).edit(10, to, itself) === true) {
        the('Selection');
        internals.selectionMoved();
      }
    };
    const enter = () => {
      const now = native.focused(0);
      if (now !== null) internals.enterHost(now, false);
    };

    let depth = 0;
    internals.canCommand = (name) => {
      name = lower(name);
      if (name === 'copy' || name === 'cut') {
        if (!isActive()) return false;
        const e = field();
        if (e !== null) return !isSecret(e) && e.selectionStart !== e.selectionEnd;
      }
      const e = field();
      if (e !== null && forFields[name]) return name === 'selectall' || !(e.readOnly || e.disabled);
      enter();
      return rare(7).edit(1, name) === true;
    };
    internals.runCommand = (name, value) => {
      name = lower(name);
      // An `input` listener may do more, but not without end.
      if (depth >= 8 || !rare(7).edit(7, name)) return false;
      depth++;
      try {
        if (name === 'copy' || name === 'cut') return clip(name === 'cut');
        const e = field();
        if (e !== null && forFields[name]) return inField(e, name, `${value ?? ''}`);
        enter();
        if (name === 'selectall') {
          if (rare(7).edit(8) !== true) return false;
          the('Selection');
          internals.selectionMoved();
          return true;
        }
        if (name !== 'stylewithcss' && name !== 'defaultparagraphseparator' && rare(7).edit(1, name) !== true) return false;
        if (name === 'inserthtml') value = typed('TrustedHTML', value, 'Document execCommand');
        return change(name, `${value ?? ''}`);
      } finally {
        depth--;
      }
    };
    internals.commandValue = (name) => {
      const v = rare(7).edit(3, name);
      if (isArray(v)) return native.computed(v[0], v[1]) ?? '';
      return v ?? '';
    };
  }
