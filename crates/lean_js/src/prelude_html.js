
  // ===== prelude_html.js: members of the HTML*Element interfaces =====

  // Runs when native code first needs an interface, with the document locked:
  // define properties here and nothing else.
  const { string, emptied, bool, signed, number, positive, length: lengthOf, url: links, keyword, realOf } = reflect;
  const policies = 'no-referrer no-referrer-when-downgrade same-origin origin strict-origin '
    + 'origin-when-cross-origin strict-origin-when-cross-origin unsafe-url';
  const shares = 'anonymous use-credentials';
  const encodings = 'application/x-www-form-urlencoded multipart/form-data text/plain';
  const FORM = 'application/x-www-form-urlencoded';
  // Numbers that need not be whole. What is not above `floor` is ignored.
  const real = (proto, list, fallback = 0, floor = -Infinity) => {
    for (const name of each(list.split(' '))) {
      accessor(proto, name,
        function get() {
          const n = realOf(ownAttr(this, name));
          return n > floor ? n : fallback;
        },
        function set(v) {
          v = +v;
          if (v - v !== 0) throw new TypeError('the number is not finite');
          if (v > floor) putAttr(this, name, v);
        });
    }
  };
  // The attribute, or the URL of the document if it is empty or not there.
  const actionOf = (proto, name) => accessor(proto, name,
    function get() {
      const v = ownAttr(this, name.toLowerCase());
      return v ? native.resolve(v, this) ?? v : document.URL;
    },
    function set(v) { putAttr(this, name.toLowerCase(), v); });
  // ----- validation -----

  // Made for the first page that asks for it.
  let cachedValidation;
  const validation = () => cachedValidation ??= (() => {
    // What `setCustomValidity()` was told.
    const complaints = new WeakMap();
    const { numbersOf, limit, stepOf, baseOf, aligned } = inputValues();
    const EMAIL = /^[\w.!#$%&'*+/=?^`{|}~-]+@[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?(?:\.[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?)*$/i;
    const noEmptiness = /^(?:hidden|range|color|submit|image|reset|button)$/;
    const isDisabled = (e) => apply(matches, e, [':disabled']);
    // `fixed`: the user cannot change it; `anywhere`: also in frames of others.
    const showPicker = (e, fixed, anywhere) => {
      if (fixed || isDisabled(e)) throw new DOMException('the control cannot be changed', 'InvalidStateError');
      if (!anywhere && !rare(8).activation(1)) throw new DOMException('the frame is of another origin than the page', 'SecurityError');
      if (rare(8).activation(0) < 2) throw new DOMException('the user has done nothing', 'NotAllowedError');
      if (e.localName === 'select' && e.getClientRects().length === 0) throw new DOMException('the control is not shown', 'NotSupportedError');
      rare(8).activation(2, e);
    };
    // Whether a control takes part.
    const isCandidate = (e) => {
      const { localName } = e;
      if (!/^(?:input|select|textarea|button)$/.test(localName) || isDisabled(e) || e.closest('datalist') !== null) return false;
      if (localName === 'button') return e.type === 'submit';
      if (localName === 'select') return true;
      return !(localName === 'input' && /^(?:hidden|reset|button)$/.test(e.type)) && !(ownAttr(e, 'readonly') !== null && (localName === 'textarea' || !/^(?:checkbox|radio|file|submit|image|range|color)$/.test(e.type)));
    };
    const missing = (e, type, value) => {
      if (type === 'radio') {
        const group = radioGroup(e);
        return listSome(group, (x) => ownAttr(x, 'required') !== null) && !listSome(group, (x) => x.checked);
      }
      if (ownAttr(e, 'required') === null) return false;
      if (type === 'checkbox') return !e.checked;
      if (type === 'file') return e.files.length === 0;
      if (type === 'select') {
        const all = e.options;
        const { 0: first } = all;
        const placeholder = !e.multiple && e.size <= 1 && first !== undefined && first.value === '' && first.parentNode === e ? first : null;
        return !listSome([...each(e.selectedOptions)], (o) => o !== placeholder && !o.disabled);
      }
      return !noEmptiness.test(type) && ownAttr(e, 'readonly') === null && value === '';
    };
    const problemsOf = (e) => {
      const { localName } = e;
      const type = localName === 'input' ? e.type : localName;
      const out = { __proto__: null, customError: complaints.has(e) };
      if (localName === 'button' || localName === 'fieldset' || localName === 'output' || localName === 'object') return out;
      const value = type === 'select' ? '' : e.value;
      out.valueMissing = !isDisabled(e) && missing(e, type, value);
      if (value === '') {
        if (numbersOf[type] !== undefined && userEdited.has(e)) out.badInput = !!native.currentValue(e, true);
        return out;
      }
      const text = /^(?:text|search|tel|url|email|password)$/.test(type);
      if ((text || type === 'textarea') && userEdited.has(e)) {
        out.tooShort = value.length < e.minLength;
        out.tooLong = e.maxLength >= 0 && value.length > e.maxLength;
      }
      if (localName !== 'input') return out;
      const values = type === 'email' && ownAttr(e, 'multiple') !== null ? value.split(',') : [value];
      if (type === 'email') out.typeMismatch = !listEvery(values, (v) => EMAIL.test(v));
      else if (type === 'url') out.typeMismatch = native.url(value) === null;
      const pattern = text ? ownAttr(e, 'pattern') : null;
      if (pattern !== null) {
        try {
          new RegExp(pattern, 'v');
          const whole = new RegExp(`^(?:${pattern})$`, 'v');
          out.patternMismatch = !listEvery(values, (v) => whole.test(v));
        } catch {}
      }
      const read = numbersOf[type];
      if (read === undefined) return out;
      const n = read(value);
      if (Number.isNaN(n)) return out;
      const min = limit(e, type, 'min');
      const max = limit(e, type, 'max');
      const least = type === 'range' && Number.isNaN(min) ? 0 : min;
      const most = type === 'range' && Number.isNaN(max) ? Math.max(100, least) : max;
      if (type === 'time' && most < least) out.rangeUnderflow = out.rangeOverflow = n > most && n < least;
      else {
        out.rangeUnderflow = n < least;
        out.rangeOverflow = n > most;
      }
      const size = stepOf(e, type);
      out.stepMismatch = size !== 0 && !aligned(n, baseOf(e, type, ownAttr(e, 'value') ?? ''), size);
      return out;
    };
    const isRight = (e) => validityOf(e, () => problemsOf(e)).valid;
    // Tells each control that is wrong. With `show`, the user gets to the first
    // of them that the page does not handle.
    const examine = (controls, show = false) => {
      let right = true;
      let first = null;
      for (const e of each(controls)) {
        if (internals.isValid(e) !== false) continue;
        right = false;
        if (dispatch(e, new Event('invalid', { cancelable: true }), true)) first ??= e;
      }
      if (show) first?.focus();
      return right;
    };
    // Texts for each problem, the first of which counts.
    const messages = {
      __proto__: null,
      badInput: 'Please enter a valid value.',
      tooShort: 'Please lengthen this text.', tooLong: 'Please shorten this text.',
      valueMissing: 'Please fill out this field.', typeMismatch: 'Please enter a valid address.', patternMismatch: 'Please match the requested format.',
      rangeUnderflow: 'The value is too low.', rangeOverflow: 'The value is too high.', stepMismatch: 'Please enter a valid value.',
    };
    return { complaints, isCandidate, isRight, examine, problemsOf, messages, showPicker };
  })();
  internals.examine = (controls, show) => validation().examine(controls, show);
  internals.isValid = (e) => {
    if (internalsOf.has(e)) {
      const it = internalsOf.get(e);
      return internals.formState(it) && it.willValidate ? it.validity.valid : null;
    }
    return validation().isCandidate(e) ? validation().isRight(e) : null;
  };
  const validity = {
    get willValidate() { return validation().isCandidate(this); },
    get validity() { return validityOf(this, () => validation().problemsOf(this)); },
    get validationMessage() {
      const { isCandidate, problemsOf, complaints, messages } = validation();
      if (!isCandidate(this)) return '';
      const now = problemsOf(this);
      if (now.customError) return complaints.get(this);
      for (const name in messages) if (now[name]) return messages[name];
      return '';
    },
    checkValidity() { return validation().examine([this]); },
    reportValidity() { return validation().examine([this], true); },
    setCustomValidity(message) {
      need(arguments, 1);
      message = `${message}`.replace(/\r\n?/g, '\n');
      if (message === '') validation().complaints.delete(this);
      else validation().complaints.set(this, message);
      native.setCurrentValue(this, null, message !== '');
    },
  };
  const formOf = {
    get form() { return formOwner(this); },
  };
  const labelled = {
    get labels() {
      const byId = this.id ? [...each(document.querySelectorAll(`label[for="${CSS.escape(this.id)}"]`))] : [];
      const around = this.closest('label');
      return native.nodeList(this, around && !byId.includes(around) ? [...each(byId), around] : byId);
    },
  };
  define(formOf, labelled);
  const buttonType = (button) => {
    const value = apply(toLowerCase, ownAttr(button, 'type') ?? '', []);
    if (value === 'button' || value === 'reset' || value === 'submit') return value;
    return ownAttr(button, 'command') !== null || ownAttr(button, 'commandfor') !== null ? 'button' : 'submit';
  };
  // The controls of a form in the order of the tree, also those that are
  // elsewhere and name it.
  // By the functions of the browser: what a page has put in their place is not asked.
  const { querySelectorAll: within, matches: isOne, closest: closestAncestor } = Element.prototype;
  const documentControls = Document.prototype.querySelectorAll;
  const fragmentControls = DocumentFragment.prototype.querySelectorAll;
  const containsControl = Node.prototype.contains;
  const controlsOf = internals.controlsOf = (form, includeImages = false) => {
    const kinds = includeImages
      ? 'button, fieldset, input, object, output, select, textarea'
      : 'button, fieldset, input:not([type=image i]), object, output, select, textarea';
    const id = ownAttr(form, 'id');
    const named = formById(form, id) === form;
    const all = [];
    const collect = (e) => {
      if (apply(elementNamespace, e, []) !== XHTML) return;
      const owner = ownAttr(e, 'form');
      if (owner === null ? formOwner(e) === form : named && owner === id) listPush(all, e);
    };
    for (const e of each(apply(within, form, [kinds]))) collect(e);
    const count = all.length;
    // A definition name need not be a CSS identifier. Only successfully
    // upgraded elements participate. The native walk includes shadow trees,
    // where the same id can identify a different form.
    if (hasFormDefinitions) {
      for (const e of each(native.customElements(form))) {
        if (upgraded.get(e)?.formAssociated && formOwner(e) === form) listPush(all, e);
      }
    }
    if (named) {
      const root = apply(formRoot, form, []);
      const query = native.nodeKind(root) === 9 ? documentControls : fragmentControls;
      for (const e of each(apply(query, root, ['[form]']))) {
        if (!apply(containsControl, form, [e]) && (upgraded.get(e)?.formAssociated || apply(isOne, e, [kinds]))) collect(e);
      }
    }
    return all.length === count ? all : listSort(all, (a, b) => (native.position(a, b) & 4 ? -1 : 1));
  };
  // One, a list of several, or undefined.
  const controlNamed = (all, name) => {
    const found = listFilter(all, (e) => e.id === name || ownAttr(e, 'name') === name);
    return found.length < 2 ? found[0] : asList('RadioNodeList', found);
  };
  internals.formControl = (form, name) => controlNamed(controlsOf(form), name)
    ?? controlNamed([...each(form.querySelectorAll('img'))], name);
  const buttonCommand = (button) => {
    const raw = ownAttr(button, 'command') ?? '';
    if (begins(raw, '--')) return raw;
    const value = apply(toLowerCase, raw, []);
    switch (value) {
      case 'show-modal': case 'close': case 'request-close':
      case 'toggle-popover': case 'show-popover': case 'hide-popover': return value;
      default: return '';
    }
  };
  const popoverTarget = {
    get popoverTargetElement() { return internals.elementNamed(this, 'popovertarget'); },
    set popoverTargetElement(v) { internals.nameElement(this, 'popovertarget', v); },
  };
  // Those that script has put into a control have no `ids`, the others are
  // the host's.
  const inputFiles = new WeakMap();
  const filesOf = internals.filesOf = (input) => {
    let now = inputFiles.get(input);
    const told = rare(6).chosenFiles(input);
    const ids = [];
    if (told) for (let i = 0; i < told.length; i += 5) listPush(ids, told[i]);
    const same = now?.ids && now.ids.length === ids.length && listEvery(now.ids, (id, i) => id === ids[i]);
    if (!now || (told && !same)) {
      const list = listMap(ids, (id, i) => {
        const { 1: path, 2: size, 3: type, 4: lastModified } = listSlice(told, i * 5, i * 5 + 5);
        const end = apply(lastIndexOf, path, ['/']);
        return new (the('File'))(only, apply(cut, path, [end + 1]), { file: [id, 0, size], type, lastModified, path: end < 0 || begins(path, '/') ? '' : path });
      });
      inputFiles.set(input, now = { ids: told && ids, list: freeze(asList('FileList', list)) });
    }
    return now.list;
  };
  const setFiles = (input, list) => {
    const parts = [];
    for (let i = 0; i < list.length; i++) {
      const file = list[i];
      if (!internals.isFile(file)) throw new TypeError('the list has something that is not a File');
      const id = internals.fileId(file);
      if (id === undefined) listAdd(parts, file.name, file.type, internals.blobBytes(file));
      else listPush(parts, id);
    }
    inputFiles.set(input, { list });
    rare(6).filesSet(input, parts);
    native.setCurrentValue(input, list.length > 1 ? list.length + " files" : list.length ? list[0].name : null);
  };
  // Whether a control was checked in the markup. Rendering reads that in the document, so
  // that is where script changes go too. What is in an <input> or a <textarea> is a state of
  // its own, see `currentValue`.
  const initial = new WeakMap();
  const keep = (element, key, value) => {
    let all = initial.get(element);
    if (all === undefined) initial.set(element, (all = { __proto__: null }));
    if (!(key in all)) all[key] = value;
  };
  // Radios can belong to a form outside their ancestors. Both the tree
  // and the form owner must agree, including for radios without an owner.
  // The cache must not keep detached subtrees alive after a removal.
  const radioTrees = new WeakMap(), RadioRef = window.WeakRef;
  const radioDeref = RadioRef.prototype.deref;
  const radioGroup = (e) => {
    const name = ownAttr(e, 'name');
    if (!name) return [e];
    const root = e.getRootNode(), version = native.radioVersion(root);
    const cached = radioTrees.get(root);
    let groups = cached && apply(radioDeref, cached, []);
    if (!groups || groups.version !== version) {
      groups = { version, owners: new WeakMap() };
      const add = (radio) => {
        const key = ownAttr(radio, 'name');
        if (!key) return;
        const owner = formOwner(radio) ?? groups;
        let names = groups.owners.get(owner);
        if (!names) groups.owners.set(owner, names = new Map());
        let group = names.get(key);
        if (!group) names.set(key, group = []);
        listPush(group, radio);
      };
      const selector = 'input[type=radio i]';
      if (root instanceof Element && apply(isOne, root, [selector])) add(root);
      for (const radio of each(root.querySelectorAll(selector))) add(radio);
      radioTrees.set(root, new RadioRef(groups));
    }
    return groups.owners.get(formOwner(e) ?? groups)?.get(name) ?? [e];
  };
  const setChecked = (e, checked) => {
    const was = ownAttr(e, 'checked') !== null;
    keep(e, 'checked', was);
    let previous;
    if (checked && e.type === 'radio') {
      for (const other of each(radioGroup(e))) {
        if (other === e || ownAttr(other, 'checked') === null) continue;
        previous = other;
        keep(other, 'checked', true);
        dropAttr(other, 'checked');
      }
    }
    if (was !== checked) flipAttr(e, 'checked', checked);
    return previous;
  };
  const urlPart = (proto, names) => {
    for (const name of each(names)) {
      accessor(proto, name,
        function get() { return native.url(this.href)?.[URL_PARTS.indexOf(name)] ?? (name === 'protocol' ? ':' : ''); },
        function set(v) {
          const changed = native.urlSet(this.href, name, `${v}`);
          if (changed) putAttr(this, 'href', changed[0]);
        });
    }
  };
  const optionsOf = (select) => [...each(select.querySelectorAll('option'))];
  const pick = (option, on) => {
    const was = ownAttr(option, 'selected') !== null;
    if (was === on) return;
    keep(option, 'selected', was);
    flipAttr(option, 'selected', on);
  };
  // What is chosen: of those that are marked the last one, unless there may be several. A list
  // that drops down shows its first option if there is none.
  const chosenOf = (select) => {
    const marked = select.querySelectorAll('option[selected]');
    if (select.multiple) return [...each(marked)];
    if (marked.length > 0) return [marked[marked.length - 1]];
    if (native.currentValue(select, true) !== null || select.size > 1) return [];
    const first = listFind(optionsOf(select), (o) => !o.disabled && !o.parentNode.disabled);
    return first === undefined ? [] : [first];
  };
  const chosenAt = (select) => {
    const { 0: first } = chosenOf(select);
    return first === undefined ? -1 : listIndexOf(optionsOf(select), first);
  };
  const chooseAt = (select, at) => {
    at |= 0;
    const all = optionsOf(select);
    listEach(all, (o, i) => pick(o, i === at));
    // The document knows of it, for what is painted and sent.
    native.setCurrentValue(select, at < 0 || at >= all.length ? '' : null);
  };
  const addOption = (select, option, before) => {
    if (before !== null && typeof before !== 'object') before = optionsOf(select)[before | 0] ?? null;
    (before?.parentNode ?? select).insertBefore(option, before);
  };
  // As many as there may be by a number.
  const MOST_OPTIONS = 100000;
  const resizeOptions = (select, n) => {
    const all = optionsOf(select);
    for (const o of each(listSlice(all, n))) o.remove();
    if (n > MOST_OPTIONS) return;
    for (let i = all.length; i < n; i++) select.appendChild(document.createElement('option'));
  };
  internals.setOptionAt = (select, at, option) => {
    const now = optionsOf(select)[at];
    if (option === null || option === undefined) {
      now?.remove();
    } else if (!(option instanceof HTMLElement) || apply(localNameOf, option, []) !== 'option') {
      throw new TypeError('that is no <option>');
    } else if (now !== undefined) {
      if (now !== option) now.parentNode.replaceChild(option, now);
    } else if (at < MOST_OPTIONS) {
      resizeOptions(select, at);
      select.appendChild(option);
    }
    return true;
  };
  // `select.options`: one list for each, which goes along with the document.
  const optionLists = new WeakMap();
  const optionList = (select) => {
    let list = optionLists.get(select);
    if (list !== undefined) return list;
    const live = select.getElementsByTagName('option');
    const isPlace = (key) => typeof key === 'string' && /^(?:0|[1-9]\d{0,8})$/.test(key);
    const { get, set, has, deleteProperty, defineProperty: put, getOwnPropertyDescriptor: read, ownKeys } = Reflect;
    const change = (target, key, value, self) => {
      if (key === 'length') resizeOptions(select, value >>> 0);
      else if (isPlace(key)) internals.setOptionAt(select, +key, value);
      else return set(target, key, value, self);
      return true;
    };
    list = new Proxy(asList('HTMLOptionsCollection', []), {
      __proto__: null,
      get: (target, key, self) => (key === 'length' ? live.length : isPlace(key) ? live[key] : get(target, key, self)),
      set: change,
      has: (target, key) => (isPlace(key) ? +key < live.length : has(target, key)),
      deleteProperty: (target, key) => (isPlace(key) ? +key >= live.length : deleteProperty(target, key)),
      defineProperty: (target, key, d) => (isPlace(key) ? 'value' in d && change(target, key, d.value) : put(target, key, d)),
      getOwnPropertyDescriptor(target, key) {
        if (key === 'length') return { __proto__: null, value: live.length, writable: true, enumerable: false, configurable: false };
        if (!isPlace(key)) return read(target, key);
        return +key < live.length ? { __proto__: null, value: live[key], writable: true, enumerable: true, configurable: true } : undefined;
      },
      ownKeys(target) {
        const all = [];
        for (let i = 0; i < live.length; i++) listPush(all, `${i}`);
        for (const key of each(ownKeys(target))) listPush(all, key);
        return all;
      },
    });
    optionLists.set(select, list);
    optionLists.set(list, select);
    return list;
  };
  const selectOf = (list) => {
    const select = optionLists.get(list);
    if (select === undefined) throw new TypeError('that is not the list of a <select>');
    return select;
  };
  internals.optionsMembers = {
    get length() { return optionsOf(selectOf(this)).length; },
    set length(v) { resizeOptions(selectOf(this), v >>> 0); },
    add(option, before = null) { addOption(selectOf(this), option, before); },
    remove(i) { optionsOf(selectOf(this))[i | 0]?.remove(); },
    namedItem(name) {
      name = `${name}`;
      return (name && listFind([...each(this)], (o) => o.id === name || ownAttr(o, 'name') === name)) || null;
    },
    get selectedIndex() { return chosenAt(selectOf(this)); },
    set selectedIndex(v) { chooseAt(selectOf(this), v); },
  };
  // What an <output> says without script, once that has given it a value.
  const outputs = new WeakMap();
  // A form is reset: as far as script or a click has changed them, controls are as in the markup.
  internals.restoreControl = (e) => {
    const back = (element) => {
      const was = initial.get(element);
      if (was === undefined) return;
      initial.delete(element);
      for (const key in was) flipAttr(element, key, was[key]);
    };
    const { localName } = e;
    if (localName === 'input') back(e);
    else if (localName === 'select') {
      native.setCurrentValue(e, null);
      listEach(optionsOf(e), back);
    } else if (localName === 'output' && outputs.has(e)) {
      e.textContent = outputs.get(e);
      outputs.delete(e);
    }
  };
  // The user has clicked it, and it is changed already: `defaultChecked` is no longer what it is.
  internals.clickedControl = (e) => {
    if (!(e instanceof HTMLElement) || apply(localNameOf, e, []) !== 'input') return;
    const { type } = e;
    if (type === 'checkbox') keep(e, 'checked', ownAttr(e, 'checked') === null);
  };
  // The shell calls this before changing any checked attributes.
  internals.beforeRadio = (e) => {
    keep(e, 'checked', ownAttr(e, 'checked') !== null);
    for (const other of each(radioGroup(e))) {
      if (ownAttr(other, 'checked') !== null) keep(other, 'checked', true);
    }
  };
  // What a form with `method=dialog` does instead of sending something. Whether it is one.
  internals.closesDialog = (form, by) => {
    const method = (by && ownAttr(by, 'formmethod')) ?? ownAttr(form, 'method') ?? '';
    if (apply(toLowerCase, method, []) !== 'dialog') return false;
    const dialog = form.closest('dialog');
    if (dialog !== null) apply(dialogMembers.close, dialog, [(by && ownAttr(by, 'value')) ?? undefined]);
    return true;
  };
  internals.controlAt = (e, at) => (apply(localNameOf, e, []) === 'select' ? optionList(e) : controlsOf(e))[at];
  const rowMembers = {
    get rows() { return this.querySelectorAll(':scope > tr'); },
    insertRow(index = -1) {
      const row = document.createElement('tr');
      this.insertBefore(row, index < 0 ? null : this.rows[index] ?? null);
      return row;
    },
    deleteRow(index) { this.rows[index < 0 ? this.rows.length - 1 : index]?.remove(); },
  };
  // 1 if it loads, 0 if nobody knows, see `ImageState`.
  const pictureState = (image) => mediaParts?.pictureState(image) ?? rare(8).player(0, image);
  const requestImage = (image) => {
    if (pictureState(image) !== 0) return;
    // The host loads no pictures. Script that waits for one goes on as if it
    // had arrived.
    later(() => { if (ownAttr(image, 'src')) dispatch(image, new Event('load'), true); });
  };

  // Handlers that an element has on behalf of the window, with its accessors.
  const forWindow = (p, local) => defineHandlers([p], windowEvents, (self) => checkElement(self, XHTML, local));
  const scriptContent = getOwnPropertyDescriptor(Node.prototype, 'textContent');

  const members = {
    __proto__: null,
    HTMLAnchorElement(p) {
      links(p, 'href');
      string(p, 'target rel download type hreflang name ping coords charset rev shape hrefTranslate');
      keyword(p, 'referrerPolicy', policies);
      tokenProperty(p, 'relList', 'rel');
      urlPart(p, listSlice(URL_PARTS, 1));
      define(p, {
        toString() { return this.href; },
        get text() { return this.textContent; },
        set text(v) { this.textContent = v; },
      });
    },
    HTMLAreaElement(p) {
      links(p, 'href');
      string(p, 'target alt coords shape rel download ping hreflang type');
      bool(p, 'noHref');
      define(p, { toString() { return this.href; } });
      keyword(p, 'referrerPolicy', policies);
      tokenProperty(p, 'relList', 'rel');
      urlPart(p, listSlice(URL_PARTS, 1));
    },
    HTMLBaseElement(p) { actionOf(p, 'href'); string(p, 'target'); },
    HTMLLinkElement(p) {
      links(p, 'href');
      string(p, 'rel type media hreflang integrity imageSrcset imageSizes charset rev target');
      keyword(p, 'as', 'fetch audio document embed font image manifest object report script sharedworker style track video worker xslt');
      keyword(p, 'referrerPolicy', policies);
      keyword(p, 'fetchPriority', 'high low auto', 'auto');
      keyword(p, 'crossOrigin', shares, null, 'anonymous');
      bool(p, 'disabled');
      tokenProperty(p, 'relList', 'rel', ['stylesheet', 'preload', 'modulepreload', 'icon', 'alternate', 'preconnect', 'prefetch', 'dns-prefetch']);
      tokenProperty(p, 'sizes', 'sizes');
      accessor(p, 'sheet', function get() { return /\bstylesheet\b/i.test(this.rel) ? sheetOf(this) : null; });
    },
    HTMLMetaElement(p) { string(p, 'name content media httpEquiv=http-equiv charset scheme'); },
    HTMLStyleElement(p) {
      string(p, 'media type');
      accessor(p, 'sheet', function get() { return sheetOf(this); });
      let disabled;
      accessor(p, 'disabled', () => !!disabled, (v) => { disabled = !!v; });
    },
    HTMLScriptElement(p) {
      links(p, 'src');
      string(p, 'type charset integrity event htmlFor=for');
      keyword(p, 'referrerPolicy', policies);
      keyword(p, 'fetchPriority', 'high low auto', 'auto');
      keyword(p, 'crossOrigin', shares, null, 'anonymous');
      bool(p, 'defer noModule');
      // Scripts made by script are async unless told otherwise.
      define(p, {
        get async() { return ownAttr(this, 'async') !== null || (rare(8).forceAsync(this) ?? !this.isConnected); },
        set async(v) {
          rare(8).forceAsync(checkElement(this, XHTML, 'script'), false);
          flipAttr(this, 'async', !!v);
        },
        get text() { return this.textContent; },
        get textContent() { return apply(scriptContent.get, checkElement(this, XHTML, 'script'), []); },
        set textContent(v) { apply(scriptContent.set, checkElement(this, XHTML, 'script'), [v]); },
        get innerText() { return renderedText(checkElement(this, XHTML, 'script')); },
        set innerText(v) { rare(8).setScriptText(checkElement(this, XHTML, 'script'), v, 'HTMLScriptElement innerText'); },
        set text(v) { rare(8).setScriptText(this, v, 'HTMLScriptElement text'); },
      });
    },
    HTMLTitleElement(p) {
      accessor(p, 'text', function get() { return this.textContent; }, function set(v) { this.textContent = v; });
    },
    HTMLTemplateElement(p) {
      accessor(p, 'content', function get() { return native.templateContent(this); });
      keyword(p, 'shadowRootMode', 'open closed');
      bool(p, 'shadowRootDelegatesFocus shadowRootClonable shadowRootSerializable');
    },
    HTMLSlotElement(p) {
      string(p, 'name');
      define(p, {
        assignedNodes(options) { return rare(5).assigned(this, !!options?.flatten); },
        assignedElements(options) { return listFilter(rare(5).assigned(this, !!options?.flatten), (n) => n instanceof Element); },
        assign(...nodes) {
          if (!listEvery(nodes, (n) => n instanceof Element || n instanceof Text)) throw new TypeError('only elements and text have a slot');
          rare(5).assignSlot(this, nodes);
        },
      });
    },
    HTMLImageElement(p) {
      string(p, 'alt srcset sizes useMap name align');
      emptied(p, 'border');
      links(p, 'lowsrc longDesc');
      number(p, 'hspace vspace');
      keyword(p, 'loading', 'lazy eager', 'eager');
      keyword(p, 'decoding', 'async sync auto', 'auto');
      keyword(p, 'referrerPolicy', policies);
      keyword(p, 'fetchPriority', 'high low auto', 'auto');
      keyword(p, 'crossOrigin', shares, null, 'anonymous');
      bool(p, 'isMap');
      const size = (name, axis) => accessor(p, name,
        function get() {
          if (native.rect(this)) return native.offsetSize(this, axis === 1, true);
          return parseInt(ownAttr(this, name), 10) || (rare(8).imageSize(this)?.[axis] ?? 0);
        },
        function set(v) { v >>>= 0; putAttr(this, name, v > 0x7fffffff ? 0 : v); });
      size('width', 0);
      size('height', 1);
      const natural = (image, axis) => rare(8).imageSize(image)?.[axis]
        ?? (pictureState(image) === 0 && parseInt(ownAttr(image, ['width', 'height'][axis]), 10) || 0);
      define(p, {
        get src() {
          const v = ownAttr(this, 'src');
          return v === null ? '' : native.resolve(v, this) ?? v;
        },
        set src(v) {
          putAttr(this, 'src', v);
          requestImage(this);
        },
        get currentSrc() {
          const chosen = rare(8).imageSource(this) ?? this.src;
          // One that is no URL is told as it is written.
          return chosen || (ownAttr(this, 'srcset') === null && ownAttr(this, 'src') || '');
        },
        get complete() {
          return pictureState(this) !== 1 || !ownAttr(this, 'src') && ownAttr(this, 'srcset') === null;
        },
        get naturalWidth() { return natural(this, 0); },
        get naturalHeight() { return natural(this, 1); },
        get x() { return boxOf(this).left; },
        get y() { return boxOf(this).top; },
        decode() { return media().decodePicture(this); },
      });
    },
    HTMLIFrameElement(p) {
      links(p, 'src longDesc');
      string(p, 'name width height allow srcdoc align scrolling frameBorder');
      emptied(p, 'marginHeight marginWidth');
      keyword(p, 'loading', 'lazy eager', 'eager');
      keyword(p, 'referrerPolicy', policies);
      bool(p, 'allowFullscreen');
      tokenProperty(p, 'sandbox', 'sandbox');
      define(p, { get contentDocument() { return native.frameDocument(this); } });
    },
    HTMLEmbedElement(p) { links(p, 'src'); string(p, 'type width height align name'); },
    HTMLObjectElement(p) {
      links(p, 'data codeBase');
      string(p, 'type name useMap width height align archive code standby codeType');
      emptied(p, 'border');
      bool(p, 'declare');
      number(p, 'hspace vspace');
    },
    HTMLParamElement(p) { string(p, 'name value type valueType'); },
    HTMLMediaElement(p) {
      links(p, 'src');
      keyword(p, 'crossOrigin', shares, null, 'anonymous');
      keyword(p, 'loading', 'lazy eager', 'eager');
      bool(p, 'autoplay loop controls defaultMuted=muted');
      // The rest is in `prelude_media.js`.
    },
    HTMLVideoElement(p) {
      number(p, 'width height');
      links(p, 'poster');
      bool(p, 'playsInline');
      bool(p, 'disablePictureInPicture');
      tokenProperty(p, 'controlsList', 'controlslist', ['nodownload', 'nofullscreen', 'noremoteplayback']);
      define(p, {
        get videoWidth() { return media().stateOf(this).width; },
        get videoHeight() { return media().stateOf(this).height; },
      });
    },
    HTMLSourceElement(p) { links(p, 'src'); string(p, 'srcset sizes media type'); number(p, 'width height'); },
    HTMLTrackElement(p) {
      links(p, 'src');
      string(p, 'label srclang');
      bool(p, 'default');
      keyword(p, 'kind', 'subtitles captions descriptions chapters metadata', 'subtitles', 'metadata');
    },
    HTMLCanvasElement(p) {
      for (const { 0: name, 1: fallback } of each([['width', 300], ['height', 150]])) {
        accessor(p, name,
          function get() {
            const n = reflect.integerOf(ownAttr(this, name));
            return n >= 0 && n <= 0x7fffffff ? n : fallback;
          },
          function set(v) {
            v = `${v >>> 0 <= 0x7fffffff ? v >>> 0 : fallback}`;
            // The same size clears it, too.
            if (ownAttr(this, name) === v) canvasParts?.resized(this);
            else putAttr(this, name, v);
          });
      }
      define(p, {
        // Null is what pages get when a context is not available.
        getContext(type, options) { return drawsCanvas ? canvas2d().getContext(this, type, options) : null; },
        toDataURL(type, quality) { return drawsCanvas ? canvas2d().toDataURL(this, type, quality) : 'data:,'; },
        toBlob(callback, type, quality) {
          if (drawsCanvas) canvas2d().toBlob(this, callback, type, quality);
          else later(() => callback(null));
        },
        captureStream(rate) {
          if (!drawsCanvas) throw new DOMException('there are no canvases', 'NotSupportedError');
          the('MediaStream');
          return internals.tracks.canvas(this, rate);
        },
        transferControlToOffscreen() {
          if (!drawsCanvas) throw new DOMException('there are no canvases', 'NotSupportedError');
          return canvas2d().handOver(this);
        },
      });
    },
    HTMLFormElement(p) {
      string(p, 'name target acceptCharset=accept-charset rel');
      bool(p, 'noValidate');
      actionOf(p, 'action');
      keyword(p, 'autocomplete', 'on off', 'on');
      keyword(p, 'enctype encoding=enctype', encodings, FORM);
      keyword(p, 'method', 'get post dialog', 'get');
      tokenProperty(p, 'relList', 'rel');
      define(p, {
        get elements() {
          const all = controlsOf(this);
          const named = new Map();
          for (const e of each(all)) {
            for (const name of each([ownAttr(e, 'name'), e.id])) {
              if (!name) continue;
              const found = named.get(name);
              if (found === undefined) named.set(name, [e]);
              else if (listLast(found) !== e) listPush(found, e);
            }
          }
          for (const { 0: name, 1: found } of each(named)) {
            if (name in all) continue;
            defineProperty(all, name, { value: found.length < 2 ? found[0] : asList('RadioNodeList', found), configurable: true });
          }
          defineProperty(all, 'namedItem', { value: (name) => controlNamed(all, `${name}`) ?? null, configurable: true });
          return asList('HTMLFormControlsCollection', all);
        },
        get length() { return controlsOf(this).length; },
        [Symbol.iterator]() { return apply(A.values, controlsOf(this), []); },
        submit() { if (!internals.closesDialog(this, null) && !native.submitForm(this, null)) native.log(3, 'form submission is not supported yet'); },
        requestSubmit(submitter = null) {
          if (submitter !== null && submitter !== undefined) {
            if (!/^(?:submit|image)$/.test(submitter.type)) throw new TypeError('the submitter is not a submit button');
            if (submitter.form !== this) throw new DOMException('the submitter is not of this form', 'NotFoundError');
          }
          if (!this.noValidate && !submitter?.formNoValidate && !this.reportValidity()) return;
          const event = new (the('SubmitEvent'))('submit', { bubbles: true, cancelable: true, submitter });
          // A host may have put its own `submit` in the place of this one.
          if (dispatch(this, event, true) && !internals.closesDialog(this, submitter) && !native.submitForm(this, submitter)) this.submit();
        },
        reset() {
          if (!dispatch(this, new Event('reset', { bubbles: true, cancelable: true }), true)) return;
          internals.forgetEdits(this);
          // A callback can change ownership for the next reset, not this one.
          const controls = controlsOf(this);
          for (const e of each(controls)) {
            if (e.localName !== 'input' && e.localName !== 'textarea') continue;
            if (e.type === 'file') e.value = '';
            else native.setCurrentValue(e, null);
          }
          if (!hasFormDefinitions) return;
          for (const e of each(controls)) {
            const callback = upgraded.get(e)?.formReset;
            if (callback) guarded(() => apply(callback, e, []));
          }
        },
        // Each of them hears about it.
        checkValidity() {
          return validation().examine([...each(this.elements)]);
        },
        reportValidity() {
          return validation().examine([...each(this.elements)], true);
        },
      });
    },
    HTMLLabelElement(p) {
      string(p, 'htmlFor=for');
      define(p, {
        get control() {
          return this.htmlFor ? document.getElementById(this.htmlFor)
            : this.querySelector('button, input, meter, output, progress, select, textarea');
        },
        get form() { return this.control?.form ?? null; },
      });
    },
    HTMLInputElement(p) {
      bool(p, 'incremental');
      string(p, 'autocomplete name placeholder pattern min max step accept alt dirName align useMap formTarget');
      links(p, 'src');
      actionOf(p, 'formAction');
      keyword(p, 'formEnctype', encodings, '', FORM);
      keyword(p, 'formMethod', 'get post dialog', '', 'get');
      keyword(p, 'popoverTargetAction', 'toggle show hide', 'toggle');
      define(p, popoverTarget);
      number(p, 'width height');
      lengthOf(p, 'maxLength minLength');
      positive(p, 'size', 20);
      bool(p, 'disabled readOnly required multiple formNoValidate switch alpha webkitdirectory');
      keyword(p, 'colorSpace', 'limited-srgb display-p3', 'limited-srgb');
      keyword(p, 'type', 'hidden text search tel url email password date month week time datetime-local number range color '
        + 'checkbox radio file submit image reset button', 'text');
      define(p, formOf);
      define(p, validity);
      define(p, textControl);
      // The value of the markup. What is in the control now is no attribute.
      const initialText = (e) => ownAttr(e, 'value') ?? '';
      // These show the attribute as it is.
      const plain = /^(?:hidden|submit|image|reset|button|checkbox|radio)$/;
      const valueAs = (e, n) => { writeControl(e, 'value', Number.isNaN(n) ? '' : inputValues().textsOf[e.type](n)); };
      const noNumber = () => { throw new DOMException('the control holds no number', 'InvalidStateError'); };
      define(p, {
        get value() {
          const { type } = this;
          if (type === 'file') {
            const list = filesOf(this);
            return list.length ? `C:\\fakepath\\${list[0].name}` : '';
          }
          const own = native.currentValue(this);
          if (plain.test(type)) return own ?? (type === 'checkbox' || type === 'radio' ? 'on' : '');
          return inputValues().sanitize(this, type, own ?? '', initialText(this));
        },
        set value(v) {
          const { type } = this;
          if (type === 'file') {
            if (v !== null && `${v}` !== '') throw new DOMException('only the user can choose a file', 'InvalidStateError');
            return setFiles(this, freeze(asList('FileList', [])));
          }
          v = v === null ? '' : `${v}`;
          if (plain.test(type)) {
            // It may have been typed when this was a field.
            native.setCurrentValue(this, null);
            if (ownAttr(this, 'value') !== v) putAttr(this, 'value', v);
            return;
          }
          const old = this.value;
          v = inputValues().sanitize(this, type, v, initialText(this));
          userEdited.delete(this);
          native.setCurrentValue(this, v);
          if (old !== v) caretToEnd(this);
        },
        get defaultValue() { return initialText(this); },
        set defaultValue(v) { putAttr(this, 'value', v); },
        get checked() { return ownAttr(this, 'checked') !== null; },
        set checked(v) { setChecked(this, !!v); },
        get defaultChecked() { return initial.get(this)?.checked ?? ownAttr(this, 'checked') !== null; },
        set defaultChecked(v) {
          const was = initial.get(this);
          if (was !== undefined && 'checked' in was) was.checked = !!v;
          else flipAttr(this, 'checked', !!v);
        },
        get indeterminate() { return internals.isMixed(this); },
        set indeterminate(v) { internals.setMixed(this, v); },
        get valueAsNumber() {
          const read = inputValues().numbersOf[this.type];
          return read === undefined ? NaN : read(this.value);
        },
        set valueAsNumber(v) {
          v = +v;
          if (v === Infinity || v === -Infinity) throw new TypeError('the number is not finite');
          if (inputValues().numbersOf[this.type] === undefined) noNumber();
          valueAs(this, v);
        },
        get valueAsDate() {
          const { type } = this;
          if (!/^(?:date|month|week|time)$/.test(type)) return null;
          const n = inputValues().numbersOf[type](this.value);
          if (Number.isNaN(n)) return null;
          const date = new InputDate(type === 'month' ? 0 : n);
          if (type === 'month') apply(setUTCFullYear, date, [1970, n, 1]);
          return Number.isNaN(inputTime(date)) ? null : date;
        },
        set valueAsDate(v) {
          v ??= null;
          if (typeof v !== 'object') throw new TypeError('the value is not a Date');
          const { type } = this;
          if (!/^(?:date|month|week|time)$/.test(type)) noNumber();
          let n = v === null ? NaN : inputTime(v);
          if (type === 'month' && !Number.isNaN(n)) n = monthIndex(v);
          valueAs(this, n);
        },
        get files() { return this.type === 'file' ? filesOf(this) : null; },
        set files(list) {
          if (list === null || list === undefined) return;
          const other = native.kinOf(0, list)?.the('FileList');
          if (!isA('FileList', list) && !(other && list instanceof other)) throw new TypeError('the value is not a FileList');
          if (this.type === 'file') setFiles(this, list);
        },
        get list() { return document.getElementById(ownAttr(this, 'list') ?? '') ?? null; },
        stepUp(n = 1) {
          const next = inputValues().stepped(this, this.type, n | 0, 1, readControl(this, 'value'), initialText(this));
          if (next !== null) writeControl(this, 'value', next);
        },
        stepDown(n = 1) {
          const next = inputValues().stepped(this, this.type, n | 0, -1, readControl(this, 'value'), initialText(this));
          if (next !== null) writeControl(this, 'value', next);
        },
        showPicker() {
          const { type } = this;
          const fixed = this.readOnly && !/^(?:button|checkbox|color|file|hidden|image|radio|range|reset|submit)$/.test(type);
          validation().showPicker(this, fixed, type === 'file' || type === 'color');
        },
      });
      ownAccess.input = { value: getOwnPropertyDescriptor(p, 'value'), checked: getOwnPropertyDescriptor(p, 'checked') };
    },
    HTMLButtonElement(p) {
      string(p, 'name value formTarget');
      actionOf(p, 'formAction');
      keyword(p, 'formEnctype', encodings, '', FORM);
      keyword(p, 'formMethod', 'get post dialog', '', 'get');
      keyword(p, 'popoverTargetAction', 'toggle show hide', 'toggle');
      define(p, {
        get type() { return buttonType(this); },
        set type(v) { putAttr(this, 'type', v); },
      });
      bool(p, 'disabled formNoValidate');
      define(p, popoverTarget);
      define(p, {
        get command() { return buttonCommand(this); },
        set command(v) { putAttr(this, 'command', v); },
        get commandForElement() { return internals.elementNamed(this, 'commandfor'); },
        set commandForElement(v) { internals.nameElement(this, 'commandfor', v); },
      });
      define(p, formOf);
      define(p, validity);
    },
    HTMLTextAreaElement(p) {
      string(p, 'name placeholder wrap autocomplete dirName');
      positive(p, 'rows', 2, true);
      positive(p, 'cols', 20, true);
      lengthOf(p, 'maxLength minLength');
      bool(p, 'disabled readOnly required');
      define(p, formOf);
      define(p, validity);
      define(p, textControl);
      define(p, {
        get type() { return 'textarea'; },
        get value() { return (native.currentValue(this, true) ?? this.defaultValue).replace(/\r\n?/g, '\n'); },
        set value(v) {
          v = v === null ? '' : `${v}`.replace(/\r\n?/g, '\n');
          const old = this.value;
          userEdited.delete(this);
          native.setCurrentValue(this, v);
          if (old !== v) caretToEnd(this);
        },
        get defaultValue() {
          let text = '';
          for (const child of each(this.childNodes)) if (child.nodeType === 3) text += child.data;
          return text;
        },
        set defaultValue(v) { this.textContent = `${v}`; },
        get textLength() { return this.value.length; },
      });
      ownAccess.textarea = { value: getOwnPropertyDescriptor(p, 'value') };
    },
    HTMLSelectElement(p) {
      string(p, 'name autocomplete');
      number(p, 'size');
      bool(p, 'disabled required multiple');
      define(p, formOf);
      define(p, validity);
      define(p, {
        get type() { return this.multiple ? 'select-multiple' : 'select-one'; },
        showPicker() { validation().showPicker(this, false, false); },
        get options() { return optionList(this); },
        get length() { return optionsOf(this).length; },
        set length(n) { resizeOptions(this, n >>> 0); },
        get selectedOptions() { return asList('HTMLOptionsCollection', chosenOf(this)); },
        get selectedIndex() { return chosenAt(this); },
        set selectedIndex(v) { chooseAt(this, v); },
        get value() { return chosenOf(this)[0]?.value ?? ''; },
        set value(v) {
          v = `${v}`;
          chooseAt(this, listFindIndex(optionsOf(this), (o) => o.value === v));
        },
        add(option, before = null) { addOption(this, option, before); },
        item(i) { return optionsOf(this)[i >>> 0] ?? null; },
        namedItem(name) { return apply(internals.optionsMembers.namedItem, optionList(this), [name]); },
        remove(i) {
          if (i === undefined) Element.prototype.remove.call(this);
          else optionsOf(this)[i]?.remove();
        },
        [Symbol.iterator]() { return optionsOf(this).values(); },
      });
    },
    HTMLOptGroupElement(p) { string(p, 'label'); bool(p, 'disabled'); },
    HTMLOptionElement(p) {
      bool(p, 'disabled');
      define(p, {
        get defaultSelected() { return initial.get(this)?.selected ?? ownAttr(this, 'selected') !== null; },
        set defaultSelected(v) {
          const was = initial.get(this);
          if (was !== undefined && 'selected' in was) was.selected = !!v;
          else flipAttr(this, 'selected', !!v);
        },
        get text() { return this.textContent.trim().replace(/\s+/g, ' '); },
        set text(v) { this.textContent = v; },
        get value() { return ownAttr(this, 'value') ?? this.text; },
        set value(v) { putAttr(this, 'value', v); },
        get label() { return ownAttr(this, 'label') ?? this.text; },
        set label(v) { putAttr(this, 'label', v); },
        get index() { return Math.max(0, optionsOf(this.closest('select') ?? this).indexOf(this)); },
        get form() { return this.closest('form'); },
        get selected() {
          const select = this.closest('select');
          return select === null || select.multiple ? ownAttr(this, 'selected') !== null : chosenOf(select)[0] === this;
        },
        set selected(v) {
          const select = this.closest('select');
          if (v && select && !select.multiple) chooseAt(select, this.index);
          else pick(this, !!v);
        },
      });
    },
    HTMLOutputElement(p) {
      string(p, 'name');
      tokenProperty(p, 'htmlFor', 'for');
      define(p, formOf);
      define(p, {
        get value() { return this.textContent; },
        set value(v) {
          if (!outputs.has(this)) outputs.set(this, this.textContent);
          this.textContent = v;
        },
        get defaultValue() { return outputs.get(this) ?? this.textContent; },
        set defaultValue(v) {
          if (outputs.has(this)) outputs.set(this, `${v}`);
          else this.textContent = v;
        },
      });
    },
    HTMLFieldSetElement(p) {
      string(p, 'name');
      bool(p, 'disabled');
      define(p, formOf);
      define(p, { get elements() { return this.querySelectorAll('button, fieldset, input, output, select, textarea'); } });
    },
    HTMLProgressElement(p) {
      define(p, labelled);
      real(p, 'max', 1, 0);
      define(p, {
        get value() { return Math.min(Math.max(realOf(ownAttr(this, 'value')) || 0, 0), this.max); },
        set value(v) {
          v = +v;
          if (v - v !== 0) throw new TypeError('the number is not finite');
          putAttr(this, 'value', v);
        },
        get position() { return ownAttr(this, 'value') !== null ? Math.min(1, this.value / this.max) : -1; },
      });
    },
    HTMLMeterElement(p) { define(p, labelled); real(p, 'value min low high optimum'); real(p, 'max', 1); },
    HTMLDetailsElement(p) { bool(p, 'open'); string(p, 'name'); },
    HTMLDialogElement(p) {
      bool(p, 'open');
      define(p, dialogMembers);
    },
    HTMLTableElement(p) {
      string(p, 'align border frame rules summary width');
      emptied(p, 'bgColor cellPadding cellSpacing');
      define(p, {
        get caption() { return this.querySelector(':scope > caption'); },
        get tHead() { return this.querySelector(':scope > thead'); },
        get tFoot() { return this.querySelector(':scope > tfoot'); },
        get tBodies() { return this.querySelectorAll(':scope > tbody'); },
        get rows() { return this.querySelectorAll(':scope > tr, :scope > * > tr'); },
        createTHead() {
          const after = () => this.querySelector(':scope > :not(caption, colgroup)');
          return this.tHead ?? this.insertBefore(document.createElement('thead'), after());
        },
        createTFoot() { return this.tFoot ?? this.appendChild(document.createElement('tfoot')); },
        createTBody() {
          const last = listLast([...each(this.tBodies)]);
          return this.insertBefore(document.createElement('tbody'), last?.nextSibling ?? null);
        },
        createCaption() { return this.caption ?? this.insertBefore(document.createElement('caption'), this.firstChild); },
        insertRow(index = -1) {
          const body = listLast([...each(this.tBodies)]) ?? this.createTBody();
          return rowMembers.insertRow.call(body, index);
        },
        deleteRow(index) { rowMembers.deleteRow.call(this, index); },
      });
    },
    HTMLTableSectionElement(p) { string(p, cellLines); define(p, rowMembers); },
    HTMLTableCaptionElement(p) { string(p, 'align'); },
    HTMLTableColElement(p) { number(p, 'span', 1, 1, 1000); string(p, `${cellLines} width`); },
    HTMLTableRowElement(p) {
      string(p, cellLines);
      emptied(p, 'bgColor');
      define(p, {
        get cells() { return this.querySelectorAll(':scope > td, :scope > th'); },
        get rowIndex() { return [...each(this.closest('table')?.rows ?? [])].indexOf(this); },
        get sectionRowIndex() { return [...each(this.parentNode?.children ?? [])].indexOf(this); },
        insertCell(index = -1) {
          return this.insertBefore(document.createElement('td'), index < 0 ? null : this.cells[index] ?? null);
        },
        deleteCell(index) { this.cells[index]?.remove(); },
      });
    },
    HTMLTableCellElement(p) {
      number(p, 'colSpan', 1, 1, 1000);
      number(p, 'rowSpan', 1, 0, 65534);
      string(p, `headers abbr axis height width ${cellLines}`);
      emptied(p, 'bgColor');
      bool(p, 'noWrap');
      keyword(p, 'scope', 'row col rowgroup colgroup');
      define(p, { get cellIndex() { return [...each(this.parentNode?.children ?? [])].indexOf(this); } });
    },
    HTMLOListElement(p) { signed(p, 'start', 1); bool(p, 'reversed compact'); string(p, 'type'); },
    HTMLUListElement(p) { bool(p, 'compact'); string(p, 'type'); },
    HTMLDListElement(p) { bool(p, 'compact'); },
    HTMLMenuElement(p) { bool(p, 'compact'); },
    HTMLDirectoryElement(p) { bool(p, 'compact'); },
    HTMLLIElement(p) { signed(p, 'value'); string(p, 'type'); },
    HTMLParagraphElement(p) { string(p, 'align'); },
    HTMLDivElement(p) { string(p, 'align'); },
    HTMLHeadingElement(p) { string(p, 'align'); },
    HTMLLegendElement(p) {
      string(p, 'align');
      accessor(p, 'form', function get() { const parent = this.parentNode; return parent?.localName === 'fieldset' ? parent.form : null; });
    },
    HTMLHRElement(p) { string(p, 'align color size width'); bool(p, 'noShade'); },
    HTMLPreElement(p) { signed(p, 'width'); },
    HTMLBRElement(p) { string(p, 'clear'); },
    HTMLHtmlElement(p) { string(p, 'version'); },
    HTMLBodyElement(p) { emptied(p, 'text link vLink aLink bgColor'); string(p, 'background'); forWindow(p, 'body'); },
    HTMLFontElement(p) { emptied(p, 'color'); string(p, 'face size'); },
    HTMLFrameSetElement(p) { string(p, 'cols rows'); forWindow(p, 'frameset'); },
    HTMLFrameElement(p) {
      string(p, 'name scrolling frameBorder');
      links(p, 'src longDesc');
      bool(p, 'noResize');
      emptied(p, 'marginHeight marginWidth');
      define(p, { get contentDocument() { return native.frameDocument(this); } });
    },
    HTMLMarqueeElement(p) {
      string(p, 'bgColor height width');
      keyword(p, 'behavior', 'scroll slide alternate', 'scroll');
      keyword(p, 'direction', 'up right down left', 'left');
      number(p, 'hspace vspace');
      number(p, 'scrollAmount', 6);
      number(p, 'scrollDelay', 85);
      bool(p, 'trueSpeed');
      define(p, { start() {}, stop() {} });
    },
    HTMLModElement(p) { links(p, 'cite'); string(p, 'dateTime'); },
    HTMLTimeElement(p) { string(p, 'dateTime'); },
    HTMLDataElement(p) { string(p, 'value'); },
    HTMLQuoteElement(p) { links(p, 'cite'); },
    HTMLMapElement(p) { string(p, 'name'); },
  };
  const cellLines = 'align ch=char chOff=charoff vAlign';
  const decorate = (name, proto) => {
    members[name]?.(proto);
    inheritStatics(proto);
    defineProperty(proto, Symbol.toStringTag, { value: name, configurable: true });
  };

  // `new Image()` and its two siblings.
  const factory = (name, tagName, interfaceName, fill) => lazy(name, () => {
    const f = {
      [name]: function (...args) {
        if (!new.target) throw new TypeError(`${name} is a constructor`);
        const element = document.createElement(tagName);
        fill(element, ...each(args));
        return element;
      },
    }[name];
    f.prototype = window[interfaceName].prototype;
    computedNames.set(f, name);
    return f;
  });
  factory('Image', 'img', 'HTMLImageElement', (e, width, height) => {
    if (width !== undefined) e.width = width;
    if (height !== undefined) e.height = height;
  });
  factory('Option', 'option', 'HTMLOptionElement', (e, text = '', value, isDefault, selected) => {
    e.textContent = text;
    if (value !== undefined) e.value = value;
    if (isDefault || selected) putAttr(e, 'selected', '');
  });
  factory('Audio', 'audio', 'HTMLAudioElement', (e, src) => {
    putAttr(e, 'preload', 'auto');
    if (src !== undefined) e.src = src;
  });
