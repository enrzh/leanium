  // ----- XPath 1.0 -----

  section('XPathResult XPathExpression XPathEvaluator', () => {
    const bad = (message) => { throw new DOMException(message, 'SyntaxError'); };
    const lexer = /[ \t\r\n]*(?:(\d+(?:\.\d*)?|\.\d+)|("[^"]*"|'[^']*')|(::|\/\/|\.\.|!=|<=|>=|[()[\].@,/|+\-=<>*$])|([\p{L}_][\p{L}\p{N}_.\-\u00B7]*(?::(?:[\p{L}_][\p{L}\p{N}_.\-\u00B7]*|\*))?)|$)/uy;
    // Each token is its kind (`n`umber, `s`tring, `o`perator, `w`ord, `e`nd)
    // and its text. What `*` and words like `div` are depends on what comes before.
    const tokensOf = (text) => {
      const tokens = [];
      lexer.lastIndex = 0;
      for (;;) {
        const found = lexer.exec(text);
        if (!found) bad(`the expression '${text}' is not valid`);
        const { 1: number, 2: string, 3: sign, 4: word } = found;
        const last = listLast(tokens);
        const operand = last !== undefined && !(last[0] === 'o' && !['.', '..', ')', ']', 'any'].includes(last[1]));
        if (number !== undefined) listPush(tokens, ['n', +number]);
        else if (string !== undefined) listPush(tokens, ['s', string.slice(1, -1)]);
        else if (sign !== undefined) listPush(tokens, ['o', sign === '*' && !operand ? 'any' : sign]);
        else if (word === undefined) return [...each(tokens), ['e', '']];
        else if (!operand) listPush(tokens, ['w', word]);
        else if (['and', 'or', 'mod', 'div'].includes(word)) listPush(tokens, ['o', word]);
        else bad(`an operator is expected in place of '${word}'`);
      }
    };

    const textOf = (node) => node.nodeType === 9 ? node.documentElement?.textContent ?? ''
      : node.nodeType === 2 ? node.value : node.textContent ?? '';
    const toText = (v) => isArray(v) ? (v.length ? textOf(v[0]) : '') : `${v}`;
    const toNumber = (v) => {
      if (typeof v === 'number') return v;
      if (typeof v === 'boolean') return +v;
      const text = toText(v).replace(/^[ \t\r\n]+|[ \t\r\n]+$/g, '');
      return /^-?(?:\d+(?:\.\d*)?|\.\d+)$/.test(text) ? +text : NaN;
    };
    const toTruth = (v) => isArray(v) ? v.length > 0 : !!v;
    const nodesOf = (v) => isArray(v) ? v : bad('the expression is no set of nodes');
    const round = (n) => Number.isFinite(n) ? Math.floor(n + 0.5) : n;

    const compare = (sign, a, b) => {
      switch (sign) {
        case '=': return a === b;
        case '!=': return a !== b;
        case '<': return a < b;
        case '<=': return a <= b;
        case '>': return a > b;
        default: return a >= b;
      }
    };
    const relate = (sign, a, b) => {
      const equality = sign === '=' || sign === '!=';
      const sets = isArray(a) + isArray(b);
      if (sets && (typeof a === 'boolean' || typeof b === 'boolean')) return relate(sign, toTruth(a), toTruth(b));
      if (sets === 2) {
        const right = listMap(b, (n) => equality ? textOf(n) : toNumber(textOf(n)));
        return listSome(a, (n) => listSome(right, (r) => compare(sign, equality ? textOf(n) : toNumber(textOf(n)), r)));
      }
      if (isArray(a)) return listSome(a, (n) => relate(sign, textOf(n), b));
      if (isArray(b)) return listSome(b, (n) => relate(sign, a, textOf(n)));
      if (!equality) return compare(sign, toNumber(a), toNumber(b));
      const to = typeof a === 'boolean' || typeof b === 'boolean' ? toTruth
        : typeof a === 'number' || typeof b === 'number' ? toNumber : toText;
      return compare(sign, to(a), to(b));
    };

    const ownerOf = (node) => node.nodeType === 2 ? node.ownerElement : node;
    const order = (a, b) => {
      const { 0: x, 1: y } = [ownerOf(a), ownerOf(b)];
      if (x !== y) return x.compareDocumentPosition(y) & 4 ? -1 : 1;
      return a === b ? 0 : a === x ? -1 : b === y ? 1 : a.name < b.name ? -1 : 1;
    };
    const unite = (nodes) => {
      const seen = new Set(), names = new Map();
      const once = listFilter(nodes, (n) => {
        if (n.nodeType !== 2) return !seen.has(n) && !!seen.add(n);
        const of = names.get(n.ownerElement) ?? new Set();
        names.set(n.ownerElement, of);
        return !of.has(n.name) && !!of.add(n.name);
      });
      return listSort(once, order);
    };

    const parentOf = (node) => node.nodeType === 2 ? node.ownerElement : node.parentNode;
    const walk = function* (node, step) { while ((node = step(node))) yield node; };
    const below = function* (node) {
      if (node.nodeType === 2) return;
      for (let at = node.firstChild; at;) {
        yield at;
        if (at.firstChild) at = at.firstChild;
        else {
          while (at !== node && !at.nextSibling) at = at.parentNode;
          at = at === node ? null : at.nextSibling;
        }
      }
    };
    const axes = {
      __proto__: null,
      self: (n) => [n],
      child: (n) => n.nodeType === 2 ? [] : [...each(n.childNodes)],
      parent: (n) => listFilter([parentOf(n)], Boolean),
      descendant: (n) => [...each(below(n))],
      'descendant-or-self': (n) => [n, ...each(below(n))],
      ancestor: (n) => [...each(walk(n, parentOf))],
      'ancestor-or-self': (n) => [n, ...each(walk(n, parentOf))],
      'following-sibling': (n) => n.nodeType === 2 ? [] : [...each(walk(n, (x) => x.nextSibling))],
      'preceding-sibling': (n) => n.nodeType === 2 ? [] : [...each(walk(n, (x) => x.previousSibling))],
      following: (n) => {
        const all = n.nodeType === 2 ? [...each(below(n.ownerElement))] : [];
        for (const up of each([ownerOf(n), ...each(walk(ownerOf(n), parentOf))])) {
          for (const next of each(walk(up, (x) => x.nextSibling))) listAdd(all, next, ...each(below(next)));
        }
        return all;
      },
      preceding: (n) => {
        const all = [];
        for (const up of each([ownerOf(n), ...each(walk(ownerOf(n), parentOf))])) {
          for (const before of each(walk(up, (x) => x.previousSibling))) listAdd(all, ...each(listReverse([before, ...each(below(before))])));
        }
        return all;
      },
      attribute: (n) => n.nodeType === 1 ? listFilter([...each(n.attributes)], (a) => a.name !== 'xmlns' && !a.name.startsWith('xmlns:')) : [],
      namespace: () => [],
    };
    const functions = {
      __proto__: null,
      last: (c) => c.size,
      position: (c) => c.at,
      count: (c, set) => nodesOf(set).length,
      id: (c, what) => {
        const ids = (isArray(what) ? listMap(what, textOf).join(' ') : toText(what)).split(/[ \t\r\n]+/);
        const root = c.node.getRootNode?.() ?? document;
        return unite(listFilter(listMap(listFilter(ids, Boolean), (id) => root.getElementById?.(id)), Boolean));
      },
      'local-name': (c, set = [c.node]) => nodesOf(set)[0]?.localName ?? set[0]?.target ?? '',
      'namespace-uri': (c, set = [c.node]) => nodesOf(set)[0]?.namespaceURI ?? '',
      name: (c, set = [c.node]) => {
        const node = nodesOf(set)[0];
        if (node?.nodeType === 1) return node.prefix ? `${node.prefix}:${node.localName}` : node.localName;
        return node?.name ?? node?.target ?? '';
      },
      string: (c, v = [c.node]) => toText(v),
      concat: (c, ...all) => listMap(all, toText).join(''),
      'starts-with': (c, a, b) => toText(a).startsWith(toText(b)),
      contains: (c, a, b) => toText(a).includes(toText(b)),
      'substring-before': (c, a, b) => {
        const i = toText(a).indexOf(toText(b));
        return i < 0 ? '' : toText(a).slice(0, i);
      },
      'substring-after': (c, a, b) => {
        const i = toText(a).indexOf(toText(b));
        return i < 0 ? '' : toText(a).slice(i + toText(b).length);
      },
      substring: (c, text, from, length) => {
        const first = round(toNumber(from));
        const end = length === undefined ? Infinity : first + round(toNumber(length));
        return listFilter([...each(toText(text))], (_, i) => i + 1 >= first && i + 1 < end).join('');
      },
      'string-length': (c, v = [c.node]) => [...each(toText(v))].length,
      'normalize-space': (c, v = [c.node]) => toText(v).replace(/[ \t\r\n]+/g, ' ').replace(/^ | $/g, ''),
      translate: (c, text, from, to) => {
        const { 0: a, 1: b } = [[...each(toText(from))], [...each(toText(to))]];
        return listMap([...each(toText(text))], (x) => {
          const i = a.indexOf(x);
          return i < 0 ? x : b[i] ?? '';
        }).join('');
      },
      boolean: (c, v) => toTruth(v),
      not: (c, v) => !toTruth(v),
      true: () => true,
      false: () => false,
      lang: (c, v) => {
        for (const n of each([ownerOf(c.node), ...each(walk(ownerOf(c.node), parentOf))])) {
          const lang = n.nodeType === 1 ? n.getAttribute('xml:lang') ?? n.getAttribute('lang') : null;
          if (lang !== null) return `${lang.toLowerCase()}-`.startsWith(`${toText(v).toLowerCase()}-`);
        }
        return false;
      },
      number: (c, v = [c.node]) => toNumber(v),
      sum: (c, set) => listReduce(nodesOf(set), (n, x) => n + toNumber(textOf(x)), 0),
      floor: (c, v) => Math.floor(toNumber(v)),
      ceiling: (c, v) => Math.ceil(toNumber(v)),
      round: (c, v) => round(toNumber(v)),
    };
    // How many arguments each takes, at least and at most.
    const takes = {
      __proto__: null, last: [0, 0], position: [0, 0], true: [0, 0], false: [0, 0], concat: [2, Infinity],
      'starts-with': [2, 2], contains: [2, 2], 'substring-before': [2, 2], 'substring-after': [2, 2],
      substring: [2, 3], translate: [3, 3], 'local-name': [0, 1], 'namespace-uri': [0, 1], name: [0, 1],
      string: [0, 1], 'string-length': [0, 1], 'normalize-space': [0, 1], number: [0, 1],
    };

    // Makes a function of a context (`{ node, at, size }`) from the text.
    const compile = (text, lookup) => {
      const tokens = tokensOf(text);
      let next = 0, depth = 0;
      const is = (sign) => tokens[next][0] === 'o' && tokens[next][1] === sign;
      const took = (sign) => is(sign) && !!++next;
      const want = (sign) => took(sign) || bad(`'${sign}' is missing in '${text}'`);
      const uriOf = (prefix) => {
        const uri = typeof lookup === 'function' ? lookup(prefix) : lookup?.lookupNamespaceURI?.(prefix);
        if (uri == null || uri === '') throw new DOMException(`the prefix '${prefix}' has no namespace`, 'NamespaceError');
        return `${uri}`;
      };
      const nodeTest = (axis) => {
        const type = axis === 'attribute' ? 2 : 1;
        if (took('any')) return (n) => n.nodeType === type;
        const { 0: kind, 1: name } = tokens[next++];
        if (kind !== 'w') bad(`a step is missing in '${text}'`);
        if (is('(')) {
          next++;
          const target = name === 'processing-instruction' && tokens[next][0] === 's' ? tokens[next++][1] : null;
          want(')');
          switch (name) {
            case 'node': return () => true;
            case 'text': return (n) => n.nodeType === 3 || n.nodeType === 4;
            case 'comment': return (n) => n.nodeType === 8;
            case 'processing-instruction': return (n) => n.nodeType === 7 && (target === null || n.target === target);
            default: return bad(`there is no kind of nodes named '${name}'`);
          }
        }
        const colon = name.indexOf(':');
        if (colon >= 0) {
          const uri = uriOf(name.slice(0, colon)), local = name.slice(colon + 1);
          return (n) => n.nodeType === type && n.namespaceURI === uri && (local === '*' || n.localName === local);
        }
        const lower = name.toLowerCase();
        return (n) => {
          if (n.nodeType !== type) return false;
          const element = ownerOf(n);
          const html = element.namespaceURI === XHTML && element.ownerDocument.contentType === 'text/html';
          if (type === 1) return html ? n.localName === lower : n.localName === name && n.namespaceURI === null;
          return n.name === (html ? lower : name);
        };
      };
      const predicates = () => {
        const all = [];
        while (took('[')) {
          listPush(all, expression());
          want(']');
        }
        return all;
      };
      const only = (nodes, tests) => listReduce(tests, (left, test) => listFilter(left, (node, i) => {
        const v = test({ node, at: i + 1, size: left.length });
        return typeof v === 'number' ? v === i + 1 : toTruth(v);
      }), nodes);
      const step = () => {
        if (took('.')) return (n) => [n];
        if (took('..')) return axes.parent;
        let axis = 'child';
        if (took('@')) axis = 'attribute';
        else if (tokens[next + 1]?.[1] === '::' && tokens[next][0] === 'w') {
          axis = tokens[next][1];
          if (!(axis in axes)) bad(`there is no axis '${axis}'`);
          next += 2;
        }
        const test = nodeTest(axis), tests = predicates();
        return (n) => only(listFilter(axes[axis](n), test), tests);
      };
      const everything = (n) => axes['descendant-or-self'](n);
      const steps = (first) => {
        const all = first;
        do {
          listPush(all, step());
          if (took('//')) listPush(all, everything);
          else if (!took('/')) return all;
        } while (true);
      };
      const run = (nodes, all) => {
        for (const one of each(all)) nodes = nodes.length === 1 && one !== axes.parent ? unite(one(nodes[0])) : unite(listFlatMap(nodes, one));
        return nodes;
      };
      const startsStep = () => tokens[next][0] === 'w' || listSome(['any', '.', '..', '@'], is);
      const rootOf = (n) => {
        n = ownerOf(n);
        while (n.parentNode) n = n.parentNode;
        return n;
      };
      const isCall = () => tokens[next][0] === 'w' && tokens[next + 1][0] === 'o' && tokens[next + 1][1] === '('
        && !['node', 'text', 'comment', 'processing-instruction'].includes(tokens[next][1]);
      const primary = () => {
        const { 0: kind, 1: value } = tokens[next++];
        if (kind === 'n' || kind === 's') return () => value;
        if (kind === 'o' && value === '(') {
          const inner = expression();
          want(')');
          return inner;
        }
        if (kind === 'o' && value === '$') bad('there are no variables');
        const call = functions[value];
        if (kind !== 'w' || !call) bad(`there is no function '${value}'`);
        want('(');
        const args = [];
        if (!took(')')) {
          do listPush(args, expression()); while (took(','));
          want(')');
        }
        const { 0: least, 1: most } = takes[value] ?? [1, 1];
        if (args.length < least || args.length > most) bad(`'${value}' takes another number of arguments`);
        return (c) => call(c, ...each(listMap(args, (a) => a(c))));
      };
      const path = () => {
        if (took('/')) {
          const all = startsStep() ? steps([]) : [];
          return (c) => run([rootOf(c.node)], all);
        }
        if (took('//')) {
          const all = steps([everything]);
          return (c) => run([rootOf(c.node)], all);
        }
        if (!isCall() && startsStep()) {
          const all = steps([]);
          return (c) => run([c.node], all);
        }
        const start = primary(), tests = predicates();
        const all = took('//') ? steps([everything]) : took('/') ? steps([]) : [];
        if (tests.length === 0 && all.length === 0) return start;
        return (c) => run(only(nodesOf(start(c)), tests), all);
      };
      const union = () => {
        const parts = [path()];
        while (took('|')) listPush(parts, path());
        return parts.length === 1 ? parts[0] : (c) => unite(listFlatMap(parts, (p) => nodesOf(p(c))));
      };
      const unary = () => {
        let minus = 0;
        while (took('-')) minus++;
        const inner = union();
        return minus === 0 ? inner : (c) => (minus % 2 ? -1 : 1) * toNumber(inner(c));
      };
      const binary = (inner, signs, f) => () => {
        let left = inner();
        for (;;) {
          const sign = listFind(signs, is);
          if (!sign) return left;
          next++;
          const a = left, b = inner();
          left = (c) => f(sign, a, b, c);
        }
      };
      const times = binary(unary, ['*', 'div', 'mod'], (sign, a, b, c) => {
        const x = toNumber(a(c)), y = toNumber(b(c));
        return sign === '*' ? x * y : sign === 'div' ? x / y : x % y;
      });
      const plus = binary(times, ['+', '-'], (sign, a, b, c) => sign === '+' ? toNumber(a(c)) + toNumber(b(c)) : toNumber(a(c)) - toNumber(b(c)));
      const less = binary(plus, ['<', '<=', '>', '>='], (sign, a, b, c) => relate(sign, a(c), b(c)));
      const same = binary(less, ['=', '!='], (sign, a, b, c) => relate(sign, a(c), b(c)));
      const and = binary(same, ['and'], (sign, a, b, c) => toTruth(a(c)) && toTruth(b(c)));
      const or = binary(and, ['or'], (sign, a, b, c) => toTruth(a(c)) || toTruth(b(c)));
      const expression = () => {
        // Neither the parser nor what it makes may run out of stack.
        if (++depth > 200) bad('the expression is nested too deeply');
        const made = or();
        depth--;
        return made;
      };
      const whole = expression();
      if (tokens[next][0] !== 'e') bad(`the expression '${text}' does not end where it should`);
      return whole;
    };

    class XPathResult {
      #type; #value; #next = 0;
      constructor(key, type, value) {
        guard(key);
        if (type === 0) type = isArray(value) ? 4 : { number: 1, string: 2, boolean: 3 }[typeof value];
        this.#type = type;
        this.#value = type === 1 ? toNumber(value) : type === 2 ? toText(value) : type === 3 ? toTruth(value) : value;
        if (type > 3 && !isArray(value)) throw new TypeError('the result is no set of nodes');
      }
      #as(...types) {
        if (!types.includes(this.#type)) throw new TypeError('the result is of another type');
        return this.#value;
      }
      get resultType() { return this.#type; }
      get numberValue() { return this.#as(1); }
      get stringValue() { return this.#as(2); }
      get booleanValue() { return this.#as(3); }
      get singleNodeValue() { return this.#as(8, 9)[0] ?? null; }
      get invalidIteratorState() { return false; }
      get snapshotLength() { return this.#as(6, 7).length; }
      iterateNext() { return this.#as(4, 5)[this.#next++] ?? null; }
      snapshotItem(index) {
        need(arguments, 1);
        return this.#as(6, 7)[index >>> 0] ?? null;
      }
    }
    constants(XPathResult, 'ANY_TYPE NUMBER_TYPE STRING_TYPE BOOLEAN_TYPE UNORDERED_NODE_ITERATOR_TYPE '
      + 'ORDERED_NODE_ITERATOR_TYPE UNORDERED_NODE_SNAPSHOT_TYPE ORDERED_NODE_SNAPSHOT_TYPE '
      + 'ANY_UNORDERED_NODE_TYPE FIRST_ORDERED_NODE_TYPE');
    tag(XPathResult);
    const checkNode = (node) => {
      if (!isNode(node) && !isA('Attr', node)) throw new TypeError('the context is not a node');
      if ([10, 11].includes(node.nodeType)) throw new DOMException('such a node cannot be the context', 'NotSupportedError');
      return node;
    };
    class XPathExpression {
      #run;
      constructor(key, run) { guard(key); this.#run = run; }
      evaluate(node, type = 0, result = null) {
        need(arguments, 1);
        type = type & 0xffff;
        if (type > 9) throw new DOMException('there is no such type of results', 'NotSupportedError');
        return new XPathResult(only, type, this.#run({ node: checkNode(node), at: 1, size: 1 }));
      }
    }
    tag(XPathExpression);
    class XPathEvaluator {
      createExpression(text, resolver = null) {
        need(arguments, 1);
        return new XPathExpression(only, compile(`${text}`, resolver));
      }
      createNSResolver(node) { need(arguments, 1); return node; }
      evaluate(text, node, resolver = null, type = 0, result = null) {
        need(arguments, 2);
        checkNode(node);
        return this.createExpression(text, resolver).evaluate(node, type, result);
      }
    }
    tag(XPathEvaluator);
    return { XPathResult, XPathExpression, XPathEvaluator };
  });
  define(Document.prototype, {
    createExpression(text, resolver = null) { need(arguments, 1); return new (the('XPathEvaluator'))().createExpression(text, resolver); },
    createNSResolver(node) { need(arguments, 1); return node; },
    evaluate(text, node, resolver = null, type = 0, result = null) {
      need(arguments, 2);
      return new (the('XPathEvaluator'))().evaluate(text, node, resolver, type, result);
    },
  });
