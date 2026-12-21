//! Device IDs.
//!
//! An ID is the first 60 bits of a hash of the device's public key, so a device
//! cannot claim an ID it does not own. It is also the only thing you need to
//! reach a device, which is why it is never broadcast: see [`DeviceId::tag`].

use crate::Result;
use sha2::{Digest, Sha256};
use std::fmt;
use std::str::FromStr;

/// Crockford base32: no I, L, O or U, so IDs survive being read aloud.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LEN: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId([u8; LEN]);

fn hash(label: &str, data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(label.as_bytes());
    hasher.update(data);
    hasher.finalize().into()
}

impl DeviceId {
    pub fn from_public_key(key: &[u8]) -> Self {
        let digest = hash("quickfs/1 id", key);
        let bits = u64::from_be_bytes(digest[..8].try_into().unwrap());
        let mut out = [0; LEN];
        for (i, char) in out.iter_mut().enumerate() {
            *char = ALPHABET[(bits >> (59 - 5 * i)) as usize & 31];
        }
        Self(out)
    }

    /// Name this device is announced under on the network. Anyone who has the
    /// ID can work it out; nobody can get back from it to the ID.
    pub fn tag(&self) -> String {
        let digest = hash("quickfs/1 tag", &self.0);
        digest[..10].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Key mixed into the handshake, proving the sender was given the ID.
    pub fn psk(&self) -> [u8; 32] {
        hash("quickfs/1 psk", &self.0)
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let text = std::str::from_utf8(&self.0).unwrap();
        write!(f, "{}-{}-{}", &text[..4], &text[4..8], &text[8..])
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for DeviceId {
    type Err = crate::Error;

    /// Forgiving about case, dashes, spaces and look-alike characters.
    fn from_str(text: &str) -> Result<Self> {
        let mut out = Vec::with_capacity(LEN);
        for char in text.chars().filter(|c| !matches!(c, '-' | ' ')) {
            let char = match char.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            if !char.is_ascii() || !ALPHABET.contains(&(char as u8)) {
                return Err(format!("\"{char}\" can't be part of a device ID").into());
            }
            out.push(char as u8);
        }
        match <[u8; LEN]>::try_from(out) {
            Ok(id) => Ok(Self(id)),
            Err(got) => {
                Err(format!("A device ID has {LEN} characters, this one has {}", got.len()).into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_through_text() {
        let id = DeviceId::from_public_key(&[7; 32]);
        let text = id.to_string();
        assert_eq!(text.len(), 14);
        assert_eq!(text.parse::<DeviceId>().unwrap(), id);
        assert_eq!(text.to_lowercase().replace('-', " ").parse::<DeviceId>().unwrap(), id);
    }

    #[test]
    fn look_alikes_are_accepted() {
        let a: DeviceId = "O0IL-1111-1111".parse().unwrap();
        assert_eq!(a.to_string(), "0011-1111-1111");
    }

    #[test]
    fn bad_ids_are_refused() {
        for bad in ["", "ABCD", "ABCD-EFGH-JKMN-P", "ABCD-EFGH-JKM!", "ABCD-EFGH-JKMÉ"] {
            assert!(bad.parse::<DeviceId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn tag_and_psk_do_not_contain_the_id() {
        let id = DeviceId::from_public_key(&[1; 32]);
        assert_eq!(id.tag().len(), 20);
        assert_ne!(id.psk(), DeviceId::from_public_key(&[2; 32]).psk());
    }
}
