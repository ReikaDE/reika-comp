// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Who made a monitor, its model, and its serial number, from its EDID, as
//! libdisplay-info reads them.
//!
//! The library is called directly. Its Rust crate binds all of it, so it
//! refuses every new version until it is updated; these functions are the
//! same since the library's first version.

use std::{
    ffi::{CStr, c_char, c_void},
    ptr::NonNull,
};

use smithay::reexports::drm::control::{Device, connector};

#[repr(C)]
struct DiInfo {
    _opaque: [u8; 0],
}

#[link(name = "display-info")]
unsafe extern "C" {
    fn di_info_parse_edid(data: *const c_void, size: usize) -> *mut DiInfo;
    fn di_info_destroy(info: *mut DiInfo);
    fn di_info_get_make(info: *const DiInfo) -> *mut c_char;
    fn di_info_get_model(info: *const DiInfo) -> *mut c_char;
    fn di_info_get_serial(info: *const DiInfo) -> *mut c_char;
}

/// What a monitor says it is; `None` where it does not say.
#[derive(Debug, Default, PartialEq)]
pub struct Identity {
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
}

impl Identity {
    /// From the connector's EDID property; nothing without a readable one.
    pub fn of(drm: &impl Device, connector: connector::Handle) -> Identity {
        blob(drm, connector).map_or_else(Identity::default, |data| Identity::parse(&data))
    }

    fn parse(edid: &[u8]) -> Identity {
        // SAFETY: the pointer and the length are of one slice, which the
        // library does not keep.
        let info = unsafe { di_info_parse_edid(edid.as_ptr().cast(), edid.len()) };
        let Some(info) = NonNull::new(info) else {
            return Identity::default();
        };
        // SAFETY: `info` is valid until it is destroyed, once, here. Each
        // function returns null or a string that is the caller's.
        unsafe {
            let identity = Identity {
                make: take(di_info_get_make(info.as_ptr())),
                model: take(di_info_get_model(info.as_ptr())),
                serial: take(di_info_get_serial(info.as_ptr())),
            };
            di_info_destroy(info.as_ptr());
            identity
        }
    }
}

/// Copies a string and frees it.
///
/// # Safety
/// `text` is null, or a string from `malloc` that nothing else uses.
unsafe fn take(text: *mut c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: as the caller promises.
    unsafe {
        let copy = CStr::from_ptr(text).to_string_lossy().into_owned();
        libc::free(text.cast());
        Some(copy)
    }
}

fn blob(drm: &impl Device, connector: connector::Handle) -> Option<Vec<u8>> {
    let properties = drm.get_properties(connector).ok()?;
    let (info, value) = properties
        .into_iter()
        .filter_map(|(handle, value)| Some((drm.get_property(handle).ok()?, value)))
        .find(|(info, _)| info.name().to_str() == Ok("EDID"))?;
    let blob = info.value_type().convert_value(value).as_blob()?;
    drm.get_property_blob(blob).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Dell monitor's EDID 1.4, with these two texts.
    fn edid(model: &[u8], serial: &[u8]) -> Vec<u8> {
        let mut e = vec![0; 128];
        e[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        // "DEL", in five bits a letter.
        e[8..10].copy_from_slice(&[0x10, 0xac]);
        e[10..12].copy_from_slice(&[0x34, 0x12]);
        e[17..21].copy_from_slice(&[30, 1, 4, 0xa5]);
        // No standard timings.
        e[38..54].fill(1);
        for (at, tag, text) in [
            (54, 0xfc, model),
            (72, 0xff, serial),
            (90, 0x10, b""),
            (108, 0x10, b""),
        ] {
            e[at + 3] = tag;
            if !text.is_empty() {
                e[at + 5..at + 18].fill(b' ');
                e[at + 5..at + 5 + text.len()].copy_from_slice(text);
                e[at + 5 + text.len()] = b'\n';
            }
        }
        let sum = e.iter().fold(0u8, |sum, b| sum.wrapping_add(*b));
        e[127] = sum.wrapping_neg();
        e
    }

    #[test]
    fn a_monitor_says_who_made_it() {
        let identity = Identity::parse(&edid(b"REIKA TEST", b"ABC123"));
        assert_eq!(identity.make.as_deref(), Some("Dell Inc."));
        assert_eq!(identity.model.as_deref(), Some("REIKA TEST"));
        assert_eq!(identity.serial.as_deref(), Some("ABC123"));
    }

    #[test]
    fn what_is_no_edid_says_nothing() {
        for data in [&b""[..], b"not an EDID", &[0; 128]] {
            assert_eq!(Identity::parse(data), Identity::default());
        }
    }
}
