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
