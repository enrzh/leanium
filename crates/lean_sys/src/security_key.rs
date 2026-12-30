//! FIDO USB HID reports and the browser's native security key sheet.
//! No HID path, input field or PIN is exposed to a page.

use crate::mac_app::{string, text_of};
use block2::RcBlock;
use hidapi::{BusType, HidApi, HidDevice};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, MainThreadMarker};
use objc2_core_foundation::CGSize;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::rc::Rc;
use zeroize::Zeroizing;

const BROADCAST: [u8; 4] = [255; 4];
const INIT: u8 = 0x86;
const CBOR: u8 = 0x90;
const CANCEL: u8 = 0x91;
const KEEPALIVE: u8 = 0xbb;
const MAX: usize = 57 + 128 * 59;

/// One allocated CTAPHID channel. Use from a dedicated worker.
pub struct Usb {
    device: HidDevice,
    channel: [u8; 4],
}

// HIDAPI requires a leading report ID, zero on the FIDO interface.
fn packets(
    channel: [u8; 4],
    command: u8,
    payload: &[u8],
    mut send: impl FnMut(&[u8; 65]) -> bool,
) -> bool {
    if payload.len() > MAX {
        return false;
    }
    let mut packet = [0; 65];
    packet[1..5].copy_from_slice(&channel);
    packet[5] = command;
    packet[6..8].copy_from_slice(&(payload.len() as u16).to_be_bytes());
    let first = payload.len().min(57);
    packet[8..8 + first].copy_from_slice(&payload[..first]);
    if !send(&packet) {
        return false;
    }
    for (n, part) in payload[first..].chunks(59).enumerate() {
        packet[5] = n as u8;
        packet[6..].fill(0);
        packet[6..6 + part.len()].copy_from_slice(part);
        if !send(&packet) {
            return false;
        }
    }
    true
}

fn fido(bus: BusType, page: u16, usage: u16) -> bool {
    matches!(bus, BusType::Usb) && page == 0xf1d0 && usage == 1
}

impl Usb {
    /// Allocate up to eight FIDO USB channels for concurrent touch selection.
    pub fn open(nonce: [u8; 8], live: &dyn Fn() -> bool) -> Option<Vec<Self>> {
        let mut keys = Vec::new();
        let api = HidApi::new().ok()?;
        for entry in api
            .device_list()
            .filter(|d| fido(d.bus_type(), d.usage_page(), d.usage()))
            .take(8)
        {
            if !live() {
                return None;
            }
            let Ok(device) = entry.open_device(&api) else {
                continue;
            };
            let mut key = Self {
                device,
                channel: BROADCAST,
            };
            let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
            let Some(answer) = key.exchange(INIT, &nonce, &|| {
                live() && std::time::Instant::now() < until
            }) else {
                continue;
            };
            if answer.len() != 17 || answer[..8] != nonce || answer[16] & 4 == 0 {
                continue;
            }
            key.channel.copy_from_slice(&answer[8..12]);
            if key.channel != BROADCAST && key.channel != [0; 4] {
                keys.push(key);
            }
        }
        (!keys.is_empty()).then_some(keys)
    }

    /// One CTAP2 command, including its command byte. Returns the CTAP status and response.
    pub fn call(&self, data: &[u8], live: &dyn Fn() -> bool) -> Option<Vec<u8>> {
        self.exchange(CBOR, data, live)
    }

    fn send(&self, command: u8, data: &[u8]) -> bool {
        packets(self.channel, command, data, |p| {
            self.device.write(p).is_ok_and(|n| n == 64 || n == 65)
        })
    }

    fn exchange(&self, command: u8, data: &[u8], live: &dyn Fn() -> bool) -> Option<Vec<u8>> {
        if !live() || !self.send(command, data) {
            return None;
        }
        let mut out = Vec::new();
        let mut remaining = 0;
        let mut seq = 0;
        while live() {
            let mut p = [0u8; 64];
            match self.device.read_timeout(&mut p, 50).ok()? {
                0 => continue,
                64 if p[..4] != self.channel => continue,
                64 => (),
                _ => return None,
            }
            let start = if remaining == 0 {
                if p[4] == KEEPALIVE {
                    continue;
                }
                if p[4] != command {
                    return None;
                }
                remaining = usize::from(u16::from_be_bytes([p[5], p[6]]));
                if remaining > MAX || remaining == 0 {
                    return None;
                }
                7
            } else {
                if p[4] != seq {
                    return None;
                }
                seq += 1;
                5
            };
            let count = remaining.min(64 - start);
            out.extend_from_slice(&p[start..start + count]);
            remaining -= count;
            if remaining == 0 {
                return Some(out);
            }
        }
        if command == CBOR {
            self.send(CANCEL, &[]);
        }
        None
    }
}

/// A sheet attached to the real browser window, owned on the main thread.
pub struct Sheet {
    alert: Retained<AnyObject>,
    field: Option<Retained<AnyObject>>,
    picker: Option<Retained<AnyObject>>,
    answer: Rc<Cell<Option<isize>>>,
}

/// The stage visible to the user.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Prompt<'a> {
    /// Choose a single account on this key.
    Account(&'a [String]),
    /// Ask before any device access.
    Allow,
    /// Explicitly choose a provider before either is contacted.
    Choose,
    /// Only platform credentials are acceptable.
    Platform,
    /// Enter the existing security key PIN.
    Pin,
    /// Wait for user presence, with a Cancel button.
    Touch,
}

impl Sheet {
    /// Wait for the previous sheet to finish its AppKit dismissal animation.
    /// A window that lost focus cannot present a new prompt.
    pub fn ready(window: &impl HasWindowHandle) -> Option<bool> {
        MainThreadMarker::new()?;
        let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        autoreleasepool(|_| {
            // SAFETY: the live view is borrowed only while its window handle is held.
            unsafe {
                let view = Retained::retain(handle.ns_view.as_ptr().cast::<AnyObject>())?;
                let parent: Option<Retained<AnyObject>> = msg_send![&*view, window];
                let parent = parent?;
                let current: *mut AnyObject = msg_send![&*parent, attachedSheet];
                if !current.is_null() {
                    return Some(false);
                }
                let key: Bool = msg_send![&*parent, isKeyWindow];
                key.as_bool().then_some(true)
            }
        })
    }

    /// Show a nonblocking sheet. The origin and RP ID come from the browser.
    pub fn show(window: &impl HasWindowHandle, site: &str, prompt: Prompt<'_>) -> Option<Self> {
        MainThreadMarker::new()?;
        let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        autoreleasepool(|_| {
            // SAFETY: the live AppKit handle supplies an NSView on the main thread. NSAlert
            // copies the completion block. All objects we access later are retained here.
            unsafe {
                let view = Retained::retain(handle.ns_view.as_ptr().cast::<AnyObject>())?;
                let parent: Option<Retained<AnyObject>> = msg_send![&*view, window];
                let parent = parent?;
                let current: *mut AnyObject = msg_send![&*parent, attachedSheet];
                if !current.is_null() {
                    return None;
                }
                let alert: Retained<AnyObject> = msg_send![AnyClass::get(c"NSAlert")?, new];
                let title = match prompt {
                    Prompt::Account(_) => "Choose an account",
                    Prompt::Choose => "Choose how to continue",
                    Prompt::Platform => "Use a passkey on this Mac?",
                    Prompt::Allow => "Use a USB security key?",
                    Prompt::Pin => "Enter your security key PIN",
                    Prompt::Touch => "Insert and touch your USB security key",
                };
                let () = msg_send![&*alert, setMessageText:&*string(title)];
                let () = msg_send![&*alert, setInformativeText:&*string(site)];
                if prompt != Prompt::Touch {
                    let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle:&*string(if prompt == Prompt::Choose { "Passkey" } else { "Continue" })];
                }
                let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle:&*string("Cancel")];
                let choose = prompt == Prompt::Choose;
                if choose {
                    let _: *mut AnyObject =
                        msg_send![&*alert, addButtonWithTitle:&*string("USB Security Key")];
                }
                let field = if prompt == Prompt::Pin {
                    let field: Retained<AnyObject> =
                        msg_send![AnyClass::get(c"NSSecureTextField")?, new];
                    let () = msg_send![&*field, setFrameSize:CGSize::new(280.,26.)];
                    let () = msg_send![&*alert, setAccessoryView:&*field];
                    let sheet: Retained<AnyObject> = msg_send![&*alert, window];
                    let () = msg_send![&*sheet, setInitialFirstResponder:&*field];
                    Some(field)
                } else {
                    None
                };
                let picker = if let Prompt::Account(names) = prompt {
                    let menu: Retained<AnyObject> =
                        msg_send![AnyClass::get(c"NSPopUpButton")?, new];
                    let () = msg_send![&*menu, setFrameSize:CGSize::new(340.,28.)];
                    for name in names {
                        let () = msg_send![&*menu, addItemWithTitle:&*string(name)];
                    }
                    let () = msg_send![&*alert, setAccessoryView:&*menu];
                    Some(menu)
                } else {
                    None
                };
                let touch = prompt == Prompt::Touch;
                let answer = Rc::new(Cell::new(None));
                let result = answer.clone();
                let block = RcBlock::new(move |code: isize| {
                    result.set(Some(if touch {
                        0
                    } else if choose && code == 1002 {
                        -2
                    } else {
                        code
                    }));
                });
                let () = msg_send![&*alert, beginSheetModalForWindow:&*parent, completionHandler:&*block];
                Some(Self {
                    alert,
                    field,
                    picker,
                    answer,
                })
            }
        })
    }

    /// Pending, cancelled, or confirmed (empty for consent, "usb" for the USB alternative, decimal account index).
    pub fn poll(&self) -> Option<Option<Zeroizing<String>>> {
        autoreleasepool(|_| {
            // SAFETY: main-thread AppKit objects retained by this sheet. Never read a
            // cancelled field. Switching to another app or window cancels the ceremony.
            unsafe {
                if let Some(code) = self.answer.get() {
                    if code == -2 {
                        return Some(Some(Zeroizing::new("usb".into())));
                    }
                    if code != 1000 {
                        return Some(None);
                    }
                    if let Some(menu) = &self.picker {
                        let at: isize = msg_send![&**menu, indexOfSelectedItem];
                        return Some(Some(Zeroizing::new(at.to_string())));
                    }
                    let Some(field) = &self.field else {
                        return Some(Some(Zeroizing::new(String::new())));
                    };
                    let value: Retained<AnyObject> = msg_send![&**field, stringValue];
                    let length: usize = msg_send![&*value, lengthOfBytesUsingEncoding:4usize];
                    let pin = text_of(&value)
                        .map(Zeroizing::new)
                        .filter(|s| s.len() == length);
                    let () = msg_send![&**field,setStringValue:&*string("")];
                    return Some(pin);
                }
                let sheet: Retained<AnyObject> = msg_send![&*self.alert, window];
                let key: Bool = msg_send![&*sheet, isKeyWindow];
                if key.as_bool() {
                    return None;
                }
                // AppKit briefly makes the parent key while animating the sheet.
                let parent: Option<Retained<AnyObject>> = msg_send![&*sheet, sheetParent];
                if let Some(parent) = parent {
                    let parent_key: Bool = msg_send![&*parent, isKeyWindow];
                    if parent_key.as_bool() {
                        return None;
                    }
                }
                Some(None)
            }
        })
    }
}

impl Drop for Sheet {
    fn drop(&mut self) {
        if self.answer.get().is_some() {
            return;
        }
        // SAFETY: the sheet belongs to this alert. It may already have been detached.
        unsafe {
            let sheet: Retained<AnyObject> = msg_send![&*self.alert, window];
            let parent: Option<Retained<AnyObject>> = msg_send![&*sheet, sheetParent];
            if let Some(parent) = parent {
                let () = msg_send![&*parent,endSheet:&*sheet,returnCode:0isize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn webauthn_usb_only() {
        assert!(fido(BusType::Usb, 0xf1d0, 1));
        assert!(!fido(BusType::Bluetooth, 0xf1d0, 1));
        assert!(!fido(BusType::Usb, 1, 1));
    }
    #[test]
    fn webauthn_hid_frames() {
        let mut frames = Vec::new();
        assert!(packets([1, 2, 3, 4], CBOR, &[9; 117], |p| {
            frames.push(*p);
            true
        }));
        assert_eq!(&frames[0][..8], &[0, 1, 2, 3, 4, 0x90, 0, 117]);
        assert_eq!(&frames[2][5..8], &[1, 9, 0]);
        assert!(!packets(BROADCAST, CBOR, &[0; MAX + 1], |_| panic!()));
    }
}
