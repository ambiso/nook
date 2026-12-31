//! The MAC address and machine ID of a persistent instance, which make the guest
//! look like the same computer after every restart. By default both are random,
//! created at the instance's first start and kept next to its home. A profile's
//! `deviceIdentity` derives them instead.

use crate::{config::Result, storage::ensure_directory_beneath};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

/// Profile value the identity is derived from.
pub const PROFILE_KEY: &str = "deviceIdentity";
const MAC_ADDRESS_FILE: &str = "mac-address";
const MACHINE_ID_FILE: &str = "machine-id";
/// Both values are shorter, with their newline.
const MAX_LENGTH: u64 = 64;

#[derive(Debug, PartialEq)]
pub struct InstanceIdentity {
    pub mac_address: String,
    pub machine_id: String,
}

impl InstanceIdentity {
    /// The identity a profile's `deviceIdentity` gives one of its instances.
    /// Changing this function changes the identity of existing instances.
    pub fn derive(device: &str, sandbox: &str, instance: &str) -> Self {
        let derive = |label| digest([label, device, sandbox, instance]);
        Self {
            mac_address: format_mac_address(first_bytes(derive("nook mac-address"))),
            machine_id: format_machine_id(first_bytes(derive("nook machine-id"))),
        }
    }

    /// Read the identity of a persistent instance, creating what is missing.
    /// Call this with the owner's credentials, holding the instance's lock. An
    /// invalid file is an error: replacing it would change the identity.
    pub fn load_or_create(state: &Path, instance: &str) -> Result<Self> {
        let directory = ensure_directory_beneath(state, &Path::new("instances").join(instance))?;
        Ok(Self {
            mac_address: read_or_create(
                &directory,
                MAC_ADDRESS_FILE,
                "a unicast MAC address such as 02:00:00:00:00:01",
                valid_mac_address,
                random_mac_address,
            )?,
            machine_id: read_or_create(
                &directory,
                MACHINE_ID_FILE,
                "a machine ID of 32 lowercase hexadecimal digits, not all zero",
                valid_machine_id,
                random_machine_id,
            )?,
        })
    }
}

/// Each part follows its length, so moving text between parts changes the hash.
fn digest(parts: [&str; 4]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

fn first_bytes<const N: usize>(digest: [u8; 32]) -> [u8; N] {
    std::array::from_fn(|index| digest[index])
}

fn read_or_create(
    directory: &Path,
    name: &str,
    expected: &str,
    valid: fn(&str) -> bool,
    generate: fn() -> io::Result<String>,
) -> Result<String> {
    let path = directory.join(name);
    match read(&path) {
        Ok(contents) => {
            let value = contents.strip_suffix('\n').unwrap_or(&contents);
            if !valid(value) {
                return Err(format!(
                    "{} does not contain {expected}; correct it, or delete it to get a new random value",
                    path.display()
                )
                .into());
            }
            Ok(value.to_owned())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let value = generate()?;
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            writeln!(file, "{value}")?;
            file.as_file().sync_all()?;
            file.persist(&path)?;
            File::open(directory)?.sync_all()?;
            Ok(value)
        }
        Err(error) => Err(format!("cannot read {}: {error}", path.display()).into()),
    }
}

/// Neither follows a link nor waits for a FIFO's writer.
fn read(path: &Path) -> io::Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file",
        ));
    }
    let mut contents = String::new();
    file.take(MAX_LENGTH).read_to_string(&mut contents)?;
    Ok(contents)
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn random_mac_address() -> io::Result<String> {
    Ok(format_mac_address(random()?))
}

/// Mark the address as locally administered and unicast.
fn format_mac_address(mut bytes: [u8; 6]) -> String {
    bytes[0] = bytes[0] & !0b01 | 0b10;
    bytes.map(|byte| format!("{byte:02x}")).join(":")
}

fn random_machine_id() -> io::Result<String> {
    Ok(format_machine_id(random()?))
}

/// Mark the ID as a random (version 4) UUID, as systemd does for its own.
fn format_machine_id(mut bytes: [u8; 16]) -> String {
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    bytes.map(|byte| format!("{byte:02x}")).concat()
}

fn valid_mac_address(value: &str) -> bool {
    let bytes: Vec<_> = value.split(':').collect();
    bytes.len() == 6
        && bytes
            .iter()
            .all(|byte| byte.len() == 2 && byte.bytes().all(|digit| digit.is_ascii_hexdigit()))
        && u8::from_str_radix(bytes[0], 16).is_ok_and(|first| first & 1 == 0)
        && value != "00:00:00:00:00:00"
}

fn valid_machine_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
        && value.bytes().any(|digit| digit != b'0')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn an_instance_keeps_its_identity_and_shares_it_with_no_other() {
        let state = tempfile::tempdir().unwrap();
        let load = |instance| InstanceIdentity::load_or_create(state.path(), instance).unwrap();
        let main = load("main");
        let named = load("n-test");
        assert_eq!(load("main"), main);
        assert_eq!(load("n-test"), named);
        assert_ne!(main.mac_address, named.mac_address);
        assert_ne!(main.machine_id, named.machine_id);

        let directory = state.path().join("instances/main");
        assert_eq!(
            fs::read_to_string(directory.join("mac-address")).unwrap(),
            format!("{}\n", main.mac_address)
        );
        assert_eq!(
            fs::read_to_string(directory.join("machine-id")).unwrap(),
            format!("{}\n", main.machine_id)
        );
        assert_eq!(fs::read_dir(directory).unwrap().count(), 2);
    }

    #[test]
    fn a_device_identity_always_derives_the_same_values() {
        assert_eq!(
            InstanceIdentity::derive("laptop", "dev", "main"),
            InstanceIdentity {
                mac_address: "42:60:47:65:4d:d7".into(),
                machine_id: "d1ddc78cf18c4ad291023d3e7bdd7c0c".into(),
            }
        );
    }

    #[test]
    fn every_input_and_its_boundaries_change_the_derived_values() {
        let identities = [
            ("laptop", "dev", "main"),
            ("desktop", "dev", "main"),
            ("laptop", "steam", "main"),
            ("laptop", "dev", "n-main"),
            ("laptopd", "ev", "main"),
            ("laptop", "devm", "ain"),
        ]
        .map(|(device, sandbox, instance)| InstanceIdentity::derive(device, sandbox, instance));
        for (index, first) in identities.iter().enumerate() {
            assert!(valid_mac_address(&first.mac_address));
            assert!(valid_machine_id(&first.machine_id));
            for second in &identities[index + 1..] {
                assert_ne!(first.mac_address, second.mac_address);
                assert_ne!(first.machine_id, second.machine_id);
            }
        }
    }

    #[test]
    fn generated_values_are_valid_for_any_random_bytes() {
        assert_eq!(format_mac_address([0; 6]), "02:00:00:00:00:00");
        assert_eq!(format_mac_address([0xff; 6]), "fe:ff:ff:ff:ff:ff");
        assert_eq!(
            format_machine_id([0; 16]),
            "00000000000040008000000000000000"
        );
        assert_eq!(
            format_machine_id([0xff; 16]),
            "ffffffffffff4fffbfffffffffffffff"
        );
        for byte in 0..=u8::MAX {
            assert!(valid_mac_address(&format_mac_address([byte; 6])));
            assert!(valid_machine_id(&format_machine_id([byte; 16])));
        }
    }

    #[test]
    fn invalid_files_are_refused_and_kept() {
        let state = tempfile::tempdir().unwrap();
        let directory = state.path().join("instances/main");
        let load = || InstanceIdentity::load_or_create(state.path(), "main");
        let identity = load().unwrap();
        let long = format!("{}\n{}", identity.machine_id, "0".repeat(100));
        for (name, original, values) in [
            (
                "mac-address",
                &identity.mac_address,
                [
                    "",
                    "01:00:00:00:00:01",
                    "00:00:00:00:00:00",
                    "02:00:00:00:00",
                    "+2:00:00:00:00:01",
                    "02:00:00:00:00:01\n\n",
                ],
            ),
            (
                "machine-id",
                &identity.machine_id,
                [
                    "",
                    "uninitialized\n",
                    "00000000000000000000000000000000",
                    "0123456789ABCDEF0123456789ABCDEF",
                    "0123456789abcdef0123456789abcde",
                    &long,
                ],
            ),
        ] {
            let path = directory.join(name);
            for value in values {
                fs::write(&path, value).unwrap();
                let error = load().unwrap_err().to_string();
                assert!(error.contains(path.to_str().unwrap()), "{error}");
                assert_eq!(fs::read_to_string(&path).unwrap(), value);
            }
            fs::write(&path, original).unwrap();
        }
        assert_eq!(load().unwrap(), identity);
    }

    #[test]
    fn links_are_not_followed_and_a_fifo_does_not_block() {
        let state = tempfile::tempdir().unwrap();
        let directory = state.path().join("instances/main");
        let load = || InstanceIdentity::load_or_create(state.path(), "main");
        load().unwrap();
        let path = directory.join("machine-id");
        let outside = state.path().join("outside");

        fs::remove_file(&path).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(load().is_err());
        assert!(!outside.exists());
        fs::write(&outside, "0123456789abcdef0123456789abcdef\n").unwrap();
        assert!(load().is_err());

        fs::remove_file(&path).unwrap();
        nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert!(load().is_err());

        // Keep the data queued after the writer closes.
        let _reader = OpenOptions::new()
            .read(true)
            .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
            .open(&path)
            .unwrap();
        fs::write(&path, "0123456789abcdef0123456789abcdef\n").unwrap();
        assert!(load().is_err());
    }
}
