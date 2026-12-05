use std::io::{self, ErrorKind};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use zeroize::Zeroizing;

pub struct Invitation {
    nameplate: String,
    secret: Zeroizing<[u8; 32]>,
}

impl Invitation {
    pub fn issue(nameplate: String) -> io::Result<Self> {
        if !valid_nameplate(&nameplate) {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "invalid relay nameplate",
            ));
        }
        Self::with_locator(nameplate)
    }

    pub(crate) fn issue_opaque() -> io::Result<Self> {
        let mut locator = [0u8; 18];
        getrandom::fill(&mut locator)
            .map_err(|_| io::Error::other("could not generate the AgentDesk locator"))?;
        Self::with_locator(format!("r{}", URL_SAFE_NO_PAD.encode(locator)))
    }

    fn with_locator(nameplate: String) -> io::Result<Self> {
        let mut secret = Zeroizing::new([0; 32]);
        getrandom::fill(secret.as_mut())
            .map_err(|_| io::Error::other("could not generate the AgentDesk invitation"))?;
        Ok(Self { nameplate, secret })
    }

    pub fn parse(encoded: &str) -> io::Result<Self> {
        let invalid = || io::Error::new(ErrorKind::InvalidInput, "invalid AgentDesk invitation");
        let (nameplate, code) = encoded.split_once('.').ok_or_else(invalid)?;
        if !(valid_nameplate(nameplate) || valid_opaque(nameplate)) || code.len() != 43 {
            return Err(invalid());
        }
        // The Base64 engine reserves three bytes per group before discarding padding.
        let mut decoded = Zeroizing::new([0; 33]);
        let n = URL_SAFE_NO_PAD
            .decode_slice(code, decoded.as_mut())
            .map_err(|_| invalid())?;
        if n != 32 {
            return Err(invalid());
        }
        let mut secret = Zeroizing::new([0; 32]);
        secret.copy_from_slice(&decoded[..n]);
        Ok(Self {
            nameplate: nameplate.to_owned(),
            secret,
        })
    }

    pub fn nameplate(&self) -> &str {
        &self.nameplate
    }

    pub(crate) fn is_remote(&self) -> bool {
        valid_opaque(&self.nameplate)
    }

    pub fn code(&self) -> Zeroizing<String> {
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(self.secret.as_ref()));
        Zeroizing::new(format!("{}.{}", self.nameplate, encoded.as_str()))
    }

    pub(crate) fn secret(&self) -> &[u8; 32] {
        &self.secret
    }
}

fn valid_nameplate(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 20
        && !value.starts_with('0')
        && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn valid_opaque(value: &str) -> bool {
    value.len() == 25
        && value.starts_with('r')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitations_are_single_secret_codes_with_routing_information() {
        let a = Invitation::issue("52".into()).unwrap();
        let b = Invitation::parse(&a.code()).unwrap();
        assert_eq!(b.nameplate(), "52");
        assert_eq!(a.secret(), b.secret());
        assert_ne!(a.secret(), Invitation::issue("52".into()).unwrap().secret());
        for invalid in ["0", "01", "../../x", "١", "a3", "123456789012345678901"] {
            assert!(Invitation::issue(invalid.into()).is_err());
        }
    }

    #[test]
    fn invalid_invitation_errors_do_not_print_the_secret() {
        let error = Invitation::parse("5.example-secret").err().unwrap();
        assert!(!error.to_string().contains("example-secret"));
    }

    #[test]
    fn opaque_routing_locators_are_high_entropy_and_distinct_from_secrets() {
        let one = Invitation::issue_opaque().unwrap();
        let two = Invitation::issue_opaque().unwrap();
        let decoded = Invitation::parse(&one.code()).unwrap();
        assert_eq!(one.nameplate(), decoded.nameplate());
        assert_eq!(one.secret(), decoded.secret());
        assert!(decoded.is_remote());
        assert_ne!(one.nameplate(), two.nameplate());
        assert_eq!(one.nameplate().len(), 25);
    }
}
