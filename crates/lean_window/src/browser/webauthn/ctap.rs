//! CTAP 2.0 authenticatorMakeCredential and authenticatorGetAssertion.
use super::{
    cbor::{
        b, t,
        Value::{self, *},
    },
    pin, sha, Request, Result, DENIED, UNSUPPORTED, URL64,
};
use base64::Engine;
use serde_json::json;
use zeroize::Zeroizing;

pub(super) trait Device {
    fn exchange(&mut self, command: &[u8]) -> Result<Vec<u8>>;
    fn pin(&mut self) -> Result<Zeroizing<String>>;
}

pub(super) fn call(
    device: &mut dyn Device,
    command: u8,
    fields: Vec<(Value, Value)>,
    max: usize,
) -> Result<Value> {
    let mut request = vec![command];
    if !fields.is_empty() {
        M(fields).encode(&mut request);
    }
    if request.len() > max.min(7609) {
        return Err(DENIED);
    }
    let reply = device.exchange(&request)?;
    let Some((&status, mut data)) = reply.split_first() else {
        return Err(DENIED);
    };
    match status {
        0 => (),
        0x19 if command == 1 => return Err("InvalidStateError"),
        0x26 => return Err(UNSUPPORTED),
        _ => return Err(DENIED),
    }
    let v = Value::read(&mut data)?;
    if !data.is_empty() || !matches!(v, M(_)) {
        return Err(DENIED);
    }
    Ok(v)
}

fn descriptors(ids: &[Vec<u8>]) -> Value {
    A(ids
        .iter()
        .map(|id| M(vec![(t("id"), b(id)), (t("type"), t("public-key"))]))
        .collect())
}

pub(super) fn run(r: &Request, device: &mut dyn Device) -> Result<String> {
    let o = &r.options;
    let info = call(device, 4, vec![], 1024)?;
    let A(versions) = info.at(1)? else {
        return Err(DENIED);
    };
    if !versions
        .iter()
        .any(|v| matches!(v,T(s) if s.starts_with("FIDO_2_")))
    {
        return Err(UNSUPPORTED);
    }
    // options is optional on CTAP 2.0 devices. The defaults are non-resident and UP only.
    let defaults = M(vec![]);
    let opts = info.get(I(4)).unwrap_or(&defaults);
    if !matches!(opts, M(_)) {
        return Err(DENIED);
    }
    let yes = |name| opts.get(t(name)) == Some(&Bool(true));
    let rk = r.create && o.rk != "discouraged" && yes("rk");
    if r.create && o.rk == "required" && !rk {
        return Err("ConstraintError");
    }
    let max = match info.get(I(5)) {
        Some(x) => usize::try_from(x.int()?).map_err(|_| DENIED)?,
        None => 1024,
    };
    // Never truncate an exclusion or turn an allow list into discovery.
    if let Some(n) = info.get(I(7)) {
        if r.ids.len() as i64 > n.int()? {
            return Err(DENIED);
        }
    }
    let hash = sha(r.client.as_bytes());
    let verify =
        o.uv != "discouraged" || yes("alwaysUv") || r.create && (rk || !yes("makeCredUvNotRqd"));
    let uv = verify && yes("uv");
    let use_pin = verify && !uv && yes("clientPin");
    if (o.uv == "required" || yes("alwaysUv")) && !(uv || use_pin) {
        return Err(DENIED);
    }
    let mut options = vec![];
    if rk {
        options.push((t("rk"), Bool(true)));
    }
    if uv {
        options.push((t("uv"), Bool(true)));
    }
    let mut fields = if r.create {
        let rp = M(vec![(t("id"), t(&o.rp)), (t("name"), t(&o.name))]);
        let user = M(vec![
            (t("id"), b(&r.user)),
            (t("name"), t(&o.username)),
            (t("displayName"), t(&o.display)),
        ]);
        let algs = A(o
            .algorithms
            .iter()
            .map(|alg| M(vec![(t("alg"), I(*alg)), (t("type"), t("public-key"))]))
            .collect());
        vec![(I(1), b(&hash)), (I(2), rp), (I(3), user), (I(4), algs)]
    } else {
        vec![(I(1), t(&o.rp)), (I(2), b(&hash))]
    };
    let k = if r.create { 5 } else { 3 };
    if !r.ids.is_empty() {
        fields.push((I(k), descriptors(&r.ids)));
    }
    if !options.is_empty() {
        fields.push((I(k + 2), M(options)));
    }
    if use_pin {
        let A(protocols) = info.at(6)? else {
            return Err(DENIED);
        };
        if !protocols.contains(&I(1)) {
            return Err(UNSUPPORTED);
        }
        fields.push((I(k + 3), B(pin::auth(device, &hash)?)));
        fields.push((I(k + 4), I(1)));
    }
    let reply = call(device, if r.create { 1 } else { 2 }, fields, max)?;
    let mut auth = reply.at(2)?.bytes()?.to_owned();
    if auth.len() < 37
        || auth[..32] != sha(o.rp.as_bytes())
        || auth[32] & 1 == 0
        || (uv || use_pin) && auth[32] & 4 == 0
        || (auth[32] & 64 != 0) != r.create
        || auth[32] & 0x18 == 0x10
    {
        return Err(DENIED);
    }
    let client = URL64.encode(&r.client);
    if r.create {
        // Always convey "none": neither an identifying certificate nor the AAGUID leaves the browser.
        if auth.len() < 55 {
            return Err(DENIED);
        }
        auth[37..53].fill(0);
        let len = usize::from(u16::from_be_bytes([auth[53], auth[54]]));
        if !(1..=1024).contains(&len) {
            return Err(DENIED);
        }
        let id = auth.get(55..55 + len).ok_or(DENIED)?;
        if r.ids.iter().any(|v| v == id) {
            return Err("InvalidStateError");
        }
        let mut tail = &auth[55 + len..];
        let key = Value::read(&mut tail)?;
        check_extensions(auth[32], tail)?;
        let alg = key.at(3)?.int()?;
        if !o.algorithms.contains(&alg) {
            return Err(DENIED);
        }
        let public = spki(&key, alg)?;
        let mut object = Vec::new();
        M(vec![
            (t("fmt"), t("none")),
            (t("attStmt"), M(vec![])),
            (t("authData"), b(&auth)),
        ])
        .encode(&mut object);
        Ok(json!({"client":client,"auth":URL64.encode(&auth),"id":URL64.encode(id),"object":URL64.encode(object),
            "alg":alg,"spki":URL64.encode(public),"rk":o.props.then_some(rk)}).to_string())
    } else {
        check_extensions(auth[32], &auth[37..])?;
        // Never silently choose between different accounts.
        if reply.get(I(5)).is_some_and(|v| v != &I(1)) {
            return Err(DENIED);
        }
        let id = match reply.get(I(1)) {
            Some(desc) if desc.get(t("type")) == Some(&t("public-key")) => {
                desc.get(t("id")).ok_or(DENIED)?.bytes()?
            }
            None if r.ids.len() == 1 => r.ids[0].as_slice(),
            _ => return Err(DENIED),
        };
        if !(1..=1024).contains(&id.len()) || !r.ids.is_empty() && !r.ids.iter().any(|v| v == id) {
            return Err(DENIED);
        }
        let user = reply
            .get(I(4))
            .and_then(|u| u.get(t("id")))
            .map(Value::bytes)
            .transpose()?;
        if user.is_some_and(|v| !(1..=64).contains(&v.len())) || user.is_none() && r.ids.is_empty()
        {
            return Err(DENIED);
        }
        let signature = reply.at(3)?.bytes()?;
        if signature.is_empty() {
            return Err(DENIED);
        }
        Ok(json!({"client":client,"auth":URL64.encode(&auth),"id":URL64.encode(id),"signature":URL64.encode(signature),
            "user":user.map(|u|URL64.encode(u))}).to_string())
    }
}

fn check_extensions(flags: u8, mut tail: &[u8]) -> Result<()> {
    if flags & 128 != 0 && !matches!(Value::read(&mut tail)?, M(_)) {
        return Err(DENIED);
    }
    if !tail.is_empty() {
        return Err(DENIED);
    }
    Ok(())
}

// SubjectPublicKeyInfo for the credential algorithms supported by getPublicKey().
fn der(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match value.len() {
        n @ 0..=127 => out.push(n as u8),
        n @ 128..=255 => out.extend([129, n as u8]),
        n => {
            out.push(130);
            out.extend((n as u16).to_be_bytes());
        }
    }
    out.extend(value);
    out
}
fn spki(key: &Value, alg: i64) -> Result<Vec<u8>> {
    let mut bits = vec![0];
    let oid: &[u8] = match (alg, key.at(1)?.int()?) {
        (-7, 2) if key.at(-1)? == &I(1) => {
            bits.push(4);
            for k in [-2, -3] {
                let v = key.at(k)?.bytes()?;
                if v.len() != 32 {
                    return Err(DENIED);
                }
                bits.extend(v);
            }
            &[
                0x30, 19, 6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206, 61, 3, 1, 7,
            ]
        }
        (-8, 1) if key.at(-1)? == &I(6) => {
            let v = key.at(-2)?.bytes()?;
            if v.len() != 32 {
                return Err(DENIED);
            }
            bits.extend(v);
            &[0x30, 5, 6, 3, 43, 101, 112]
        }
        (-257, 3) => {
            let mut pair = vec![];
            for k in [-1, -2] {
                let v = key.at(k)?.bytes()?;
                if v.is_empty() || v.len() > 512 || v[0] == 0 {
                    return Err(DENIED);
                }
                let mut n = vec![0; usize::from(v[0] >= 128)];
                n.extend(v);
                pair.extend(der(2, &n));
            }
            bits.extend(der(0x30, &pair));
            &[0x30, 13, 6, 9, 42, 134, 72, 134, 247, 13, 1, 1, 1, 5, 0]
        }
        _ => return Err(DENIED),
    };
    Ok(der(0x30, &[oid, &der(3, &bits)].concat()))
}
