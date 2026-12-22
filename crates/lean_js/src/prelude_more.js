
  // ===== prelude_more.js: interfaces that pages test for, SVG, media lists =====

  // Lists that native code or the parts before make as arrays: with one of
  // these prototypes they pass for what a browser returns.
  const listClasses = {};
  const listClass = (name) => (listClasses[name] ??= (() => {
    const cls = illegal(name, Array);
    define(cls.prototype, { item(i) { return this[i] ?? null; } });
    // `map` and the like return plain arrays.
    defineProperty(cls, Symbol.species, { value: Array });
    return cls;
  })());
  for (const name of ['StyleSheetList', 'CSSRuleList', 'FileList', 'DOMRectList', 'TouchList', 'TextTrackList',
    'TextTrackCueList', 'HTMLOptionsCollection', 'HTMLFormControlsCollection', 'RadioNodeList', 'DOMStringList',
    'MediaList', 'PluginArray', 'MimeTypeArray']) lazy(name, () => listClass(name));
  const asList = (name, array) => setPrototypeOf(array, listClass(name).prototype);

  // Interfaces of objects that only the engine makes. `what` is the parent, if
  // that is not Object.
  globals.EventTarget = () => EventTarget;
  for (const [names, parent] of [
    ['ResizeObserverEntry ResizeObserverSize ValidityState IdleDeadline TimeRanges MediaError Touch '
      + 'AbstractRange UserActivation PerformanceEntry '
      + 'PerformanceObserverEntryList PerformanceTiming PerformanceNavigation PerformanceServerTiming'],
    ['Animation Screen ScreenOrientation VisualViewport', 'EventTarget'],
    ['StaticRange', 'AbstractRange'],
    ['PerformanceMark PerformanceMeasure PerformanceResourceTiming PerformancePaintTiming '
      + 'PerformanceLongTaskTiming PerformanceEventTiming LargestContentfulPaint LayoutShift', 'PerformanceEntry'],
    ['PerformanceNavigationTiming', 'PerformanceResourceTiming'],
    ['CSSStyleRule CSSGroupingRule CSSImportRule CSSFontFaceRule CSSKeyframesRule CSSKeyframeRule CSSPageRule '
      + 'CSSNamespaceRule CSSLayerStatementRule CSSPropertyRule', 'CSSRule'],
    ['CSSConditionRule CSSLayerBlockRule', 'CSSGroupingRule'],
    ['CSSMediaRule CSSSupportsRule CSSContainerRule', 'CSSConditionRule'],
  ]) for (const name of names.split(' ')) lazy(name, () => illegal(name, globals[parent]?.()));

  // The elements of SVG. What layout knows is their box.
  const lengths = (proto, list) => {
    for (const name of list.split(' ')) {
      accessor(proto, name, function get() {
        const element = this;
        const length = {
          get value() { return parseFloat(element.getAttribute(name)) || 0; },
          set value(v) { element.setAttribute(name, v); },
          get valueInSpecifiedUnits() { return length.value; },
          get valueAsString() { return element.getAttribute(name) ?? '0'; },
          set valueAsString(v) { element.setAttribute(name, v); },
          unitType: 1,
        };
        return { baseVal: length, animVal: length };
      });
    }
  };
  // `transform` in the notation of the attribute, which has no units.
  const transformList = (element, attribute = 'transform') => {
    const text = element.getAttribute(attribute) ?? '';
    let list = [];
    try {
      list = [...text.matchAll(/\w+\s*\([^)]*\)/g)].map(([t]) => ({ matrix: new window.DOMMatrix(t), type: 1 }));
    } catch { /* What cannot be parsed counts as nothing. */ }
    asList('SVGTransformList', list);
    define(list, {
      get numberOfItems() { return list.length; },
      getItem: (i) => list[i],
      consolidate: () => (list.length === 0 ? null
        : { type: 1, matrix: list.reduce((m, t) => m.multiply(t.matrix), new window.DOMMatrix()) }),
    });
    return { baseVal: list, animVal: list };
  };
  lazy('SVGTransformList', () => listClass('SVGTransformList'));
  const box = 'x y width height';
  Object.assign(members, {
    SVGGraphicsElement(p) {
      define(p, {
        getBBox() { return boxOf(this); },
        getCTM() { return null; },
        getScreenCTM() { return null; },
        get transform() { return transformList(this); },
        get nearestViewportElement() { return this.ownerSVGElement; },
        get farthestViewportElement() { return this.ownerSVGElement?.farthestViewportElement ?? this.ownerSVGElement; },
      });
    },
    SVGGeometryElement(p) {
      define(p, {
        getTotalLength() { return 0; },
        getPointAtLength() { return new window.DOMPoint(); },
        isPointInFill() { return false; },
        isPointInStroke() { return false; },
      });
    },
    SVGSVGElement(p) {
      lengths(p, box);
      define(p, {
        get viewBox() {
          const v = (this.getAttribute('viewBox') ?? '').trim().split(/[\s,]+/).map(Number);
          const rect = v.length === 4 && !v.some(Number.isNaN) ? new DOMRect(...v) : new DOMRect();
          return { baseVal: rect, animVal: rect };
        },
        createSVGPoint() { return new window.DOMPoint(); },
        createSVGRect() { return new DOMRect(); },
        createSVGMatrix() { return new window.DOMMatrix(); },
        getElementById(id) { return this.querySelector(`#${CSS.escape(id)}`); },
        get currentScale() { return 1; },
        get currentTranslate() { return new window.DOMPoint(); },
        getCurrentTime() { return 0; },
        setCurrentTime() {}, pauseAnimations() {}, unpauseAnimations() {}, forceRedraw() {},
        animationsPaused() { return false; },
        suspendRedraw() { return 0; }, unsuspendRedraw() {}, unsuspendRedrawAll() {},
      });
    },
    SVGAElement(p) {
      string(p, 'rel download hreflang type ping referrerPolicy');
      tokenProperty(p, 'relList', 'rel');
      define(p, { get target() { return new SVGAnimatedString(only, this, 'target'); } });
    },
    SVGCircleElement(p) { lengths(p, 'cx cy r'); },
    SVGEllipseElement(p) { lengths(p, 'cx cy rx ry'); },
    SVGRectElement(p) { lengths(p, `${box} rx ry`); },
    SVGLineElement(p) { lengths(p, 'x1 y1 x2 y2'); },
    SVGUseElement(p) { lengths(p, box); },
    SVGImageElement(p) { lengths(p, box); nullable(p, 'crossOrigin'); },
    SVGForeignObjectElement(p) { lengths(p, box); },
    SVGMarkerElement(p) { lengths(p, 'refX refY markerWidth markerHeight'); },
    SVGMaskElement(p) { lengths(p, box); },
    SVGPatternElement(p) { lengths(p, box); },
    SVGLinearGradientElement(p) { lengths(p, 'x1 y1 x2 y2'); },
    SVGRadialGradientElement(p) { lengths(p, 'cx cy r fx fy fr'); },
    SVGGradientElement(p) { define(p, { get gradientTransform() { return transformList(this, 'gradientTransform'); } }); },
    SVGTextContentElement(p) {
      define(p, {
        getComputedTextLength() { return boxOf(this).width; },
        getNumberOfChars() { return this.textContent.length; },
        getSubStringLength(at, count) {
          const all = this.textContent.length;
          return all === 0 ? 0 : boxOf(this).width * Math.min(count, all - at) / all;
        },
      });
    },
    SVGStyleElement(p) {
      string(p, 'type media title');
      accessor(p, 'sheet', function get() { return sheetOf(this); });
    },
    SVGScriptElement(p) { string(p, 'type'); },
    MathMLElement(p) { define(p, focusMembers); },
  });

  // Text tracks: script finds the tracks of the markup, without their cues.
  lazy('TextTrack', () => illegal('TextTrack', EventTarget));
  lazy('TextTrackCue', () => illegal('TextTrackCue', EventTarget));
  lazy('VTTCue', () => {
    class VTTCue extends EventTarget {
      constructor(startTime, endTime, text) {
        super();
        Object.assign(this, {
          startTime: +startTime, endTime: +endTime, text: `${text}`, id: '', track: null, pauseOnExit: false,
          align: 'center', line: 'auto', position: 'auto', size: 100, snapToLines: true, vertical: '',
          onenter: null, onexit: null,
        });
      }
      getCueAsHTML() {
        const fragment = document.createDocumentFragment();
        fragment.append(this.text.replace(/<[^>]*>/g, ''));
        return fragment;
      }
    }
    as('TextTrackCue', VTTCue.prototype);
    tag(VTTCue);
    return VTTCue;
  });
  const makeTrack = (kind, label, language, id = '') => {
    const track = new (globals.TextTrack())(only);
    const cues = asList('TextTrackCueList', []);
    define(cues, { getCueById: (name) => cues.find((c) => c.id === `${name}`) ?? null });
    define(track, {
      kind, label, language, id, mode: 'disabled', cues, activeCues: asList('TextTrackCueList', []),
      oncuechange: null, inBandMetadataTrackDispatchType: '',
      addCue(cue) {
        cues.push(cue);
        cue.track = track;
        cues.sort((a, b) => a.startTime - b.startTime);
      },
      removeCue(cue) {
        const at = cues.indexOf(cue);
        if (at < 0) throw new DOMException('the cue is not in the track', 'NotFoundError');
        cues.splice(at, 1);
      },
    });
    return track;
  };
  const elementTracks = new WeakMap();
  const trackOf = (element) => {
    let track = elementTracks.get(element);
    if (!track) {
      track = makeTrack(element.kind || 'subtitles', element.label, element.srclang, element.id);
      elementTracks.set(element, track);
    }
    return track;
  };
  const addedTracks = new WeakMap();
  const emptyRanges = () => {
    const end = () => { throw new DOMException('the index is out of range', 'IndexSizeError'); };
    return as('TimeRanges', { length: 0, start: end, end });
  };

  const extend = (name, more) => {
    const before = members[name];
    members[name] = (p) => {
      before?.(p);
      more(p);
    };
  };
  extend('HTMLMediaElement', (p) => {
    constants(p.constructor, 'HAVE_NOTHING HAVE_METADATA HAVE_CURRENT_DATA HAVE_FUTURE_DATA HAVE_ENOUGH_DATA');
    constants(p.constructor, 'NETWORK_EMPTY NETWORK_IDLE NETWORK_LOADING NETWORK_NO_SOURCE');
    const streams = new WeakMap();
    define(p, {
      get textTracks() {
        const list = [...this.querySelectorAll('track')].map(trackOf).concat(addedTracks.get(this) ?? []);
        asList('TextTrackList', list);
        define(list, {
          getTrackById: (id) => list.find((t) => t.id === `${id}`) ?? null,
          addEventListener() {}, removeEventListener() {}, onchange: null, onaddtrack: null, onremovetrack: null,
        });
        return list;
      },
      addTextTrack(kind, label = '', language = '') {
        const track = makeTrack(`${kind}`, `${label}`, `${language}`);
        track.mode = 'hidden';
        addedTracks.set(this, [...addedTracks.get(this) ?? [], track]);
        return track;
      },
      get buffered() { return emptyRanges(); },
      get played() { return emptyRanges(); },
      get seekable() { return emptyRanges(); },
      get srcObject() { return streams.get(this) ?? null; },
      set srcObject(v) { streams.set(this, v); },
      preservesPitch: true,
    });
  });
  extend('HTMLTrackElement', (p) => {
    constants(p.constructor, 'NONE LOADING LOADED ERROR');
    bool(p, 'default');
    define(p, { get track() { return trackOf(this); }, get readyState() { return 0; } });
  });
  extend('HTMLDataListElement', (p) => define(p, { get options() { return this.querySelectorAll('option'); } }));
  extend('HTMLMapElement', (p) => define(p, { get areas() { return this.querySelectorAll('area'); } }));
  extend('HTMLTableElement', (p) => define(p, {
    deleteTHead() { this.tHead?.remove(); },
    deleteTFoot() { this.tFoot?.remove(); },
    deleteCaption() { this.caption?.remove(); },
  }));
  extend('HTMLFormElement', (p) => define(p, {
    get encoding() { return this.enctype; },
    set encoding(v) { this.enctype = v; },
  }));
  extend('HTMLModElement', (p) => { links(p, 'cite'); string(p, 'dateTime'); });
  for (const [name, type] of [['HTMLFieldSetElement', 'fieldset'], ['HTMLOutputElement', 'output']]) {
    extend(name, (p) => {
      define(p, validity);
      define(p, { get type() { return type; }, get willValidate() { return false; } });
    });
  }
  extend('HTMLObjectElement', (p) => {
    define(p, formOf);
    define(p, { get contentDocument() { return null; }, get contentWindow() { return null; } });
  });
  extend('HTMLButtonElement', (p) => {
    string(p, 'popoverTargetAction command formEnctype');
    define(p, {
      get popoverTargetElement() { return document.getElementById(this.getAttribute('popovertarget') ?? ''); },
      get commandForElement() { return document.getElementById(this.getAttribute('commandfor') ?? ''); },
    });
  });

  string(HTMLElement.prototype, 'inputMode enterKeyHint autocapitalize');
  bool(HTMLElement.prototype, 'autofocus');
  nullable(Element.prototype, 'ariaAtomic=aria-atomic ariaAutoComplete=aria-autocomplete ariaColCount=aria-colcount '
    + 'ariaColIndex=aria-colindex ariaColSpan=aria-colspan ariaInvalid=aria-invalid '
    + 'ariaKeyShortcuts=aria-keyshortcuts ariaMultiLine=aria-multiline '
    + 'ariaMultiSelectable=aria-multiselectable ariaOrientation=aria-orientation '
    + 'ariaPlaceholder=aria-placeholder ariaPosInSet=aria-posinset ariaReadOnly=aria-readonly '
    + 'ariaRequired=aria-required ariaRoleDescription=aria-roledescription ariaRowCount=aria-rowcount '
    + 'ariaRowIndex=aria-rowindex ariaRowSpan=aria-rowspan ariaSetSize=aria-setsize ariaSort=aria-sort');
  define(Element.prototype, {
    getAttributeNodeNS(ns, name) { return this.getAttributeNode(qualified(ns, name)); },
    setAttributeNodeNS(attr) { return this.setAttributeNode(attr); },
  });
  define(Document.prototype, {
    createAttributeNS(ns, name) { return new Attr(only, null, `${name}`, ''); },
    queryCommandState() { return false; },
    queryCommandIndeterm() { return false; },
    queryCommandValue() { return ''; },
    caretRangeFromPoint() { return null; },
    caretPositionFromPoint() { return null; },
  });

  constants(DOMException, '- INDEX_SIZE_ERR DOMSTRING_SIZE_ERR HIERARCHY_REQUEST_ERR WRONG_DOCUMENT_ERR '
    + 'INVALID_CHARACTER_ERR NO_DATA_ALLOWED_ERR NO_MODIFICATION_ALLOWED_ERR NOT_FOUND_ERR NOT_SUPPORTED_ERR '
    + 'INUSE_ATTRIBUTE_ERR INVALID_STATE_ERR SYNTAX_ERR INVALID_MODIFICATION_ERR NAMESPACE_ERR '
    + 'INVALID_ACCESS_ERR VALIDATION_ERR TYPE_MISMATCH_ERR SECURITY_ERR NETWORK_ERR ABORT_ERR URL_MISMATCH_ERR '
    + 'QUOTA_EXCEEDED_ERR TIMEOUT_ERR INVALID_NODE_TYPE_ERR DATA_CLONE_ERR');

  // Workers would need an isolate of their own. As with connections that stay
  // open, the object is there and reports that its script cannot be loaded, so
  // pages take the way they have for that.
  for (const name of ['Worker', 'SharedWorker']) {
    lazy(name, () => {
      const cls = {
        [name]: class extends EventTarget {
          constructor(url) {
            if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
            if (native.resolve(`${url}`) === null) throw new DOMException(`'${url}' is not a valid URL`, 'SyntaxError');
            super();
            native.log(3, `${name} is not supported yet: ${url}`);
            if (name === 'SharedWorker') this.port = new window.MessageChannel().port1;
            later(() => dispatch(this, new window.ErrorEvent('error', { cancelable: true, message: 'workers are not supported' }), true));
          }
        },
      }[name];
      if (name === 'Worker') define(cls.prototype, { postMessage() {}, terminate() {} });
      defineHandlers([cls.prototype], ['message', 'messageerror', 'error']);
      tag(cls, name);
      return cls;
    });
  }
  lazy('Notification', () => {
    class Notification extends EventTarget {
      constructor(title, options) {
        super();
        Object.assign(this, { body: '', tag: '', icon: '', ...options, title: `${title}` });
        later(() => dispatch(this, new Event('error'), true));
      }
      close() {}
      static get permission() { return 'denied'; }
      static async requestPermission(f) { f?.('denied'); return 'denied'; }
      static get maxActions() { return 0; }
    }
    defineHandlers([Notification.prototype], ['click', 'close', 'error', 'show']);
    tag(Notification);
    return Notification;
  });
  lazy('ImageData', () => {
    class ImageData {
      constructor(a, b, c) {
        const given = typeof a === 'object';
        const [width, height] = given ? [b >>> 0, c === undefined ? a.length / 4 / b : c >>> 0] : [a >>> 0, b >>> 0];
        if (!width || !height || (given && a.length !== width * height * 4)) {
          throw new DOMException('the size does not fit', given ? 'InvalidStateError' : 'IndexSizeError');
        }
        const data = given ? a : new Uint8ClampedArray(width * height * 4);
        define(this, { width, height, data, colorSpace: 'srgb' });
      }
    }
    tag(ImageData);
    return ImageData;
  });
  lazy('DataTransfer', () => {
    class DataTransfer {
      #data = new Map();
      dropEffect = 'none'; effectAllowed = 'none';
      get types() { return Object.freeze([...this.#data.keys()]); }
      get files() { return asList('FileList', []); }
      get items() { return [...this.#data].map(([type, text]) => ({ kind: 'string', type, getAsString: (f) => later(() => f(text)), getAsFile: () => null })); }
      static #type(type) {
        type = `${type}`.toLowerCase();
        return type === 'text' ? 'text/plain' : type === 'url' ? 'text/uri-list' : type;
      }
      getData(type) { return this.#data.get(DataTransfer.#type(type)) ?? ''; }
      setData(type, text) { this.#data.set(DataTransfer.#type(type), `${text}`); }
      clearData(type) { if (type === undefined) this.#data.clear(); else this.#data.delete(DataTransfer.#type(type)); }
      setDragImage() {}
    }
    tag(DataTransfer);
    return DataTransfer;
  });
  for (const [name, size] of [['CountQueuingStrategy', () => 1], ['ByteLengthQueuingStrategy', (chunk) => chunk.byteLength]]) {
    lazy(name, () => {
      const cls = { [name]: class { constructor({ highWaterMark }) { this.highWaterMark = +highWaterMark; } get size() { return size; } } }[name];
      tag(cls, name);
      return cls;
    });
  }

  // Documents without a window are fragments (see `inertDocument`). They keep
  // the functions of one, which look at what they are called on, but are
  // instances of `Document`.
  const inertPrototypes = {};
  const dressAs = (name, doc) => {
    inertPrototypes[name] ??= (() => {
      const members = Object.getOwnPropertyDescriptors(DocumentFragment.prototype);
      delete members.constructor;
      delete members[Symbol.toStringTag];
      return create(globals[name]().prototype, members);
    })();
    setPrototypeOf(doc, inertPrototypes[name]);
  };
  const { HTMLDocument } = window;
  globals.HTMLDocument = () => HTMLDocument;
  tag(HTMLDocument);
  for (const cls of [Node, Document, HTMLDocument, DocumentFragment, DocumentType, CharacterData, Text,
    Comment, Element, HTMLElement, SVGElement]) inheritStatics(cls.prototype);
  lazy('XMLDocument', () => illegal('XMLDocument', Document));
