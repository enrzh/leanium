use super::{
    cbor::{
        b, t,
        Value::{self, *},
    },
    ctap::Device,
    *,
};
use serde_json::json;
use zeroize::Zeroizing;

const ORIGIN: &str = "https://login.example.com:8443";
fn options() -> serde_json::Value {
    json!({"challenge":"AAEC_f7_","rp":"example.com","timeout":60000,"uv":"preferred",
           "rk":"required","props":true,"uid":"AQ","algorithms":[-123,-7],"ids":["Ag"]})
}

#[test]
fn webauthn_origin_scope_and_collected_client_data() {
    for rp in [
        "com",
        "ample.com",
        "example.com.",
        "co.uk",
        "evil.com",
        "login.example.com:8443",
        "com/",
        "example..com",
    ] {
        assert_eq!(rp_id(ORIGIN, rp), Err(SECURITY));
    }
    for (url, rp) in [
        ("https://a.github.io", "github.io"),
        ("https://a.co.uk", "co.uk"),
        ("https://127.0.0.1", ""),
        ("http://example.com", ""),
        ("file:///", ""),
        ("null", ""),
    ] {
        assert_eq!(rp_id(url, rp), Err(SECURITY));
    }
    assert_eq!(rp_id("http://localhost:8080", "").unwrap(), "localhost");
    assert_eq!(rp_id(ORIGIN, "EXAMPLE.com").unwrap(), "example.com");
    let r = Request::parse(ORIGIN, true, &options().to_string()).unwrap();
    assert_eq!(
        r.client,
        r#"{"type":"webauthn.create","challenge":"AAEC_f7_","origin":"https://login.example.com:8443","crossOrigin":false}"#
    );
    let mut o = options();
    o["algorithms"] = json!([-999]);
    assert!(matches!(
        Request::parse(ORIGIN, true, &o.to_string()),
        Err(UNSUPPORTED)
    ));
    o["algorithms"] = json!([-7]);
    o["uid"] = json!(URL64.encode([0; 65]));
    assert!(Request::parse(ORIGIN, true, &o.to_string()).is_err());
    o["origin"] = json!("https://example.com");
    assert!(Request::parse(ORIGIN, false, &o.to_string()).is_err());
}

struct Fake {
    flags: u8,
    id: u8,
    status: u8,
    sent: Vec<Vec<u8>>,
}
impl Device for Fake {
    fn pin(&mut self) -> Result<Zeroizing<String>> {
        panic!("no client PIN on this device")
    }
    fn exchange(&mut self, cmd: &[u8]) -> Result<Vec<u8>> {
        self.sent.push(cmd.to_vec());
        let mut auth = sha(b"example.com");
        auth.extend([self.flags, 0, 0, 0, 1]);
        let mut out = vec![0];
        let value = match cmd[0] {
            4 => M(vec![
                (I(1), A(vec![t("FIDO_2_0")])),
                (I(4), M(vec![(t("rk"), Bool(true))])),
            ]),
            _ if self.status != 0 => return Ok(vec![self.status]),
            1 => {
                auth.extend([42; 16]);
                auth.extend([0, 1, self.id]);
                // RFC 8152 Appendix C.7.1 P-256 public coordinates in the
                // WebAuthn ES256 COSE_Key layout (kty, alg, crv, x, y).
                auth.extend(URL64.decode("pQECAyYgASFYIGXtpaEld8K66ClDf-M4cBoQqqN14btbXeEI3kOcCFUdIlggHlLtdXARY_f55A3fnzQbPcm6hgr34Mp8p-nuzQCE0Zw").unwrap());
                M(vec![
                    (I(1), t("packed")),
                    (I(2), B(auth)),
                    (I(3), M(vec![])),
                ])
            }
            2 => M(vec![
                (
                    I(1),
                    M(vec![(t("id"), b(&[self.id])), (t("type"), t("public-key"))]),
                ),
                (I(2), B(auth)),
                (I(3), b(&[7])),
            ]),
            _ => panic!("unexpected command"),
        };
        value.encode(&mut out);
        Ok(out)
    }
}

#[test]
fn webauthn_make_then_get() {
    let mut dev = Fake {
        flags: 65,
        id: 1,
        status: 0,
        sent: vec![],
    };
    let create = Request::parse(ORIGIN, true, &options().to_string()).unwrap();
    let result = ctap::run(&create, &mut dev).unwrap();
    let data: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(data["id"], "AQ");
    assert_eq!(data["rk"], true);
    assert_eq!(data["spki"], "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEZe2loSV3wrroKUN_4zhwGhCqo3Xhu1td4QjeQ5wIVR0eUu11cBFj9_nkDd-fNBs9ybqGCvfgynyn6e7NAITRnA");
    let auth = URL64.decode(data["auth"].as_str().unwrap()).unwrap();
    assert_eq!(auth[37..53], [0; 16]);
    let command = Value::read(&mut &dev.sent[1][1..]).unwrap();
    assert_eq!(command.at(1).unwrap(), &B(sha(create.client.as_bytes())));
    assert!(matches!(command.at(5),Ok(A(list)) if list.len()==1));
    dev.status = 0x19;
    assert_eq!(ctap::run(&create, &mut dev), Err("InvalidStateError"));
    dev.status = 0;
    dev.flags = 1;
    let get = Request::parse(ORIGIN, false, &options().to_string()).unwrap();
    assert_eq!(ctap::run(&get, &mut dev), Err(DENIED));
    dev.id = 2;
    let data: serde_json::Value =
        serde_json::from_str(&ctap::run(&get, &mut dev).unwrap()).unwrap();
    assert_eq!(data["signature"], "Bw");
    assert_eq!(data["id"], "Ag");
    dev.flags = 0;
    assert_eq!(ctap::run(&get, &mut dev), Err(DENIED));
    let mut o = options();
    o["uv"] = json!("required");
    let uv = Request::parse(ORIGIN, false, &o.to_string()).unwrap();
    assert_eq!(ctap::run(&uv, &mut dev), Err(DENIED));
    assert_eq!(dev.sent.last().unwrap(), &[4]);
}

#[test]
fn webauthn_account_warning_and_embedded_client_data() {
    let mut o = options();
    o["username"] = json!("alice\n");
    o["display"] = json!("Alice");
    let r =
        Request::from_document(ORIGIN, true, &o.to_string(), Some("https://outer.test")).unwrap();
    let data: serde_json::Value = serde_json::from_str(&r.client).unwrap();
    assert_eq!(data["origin"], ORIGIN);
    assert_eq!(data["crossOrigin"], true);
    assert_eq!(data["topOrigin"], "https://outer.test");
    let prompt = r.prompt(false);
    assert!(prompt.contains("“alice” (Alice)") && prompt.contains("permanently replace"));
}

struct Script {
    replies: std::collections::VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
}
impl Script {
    fn new(replies: Vec<Vec<u8>>) -> Self {
        Self {
            replies: replies.into(),
            sent: vec![],
        }
    }
}
impl Device for Script {
    fn exchange(&mut self, cmd: &[u8]) -> Result<Vec<u8>> {
        self.sent.push(cmd.to_vec());
        self.replies.pop_front().ok_or(DENIED)
    }
    fn pin(&mut self) -> Result<Zeroizing<String>> {
        panic!("unexpected PIN")
    }
    fn choose(&mut self, names: Vec<String>) -> Result<usize> {
        assert_eq!(names, ["1. alice", "2. bob"]);
        Ok(1)
    }
}
fn ok(value: Value) -> Vec<u8> {
    let mut bytes = vec![0];
    value.encode(&mut bytes);
    bytes
}
fn info() -> Vec<u8> {
    ok(M(vec![
        (I(1), A(vec![t("FIDO_2_1")])),
        (I(4), M(vec![(t("rk"), Bool(true))])),
        (I(7), I(1)),
        (I(8), I(1)),
    ]))
}
#[test]
fn webauthn_selection_requires_presence_before_pin() {
    let old = ok(M(vec![
        (I(1), A(vec![t("FIDO_2_0")])),
        (I(4), M(vec![(t("clientPin"), Bool(true))])),
    ]));
    for (device, command, status) in [(info(), 11, 0), (old, 2, 0x31)] {
        let mut denied = Script::new(vec![device.clone(), vec![0x27]]);
        assert_eq!(ctap::select(&mut denied, true), Err(DENIED));
        let mut yes = Script::new(vec![device, vec![status]]);
        ctap::select(&mut yes, true).unwrap();
        assert_eq!(yes.sent[1][0], command);
        if command == 2 {
            let probe = Value::read(&mut &yes.sent[1][1..]).unwrap();
            assert_eq!(probe.at(6).unwrap(), &b(&[]));
        }
    }
}
fn assertion(id: &[u8], name: &str, count: i64) -> Vec<u8> {
    let mut auth = sha(b"example.com");
    auth.extend([1, 0, 0, 0, 1]);
    let mut fields = vec![
        (
            I(1),
            M(vec![(t("id"), b(id)), (t("type"), t("public-key"))]),
        ),
        (I(2), B(auth)),
        (I(3), b(&[7])),
        (I(4), M(vec![(t("id"), b(&[1])), (t("name"), t(name))])),
    ];
    if count != 1 {
        fields.push((I(5), I(count)));
    }
    ok(M(fields))
}
#[test]
fn webauthn_only_returns_the_chosen_account() {
    let mut o = options();
    o["ids"] = json!([]);
    let r = Request::parse(ORIGIN, false, &o.to_string()).unwrap();
    let mut dev = Script::new(vec![
        info(),
        assertion(&[1], "alice", 2),
        assertion(&[2], "bob", 1),
    ]);
    let result: serde_json::Value =
        serde_json::from_str(&ctap::run(&r, &mut dev).unwrap()).unwrap();
    assert_eq!(result["id"], "Ag");
    assert_eq!(dev.sent[2], [8]);
    let mut excessive = Script::new(vec![info(), assertion(&[1], "alice", 17)]);
    assert_eq!(ctap::run(&r, &mut excessive), Err(DENIED));
    assert_eq!(excessive.sent.len(), 2);
}
#[test]
fn webauthn_batches_keep_exclusions_and_never_enable_discovery() {
    let mut o = options();
    o["ids"] = json!(["AQI", "AQ", "Ag"]);
    for create in [true, false] {
        let r = Request::parse(ORIGIN, create, &o.to_string()).unwrap();
        let mut dev = Script::new(vec![info(), vec![0x2e], assertion(&[2], "bob", 1)]);
        let result = ctap::run(&r, &mut dev);
        if create {
            assert_eq!(result, Err("InvalidStateError"));
        } else {
            assert!(result.is_ok());
        }
        assert_eq!(dev.sent.len(), 3);
        for (i, cmd) in dev.sent.iter().enumerate().skip(1) {
            assert_eq!(cmd[0], 2);
            let request = Value::read(&mut &cmd[1..]).unwrap();
            let A(ids) = request.at(3).unwrap() else {
                panic!()
            };
            assert_eq!(ids.len(), 1);
            assert_eq!(ids[0].get(t("id")), Some(&b(&[i as u8])));
        }
    }
    o["ids"] = json!(["AQI"]);
    let mut dev = Script::new(vec![info()]);
    assert_eq!(
        ctap::run(
            &Request::parse(ORIGIN, false, &o.to_string()).unwrap(),
            &mut dev
        ),
        Err(DENIED)
    );
    assert_eq!(dev.sent.len(), 1);
}
#[test]
fn webauthn_credential_id_boundary() {
    for n in [1023, 1024] {
        let mut o = options();
        let id = vec![1; n];
        o["ids"] = json!([URL64.encode(&id)]);
        assert_eq!(
            Request::parse(ORIGIN, false, &o.to_string()).is_ok(),
            n == 1023
        );
        o["ids"] = json!([]);
        let r = Request::parse(ORIGIN, false, &o.to_string()).unwrap();
        let mut dev = Script::new(vec![info(), assertion(&id, "alice", 1)]);
        assert_eq!(ctap::run(&r, &mut dev).is_ok(), n == 1023);
        let make = Request::parse(ORIGIN, true, &o.to_string()).unwrap();
        let mut auth = sha(b"example.com");
        auth.extend([65, 0, 0, 0, 1]);
        auth.extend([0; 16]);
        auth.extend((n as u16).to_be_bytes());
        auth.extend(&id);
        M(vec![
            (I(1), I(2)),
            (I(3), I(-7)),
            (I(-1), I(1)),
            (I(-2), b(&[1; 32])),
            (I(-3), b(&[2; 32])),
        ])
        .encode(&mut auth);
        let mut dev = Script::new(vec![info(), ok(M(vec![(I(2), B(auth))]))]);
        assert_eq!(ctap::run(&make, &mut dev).is_ok(), n == 1023);
    }
}

#[test]
fn webauthn_batches_fit_the_message_and_stop_on_errors() {
    let mut o = options();
    o["ids"] = json!([URL64.encode([1; 600]), URL64.encode([2; 600])]);
    let r = Request::parse(ORIGIN, false, &o.to_string()).unwrap();
    let caps = ok(M(vec![(I(1), A(vec![t("FIDO_2_0")]))]));
    let mut dev = Script::new(vec![
        caps.clone(),
        vec![0x2e],
        assertion(&[2; 600], "bob", 1),
    ]);
    ctap::run(&r, &mut dev).unwrap();
    assert_eq!(dev.sent.len(), 3);
    assert!(dev.sent.iter().all(|cmd| cmd.len() <= 1024));
    let make = Request::parse(ORIGIN, true, &o.to_string()).unwrap();
    assert_eq!(
        ctap::run(&make, &mut Script::new(vec![caps])),
        Err("ConstraintError")
    );
    let resident = ok(M(vec![
        (I(1), A(vec![t("FIDO_2_0")])),
        (I(4), M(vec![(t("rk"), Bool(true))])),
    ]));
    let mut dev = Script::new(vec![resident, vec![0x2e], vec![0x27]]);
    assert_eq!(ctap::run(&make, &mut dev), Err(DENIED));
    assert_eq!(
        dev.sent.iter().map(|cmd| cmd[0]).collect::<Vec<_>>(),
        [4, 2, 2]
    );
}

#[test]
fn webauthn_passkey_attachment_is_checked_in_browser() {
    let mut o = options();
    for attachment in ["platform", "cross-platform"] {
        o["attachment"] = json!(attachment);
        assert!(Request::parse(ORIGIN, true, &o.to_string()).is_ok());
        assert!(Request::parse(ORIGIN, false, &o.to_string()).is_err());
    }
    for forged in ["usb", "hybrid", "authorized"] {
        o["attachment"] = json!(forged);
        assert!(Request::parse(ORIGIN, true, &o.to_string()).is_err());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn webauthn_passkey_offers_and_attachment_limits() {
    use super::passkey::Offer;
    use lean_sys::passkey::Access;
    let allowed = Access::Allowed { configured: true };
    let mut o = options();
    let parse = |o: &serde_json::Value| Request::parse(ORIGIN, true, &o.to_string()).unwrap();
    let any = parse(&o);
    assert_eq!(any.offer(Access::None), Ok(Offer::Usb));
    assert_eq!(any.offer(Access::Ask), Ok(Offer::Choice));
    assert_eq!(any.offer(allowed), Ok(Offer::Choice));
    assert!(any.hybrid());
    assert_eq!(Offer::Choice.select_native("usb"), Ok(false));
    assert_eq!(Offer::Choice.select_native(""), Ok(true));
    assert_eq!(Offer::Platform.select_native("usb"), Err(DENIED));
    o["attachment"] = json!("cross-platform");
    assert_eq!(parse(&o).offer(allowed), Ok(Offer::Usb));
    o["attachment"] = json!("platform");
    let local = parse(&o);
    assert_eq!(local.offer(Access::None), Err(DENIED));
    assert_eq!(local.offer(allowed), Ok(Offer::Platform));
    assert!(!local.hybrid());
    o["algorithms"] = json!([-257]);
    assert_eq!(parse(&o).offer(allowed), Err(DENIED));
}

#[cfg(target_os = "macos")]
#[test]
fn webauthn_passkey_assertion_checks_signed_data_and_allow_list() {
    use lean_sys::passkey::Reply;
    let mut o = options();
    o["uv"] = json!("required");
    let r = Request::parse(ORIGIN, false, &o.to_string()).unwrap();
    let reply = || Reply {
        client: format!("{} ", r.client).into_bytes(),
        id: vec![2],
        data: [sha(b"example.com"), vec![5, 0, 0, 0, 1]].concat(),
        signature: vec![7],
        user: vec![1],
        remote: true,
    };
    let text = r.native_response(reply()).unwrap();
    let result: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(result["attachment"], "cross-platform");
    assert_eq!(result["client"], URL64.encode(reply().client));
    for field in 0..6 {
        let mut bad = reply();
        match field {
            0 => bad.id = vec![3],
            1 => bad.data[32] = 1,
            2 => bad.data[0] ^= 1,
            3 => bad.client = r.client.replace(ORIGIN, "https://evil.test").into_bytes(),
            4 => bad.client = r.client.replace("AAEC_f7_", "AQ").into_bytes(),
            _ => bad.client = r.client.replace("false", "true").into_bytes(),
        }
        assert_eq!(r.native_response(bad), Err(DENIED));
    }
    o["hybrid"] = json!(false);
    let no_hybrid = Request::parse(ORIGIN, false, &o.to_string()).unwrap();
    assert_eq!(no_hybrid.native_response(reply()), Err(DENIED));
}

#[cfg(target_os = "macos")]
#[test]
fn webauthn_passkey_registration_checks_exclusions_and_id() {
    use lean_sys::passkey::Reply;
    let mut o = options();
    o["attachment"] = json!("platform");
    let r = Request::parse(ORIGIN, true, &o.to_string()).unwrap();
    let reply = |id| {
        let mut dev = Fake {
            flags: 69,
            id,
            status: 0,
            sent: vec![],
        };
        let raw = dev.exchange(&[1]).unwrap();
        let data = Value::read(&mut &raw[1..]).unwrap();
        let mut object = vec![];
        M(vec![
            (t("fmt"), t("none")),
            (t("attStmt"), M(vec![])),
            (t("authData"), data.at(2).unwrap().clone()),
        ])
        .encode(&mut object);
        Reply {
            client: r.client.as_bytes().to_vec(),
            id: vec![id],
            data: object,
            signature: vec![],
            user: vec![],
            remote: false,
        }
    };
    let text = r.native_response(reply(1)).unwrap();
    let result: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(result["attachment"], "platform");
    assert_eq!(result["rk"], true);
    assert_eq!(result["alg"], -7);
    assert_eq!(r.native_response(reply(2)), Err("InvalidStateError"));
    assert_eq!(
        r.native_response(Reply {
            id: vec![3],
            ..reply(1)
        }),
        Err(DENIED)
    );
    assert_eq!(
        r.native_response(Reply {
            remote: true,
            ..reply(1)
        }),
        Err(DENIED)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn webauthn_passkey_discouraged_registration_warns_before_consent() {
    use lean_sys::passkey::Access;
    let mut o = options();
    o["rk"] = json!("discouraged");
    o["username"] = json!("ali\nce");
    o["display"] = json!("A\u{202e}lice");
    for attachment in ["platform", ""] {
        o["attachment"] = json!(attachment);
        let r = Request::parse(ORIGIN, true, &o.to_string()).unwrap();
        let offer = r.offer(Access::Ask).unwrap();
        assert_ne!(offer, passkey::Offer::Usb);
        let text = r.prompt(offer != passkey::Offer::Usb);
        assert!(text.contains("“alice” (Alice)"));
        assert!(
            text.contains("permanently replace") && text.contains("even if registration fails")
        );
    }
    o["attachment"] = json!("cross-platform");
    let usb = Request::parse(ORIGIN, true, &o.to_string()).unwrap();
    assert!(!usb.prompt(false).contains("Account"));
}

#[cfg(target_os = "macos")]
#[test]
fn webauthn_passkey_client_extensions_preserve_bytes_and_reject_ambiguous_context() {
    use lean_sys::passkey::Reply;
    let r = Request::parse(ORIGIN, false, &options().to_string()).unwrap();
    let reply = |extra: &str| Reply {
        client: format!("{{ {extra}, {} \n", &r.client[1..]).into_bytes(),
        id: vec![2],
        data: [sha(b"example.com"), vec![5, 0, 0, 0, 1]].concat(),
        signature: vec![7],
        user: vec![1],
        remote: false,
    };
    for extra in [
        r#""topOrigin":null"#,
        r#""topOrigin":"https://login.example.com:8443""#,
        r#""payment":{}"#,
        r#""tokenBinding":{}"#,
        r#""androidPackageName":"example""#,
        r#""origin":"https://login.example.com:8443""#,
        r#""crossOrigin":false"#,
        r#""challenge":"AAEC_f7_""#,
        r#""type":"webauthn.get""#,
        r#""future":1,"f\u0075ture":2"#,
    ] {
        assert_eq!(r.native_response(reply(extra)), Err(DENIED));
    }
    for invalid in [
        r.client.replace("webauthn.get", "webauthn.create"),
        r.client.replace(r#","crossOrigin":false"#, ""),
        r.client.replace("false", "0"),
        format!("{} {{}}", r.client),
    ] {
        let mut bad = reply(r#""future":1"#);
        bad.client = invalid.into_bytes();
        assert_eq!(r.native_response(bad), Err(DENIED));
    }
    let valid = reply(r#""future":{"items":[null,1,true]},"note":"ok""#);
    let signed = URL64.encode(&valid.client);
    let output: serde_json::Value =
        serde_json::from_str(&r.native_response(valid).unwrap()).unwrap();
    assert_eq!(output["client"], signed);
}
