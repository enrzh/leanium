  // ===== prelude_text.js: `innerText` and `outerText` =====
  // The rendered text of HTML: by computed `display`, `visibility`, `white-space`
  // and `text-transform`. Not looked at: `::first-line` and `::first-letter`.

  // The text nodes and `<br>`s that setting `innerText` or `outerText` makes.
  function textLines(text, owner) {
    const fragment = owner.createDocumentFragment();
    const lines = `${text}`.split(/\r\n|\r|\n/);
    for (let i = 0; i < lines.length; i++) {
      if (i) fragment.appendChild(owner.createElement('br'));
      if (lines[i]) fragment.appendChild(owner.createTextNode(lines[i]));
    }
    return fragment;
  }

  function replaceByText(element, text) {
    const parent = element.parentNode;
    if (!parent) throw new DOMException('the element has no parent', 'NoModificationAllowedError');
    const next = element.nextSibling;
    const previous = element.previousSibling;
    const owner = element.ownerDocument;
    const fragment = textLines(text === null ? '' : text, owner);
    if (!fragment.firstChild) fragment.appendChild(owner.createTextNode(''));
    element.replaceWith(fragment);
    const join = (node) => {
      const after = node?.nodeType === 3 ? node.nextSibling : null;
      if (after?.nodeType !== 3) return;
      node.appendData(after.data);
      after.remove();
    };
    if (next) join(next.previousSibling);
    join(previous);
  }

  function renderedText(root) {
    const HTML = 'http://www.w3.org/1999/xhtml';
    const SVG = 'http://www.w3.org/2000/svg';
    // Elements whose children are not shown.
    const closed = /^(?:audio|canvas|embed|iframe|img|input|noscript|object|template|textarea|video)$/;
    const css = (element, name) => native.computed(element, name);
    // Not being rendered: all of the text, as it is in the tree.
    if (!root.isConnected) return root.textContent;
    let childOfAncestor = null;
    for (let e = root; e; e = e.assignedSlot ?? e.parentElement ?? e.getRootNode().host) {
      if (e !== root && (css(e, 'content-visibility') === 'hidden'
        || (e.localName === 'details' && !e.open && childOfAncestor !== e.querySelector(':scope > summary')))) return root.textContent;
      childOfAncestor = e;
      const display = css(e, 'display');
      if (display === undefined || display === 'none' || (e !== root && closed.test(e.localName))) return root.textContent;
    }

    let out = '';
    // Line breaks that are required before the next text, a collapsible space
    // that waits for it, and whether one here would be at the start of a line.
    let breaks = 0;
    let space = false;
    let start = true;
    // A visible row or cell contributes a separator if another follows,
    // even when that following box has hidden text.
    let rows = false;
    let cells = false;
    const flush = () => {
      if (breaks && out !== '') out += breaks === 2 ? '\n\n' : '\n';
      breaks = 0;
      if (space) out += ' ';
      space = false;
    };
    const block = (count) => {
      space = false;
      start = true;
      if (count > breaks) breaks = count;
    };
    const hard = (text) => {
      space = false;
      flush();
      out += text;
      start = true;
    };
    const cased = (text, style, wordStart) => {
      const how = style.transform;
      if (how === 'uppercase' || how === 'lowercase') {
        const lang = style.element.closest('[lang]')?.getAttribute('lang');
        if (lang && /^(?:tr|az|lt)(?:-|$)/i.test(lang)) {
          const language = apply(cut, lang, [0, 2]);
          return how === 'uppercase' ? text.toLocaleUpperCase(language) : text.toLocaleLowerCase(language);
        }
        return how === 'uppercase' ? text.toUpperCase() : text.toLowerCase();
      }
      if (how === 'capitalize' && wordStart) return text.replace(/[a-z\u00c0-\u024f\u0370-\u1fff]/i, (c) => c.toUpperCase());
      return text;
    };
    const collapsed = (text, style) => {
      const words = text.split(/[ \t\n\r\f]+/);
      for (let i = 0; i < words.length; i++) {
        if (i && !start) space = true;
        if (words[i] === '') continue;
        // Looking at the end of `out` costs, so only where it is needed.
        const word = cased(words[i], style, style.transform === 'capitalize' && (space || start || /\s/.test(out.slice(-1))));
        flush();
        out += word;
        start = false;
      }
    };
    const write = (data, style) => {
      if (!style.visible || data === '') return;
      // Between flex items, table cells and the like there is no white space.
      if (/flex|grid|^table(?!-(?:cell|caption))/.test(style.display) && !/[^ \t\n\r\f]/.test(data)) return;
      const white = style.white;
      if (white === 'pre' || white === 'pre-wrap' || white === 'break-spaces') {
        const text = cased(data.replace(/\r\n?/g, '\n'), style, true);
        flush();
        out += text;
        start = text.endsWith('\n');
      } else if (white === 'pre-line') {
        const lines = data.split(/\r\n|\r|\n/);
        for (let i = 0; i < lines.length; i++) {
          if (i) hard('\n');
          collapsed(lines[i], style);
        }
      } else collapsed(data, style);
    };
    const styleOfText = (element, display) => ({
      element,
      display,
      visible: (css(element, 'visibility') ?? 'visible') === 'visible',
      white: css(element, 'white-space') ?? 'normal',
      transform: css(element, 'text-transform') ?? 'none',
    });

    // Without recursion, as trees may be very deep. What is left to do is
    // either a node with the style around it, or the end of an element.
    const todo = [];
    const enter = (element, style, inSelect, svgText) => {
      let text = svgText;
      if (element.namespaceURI === SVG) {
        const name = element.localName;
        if (/^(?:defs|clipPath|mask|marker|pattern|symbol|title|desc|metadata|style|script)$/.test(name)) return;
        text = name === 'foreignObject' ? true : name === 'text' || (svgText === true && name !== 'svg') ? true : false;
      } else text = true;
      if (css(element, 'content-visibility') === 'hidden') return;
      const details = element.localName === 'details' && !element.open;
      const summary = details ? element.querySelector(':scope > summary') : null;
      const host = element.shadowRoot;
      // By the siblings, as an index into `childNodes` may count from the start.
      for (let child = element.lastChild; child; child = child.previousSibling) {
        if (details && child !== summary) continue;
        if (host && !child.assignedSlot) continue;
        listPush(todo, { node: child, style, inSelect, svgText: text, end: null });
      }
    };

    const top = styleOfText(root, css(root, 'display'));
    if (!closed.test(root.localName)) {
      enter(root, top, root.localName === 'select', root.namespaceURI !== SVG || root.localName === 'text');
    }
    while (todo.length) {
      const item = listPop(todo);
      if (item.end) {
        item.end();
        continue;
      }
      const { node, inSelect } = item;
      if (node.nodeType === 3 || node.nodeType === 4) {
        if (!inSelect && item.svgText) write(node.data, item.style);
        continue;
      }
      if (node.nodeType !== 1) continue;
      const name = node.localName;
      const html = node.namespaceURI === HTML;
      // The options of a `<select>` have no boxes of their own.
      if (inSelect && html && name === 'option') {
        block(1);
        listPush(todo, { end: () => block(1) });
        enter(node, item.style, false, true);
        continue;
      }
      const display = css(node, 'display') ?? (node.namespaceURI === SVG ? 'inline' : 'none');
      if (inSelect) {
        if (html && name === 'optgroup') {
          block(1);
          listPush(todo, { end: () => block(1) });
        }
        enter(node, item.style, true, true);
        continue;
      }
      if (display === 'none') continue;
      const style = styleOfText(node, display);
      const visible = style.visible;
      if (html && name === 'br') {
        if (visible) hard('\n');
        continue;
      }
      // What the end of the element does, in the reverse order of the start.
      const ends = [];
      if (visible) {
        const count = html && name === 'p' ? 2 : /^(?:inline|contents|ruby|math|table-(?:row|cell|column|header|footer))/.test(display) ? 0 : 1;
        if (count) {
          block(count);
          listPush(ends, () => block(count));
        }
      }
      if (display === 'table-row') {
        if (rows) hard('\n');
        rows = visible;
        const outer = cells;
        cells = false;
        listPush(ends, () => { cells = outer; });
      } else if (display === 'table-cell') {
        if (cells) hard('\t');
        cells = visible;
      } else if (display === 'table' || display === 'inline-table') {
        const outer = [rows, cells];
        rows = false;
        cells = false;
        listPush(ends, () => { rows = outer[0]; cells = outer[1]; });
      }
      // A box in a line that is one piece: spaces around it stay.
      const replaced = html && /^(?:audio|canvas|embed|iframe|img|input|object|select|textarea|video)$/.test(name);
      if (visible && (display.startsWith('inline-') || (display === 'inline' && (replaced || name === 'svg')))) {
        if (space) flush();
        start = true;
        listPush(ends, () => {
          space = false;
          start = false;
        });
      }
      if (ends.length) listPush(todo, { end: () => { for (let i = ends.length - 1; i >= 0; i--) ends[i](); } });
      if (!(html && closed.test(name))) enter(node, style, html && name === 'select', item.svgText);
    }
    return out;
  }
