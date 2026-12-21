//! Select nodes using host udev metadata, before cloning them into an instance.
use crate::config::Result;
use serde::Deserialize;
use std::{collections::BTreeMap, ffi::OsStr, fs, path::Path};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Subsystem {
    Input,
    Hidraw,
    Usb,
}

impl Subsystem {
    fn path(self) -> &'static str {
        match self {
            Self::Input => "/dev/input",
            Self::Hidraw => "/dev/hidraw*",
            Self::Usb => "/dev/bus/usb",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Access {
    Read,
    ReadWrite,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    subsystem: Subsystem,
    vendor: Option<String>,
    product: Option<String>,
    interface: Option<String>,
    properties: BTreeMap<String, String>,
    access: Access,
}

#[derive(Debug)]
pub(crate) struct Rules(Vec<Rule>);

impl Rules {
    pub(crate) fn parse(json: &str) -> Result<Self> {
        let rules: Vec<Rule> = serde_json::from_str(json)?;
        for rule in &rules {
            for (id, length) in [(&rule.vendor, 4), (&rule.product, 4), (&rule.interface, 2)] {
                if let Some(id) = id
                    && (id.len() != length || !id.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    return Err("invalid device rule USB identifier".into());
                }
            }
            if rule.subsystem == Subsystem::Usb && rule.interface.is_some() {
                return Err("a USB device node grants all interfaces".into());
            }
            if rule.subsystem != Subsystem::Input
                && rule.properties.is_empty()
                && (rule.vendor.is_none() || rule.product.is_none())
            {
                return Err("device rule needs USB vendor and product or udev properties".into());
            }
            if rule
                .properties
                .keys()
                .any(|key| key.is_empty() || key.contains('\0'))
            {
                return Err("invalid udev property name".into());
            }
        }
        Ok(Self(rules))
    }

    pub(crate) fn selects(&self, path: &str) -> bool {
        self.0.iter().any(|rule| rule.subsystem.path() == path)
    }

    pub(crate) fn access(&self, source: &Path, rdev: u64) -> Option<Access> {
        let device = udev::Device::from_devnum(udev::DeviceType::Character, rdev).ok()?;
        if !device.is_initialized() || device.devnode()? != source {
            return None;
        }
        let subsystem = match device.subsystem()?.to_str()? {
            "input" => {
                let name = device.sysname().to_str()?;
                if !name.starts_with("event") && !name.starts_with("js") {
                    return None;
                }
                let caps = device.syspath().join("device/capabilities");
                if !controller(
                    |key| device.property_value(key),
                    &fs::read_to_string(caps.join("key")).ok()?,
                    &fs::read_to_string(caps.join("rel")).ok()?,
                ) {
                    return None;
                }
                Subsystem::Input
            }
            "hidraw" => Subsystem::Hidraw,
            "usb" if device.devtype()? == "usb_device" => Subsystem::Usb,
            _ => return None,
        };
        // Use the nearest USB ancestors, not a hub's ID or a guessed interface.
        let parent = device
            .parent_with_subsystem_devtype("usb", "usb_device")
            .ok()?;
        let usb = if subsystem == Subsystem::Usb {
            Some(&device)
        } else {
            parent.as_ref()
        };
        let interface = device
            .parent_with_subsystem_devtype("usb", "usb_interface")
            .ok()?;
        self.select(
            subsystem,
            |key| device.property_value(key),
            usb.and_then(|d| d.attribute_value("idVendor")),
            usb.and_then(|d| d.attribute_value("idProduct")),
            interface
                .as_ref()
                .and_then(|d| d.attribute_value("bInterfaceNumber")),
        )
    }

    fn select<'a>(
        &self,
        subsystem: Subsystem,
        property: impl Fn(&str) -> Option<&'a OsStr>,
        vendor: Option<&OsStr>,
        product: Option<&OsStr>,
        interface: Option<&OsStr>,
    ) -> Option<Access> {
        let matches = |expected: &Option<String>, actual: Option<&OsStr>| {
            expected
                .as_ref()
                .is_none_or(|id| actual.is_some_and(|s| s.eq_ignore_ascii_case(id)))
        };
        self.0
            .iter()
            .filter(|rule| {
                rule.subsystem == subsystem
                    && matches(&rule.vendor, vendor)
                    && matches(&rule.product, product)
                    && matches(&rule.interface, interface)
                    && rule
                        .properties
                        .iter()
                        .all(|(k, v)| property(k) == Some(OsStr::new(v)))
            })
            .map(|rule| rule.access)
            .max()
    }
}

// Input classifications can overlap. Also inspect the kernel bitmap so a
// combined keyboard/gamepad cannot qualify purely by its joystick tag.
fn controller<'a>(property: impl Fn(&str) -> Option<&'a OsStr>, keys: &str, rel: &str) -> bool {
    if property("ID_INPUT_JOYSTICK") != Some(OsStr::new("1"))
        || [
            "ID_INPUT_KEYBOARD",
            "ID_INPUT_MOUSE",
            "ID_INPUT_TOUCHPAD",
            "ID_INPUT_TOUCHSCREEN",
            "ID_INPUT_TABLET",
            "ID_INPUT_POINTINGSTICK",
        ]
        .iter()
        .any(|key| property(key) == Some(OsStr::new("1")))
        || rel.trim() != "0"
        || keys.trim().is_empty()
    {
        return false;
    }
    // sysfs prints native words, most significant first. Allow only buttons
    // from linux/input-event-codes.h, including d-pad and trigger-happy.
    for (i, word) in keys.split_whitespace().rev().enumerate() {
        let Ok(mut bits) = usize::from_str_radix(word, 16) else {
            return false;
        };
        while bits != 0 {
            let code = i * usize::BITS as usize + bits.trailing_zeros() as usize;
            if !matches!(
                code,
                0x100..=0x109 | 0x120..=0x13f | 0x150..=0x151 | 0x220..=0x223 | 0x2c0..=0x2e7
            ) {
                return false;
            }
            bits &= bits - 1;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_requested_hid_interface_matches() {
        let rules = Rules::parse(
            r#"[{"subsystem":"hidraw","vendor":"6603","product":"1007",
            "interface":"00","properties":{"ID_BUS":"usb"},"access":"read-write"}]"#,
        )
        .unwrap();
        let access = |interface: Option<&str>, bus: &str, product: &str| {
            rules.select(
                Subsystem::Hidraw,
                |key| (key == "ID_BUS").then_some(OsStr::new(bus)),
                Some(OsStr::new("6603")),
                Some(OsStr::new(product)),
                interface.map(OsStr::new),
            )
        };
        assert_eq!(access(Some("00"), "usb", "1007"), Some(Access::ReadWrite));
        assert_eq!(access(Some("01"), "usb", "1007"), None);
        assert_eq!(access(None, "usb", "1007"), None);
        assert_eq!(access(Some("00"), "usb", "1008"), None);
        assert_eq!(access(Some("00"), "bluetooth", "1007"), None);
        assert!(rules.selects("/dev/hidraw*"));
        assert!(!rules.selects("/dev/input"));
    }

    #[test]
    fn reject_ambiguous_or_malformed_rules() {
        for rule in [
            r#""subsystem":"usb","vendor":"6603","product":"1007","interface":"00""#,
            r#""subsystem":"hidraw""#,
            r#""subsystem":"input","vendor":"abcd0""#,
            r#""subsystem":"input","interface":"0x""#,
            r#""subsystem":"input","unknown":"1""#,
            r#""subsystem":"misc""#,
        ] {
            assert!(
                Rules::parse(&format!(
                    r#"[{{{rule},"access":"read","properties":{{}}}}]"#
                ))
                .is_err(),
                "{rule}"
            );
        }
    }

    #[test]
    fn read_write_requires_a_matching_grant() {
        let rules = Rules::parse(
            r#"[
            {"subsystem":"input","properties":{},"access":"read"},
            {"subsystem":"input","properties":{"ID_BUS":"usb"},"access":"read-write"}
        ]"#,
        )
        .unwrap();
        let access = |bus: Option<&str>| {
            rules.select(Subsystem::Input, |_| bus.map(OsStr::new), None, None, None)
        };
        assert_eq!(access(None), Some(Access::Read));
        assert_eq!(access(Some("usb")), Some(Access::ReadWrite));
        assert_eq!(access(Some("bluetooth")), Some(Access::Read));
    }

    #[test]
    fn reject_mixed_or_unknown_input_capabilities() {
        let has = |key: &str| (key == "ID_INPUT_JOYSTICK").then_some(OsStr::new("1"));
        // BTN_SOUTH (0x130), on Nook's 64-bit platforms.
        let buttons = "1000000000000 0 0 0 0";
        assert!(controller(has, buttons, "0\n"));
        assert!(!controller(|_| None, buttons, "0"));
        for tag in ["ID_INPUT_MOUSE", "ID_INPUT_KEYBOARD", "ID_INPUT_TOUCHPAD"] {
            assert!(!controller(
                |key| if key == tag {
                    Some(OsStr::new("1"))
                } else {
                    has(key)
                },
                buttons,
                "0"
            ));
        }
        // KEY_A, BTN_LEFT, malformed bitmap and relative mouse motion.
        for keys in [
            "1000000000000 0 0 0 40000000",
            "1000000010000 0 0 0 0",
            "xyz",
            "",
        ] {
            assert!(!controller(has, keys, "0"));
        }
        assert!(!controller(has, buttons, "3"));
    }
}
