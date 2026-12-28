mod common;
use common::*;

#[test]
fn editable_and_constraint_queries_follow_changes() {
    let (mut js, _) =
        page("<div contenteditable><span></span><i contenteditable=false></i></div><input id=x>");
    check(&mut js,&[
        ("document.querySelector('div:read-write span:read-write + i:read-only') !== null", "true"),
        ("x.matches(':optional:valid:read-write')", "true"),
        ("x.setCustomValidity('stop'); x.matches(':invalid')","true"),
        ("x.type='number'; x.min='2'; x.max='9'; x.value='5'; x.matches(':in-range:invalid')","true"),
        ("x.setCustomValidity(''); x.value='12'; x.matches(':out-of-range:invalid')","true"),
        ("x.readOnly=true; x.matches(':read-only:not(:invalid)')","true"),
    ]);
}

#[test]
fn labels_hints_and_matrix_properties_are_live() {
    let (mut js,_) = page("<button accesskey='bad q'></button><svg><filter><feColorMatrix type='saturate'/></filter></svg>");
    check(&mut js,&[
        ("const btn=document.querySelector('button'); btn.accessKeyLabel","Control+Option+q"),
        ("btn.accessKey='invalid'; btn.accessKeyLabel",""),
        ("const rel=document.createElement('link').relList; ['prefetch','DNS-PREFETCH','preconnect'].every(k=>rel.supports(k)) && !rel.supports('bad')","true"),
        ("const matrix=document.querySelector('filter').firstChild; matrix instanceof SVGFEColorMatrixElement && matrix.type.baseVal === SVGFEColorMatrixElement.SVG_FECOLORMATRIX_TYPE_SATURATE","true"),
        ("matrix.setAttribute('values','0.4'); matrix.values.baseVal.getItem(0).value=0.75; matrix.values.animVal[0].value", "0.75"),
        ("matrix.type.baseVal=3; matrix.in1.baseVal='SourceGraphic'; matrix.getAttribute('type')+' '+matrix.getAttribute('in')","hueRotate SourceGraphic"),
    ]);
}

#[test]
fn desktop_events_and_protocol_validation() {
    let (mut js, _) = page("");
    check(&mut js,&[
        ("let sample; window.ondeviceorientation=e=>sample=e; dispatchEvent(new DeviceOrientationEvent('deviceorientation',{beta:4})); sample.beta===4 && sample.alpha===null && !sample.absolute","true"),
        ("new DeviceMotionEvent('devicemotion',{acceleration:{y:5}}).acceleration.y","5"),
        ("try { navigator.registerProtocolHandler('web+demo','https://other.example/%s') } catch(e) { e.name }","SecurityError"),
        ("try { navigator.registerProtocolHandler('web+demo','/missing') } catch(e) { e.name }","SyntaxError"),
    ]);
}

#[test]
fn no_desktop_backend_in_a_helper() {
    let (mut js, _) = page("");
    check(
        &mut js,
        &[(
            "!('speechSynthesis' in window) && !('getGamepads' in navigator)",
            "true",
        )],
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "interactive macOS window with GameController and installed voices"]
fn native_voices_queue_and_pad_slots() {
    lean_sys::desktop::enable();
    let (mut js, _) = page("");
    check(&mut js, &[
        ("navigator.getGamepads().length", "4"),
        ("speechSynthesis.getVoices().some(v=>v.name && v.lang && v.voiceURI)", "true"),
        ("speechSynthesis.pause(); speechSynthesis.speak(new SpeechSynthesisUtterance('one')); speechSynthesis.pending && !speechSynthesis.speaking", "true"),
        ("speechSynthesis.cancel(); speechSynthesis.resume(); !speechSynthesis.pending && !speechSynthesis.paused", "true"),
    ]);
}
