//! DOM and web API cases that cross binding boundaries.
mod common;
use common::{check, page, run};

#[test]
fn connected_without_a_window() {
    let (mut js, _) = page("<button>main</button>");
    check(&mut js, &[
        ("const d = document.implementation.createHTMLDocument(''), host = d.createElement('div'); [d.isConnected, d.body.isConnected, host.isConnected].join()", "true,true,false"),
        ("const root = host.attachShadow({mode:'open'}), input = d.createElement('input'); root.append(input); d.body.append(host); [host, root, input].every(n => n.isConnected)", "true"),
        ("const main = document.querySelector('button'); main.focus(); input.focus(); document.activeElement === main && d.activeElement === null", "true"),
        ("const block = d.createElement('div'); block.innerHTML = '<p>one</p><p>two</p>'; d.body.append(block); block.innerText", "onetwo"),
        ("host.remove(); [host, root, input].some(n => n.isConnected)", "false"),
        ("const dialog = d.createElement('dialog'); d.body.append(dialog); try { dialog.showModal() } catch (e) { e.name }", "InvalidStateError"),
        ("const pop = d.createElement('div'); pop.popover = 'auto'; d.body.append(pop); try { pop.showPopover() } catch (e) { e.name }", "InvalidStateError"),
    ]);
}

#[test]
fn observer_options_are_checked_before_replacing_a_registration() {
    let (mut js, _) = page("<div></div>");
    check(&mut js, &[
        ("const el = document.body, mo = new MutationObserver(() => {}); mo.observe(el, {attributeOldValue:false}); 0", "0"),
        ("[{attributes:false, attributeFilter:[]}, {attributes:null, attributeOldValue:true}, {characterData:false, characterDataOldValue:true}, {attributeFilter:null}].map(o => { try { mo.observe(el, {childList:true, ...o}) } catch(e) { return e.name } }).join()", "TypeError,TypeError,TypeError,TypeError"),
        ("el.id = 'x'; mo.takeRecords().map(r => r.attributeName).join()", "id"),
    ]);
}

#[test]
fn capture_and_bubble_are_separate_invocations_at_target() {
    let (mut js, _) = page("<button>button</button>");
    check(&mut js, &[
        ("const b = document.querySelector('button'), seen = []; b.addEventListener('click', e => { seen.push(1); e.stopPropagation() }, true); b.addEventListener('click', () => seen.push(2), true); b.onclick = () => seen.push(3); b.click(); seen.join()", "1,2"),
        ("[b.hasPointerCapture(77), ...['setPointerCapture','releasePointerCapture'].map(k => { try { b[k](77) } catch(e) { return e.name } })].join()", "false,NotFoundError,NotFoundError"),
    ]);
}

#[test]
fn form_owners_and_reassociation() {
    let (mut js, _) = page("<div id=bad></div><form id=f><input form=''><input form=bad><x-field></x-field></form><form id=g></form><form id=g></form><input form=g>");
    check(&mut js, &[
        ("const forms = document.querySelectorAll('form'), fields = document.querySelectorAll('input'); [fields[0].form, fields[1].form, forms[0].length, forms[1].length, forms[2].length].join()", ",,0,1,0"),
        ("const log = []; customElements.define('x-field', class extends HTMLElement { static formAssociated = true; formAssociatedCallback(f) { log.push(f?.id ?? '-') } }); const x = document.querySelector('x-field'); x.setAttribute('form','g'); x.setAttribute('form','bad'); x.removeAttribute('form'); log.join()", "f,g,-,f"),
    ]);
}

#[test]
fn delegated_focus_and_disabled_controls() {
    let (mut js, _) =
        page("<div></div><select><optgroup disabled><option>one</option></optgroup></select>");
    check(&mut js, &[
        ("const host = document.querySelector('div'), s = host.attachShadow({mode:'open', delegatesFocus:true}); s.innerHTML = '<input type=hidden><fieldset disabled><legend><button>ok</button></legend><legend><button tabindex=0>no</button></legend></fieldset>'; host.focus(); s.activeElement === s.querySelector('button')", "true"),
        ("const [yes,no] = s.querySelectorAll('button'); let clicks = 0; yes.onclick = no.onclick = () => clicks++; yes.click(); no.click(); no.focus(); [clicks, s.activeElement === yes, document.querySelector('option').matches(':disabled')].join()", "1,true,true"),
    ]);
}

#[test]
fn requests_preserve_the_stream_on_failure() {
    let (mut js, _) = page("");
    check(&mut js, &[
        ("[{}, {duplex:'full'}, {duplex:'half', keepalive:true}, {duplex:'half', mode:'no-cors'}, {duplex:'half'}].map(opts => { try { return new Request('/s', {method:'POST', body:new ReadableStream(), ...opts}).duplex } catch(e) { return e.name } }).join()", "TypeError,TypeError,TypeError,TypeError,half"),
        ("const req = new Request('/a', {method:'POST', body:'text'}), stream = req.body; try { new Request(req, {method:'GET'}) } catch(e) { [e.name, req.body === stream, stream.locked, req.bodyUsed].join() }", "TypeError,true,false,false"),
        ("const reader = stream.getReader(); try { new Response(stream) } catch(e) { e.name }", "TypeError"),
        ("reader.read(); reader.releaseLock(); try { new Request('/b', {method:'POST', body:stream, duplex:'half'}) } catch(e) { e.name }", "TypeError"),
    ]);
}

#[test]
fn urls_and_same_document_history() {
    let (mut js, _) = page("");
    check(&mut js, &[
        ("let n = 0; const u = URL.parse({toString(){return 'p'+(++n)}}, {toString(){n++; return 'https://example.org/'}}); [u.href,n].join()", "https://example.org/p1,2"),
        ("history.replaceState(1, '', ''); location.hash", "#top"),
        ("navigation.addEventListener('navigate', e => e.preventDefault(), {once:true}); history.pushState(2, '', '/blocked'); [history.state,history.length,navigation.entries().length].join()", "1,1,1"),
        ("location.hash = 'next'; [history.length,navigation.entries().length].join()", "2,2"),
        ("try { history.pushState(1) } catch(e) { e.name }", "TypeError"),
    ]);
}

#[test]
fn import_map_prefixes_and_blocks() {
    let (mut js, _) = page("<script type=module></script>");
    js.set_import_map(r#"{"imports":{"pkg/":"/lib/", "bad/":"/file", "/deny":null, "data:text/":null, "data:text/exact":"/exact"}}"#)
        .unwrap();
    js.set_import_map(r#"{"imports":{"pkg/":"/other/"}}"#)
        .unwrap();
    let node = js.with_document(|d| {
        d.descendants(d.root())
            .find(|&n| d.tag(n) == Some(lean_dom::atoms::SCRIPT))
            .unwrap()
    });
    let script = js.add_module_script(
        node,
        "https://example.com:8080/a/b",
        Some("globalThis.result = ['pkg/a/../b','pkg/%2e%2e/x','bad/x','/deny','data:text/plain,x','data:text/exact'].map(s => { try { return import.meta.resolve(s) } catch(e) { return e.name } }).join()"),
    );
    js.run_module(&script).unwrap();
    assert_eq!(
        run(&mut js, "result"),
        "https://example.com:8080/lib/b,TypeError,TypeError,TypeError,data:text/plain,x,https://example.com:8080/exact"
    );
}

#[test]
fn canceling_a_radio_click_restores_its_group() {
    let (mut js, _) = page("<form id=f><input type=radio name=q checked></form><input type=radio name=q form=f><input type=radio name=q checked>");
    check(&mut js, &[
        ("const [a,b,c] = document.querySelectorAll('input'), state = () => [a.checked,b.checked,c.checked].join(); let during; b.onclick = e => { during = state(); e.preventDefault() }; b.click(); during + '/' + state()", "false,true,true/true,false,true"),
        ("b.onclick = null; b.click(); const after = state(); a.form.reset(); after + '/' + state()", "false,true,true/true,false,true"),
    ]);
}

#[test]
fn invalid_worker_options_fail_before_startup() {
    let (mut js, _) = page("");
    assert_eq!(
        run(&mut js, "[{credentials:'invalid'}, {credentials:null}, {type:null}].map(o => { try { new Worker('/worker.js', o) } catch(e) { return e.name } }).join()"),
        "TypeError,TypeError,TypeError"
    );
}

#[test]
fn file_lists_clone_locally_and_over_the_wire() {
    let (mut js, _) = page("<input type=file>");
    check(&mut js, &[
        ("const dt = new DataTransfer(), file = new File(['abc'], 'a', {lastModified:12}); dt.items.add(file); const files = dt.files; structuredClone(document.querySelector('input').files).length", "0"),
        ("const valid = ([l,f]) => l instanceof FileList && l !== files && l.length === 1 && l.item(0) === f && f !== file && f instanceof File && f.name === 'a' && f.size === 3 && f.lastModified === 12; valid(structuredClone([files,file]))", "true"),
        ("const channel = new MessageChannel(); let received = false; channel.port1.onmessage = e => received = valid(e.data); channel.port2.postMessage([files,file], [new ArrayBuffer(1)]); 0", "0"),
    ]);
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(run(&mut js, "received"), "true");
}

#[test]
fn request_transfer_proxies_only_after_mode_checks() {
    let (mut js, _) = page("");
    check(&mut js, &[
        ("let reason; const source = new ReadableStream({cancel(r){reason=r}}), r = new Request('/s',{method:'POST',body:source,duplex:'half'}); try { new Request(r,{mode:'no-cors'}) } catch(e) { [e.name,r.bodyUsed,source.locked].join() }", "TypeError,false,false"),
        ("const moved = new Request(r); [r.body === source,r.bodyUsed,source.locked,moved.body === source,moved.bodyUsed].join()", "true,true,true,false,false"),
        ("moved.body.cancel('stop'); 0", "0"),
        ("reason", "stop"),
        ("const bytes = new Request('/s',{method:'POST',body:'abc'}); void bytes.body; const twin = bytes.clone(); [bytes.bodyUsed,new Request(twin,{mode:'no-cors'}).mode].join()", "false,no-cors"),
    ]);
}

#[test]
fn toggle_source_after_dispatch_stays_outside_closed_roots() {
    let (mut js, _) = page("<div></div>");
    check(&mut js, &[
        ("const host = document.querySelector('div'), root = host.attachShadow({mode:'closed'}), source = document.createElement('span'); root.append(source); const event = new ToggleEvent('toggle',{source}); let inside; source.addEventListener('toggle', e => inside = e.source); source.dispatchEvent(event); inside === source && event.currentTarget === null && event.source === host", "true"),
    ]);
}

#[test]
fn radio_groups_reuse_the_tree_walk_until_membership_changes() {
    let (mut js, _) = page("<form id=f><input type=radio name=q></form><form id=g><input type=radio name=q></form><input type=radio name=q form=f>");
    check(&mut js, &[
        ("const [a,b,c] = document.querySelectorAll('input'), query = document.querySelectorAll; let scans = 0; document.querySelectorAll = function(s){ scans++; return query.call(this,s) }; a.checked = true; b.checked = true; c.checked = true; [a.checked,b.checked,c.checked,scans <= 1].join()", "false,true,true,true"),
        ("c.setAttribute('form','g'); b.checked = true; !c.checked", "true"),
        ("c.name = 'other'; c.checked = true; b.checked", "true"),
        ("c.removeAttribute('form'); c.name = 'q'; a.parentNode.append(c); a.checked = true; !c.checked", "true"),
    ]);
}

#[test]
fn transfer_items_keep_order_and_disable_removed_handles() {
    let (mut js, _) = page("");
    check(&mut js, &[
        ("const dt = new DataTransfer(), items = dt.items, f = items.add(new File([], 'a')), t = items.add('abc','text/plain'); dt.setData('text','new'); items[0] === f && items[1] === t && dt.getData('text') === 'new'", "true"),
        ("items.remove(0); items[0] === t && !dt.files.length && f.kind === '' && f.type === '' && f.getAsFile() === null", "true"),
        ("const other = items.add(new File([], 'b')); dt.clearData(); const kept = items[0] === other && t.kind === ''; items.clear(); kept && other.kind === '' && other.getAsFile() === null", "true"),
    ]);
}

#[test]
fn transform_items_follow_positions_and_copy_bound_arguments() {
    let (mut js, _) = page("<svg><g transform='translate(1 2) scale(3)'></g></svg>");
    check(&mut js, &[
        ("const g = document.querySelector('g'), list = g.transform.baseVal, first = list[0], matrix = first.matrix, second = list[1]; g.setAttribute('transform','scale(4)'); matrix.a === 4 && first.type === 3 && first === list[0] && first.matrix === matrix", "true"),
        ("second.setTranslate(9,9); const copy = list.appendItem(first); copy !== first && list.length === 2 && list[0] === first && copy.matrix.a === 4", "true"),
        ("const replaced = list.replaceItem(first,1); replaced !== first && replaced !== copy && list.length === 2 && list[0] === first", "true"),
        ("list[0] = second; list[0] === second && list[1] === replaced && g.getAttribute('transform') === 'translate(9 9) scale(4 4)'", "true"),
        ("try { list[2] = first } catch(e) { e.name }", "IndexSizeError"),
    ]);
}

#[test]
fn matrix_aliases_and_explicit_dimension() {
    let (mut js, _) = page("");
    check(&mut js, &[
        ("Object.is(DOMMatrix.fromMatrix({a:0,m11:-0}).a,-0) && Number.isNaN(DOMMatrix.fromMatrix({a:NaN,m11:NaN}).a)", "true"),
        ("const m = DOMMatrixReadOnly.fromMatrix({is2D:false}); m.isIdentity && !m.is2D && !DOMMatrix.fromMatrix(m).translate(1).is2D", "true"),
    ]);
}
