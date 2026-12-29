//! Web IDL members exercised both through their descriptors and on real objects.
mod common;
use common::{check, page, run};

#[test]
fn interface_descriptors() {
    let (mut js, _) = page("");
    let source = r#"
        const desc = Object.getOwnPropertyDescriptor, bad = [];
        function field(c, names, writable = false) {
          for (const name of names.split(' ')) {
            const d = desc(c.prototype, name);
            if (!d?.enumerable || !d.configurable || typeof d.get !== 'function' ||
                (typeof d.set === 'function') !== writable) bad.push(c.name + '.' + name);
          }
        }
        function method(p, name, n) {
          const d = desc(p, name);
          if (!d?.writable || !d.configurable || d.enumerable !== (typeof name === 'string') ||
              typeof d.value !== 'function' || d.value.length !== n) bad.push(String(name));
        }
        for (const c of [DOMStringList,FileList,DOMRectList,StyleSheetList,CSSRuleList,
                         TouchList,NamedNodeMap,DataTransferItemList,SVGTransformList]) field(c,'length');
        field(HTMLOptionsCollection,'length',true);
        field(ToggleEvent,'source');
        field(IdleDeadline,'didTimeout');
        method(IdleDeadline.prototype,'timeRemaining',0);
        field(ResizeObserverSize,'inlineSize blockSize');
        field(DOMException,'name message');
        field(Document,'webkitHidden webkitVisibilityState rootElement');
        field(File,'lastModifiedDate');
        field(FontFaceSet,'onloading onloadingdone onloadingerror',true);
        field(CSSStyleDeclaration,'cssFloat',true);
        field(HTMLInputElement,'incremental',true);
        field(HTMLSourceElement,'width height',true);
        field(HTMLAnchorElement,'hrefTranslate',true);
        field(Element,'elementTiming ariaActionsElements',true);
        field(ElementInternals,'ariaActionsElements',true);
        for (const c of [SVGElement,MathMLElement]) field(c,'autofocus',true);
        for (const c of [HTMLFormElement,CSSKeyframesRule]) method(c.prototype,Symbol.iterator,0);
        for (const c of [DOMMatrix,WebKitCSSMatrix]) {
          method(c,'fromMatrix',0);
          method(c,'fromFloat32Array',1);
          method(c,'fromFloat64Array',1);
        }
        for (const c of [KeyboardEvent,CompositionEvent,TextEvent,StorageEvent]) method(c.prototype,'init'+c.name,1);
        for (const name of ['webkitRequestAnimationFrame','webkitCancelAnimationFrame']) method(window,name,1);
        method(HTMLAreaElement.prototype,'toString',0);
        method(NamedNodeMap.prototype,'removeNamedItemNS',2);
        for (const name of ['add','remove','clear']) method(DataTransferItemList.prototype,name,name==='clear'?0:1);
        field(SVGAnimatedTransformList,'baseVal animVal');
        field(SVGAnimatedAngle,'baseVal animVal');
        field(SVGMarkerElement,'markerUnits orientAngle orientType');
        field(SVGTextPathElement,'method spacing side');
        method(SVGMarkerElement.prototype,'setOrientToAngle',1);
        method(SVGMarkerElement.prototype,'setOrientToAuto',0);
        for (const name of ['createSVGLength','createSVGNumber','createSVGAngle']) method(SVGSVGElement.prototype,name,0);
        field(SVGTransformList,'numberOfItems');
        for (const name of ['getItem','removeItem','appendItem','initialize','createSVGTransformFromMatrix'])
          method(SVGTransformList.prototype,name,1);
        for (const name of ['insertItemBefore','replaceItem']) method(SVGTransformList.prototype,name,2);
        for (const name of ['clear','consolidate']) method(SVGTransformList.prototype,name,0);
        for (const c of [SVGLength,SVGAngle]) {
          method(c.prototype,'newValueSpecifiedUnits',2);
          method(c.prototype,'convertToSpecifiedUnits',1);
        }
        for (const [c,key,n] of [[CSSRule,'FONT_FEATURE_VALUES_RULE',14],[SVGLength,'SVG_LENGTHTYPE_IN',8],
            [SVGPreserveAspectRatio,'SVG_PRESERVEASPECTRATIO_XMIDYMID',6],
            [SVGPreserveAspectRatio,'SVG_MEETORSLICE_SLICE',2],[SVGUnitTypes,'SVG_UNIT_TYPE_OBJECTBOUNDINGBOX',2]]) {
          for (const p of [c,c.prototype]) {
            const d = desc(p,key);
            if (!d?.enumerable || d.configurable || d.writable || d.value !== n) bad.push(key);
          }
        }
        bad.join()
    "#;
    assert_eq!(run(&mut js, source), "");
}

#[test]
fn reflected_properties_and_collections() {
    let (mut js, _) = page(
        "<style>@keyframes a {from {opacity:0} to {opacity:1}}</style>         <form><input type=file><select><option>A</select></form><source><a></a><area href='/go'>         <svg></svg><math></math>",
    );
    check(&mut js, &[
        ("const q = s => document.querySelector(s), form = q('form'), input = q('input'); [...form].map(e=>e.localName).join()", "input,select"),
        ("const lengthOf = (c,x) => Object.getOwnPropertyDescriptor(c.prototype,'length').get.call(x); lengthOf(FileList,input.files)", "0"),
        ("const options = q('select').options; Object.getOwnPropertyDescriptor(HTMLOptionsCollection.prototype,'length').set.call(options,3); lengthOf(HTMLOptionsCollection,options)", "3"),
        ("const sheets = document.styleSheets, rules = sheets[0].cssRules; [lengthOf(StyleSheetList,sheets),lengthOf(CSSRuleList,rules),[...rules[0]].length].join()", "1,1,2"),
        ("const src = q('source'); src.width=33; src.height=44; [src.getAttribute('width'),src.height].join()", "33,44"),
        ("input.incremental=true; input.elementTiming='hero'; q('a').hrefTranslate='de'; [input.hasAttribute('incremental'),input.getAttribute('elementtiming'),q('a').getAttribute('hreftranslate'),String(q('area'))===q('area').href].join()", "true,hero,de,true"),
        ("[q('svg'),q('math')].every(e=>{e.autofocus=true; return e.hasAttribute('autofocus')})", "true"),
        ("form.ariaActionsElements=[input]; form.ariaActionsElements[0]===input", "true"),
        ("form.style.cssFloat='right'; form.style.getPropertyValue('float')", "right"),
        ("const el=q('svg'); el.setAttributeNS('urn:a','a:x','v'); el.setAttribute('x','other'); const attrs=el.attributes; lengthOf(NamedNodeMap,attrs)===el.getAttributeNames().length", "true"),
        ("const old=attrs.removeNamedItemNS('urn:a','x'); [old.value,old.ownerElement===null,el.getAttribute('x'),el.hasAttributeNS('urn:a','x')].join()", "v,true,other,false"),
        ("try { attrs.removeNamedItemNS('urn:a','x') } catch(e) { e.name }", "NotFoundError"),
        ("document.webkitHidden===document.hidden && document.webkitVisibilityState===document.visibilityState && document.rootElement===null", "true"),
        ("let count=0; document.fonts.onloadingdone=()=>count++; document.fonts.dispatchEvent(new Event('loadingdone')); count", "1"),
    ]);
}

#[test]
fn legacy_events_files_and_frames() {
    let (mut js, _) = page("");
    check(&mut js, &[
        ("const k=document.createEvent('KeyboardEvent'); k.initKeyboardEvent('keydown',true,true,window,'a',1,true); [k.type,k.bubbles,k.location,k.ctrlKey].join()", "keydown,true,1,true"),
        ("const t=document.createEvent('TextEvent'); t.initTextEvent('textInput',false,true,window,'hi'); t.data", "hi"),
        ("const c=document.createEvent('CompositionEvent'); c.initCompositionEvent('compositionend',true,false,window,'ok'); c.data", "ok"),
        ("const s=document.createEvent('StorageEvent'); s.initStorageEvent('storage',false,false,'a',null,7,'url'); [s.key,s.oldValue===null,s.newValue==='7',s.url].join()", "a,true,true,url"),
        ("const touch=new Touch({identifier:1,target:document.body}), list=new TouchEvent('touchstart',{touches:[touch]}).touches; list instanceof TouchList && list.length===1 && list.item(0)===touch", "true"),
        ("const ex=new DOMException('gone','AbortError'); ['name','message'].map(k=>Object.getOwnPropertyDescriptor(DOMException.prototype,k).get.call(ex)).join()", "AbortError,gone"),
        ("const f=new File([],'a',{lastModified:123}), dt=new DataTransfer(), items=dt.items; items.add(f); items.add('hello','text/plain'); [dt.files[0].lastModifiedDate.getTime(),items.length,dt.getData('text')].join()", "123,2,hello"),
        ("items.remove(0); const n=items.length; items.clear(); [n,dt.files.length,items.length].join()", "1,0,0"),
        ("dt.setData('text','ok'); const same=items===dt.items && items[0].kind==='string'; dt.clearData(); same && !items.length", "true"),
        ("const pop=document.createElement('div'); pop.popover='manual'; document.body.append(pop); let src; pop.addEventListener('beforetoggle',e=>src=e.source); pop.showPopover({source:document.body}); src===document.body", "true"),
        ("let framesSeen=0; webkitCancelAnimationFrame(requestAnimationFrame(()=>framesSeen++)); webkitRequestAnimationFrame(()=>framesSeen+=2); framesSeen", "0"),
    ]);
    js.run_animation_frame();
    assert_eq!(run(&mut js, "framesSeen"), "2");
}

#[test]
fn svg_units_matrices_and_live_transforms() {
    let (mut js, _) = page(
        "<svg viewBox='0 0 200 100'><rect width='50%'/><marker/><text><textPath/></text></svg>",
    );
    check(&mut js, &[
        ("const svg=document.querySelector('svg'), rect=svg.firstChild, len=svg.createSVGLength(); len.newValueSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_IN,2); len.value", "192"),
        ("len.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PT); len.valueAsString", "144pt"),
        ("const w=rect.width.baseVal; w.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PX); rect.getAttribute('width')", "100px"),
        ("try { rect.width.animVal.newValueSpecifiedUnits(1,1) } catch(e) { e.name }", "NoModificationAllowedError"),
        ("try { len.convertToSpecifiedUnits(0) } catch(e) { e.name }", "NotSupportedError"),
        ("const a=svg.createSVGAngle(), n=svg.createSVGNumber(); a.valueAsString='100grad'; a.convertToSpecifiedUnits(SVGAngle.SVG_ANGLETYPE_DEG); n.value=3; [a.valueAsString,n.value].join()", "90deg,3"),
        ("const marker=svg.children[1], tp=svg.lastChild.firstChild; marker.setOrientToAuto(); marker.orientType.baseVal===SVGMarkerElement.SVG_MARKER_ORIENT_AUTO", "true"),
        ("marker.setOrientToAngle(a); marker.markerUnits.baseVal=SVGMarkerElement.SVG_MARKERUNITS_USERSPACEONUSE; [marker.getAttribute('markerUnits'),marker.orientAngle.baseVal.value,marker.orientType.baseVal].join()", "userSpaceOnUse,90,2"),
        ("tp.side.baseVal=SVGTextPathElement.TEXTPATH_SIDETYPE_RIGHT; [tp.getAttribute('side'),tp.method.baseVal,tp.spacing.baseVal].join()", "right,1,2"),
        ("const m=DOMMatrix.fromMatrix({e:4}); DOMMatrix.fromFloat32Array(m.toFloat32Array()).e+WebKitCSSMatrix.fromFloat64Array(m.toFloat64Array()).e", "8"),
        ("try { DOMMatrix.fromMatrix({e:1,m41:2}) } catch(e) { e.name }", "TypeError"),
        ("try { DOMMatrix.fromMatrix({is2D:true,m13:1}) } catch(e) { e.name }", "TypeError"),
        ("const factory=DOMMatrix.fromMatrix; factory({m11:'2'}).a===2", "true"),
        ("try { DOMMatrix.fromFloat32Array(new Float64Array(6)) } catch(e) { e.name }", "TypeError"),
        ("const tr=rect.transform, l=tr.baseVal; l.appendItem(l.createSVGTransformFromMatrix(m)); tr instanceof SVGAnimatedTransformList && l===rect.transform.baseVal && l[0].matrix.e===4", "true"),
        ("rect.setAttribute('transform','translate(5) scale(2)'); [l.length,[...l].length,l.numberOfItems,l.consolidate().matrix.e].join()", "2,2,2,5"),
        ("try { tr.animVal.clear() } catch(e) { e.name }", "NoModificationAllowedError"),
        ("try { tr.animVal[0].setScale(3,3) } catch(e) { e.name }", "NoModificationAllowedError"),
        ("const animated=tr.animVal[0]; l.appendItem(animated)!==animated", "true"),
        ("l.clear(); tr.animVal.length", "0"),
    ]);
}

#[test]
fn string_list_contains_uses_the_list_record() {
    let (mut js, _) = page("");
    let source = r#"
        const list = location.ancestorOrigins;
        let reads = 0;
        const other = { get length() { reads++; return 1; }, 0: 'x' };
        const value = { toString() { reads++; return 'x'; } };
        const error = f => { try { return f(); } catch (e) { return e.name; } };
        const wrong = error(() => list.contains.call(other, value));
        Object.defineProperty(list, 'length', { get() { reads++; return 1; } });
        list[0] = 'x';
        [wrong, error(() => list.contains()), list.contains('x'), reads].join()
    "#;
    assert_eq!(run(&mut js, source), "TypeError,TypeError,false,0");
}
