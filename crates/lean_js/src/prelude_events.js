  // ===== prelude_events.js: input of the user, the focus, dialogs and popovers =====

  // All in a block, as few parts of it are for others: beyond a number of names
  // in the scope of the prelude each heap has a table of twice the size.
  let onHost;
  let dialogMembers;
  {
    // ----- typed events -----

    const mouseNames = 'clientX clientY screenX screenY movementX movementY button buttons detail ctrlKey shiftKey altKey metaKey';
    // The interfaces by number, with their fields in the order of `EventData::args`
    // in events.rs. Split on first use.
    const eventKinds = [
      ['Event', ''],
      ['MouseEvent', mouseNames],
      ['PointerEvent', `${mouseNames} pointerId pointerType isPrimary width height pressure tiltX tiltY`],
      ['WheelEvent', `${mouseNames} deltaX deltaY deltaZ deltaMode`],
      ['DragEvent', `${mouseNames} dataTransfer`],
      ['KeyboardEvent', 'ctrlKey shiftKey altKey metaKey key code location repeat isComposing keyCode charCode'],
      ['FocusEvent', ''],
      ['InputEvent', 'inputType data isComposing'],
      ['CompositionEvent', 'data'],
      ['ClipboardEvent', 'clipboardData'],
      ['ToggleEvent', 'oldState newState'],
    ];
    // What follows from the other fields, if script asks.
    const mouseRest = {
      __proto__: null,
      view: window,
      get which() { return this.button + 1; },
      get x() { return this.clientX; },
      get y() { return this.clientY; },
      get pageX() { return this.clientX + (native.scrollBox(null)?.[0] ?? 0); },
      get pageY() { return this.clientY + (native.scrollBox(null)?.[1] ?? 0); },
      get offsetX() { return this.clientX - boxOf(this.at).left - (this.at.clientLeft ?? 0); },
      get offsetY() { return this.clientY - boxOf(this.at).top - (this.at.clientTop ?? 0); },
    };
    const keyRest = { __proto__: null, view: window, get which() { return this.keyCode || this.charCode; } };
    const viewRest = { __proto__: null, view: window };
    const restOf = (kind) => (kind >= 1 && kind <= 4 ? mouseRest : kind === 5 ? keyRest : viewRest);

    const fireTyped = (target, type, kind, values, bubbles, cancelable, composed, relatedTarget) => {
      const entry = eventKinds[kind];
      const names = typeof entry[1] === 'string' ? (entry[1] = entry[1].split(' ')) : entry[1];
      const init = create(restOf(kind));
      init.bubbles = bubbles;
      init.cancelable = cancelable;
      init.composed = composed;
      init.relatedTarget = relatedTarget;
      init.at = target;
      for (let i = 0; i < values.length; i++) init[names[i]] = values[i];
      let transfer;
      if (kind === 4 || kind === 9) {
        const last = names[names.length - 1];
        the('DataTransfer');
        transfer = init[last] = internals.makeTransfer(init[last]);
      }
      const go = dispatch(target, new (the(entry[0]))(type, init), true);
      return transfer === undefined ? go : [go, ...internals.endTransfer(transfer)];
    };

    define(Element.prototype, {
      setPointerCapture(id) { rare(8).pointer(this, id, 1); },
      releasePointerCapture(id) { rare(8).pointer(this, id, 2); },
      hasPointerCapture(id) { return rare(8).pointer(this, id, 0) === true; },
    });

    // ----- toggling -----

    // An element -> the state before the `toggle` event that waits.
    const toggles = new WeakMap();
    const openness = (open) => (open ? 'open' : 'closed');
    const queueToggle = (element, open) => {
      if (toggles.has(element)) {
        // One event for all changes.
        toggles.get(element)[1] = open;
        return;
      }
      const entry = [!open, open];
      toggles.set(element, entry);
      native.task(() => {
        toggles.delete(element);
        dispatch(element, new (the('ToggleEvent'))('toggle', { oldState: openness(entry[0]), newState: openness(entry[1]) }), true);
      });
    };
    const beforeToggle = (element, open) => dispatch(element, new (the('ToggleEvent'))('beforetoggle', {
      cancelable: open, oldState: openness(!open), newState: openness(open),
    }), true);

    // ----- the top layer -----

    const [MODAL, AUTO, MANUAL] = [1, 2, 3];
    const kindOf = (element) => {
      const top = native.topLayer(0);
      const at = top.indexOf(element);
      return at < 0 ? 0 : top[at + 1];
    };
    const autoPopovers = () => native.topLayer(0).filter((_, i, all) => i % 2 === 0 && all[i + 1] === AUTO);
    // Where the focus was before an element of the top layer took it, and which
    // button has opened a popover.
    const before = new WeakMap();
    const openers = new WeakMap();
    const parentOf = (node) => node.assignedSlot ?? node.parentNode ?? node.host ?? null;
    const holds = (outer, node) => {
      for (; node; node = parentOf(node)) if (node === outer) return true;
      return false;
    };
    // The topmost of the open popovers that a node is in, also through the
    // buttons that have opened them; its place, or -1.
    const popoverAround = (list, node, opener) => {
      let found = -1;
      for (const start of [node, opener]) {
        if (start) list.forEach((p, i) => { if (i > found && p !== node && holds(p, start)) found = i; });
      }
      return found;
    };
    const takeFocus = (element, dialog) => {
      const inside = [element, ...element.querySelectorAll('*')];
      const wanted = inside.find((e) => ownAttr(e, 'autofocus') !== null && focusable(e))
        ?? (dialog ? inside.find((e) => e !== element && focusable(e)) : undefined);
      const old = native.focused(0);
      if (wanted) wanted.focus();
      else if (dialog) moveFocus(null);
      return old;
    };
    const giveBack = (element) => {
      const old = before.get(element);
      before.delete(element);
      const now = native.focused(0);
      if (old?.isConnected && (now === null || holds(element, now))) old.focus({ preventScroll: true });
    };

    const popoverKind = (element) => {
      const value = ownAttr(element, 'popover');
      if (value === null) return 0;
      return /^(auto|hint)?$/i.test(value) ? AUTO : MANUAL;
    };
    // Whether it can change to the other state; throws if it never can.
    const canToggle = (element, open) => {
      if (popoverKind(element) === 0) throw new DOMException('the element has no popover attribute', 'NotSupportedError');
      const kind = kindOf(element);
      if ((kind > MODAL) === open) return false;
      if (!element.isConnected) throw new DOMException('the element is not in the document', 'InvalidStateError');
      if (kind === MODAL || (open && element.localName === 'dialog' && element.open)) throw new DOMException('the element is an open dialog', 'InvalidStateError');
      return true;
    };
    const hiding = new Set();
    whenStopped.push(() => hiding.clear());
    const hidePopover = (element, focus, events = true) => {
      if (kindOf(element) <= MODAL) return;
      // Those that it has opened go first.
      const list = autoPopovers();
      const at = list.indexOf(element);
      if (at >= 0) hideAbove(at, focus, events);
      // Not again from its own event, or they would go on for ever.
      if (events && !hiding.has(element)) {
        hiding.add(element);
        try {
          beforeToggle(element, false);
        } finally {
          hiding.delete(element);
        }
        if (kindOf(element) <= MODAL) return;
      }
      native.setTop(element, 0);
      openers.delete(element);
      queueToggle(element, false);
      if (focus) giveBack(element);
      else before.delete(element);
    };
    // Closes all popovers above the one at a place.
    const hideAbove = (at, focus, events) => {
      // Listeners may open others, but not for ever.
      for (let n = 0; n < 100; n++) {
        const list = autoPopovers();
        if (list.length <= at + 1) return;
        hidePopover(list[list.length - 1], focus, events && n < 50);
      }
    };
    const showPopover = (element, opener) => {
      if (!canToggle(element, true)) return;
      if (!beforeToggle(element, true) || !canToggle(element, true)) return;
      const kind = popoverKind(element);
      if (kind === AUTO) {
        hideAbove(popoverAround(autoPopovers(), element, opener), false, true);
        if (popoverKind(element) !== kind || !canToggle(element, true)) return;
      }
      const first = autoPopovers().length === 0;
      if (opener) openers.set(element, opener);
      native.setTop(element, kind);
      const old = takeFocus(element, false);
      if (first && kind === AUTO && old) before.set(element, old);
      queueToggle(element, true);
    };
    define(HTMLElement.prototype, {
      showPopover(options) { showPopover(this, options?.source); },
      hidePopover() { if (canToggle(this, false)) hidePopover(this, true); },
      togglePopover(options) {
        const force = typeof options === 'object' && options !== null ? options.force : options;
        const open = kindOf(this) > MODAL;
        if (open && force !== true) this.hidePopover();
        else if (!open && force !== false) showPopover(this, options?.source);
        else canToggle(this, !open);
        return kindOf(this) > MODAL;
      },
    });

    // ----- dialogs -----

    const returnValues = new WeakMap();
    const showDialog = (dialog, modal) => {
      const now = kindOf(dialog);
      if (dialog.open) {
        if ((now === MODAL) === modal) return;
        throw new DOMException('the dialog is open already', 'InvalidStateError');
      }
      if (modal && !dialog.isConnected) throw new DOMException('the dialog is not in the document', 'InvalidStateError');
      if (now > MODAL) throw new DOMException('the dialog is an open popover', 'InvalidStateError');
      if (!beforeToggle(dialog, true) || dialog.open || (modal && (!dialog.isConnected || kindOf(dialog) !== 0))) return;
      queueToggle(dialog, true);
      putAttr(dialog, 'open', '');
      if (modal) native.setTop(dialog, MODAL);
      hideAbove(popoverAround(autoPopovers(), dialog), false, true);
      const old = takeFocus(dialog, true);
      if (old) before.set(dialog, old);
    };
    const closeDialog = (dialog, value) => {
      if (!dialog.open) return;
      beforeToggle(dialog, false);
      if (!dialog.open) return;
      queueToggle(dialog, false);
      dropAttr(dialog, 'open');
      if (kindOf(dialog) === MODAL) native.setTop(dialog, 0);
      if (value !== undefined) returnValues.set(dialog, `${value}`);
      giveBack(dialog);
      native.task(() => dispatch(dialog, new Event('close'), true));
    };
    const requestClose = (dialog, value) => {
      if (dialog.open && dispatch(dialog, new Event('cancel', { cancelable: true }), true)) closeDialog(dialog, value);
    };
    dialogMembers = {
      get returnValue() { return returnValues.get(this) ?? ''; },
      set returnValue(v) { returnValues.set(this, `${v}`); },
      show() { showDialog(this, false); },
      showModal() { showDialog(this, true); },
      close(value) { closeDialog(this, value); },
      requestClose(value) { requestClose(this, value); },
    };

    // ----- what the browser asks for -----

    // A button for another element: does what it says.
    const activateButton = (button) => {
      if (button.disabled || !/^(button|input)$/.test(button.localName)) return false;
      const root = button.getRootNode();
      const find = (name) => root.getElementById?.(ownAttr(button, name) ?? '') ?? null;
      const target = find('commandfor');
      if (target !== null && button.localName === 'button') {
        const command = (ownAttr(button, 'command') ?? '').toLowerCase();
        if (command === '') return true;
        const event = new (the('CommandEvent'))('command', { cancelable: true, composed: true, command, source: button });
        if (!dispatch(target, event, true)) return true;
        const dialog = target.localName === 'dialog';
        const open = kindOf(target) > MODAL;
        if (dialog && command === 'show-modal') { if (!target.open) target.showModal(); }
        else if (dialog && command === 'close') closeDialog(target, ownAttr(button, 'value') ?? undefined);
        else if (dialog && command === 'request-close') requestClose(target, ownAttr(button, 'value') ?? undefined);
        else if (popoverKind(target) !== 0) {
          if (open && /^(toggle|hide)-popover$/.test(command)) hidePopover(target, true);
          else if (!open && /^(toggle|show)-popover$/.test(command)) showPopover(target, button);
        }
        return true;
      }
      const popover = find('popovertarget');
      if (popover === null || popoverKind(popover) === 0) return false;
      const action = (ownAttr(button, 'popovertargetaction') ?? '').toLowerCase();
      const open = kindOf(popover) > MODAL;
      if (open && action !== 'show') hidePopover(popover, true);
      else if (!open && action !== 'hide') showPopover(popover, button);
      return true;
    };

    // By the numbers of `Call` in events.rs.
    onHost = [
      fireTyped,
      (element) => {
        if (element === null) moveFocus(null);
        else element.focus();
      },
      (element) => {
        const parts = internalsOf.has(element) && internals.formState(internalsOf.get(element));
        if (!parts) return undefined;
        const [flags, message, value] = parts;
        const out = [!Object.values(flags).some(Boolean), message];
        const add = (name, v) => {
          if (internals.isBlob(v)) out.push(name, internals.blobBytes(v), v.name ?? 'blob', v.type);
          else out.push(name, `${v}`);
        };
        if (isA('FormData', value)) for (const [name, v] of value) add(name, v);
        else if (value !== null) add(null, value);
        return out;
      },
      () => {
        const top = native.topLayer(0);
        for (let i = top.length - 2; i >= 0; i -= 2) {
          if (top[i + 1] === MANUAL) continue;
          if (top[i + 1] === AUTO) hidePopover(top[i], true);
          else requestClose(top[i]);
          return true;
        }
        return false;
      },
      (target) => {
        const list = autoPopovers();
        let keep = -1;
        list.forEach((p, i) => { if (target && (holds(p, target) || holds(openers.get(p), target))) keep = i; });
        hideAbove(keep, false, true);
      },
      activateButton,
    ];
  }
