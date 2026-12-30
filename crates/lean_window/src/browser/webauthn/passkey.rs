//! Policy and validation for the macOS browser provider.
use super::{
    binary,
    cbor::{
        b, t,
        Value::{self, *},
    },
    ctap, Request, Result, DENIED,
};
use lean_sys::passkey::{Access, Ceremony, Progress, Reply};
use lean_sys::security_key::{Prompt, Sheet};
use serde::de::{Deserializer, Error, IgnoredAny, MapAccess, Visitor};
use serde_json::json;
use std::collections::BTreeSet;
use winit::window::Window;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Offer {
    Usb,
    Platform,
    Choice,
}

impl Offer {
    pub(super) fn prompt(self) -> Prompt<'static> {
        match self {
            Self::Usb => Prompt::Allow,
            Self::Platform => Prompt::Platform,
            Self::Choice => Prompt::Choose,
        }
    }

    pub(super) fn select_native(self, answer: &str) -> Result<bool> {
        match (self, answer) {
            (Self::Usb, "") | (Self::Choice, "usb") => Ok(false),
            (Self::Platform | Self::Choice, "") => Ok(true),
            _ => Err(DENIED),
        }
    }
}

// CollectedClientData is extensible. Check each decoded member name before
// consuming its value so an escaped duplicate cannot overwrite a checked field.
struct ClientData<'a>(&'a Request);

impl<'de> Visitor<'de> for ClientData<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("same-origin WebAuthn client data")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        let r = self.0;
        let kind = if r.create {
            "webauthn.create"
        } else {
            "webauthn.get"
        };
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(M::Error::custom("duplicate client data field"));
            }
            let valid = match key.as_str() {
                "type" => map.next_value::<String>()? == kind,
                "origin" => map.next_value::<String>()? == r.origin,
                "challenge" => map.next_value::<String>()? == r.options.challenge,
                "crossOrigin" => !map.next_value::<bool>()?,
                // Neither embedded, payment, token-bound nor native-app context
                // is requested by this browser provider.
                "topOrigin" | "payment" | "tokenBinding" | "androidPackageName" => false,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                    true
                }
            };
            if !valid {
                return Err(M::Error::custom("unexpected client data"));
            }
        }
        for field in ["type", "origin", "challenge", "crossOrigin"] {
            if !seen.contains(field) {
                return Err(M::Error::missing_field(field));
            }
        }
        Ok(())
    }
}

impl Request {
    pub(super) fn offer(&self, access: Access) -> Result<Offer> {
        let o = &self.options;
        // The platform provider has no COSE algorithm selector and creates ES256 passkeys.
        let eligible = access != Access::None && (!self.create || o.algorithms.contains(&-7));
        match o.attachment.as_str() {
            "platform" if eligible => Ok(Offer::Platform),
            "platform" => Err(DENIED),
            "" if eligible => Ok(Offer::Choice),
            _ => Ok(Offer::Usb),
        }
    }

    pub(super) fn hybrid(&self) -> bool {
        self.options.attachment.is_empty() && self.options.hybrid.unwrap_or(true)
    }

    pub(super) fn native_response(&self, result: Reply) -> Result<String> {
        // Validate without reserializing the signed bytes.
        let mut decoder = serde_json::Deserializer::from_slice(&result.client);
        decoder
            .deserialize_map(ClientData(self))
            .map_err(|_| DENIED)?;
        decoder.end().map_err(|_| DENIED)?;
        if result.remote && !self.hybrid() || self.options.attachment == "cross-platform" {
            return Err(DENIED);
        }
        let fields = if self.create {
            let mut input = result.data.as_slice();
            let object = Value::read(&mut input)?;
            if !input.is_empty() {
                return Err(DENIED);
            }
            vec![(I(2), object.get(t("authData")).ok_or(DENIED)?.clone())]
        } else {
            let mut fields = vec![
                (
                    I(1),
                    M(vec![(t("type"), t("public-key")), (t("id"), b(&result.id))]),
                ),
                (I(2), B(result.data)),
                (I(3), B(result.signature)),
            ];
            if !result.user.is_empty() {
                fields.push((I(4), M(vec![(t("id"), B(result.user))])));
            }
            fields
        };
        let mut output = ctap::checked_response(
            self,
            M(fields),
            true,
            self.options.uv == "required",
            &self.ids,
            &result.client,
        )?;
        if self.create {
            use super::{Engine, URL64};
            if output["id"] != URL64.encode(&result.id) {
                return Err(DENIED);
            }
            output["transports"] = json!(["internal", "hybrid"]);
        }
        output["attachment"] = json!(if result.remote {
            "cross-platform"
        } else {
            "platform"
        });
        Ok(output.to_string())
    }
}

/// Once selected, all errors (including cancellation) are terminal.
#[derive(Default)]
pub(super) struct Native(Option<Ceremony>);

impl Native {
    pub(super) fn step(&mut self, r: &Request, window: &Window) -> Result<Option<String>> {
        let Some(job) = &mut self.0 else {
            if Sheet::ready(window).ok_or(DENIED)? {
                self.0 = Some(Ceremony::new(window).ok_or(DENIED)?);
            }
            return Ok(None);
        };
        match job.poll() {
            Progress::Failed => Err(DENIED),
            Progress::Pending => Ok(None),
            Progress::Done(reply) => r.native_response(reply).map(Some),
            Progress::Ready => {
                if Sheet::ready(window).ok_or(DENIED)? {
                    let o = &r.options;
                    job.start(
                        &r.origin,
                        &o.rp,
                        &binary(&o.challenge, 4096)?,
                        &o.username,
                        &o.display,
                        &r.user,
                        &r.ids,
                        &o.uv,
                        r.hybrid(),
                    );
                }
                Ok(None)
            }
        }
    }
}
