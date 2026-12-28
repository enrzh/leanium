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
    js.set_import_map(r#"{"imports":{"pkg/":"/lib/", "bad/":"/file", "/deny":null}}"#)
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
        Some("globalThis.result = ['pkg/a/../b','pkg/%2e%2e/x','bad/x','/deny'].map(s => { try { return import.meta.resolve(s) } catch(e) { return e.name } }).join()"),
    );
    js.run_module(&script).unwrap();
    assert_eq!(
        run(&mut js, "result"),
        "https://example.com:8080/lib/b,TypeError,TypeError,TypeError"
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
