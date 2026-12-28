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
      ['InputEvent', 'inputType data isComposing dataTransfer targetRanges'],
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
      if (kind === 4 || kind === 9 || (kind === 11 && init.dataTransfer !== null)) {
        const last = kind === 11 ? 'dataTransfer' : names[names.length - 1];
        the('DataTransfer');
        transfer = init[last] = internals.makeTransfer(init[last]);
      }
      const event = new (the(entry[0]))(type, init);
      if (type === 'click') internals.clickedControl(target);
      if (kind === 11) internals.keepRanges(event, init.targetRanges);
      const go = dispatch(target, event, true);
      return transfer === undefined ? go : [go, ...each(internals.endTransfer(transfer))];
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
    const queueToggle = (element, open, source = null) => {
      if (toggles.has(element)) {
        // One event for all changes.
        toggles.get(element)[1] = open;
        toggles.get(element)[2] = source;
        return;
      }
      const entry = [!open, open, source];
      toggles.set(element, entry);
      native.task(() => {
        toggles.delete(element);
        dispatch(element, new (the('ToggleEvent'))('toggle', { oldState: openness(entry[0]), newState: openness(entry[1]), source: entry[2] }), true);
      });
    };
    // Script has written or removed `open` of a <details>, which `was` open or not. Of those
    // with the same name only one is.
    internals.detailsChanged = (details, was) => {
      const open = ownAttr(details, 'open') !== null;
      if (open === was) return;
      queueToggle(details, open);
      const name = ownAttr(details, 'name') ?? '';
      if (!open || name === '') return;
      for (const other of each(details.getRootNode().querySelectorAll('details[open][name]'))) {
        if (other !== details && ownAttr(other, 'name') === name) dropAttr(other, 'open');
      }
    };
    const beforeToggle = (element, open, source = null) => dispatch(element, new (the('ToggleEvent'))('beforetoggle', {
      cancelable: open, source, oldState: openness(!open), newState: openness(open),
    }), true);

    // ----- the top layer -----

    const { 0: MODAL, 1: AUTO, 2: MANUAL } = [1, 2, 3];
    const kindOf = (element) => {
      const top = native.topLayer(0);
      const at = listIndexOf(top, element);
      return at < 0 ? 0 : top[at + 1];
    };
    const autoPopovers = () => listFilter(native.topLayer(0), (_, i, all) => i % 2 === 0 && all[i + 1] === AUTO);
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
      for (const start of each([node, opener])) {
        if (start) listEach(list, (p, i) => { if (i > found && p !== node && holds(p, start)) found = i; });
      }
      return found;
    };
    const takeFocus = (element, dialog) => {
      const inside = [element, ...each(element.querySelectorAll('*'))];
      const wanted = listFind(inside, (e) => ownAttr(e, 'autofocus') !== null && focusable(e))
        ?? (dialog ? listFind(inside, (e) => e !== element && focusable(e)) : undefined);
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

    // Hints share light dismissal and Escape with auto popovers. A new hint
    // replaces only unrelated hints, leaving the auto stack underneath intact.
    const isHint = (element) => apply(toLowerCase, ownAttr(element, 'popover') ?? '', []) === 'hint';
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
      if (!onPage(element)) throw new DOMException('the element is not in the document', 'InvalidStateError');
      if (kind === MODAL || (open && element.localName === 'dialog' && element.open)) throw new DOMException('the element is an open dialog', 'InvalidStateError');
      return true;
    };
    const hiding = atWork(() => new Set());
    const hidePopover = (element, focus, events = true, source = null) => {
      if (kindOf(element) <= MODAL) return;
      // Those that it has opened go first.
      const list = autoPopovers();
      const at = list.indexOf(element);
      if (at >= 0) hideAbove(at, focus, events);
      // Not again from its own event, or they would go on for ever.
      if (events && !hiding().has(element)) {
        hiding().add(element);
        try {
          beforeToggle(element, false, source);
        } finally {
          hiding().delete(element);
        }
        if (kindOf(element) <= MODAL) return;
      }
      native.setTop(element, 0);
      openers.delete(element);
      queueToggle(element, false, source);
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
      if (!beforeToggle(element, true, opener) || !canToggle(element, true)) return;
      const kind = popoverKind(element);
      if (kind === AUTO) {
        const list = autoPopovers();
        const hint = isHint(element);
        let at = popoverAround(list, element, opener);
        if (hint) {
          while (at + 1 < list.length && !isHint(list[at + 1])) at++;
        } else {
          while (at >= 0 && isHint(list[at])) at--;
        }
        hideAbove(at, false, true);
        if (popoverKind(element) !== kind || isHint(element) !== hint || !canToggle(element, true)) return;
      }
      const first = autoPopovers().length === 0;
      if (opener) openers.set(element, opener);
      // The browser wants to know the button, for the order of the Tab key.
      native.setTop(element, kind, opener);
      const old = takeFocus(element, false);
      if (first && kind === AUTO && old) before.set(element, old);
      queueToggle(element, true, opener);
    };
    define(HTMLElement.prototype, {
      showPopover(options) { showPopover(this, options?.source); },
      hidePopover() { if (canToggle(this, false)) hidePopover(this, true); },
      togglePopover(options) {
        const force = typeof options === 'object' && options !== null ? options.force : options;
        const open = kindOf(this) > MODAL;
        if (open && force !== true) hidePopover(this, true, true, options?.source);
        else if (!open && force !== false) showPopover(this, options?.source);
        else canToggle(this, !open);
        return kindOf(this) > MODAL;
      },
    });

    // ----- dialogs -----

    const returnValues = new WeakMap();
    // In the order of `show`. Those that open by their attribute are looked up.
    const shownDialogs = new Set();
    // What closes a dialog: a close request (the escape key), a click outside
    // too, or only script.
    const closedByOf = (dialog) => {
      const value = (ownAttr(dialog, 'closedby') ?? '').toLowerCase();
      if (value === 'any' || value === 'closerequest' || value === 'none') return value;
      return kindOf(dialog) === MODAL ? 'closerequest' : 'none';
    };
    // The open dialogs that are not modal, the topmost last.
    const plainDialogs = () => {
      const all = new Set();
      for (const dialog of each(shownDialogs)) {
        if (onPage(dialog) && dialog.open) all.add(dialog);
        else shownDialogs.delete(dialog);
      }
      for (const dialog of each(document.querySelectorAll('dialog[open]'))) all.add(dialog);
      return listFilter([...each(all)], (dialog) => kindOf(dialog) === 0);
    };
    const showDialog = (dialog, modal, source = null) => {
      const now = kindOf(dialog);
      if (dialog.open) {
        if ((now === MODAL) === modal) return;
        throw new DOMException('the dialog is open already', 'InvalidStateError');
      }
      if (modal && !onPage(dialog)) throw new DOMException('the dialog is not in the document', 'InvalidStateError');
      if (now > MODAL) throw new DOMException('the dialog is an open popover', 'InvalidStateError');
      if (!beforeToggle(dialog, true, source) || dialog.open || (modal && (!onPage(dialog) || kindOf(dialog) !== 0))) return;
      queueToggle(dialog, true, source);
      putAttr(dialog, 'open', '');
      if (modal) native.setTop(dialog, MODAL);
      shownDialogs.add(dialog);
      hideAbove(popoverAround(autoPopovers(), dialog), false, true);
      const old = takeFocus(dialog, true);
      if (old) before.set(dialog, old);
    };
    const closeDialog = (dialog, value, source = null) => {
      if (!dialog.open) return;
      beforeToggle(dialog, false, source);
      if (!dialog.open) return;
      queueToggle(dialog, false, source);
      dropAttr(dialog, 'open');
      shownDialogs.delete(dialog);
      if (kindOf(dialog) === MODAL) native.setTop(dialog, 0);
      if (value !== undefined) returnValues.set(dialog, `${value}`);
      giveBack(dialog);
      native.task(() => dispatch(dialog, new Event('close'), true));
    };
    const requestClose = (dialog, value, source = null) => {
      if (dialog.open && dispatch(dialog, new Event('cancel', { cancelable: true }), true)) closeDialog(dialog, value, source);
    };
    dialogMembers = {
      get closedBy() { return closedByOf(this); },
      set closedBy(v) { putAttr(this, 'closedby', `${v}`); },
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
      if (!(button instanceof HTMLElement)) return false;
      const name = apply(localNameOf, button, []);
      if (name !== 'button' && name !== 'input') return false;
      if (ownAttr(button, 'popovertarget') === null && ownAttr(button, 'commandfor') === null) return false;
      if (apply(matches, button, [':disabled'])) return false;
      if (button.form && apply(toLowerCase, ownAttr(button, 'type') ?? '', []) !== 'button') return false;
      // Of the inputs, only buttons are for this.
      if (button.localName === 'input' && !/^(button|reset|submit|image)$/.test(button.type)) return false;
      const target = internals.elementNamed(button, 'commandfor');
      if (target !== null && button.localName === 'button') {
        const command = buttonCommand(button);
        if (command === '') return true;
        const custom = begins(command, '--');
        const popover = /-popover$/.test(command);
        const dialog = target instanceof HTMLElement && apply(localNameOf, target, []) === 'dialog';
        // Only what the target knows is told of, unless it is a name of the page's own.
        if (!custom && !(target instanceof HTMLElement && (dialog || popover || popoverKind(target) !== 0))) return true;
        const event = new (the('CommandEvent'))('command', { cancelable: true, composed: true, command, source: button });
        if (!dispatch(target, event, true) || custom || !target.isConnected) return true;
        const kind = kindOf(target);
        const open = kind > MODAL;
        const shown = dialog && ownAttr(target, 'open') !== null;
        if (!popover) {
          if (!dialog) return true;
          if (command === 'show-modal') { if (!shown && kind === 0) showDialog(target, true, button); }
          else if (command === 'close') closeDialog(target, ownAttr(button, 'value') ?? undefined, button);
          else requestClose(target, ownAttr(button, 'value') ?? undefined, button);
        } else if (popoverKind(target) !== 0 && !shown) {
          if (open && /^(toggle|hide)-popover$/.test(command)) hidePopover(target, true, true, button);
          else if (!open && /^(toggle|show)-popover$/.test(command)) showPopover(target, button);
        }
        return true;
      }
      const popover = internals.elementNamed(button, 'popovertarget');
      if (popover === null || popoverKind(popover) === 0) return false;
      const action = apply(toLowerCase, ownAttr(button, 'popovertargetaction') ?? '', []);
      const open = kindOf(popover) > MODAL;
      if (open && action !== 'show') hidePopover(popover, true, true, button);
      else if (!open && action !== 'hide') showPopover(popover, button);
      return true;
    };

    internals.activateButton = activateButton;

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
        const { 0: flags, 1: message, 2: value } = parts;
        const out = [!listSome(Object.values(flags), Boolean), message];
        const add = (name, v) => {
          if (internals.isBlob(v)) listAdd(out, name, internals.blobBytes(v), v.name ?? 'blob', v.type);
          else listAdd(out, name, `${v}`);
        };
        if (isA('FormData', value)) for (const { 0: name, 1: v } of each(value)) add(name, v);
        else if (value !== null) add(null, value);
        return out;
      },
      () => {
        const top = native.topLayer(0);
        for (let i = top.length - 2; i >= 0; i -= 2) {
          if (top[i + 1] === MANUAL) continue;
          if (top[i + 1] === AUTO) hidePopover(top[i], true);
          // Nothing below a modal dialog closes.
          else if (closedByOf(top[i]) === 'none') return false;
          else requestClose(top[i]);
          return true;
        }
        const dialog = listFind(listReverse(plainDialogs()), (d) => closedByOf(d) !== 'none');
        if (dialog === undefined) return false;
        requestClose(dialog);
        return true;
      },
      (target) => {
        const list = autoPopovers();
        let keep = -1;
        listEach(list, (p, i) => { if (target && (holds(p, target) || holds(openers.get(p), target))) keep = i; });
        // Nor does a click close what a button under it is for: the button
        // does that, or leaves it open.
        for (let x = target; x; x = parentOf(x)) {
          if (x.localName !== 'button' && x.localName !== 'input') continue;
          keep = Math.max(keep, list.indexOf(internals.elementNamed(x, 'popovertarget')));
          break;
        }
        // The dialog is found first, as closing the popovers runs script.
        const top = native.topLayer(0);
        let dialog;
        for (let i = top.length - 2; i >= 0 && dialog === undefined; i -= 2) if (top[i + 1] === MODAL) dialog = top[i];
        dialog ??= listPop(plainDialogs());
        hideAbove(keep, false, true);
        if (dialog !== undefined && closedByOf(dialog) === 'any' && !(target && holds(dialog, target))) requestClose(dialog);
      },
      activateButton,
    ];
  }
