//! Random values and PKCE for ChatGPT sign-in.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fusor_secrets::Scanner;
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub(crate) struct RandomError;

impl fmt::Display for RandomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the system random source failed")
    }
}

pub(crate) fn bytes<const N: usize>() -> Result<[u8; N], RandomError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| RandomError)?;
    Ok(bytes)
}

pub(crate) fn encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn decode(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok()
}

pub(crate) fn public32() -> Result<String, RandomError> {
    Ok(encode(&bytes::<32>()?))
}

pub(crate) fn verifier(scanner: &Scanner) -> Result<SecretString, RandomError> {
    let value = public32()?;
    scanner.learn("chatgpt sign-in verifier", &value);
    Ok(SecretString::from(value))
}

pub(crate) fn challenge(verifier: &SecretString) -> String {
    encode(&Sha256::digest(verifier.expose_secret().as_bytes()))
}

/// Compare all 32 digest bytes regardless of where the inputs differ.
pub(crate) fn same(a: &[u8], b: &[u8]) -> bool {
    Sha256::digest(a)
        .iter()
        .zip(Sha256::digest(b).iter())
        .fold(0, |diff, (x, y)| diff | (x ^ y))
        == 0
}

#[cfg(test)]
mod tests {
    use fusor_secrets::Scanner;
    use secrecy::{ExposeSecret, SecretString};

    use super::{challenge, decode, encode, public32, same, verifier};

    #[test]
    fn the_challenge_is_the_s256_of_the_verifier() {
        // RFC 7636, Appendix B.
        let value = SecretString::from("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(
            challenge(&value),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn random_values_are_43_url_safe_characters_and_differ() {
        let state = public32().unwrap();
        let nonce = public32().unwrap();
        assert_ne!(state, nonce);
        let scanner = Scanner::empty();
        let secret = verifier(&scanner).unwrap();
        for text in [state.as_str(), nonce.as_str(), secret.expose_secret()] {
            assert_eq!(text.len(), 43);
            assert!(
                text.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            );
            assert_eq!(decode(text).unwrap().len(), 32);
        }
        assert!(
            scanner.redact(secret.expose_secret()).text == "[redacted: chatgpt sign-in verifier]"
        );
    }

    #[test]
    fn same_compares_whole_values() {
        assert!(same(b"fake-value", b"fake-value"));
        assert!(!same(b"fake-value", b"fake-values"));
        assert!(!same(b"fake-value", b"fake-valuf"));
        assert!(same(b"", b""));
    }

    #[test]
    fn decode_refuses_padding_and_the_standard_alphabet() {
        let bytes = b"fake-data\xfb\xff";
        let encoded = "ZmFrZS1kYXRh-_8";
        assert_eq!(encode(bytes), encoded);
        assert_eq!(decode(encoded).unwrap(), bytes);
        assert!(decode(&format!("{encoded}=")).is_none());
        assert!(decode("ZmFrZS1kYXRh+_8").is_none());
        assert!(decode("ZmFrZS1kYXRh-/8").is_none());
        assert!(decode("ZmFrZS1kYXRh+/8").is_none());
    }
}
