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
    fn choose(&mut self, _names: Vec<String>) -> Result<usize> {
        Err(DENIED)
    }
    fn pin(&mut self) -> Result<Zeroizing<String>>;
}

const NO_CREDENTIALS: &str = "CTAP_NO_CREDENTIALS";

fn wire(command: u8, fields: Vec<(Value, Value)>) -> Vec<u8> {
    let mut request = vec![command];
    if !fields.is_empty() {
        M(fields).encode(&mut request);
    }
    request
}

// CTAP 2.1 §6.9. Older PIN devices acknowledge presence with a PIN status
// for an empty pinAuth. Never use a real RP or a credential-creating probe.
pub(super) fn select(device: &mut dyn Device, multiple: bool) -> Result<Value> {
    let info = call(device, 4, vec![], 1024)?;
    let A(versions) = info.at(1)? else {
        return Err(DENIED);
    };
    let pin = info.get(I(4)).and_then(|v| v.get(t("clientPin")));
    if !multiple && pin != Some(&Bool(true)) {
        return Ok(info);
    }
    if versions
        .iter()
        .any(|v| matches!(v,T(s) if matches!(s.as_str(),"FIDO_2_1"|"FIDO_2_2")))
    {
        if device.exchange(&[11])? == [0] {
            return Ok(info);
        }
    } else if pin.is_some() {
        let probe = wire(
            2,
            vec![
                (I(1), t("selection.invalid")),
                (I(2), b(&[0; 32])),
                (I(6), b(&[])),
                (I(7), I(1)),
            ],
        );
        if matches!(device.exchange(&probe)?.as_slice(), [0x31 | 0x35]) {
            return Ok(info);
        }
    }
    Err(DENIED)
}

pub(super) fn call(
    device: &mut dyn Device,
    command: u8,
    fields: Vec<(Value, Value)>,
    max: usize,
) -> Result<Value> {
    let request = wire(command, fields);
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
        0x2e if command == 2 => return Err(NO_CREDENTIALS),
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

#[cfg(test)]
pub(super) fn run(r: &Request, device: &mut dyn Device) -> Result<String> {
    let info = select(device, false)?;
    run_selected(r, device, info)
}

pub(super) fn run_selected(r: &Request, device: &mut dyn Device, info: Value) -> Result<String> {
    let o = &r.options;
    if o.attachment == "platform" {
        return Err(DENIED);
    }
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
    let limit = |key, default| match info.get(I(key)) {
        Some(v) => usize::try_from(v.int()?)
            .ok()
            .filter(|n| *n > 0)
            .ok_or(DENIED),
        None => Ok(default),
    };
    let count = limit(7, 64)?;
    let length = limit(8, 1023)?;
    let ids: Vec<_> = r
        .ids
        .iter()
        .filter(|id| id.len() <= length)
        .cloned()
        .collect();
    if !r.create && !r.ids.is_empty() && ids.is_empty() {
        return Err(DENIED);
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
    let (reply, used) = listed(
        device,
        r.create,
        fields,
        &ids,
        count,
        max.min(7609),
        &o.rp,
        &hash,
    )?;
    if r.create {
        return response(r, reply, rk, uv || use_pin, used);
    }
    let n = reply.get(I(5)).map(Value::int).transpose()?.unwrap_or(1);
    if !(1..=16).contains(&n) {
        return Err(DENIED);
    }
    if n == 1 {
        return response(r, reply, false, uv || use_pin, used);
    }
    let mut names = Vec::new();
    let mut answers = Vec::new();
    let mut next = reply;
    for i in 1..=n {
        if i > 1 {
            next = call(device, 8, vec![], max)?;
        }
        let user = next.get(I(4));
        let name = ["name", "displayName"]
            .iter()
            .find_map(|field| match user?.get(t(field)) {
                Some(T(s)) if !s.is_empty() => Some(super::label(s)),
                _ => None,
            })
            .unwrap_or_else(|| "Account".into());
        names.push(format!("{i}. {name}"));
        answers.push(response(r, next.clone(), false, uv || use_pin, used)?);
    }
    let at = device.choose(names)?;
    answers.into_iter().nth(at).ok_or(DENIED)
}

fn with_ids(fields: &[(Value, Value)], key: i64, ids: &[Vec<u8>]) -> Vec<(Value, Value)> {
    let mut out = fields.to_vec();
    if !ids.is_empty() {
        out.insert((key - 1) as usize, (I(key), descriptors(ids)));
    }
    out
}

// Only NO_CREDENTIALS permits skipping a batch. For registration, probe
// every exclusion before the single irreversible makeCredential command.
fn listed<'a>(
    device: &mut dyn Device,
    create: bool,
    fields: Vec<(Value, Value)>,
    ids: &'a [Vec<u8>],
    count: usize,
    max: usize,
    rp: &str,
    hash: &[u8],
) -> Result<(Value, &'a [Vec<u8>])> {
    let key = if create { 5 } else { 3 };
    let cmd = if create { 1 } else { 2 };
    let size = |part: &[Vec<u8>]| wire(cmd, with_ids(&fields, key, part)).len();
    if ids.len() <= count && size(ids) <= max {
        return call(device, cmd, with_ids(&fields, key, ids), max)
            .map(|v| (v, ids))
            .map_err(|e| if e == NO_CREDENTIALS { DENIED } else { e });
    }
    let mut left = ids;
    while !left.is_empty() {
        let mut n = count.min(left.len());
        while n > 1 && size(&left[..n]) > max {
            n /= 2;
        }
        let (part, rest) = left.split_at(n);
        left = rest;
        // An ID too large even on its own cannot be sent. An exclusion
        // must still be checked, so only allow lists can skip that ID.
        if !create && n == 1 && size(part) > max {
            continue;
        }
        let batch = if create {
            let mut opts = vec![(t("up"), Bool(false))];
            if fields
                .iter()
                .any(|(k, v)| *k == I(7) && v.get(t("uv")) == Some(&Bool(true)))
            {
                opts.push((t("uv"), Bool(true)));
            }
            let mut probe = vec![
                (I(1), t(rp)),
                (I(2), b(hash)),
                (I(3), descriptors(part)),
                (I(5), M(opts)),
            ];
            for (k, v) in &fields {
                if let I(i @ 8..=9) = k {
                    probe.push((I(*i - 2), v.clone()));
                }
            }
            probe
        } else {
            with_ids(&fields, 3, part)
        };
        match call(device, 2, batch, max) {
            Err(NO_CREDENTIALS) => continue,
            Err(e) => return Err(e),
            Ok(_) if create => return Err("InvalidStateError"),
            Ok(v) => return Ok((v, part)),
        }
    }
    if !create {
        return Err(DENIED);
    }
    call(device, 1, fields, max).map(|v| (v, ids))
}

fn response(
    r: &Request,
    reply: Value,
    rk: bool,
    verified: bool,
    used: &[Vec<u8>],
) -> Result<String> {
    checked_response(r, reply, rk, verified, used, r.client.as_bytes()).map(|v| v.to_string())
}

// Share RP, flags, ID, COSE and privacy checks with AuthenticationServices.
pub(super) fn checked_response(
    r: &Request,
    reply: Value,
    rk: bool,
    verified: bool,
    used: &[Vec<u8>],
    client: &[u8],
) -> Result<serde_json::Value> {
    let o = &r.options;
    let mut auth = reply.at(2)?.bytes()?.to_owned();
    if auth.len() < 37
        || auth[..32] != sha(o.rp.as_bytes())
        || auth[32] & 1 == 0
        || verified && auth[32] & 4 == 0
        || (auth[32] & 64 != 0) != r.create
        || auth[32] & 0x18 == 0x10
    {
        return Err(DENIED);
    }
    let client = URL64.encode(client);
    if r.create {
        // Always convey "none": neither an identifying certificate nor the AAGUID leaves the browser.
        if auth.len() < 55 {
            return Err(DENIED);
        }
        auth[37..53].fill(0);
        let len = usize::from(u16::from_be_bytes([auth[53], auth[54]]));
        if !(1..=1023).contains(&len) {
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
        Ok(
            json!({"client":client,"auth":URL64.encode(&auth),"id":URL64.encode(id),"object":URL64.encode(object),
            "alg":alg,"spki":URL64.encode(public),"rk":o.props.then_some(rk)}),
        )
    } else {
        check_extensions(auth[32], &auth[37..])?;
        let id = match reply.get(I(1)) {
            Some(desc) if desc.get(t("type")) == Some(&t("public-key")) => {
                desc.get(t("id")).ok_or(DENIED)?.bytes()?
            }
            None if used.len() == 1 => used[0].as_slice(),
            _ => return Err(DENIED),
        };
        if !(1..=1023).contains(&id.len()) || !used.is_empty() && !used.iter().any(|v| v == id) {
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
        Ok(
            json!({"client":client,"auth":URL64.encode(&auth),"id":URL64.encode(id),"signature":URL64.encode(signature),
            "user":user.map(|u|URL64.encode(u))}),
        )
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
