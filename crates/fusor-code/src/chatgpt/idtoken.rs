//! Verify an ID token against the issuer's published RSA signing keys.

use std::collections::HashMap;
use std::fmt;

use fusor_protocol::Timestamp;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

use super::issuer::{DiscoveryError, HttpError, Issuer, IssuerClient};
use super::random;

const MAX_TOKEN: usize = 16 * 1024;
const MAX_SUBJECT: usize = 255;
const MAX_EMAIL: usize = 254;

// ring refuses a key component with a leading zero byte, which some issuers publish.
fn without_leading_zeros(bytes: Vec<u8>) -> Vec<u8> {
    bytes.into_iter().skip_while(|byte| *byte == 0).collect()
}

/// Identifiers must fit in one word and display unchanged under the question
/// reader's rules for controls, invisible characters and blank glyphs.
fn displays_plainly(text: &str) -> bool {
    !text.contains(char::is_whitespace) && fusor_tui::ask::shown_safely(text) == text
}

pub(crate) struct KeySet {
    keys: HashMap<String, RsaPublicKeyComponents<Vec<u8>>>,
}

impl KeySet {
    pub(crate) fn parse(document: &Value) -> Option<Self> {
        let keys = document
            .get("keys")?
            .as_array()?
            .iter()
            .filter_map(|key| {
                if key.get("kty")? != "RSA"
                    || key.get("alg").is_some_and(|alg| alg != "RS256")
                    || key.get("use").is_some_and(|usage| usage != "sig")
                {
                    return None;
                }
                let kid = key.get("kid")?.as_str()?;
                let n = without_leading_zeros(random::decode(key.get("n")?.as_str()?)?);
                let e = without_leading_zeros(random::decode(key.get("e")?.as_str()?)?);
                Some((kid.to_owned(), RsaPublicKeyComponents { n, e }))
            })
            .collect();
        Some(Self { keys })
    }
}

pub(crate) async fn fetch_keys(client: &IssuerClient) -> Result<KeySet, IdTokenError> {
    let endpoints = client.discover().await.map_err(|error| match error {
        DiscoveryError::Http(error) => IdTokenError::Keys(error),
        _ => IdTokenError::KeysMalformed,
    })?;
    let document = client
        .get_json(endpoints.jwks())
        .await
        .map_err(IdTokenError::Keys)?;
    KeySet::parse(&document).ok_or(IdTokenError::KeysMalformed)
}

pub(crate) struct Expected<'a> {
    pub(crate) issuer: &'a Issuer,
    pub(crate) client_id: &'a str,
    pub(crate) nonce: &'a str,
}

pub(crate) struct Claims {
    pub(crate) sub: String,
    pub(crate) email: Option<String>,
    pub(crate) email_present: bool,
    // None means absent. A present claim of the wrong type verifies nothing.
    pub(crate) email_verified: Option<bool>,
}

// A display check only. Keep international addresses, but drop an empty or
// malformed local part or domain along with text that could disguise the address.
fn display_email(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    address.chars().count() <= MAX_EMAIL
        && displays_plainly(address)
        && !local.contains(['(', ')', '<', '>', '[', ']', ':', ';', ',', '\\', '"'])
        && local.split('.').all(|part| !part.is_empty())
        && domain.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|ch| ch.is_alphanumeric() || ch == '-')
        })
}

#[derive(Debug, PartialEq)]
pub(crate) enum IdTokenError {
    Keys(HttpError),
    KeysMalformed,
    TooLarge,
    Malformed,
    Algorithm,
    UnknownKey,
    Signature,
    Issuer,
    Audience,
    Expired,
    Nonce,
    Subject,
}

impl fmt::Display for IdTokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Keys(error) => return write!(f, "could not fetch ID token keys: {error}"),
            Self::KeysMalformed => "the issuer's signing key set is malformed",
            Self::TooLarge => "the ID token is too large",
            Self::Malformed => "the ID token is malformed",
            Self::Algorithm => "the ID token uses an unsupported signing algorithm",
            Self::UnknownKey => "the ID token does not identify a known signing key",
            Self::Signature => "the ID token signature is invalid",
            Self::Issuer => "the ID token issuer does not match",
            Self::Audience => "the ID token audience does not match",
            Self::Expired => "the ID token has expired or has no valid expiry",
            Self::Nonce => "the ID token nonce does not match",
            Self::Subject => "the ID token has no valid subject",
        })
    }
}

pub(crate) fn verify(
    id_token: &SecretString,
    keys: &KeySet,
    expected: &Expected<'_>,
    now: Timestamp,
) -> Result<Claims, IdTokenError> {
    use IdTokenError::*;
    let token = id_token.expose_secret();
    if token.len() > MAX_TOKEN {
        return Err(TooLarge);
    }
    // Keep the exact bytes signed by the issuer, including the separator.
    let (message, signature) = token.rsplit_once('.').ok_or(Malformed)?;
    let (header, payload) = message.split_once('.').ok_or(Malformed)?;
    let header = random::decode(header).ok_or(Malformed)?;
    let payload = random::decode(payload).ok_or(Malformed)?;
    let signature = random::decode(signature).ok_or(Malformed)?;
    let header: Value = serde_json::from_slice(&header).map_err(|_| Malformed)?;
    let header = header.as_object().ok_or(Malformed)?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(Algorithm);
    }
    let kid = header
        .get("kid")
        .and_then(Value::as_str)
        .ok_or(UnknownKey)?;
    let key = keys.keys.get(kid).ok_or(UnknownKey)?;
    key.verify(&RSA_PKCS1_2048_8192_SHA256, message.as_bytes(), &signature)
        .map_err(|_| Signature)?;

    let claims: Value = serde_json::from_slice(&payload).map_err(|_| Malformed)?;
    let claims = claims.as_object().ok_or(Malformed)?;
    let text = |name: &str| claims.get(name).and_then(Value::as_str);
    if text("iss") != Some(expected.issuer.as_str()) {
        return Err(Issuer);
    }
    let audience = match claims.get("aud") {
        Some(Value::Array(values)) => match values.as_slice() {
            [only] => only.as_str(),
            _ => None,
        },
        _ => text("aud"),
    };
    if audience != Some(expected.client_id) {
        return Err(Audience);
    }
    let exp = claims.get("exp").and_then(Value::as_f64).ok_or(Expired)?;
    if exp <= now.timestamp_millis().saturating_sub(60_000) as f64 / 1000.0 {
        return Err(Expired);
    }
    let nonce = text("nonce").ok_or(Nonce)?;
    if !random::same(nonce.as_bytes(), expected.nonce.as_bytes()) {
        return Err(Nonce);
    }
    // The subject becomes a record key and is shown to the person.
    let sub = text("sub")
        .filter(|s| (1..=MAX_SUBJECT).contains(&s.len()) && displays_plainly(s))
        .ok_or(Subject)?;
    Ok(Claims {
        sub: sub.to_owned(),
        email: text("email")
            .filter(|s| display_email(s))
            .map(str::to_owned),
        email_present: claims.get("email").is_some_and(|v| !v.is_null()),
        email_verified: claims.get("email_verified").map(|v| v == true),
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use fusor_protocol::Timestamp;
    use secrecy::SecretString;
    use serde_json::{Value, json};
    use wiremock::{MockServer, ResponseTemplate};

    use super::{
        Expected, IdTokenError, KeySet, display_email, displays_plainly, fetch_keys, verify,
    };
    use crate::chatgpt::{
        fake::FakeIssuer,
        issuer::{HttpError, Issuer},
        random,
    };

    const NOW: u64 = 1_700_000_000;

    fn now() -> Timestamp {
        (UNIX_EPOCH + Duration::from_secs(NOW)).into()
    }

    fn expected(issuer: &Issuer) -> Expected<'_> {
        Expected {
            issuer,
            client_id: "fake-client",
            nonce: "fake-nonce",
        }
    }

    fn claims(fake: &FakeIssuer) -> Value {
        json!({
            "iss": fake.uri(), "aud": "fake-client", "exp": NOW + 3600,
            "nonce": "fake-nonce", "sub": "fake-subject", "email": "fake@example.test",
        })
    }

    fn check_error_text(text: &str, token: &str) {
        for part in token.split('.').filter(|p| !p.is_empty()) {
            assert!(!text.contains(part));
        }
        if let Some(payload) = token.split('.').nth(1).and_then(random::decode)
            && let Ok(Value::Object(values)) = serde_json::from_slice(&payload)
        {
            for value in values.values() {
                for item in value
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(std::slice::from_ref(value))
                {
                    assert!(!text.contains(item.to_string().trim_matches('"')));
                }
            }
        }
    }

    #[tokio::test]
    async fn an_id_token_with_a_bad_signature_nonce_or_audience_is_refused() {
        use IdTokenError::*;
        let fake = FakeIssuer::start().await;
        let client = fake.client();
        let keys = fetch_keys(&client).await.unwrap();
        let expected = expected(client.issuer());
        let check = |token: &str| verify(&SecretString::from(token), &keys, &expected, now());
        let good = claims(&fake);
        let token = fake.id_token(good.clone());
        let verified = check(&token).unwrap();
        assert_eq!(verified.sub, "fake-subject");
        assert_eq!(verified.email.as_deref(), Some("fake@example.test"));

        let refuse = |token: &str, reason| {
            let error = check(token).err().unwrap();
            assert_eq!(error, reason);
            check_error_text(&error.to_string(), token);
            check_error_text(&format!("{error:?}"), token);
        };
        let (message, signature) = token.rsplit_once('.').unwrap();
        let (header, _) = message.split_once('.').unwrap();
        let mut changed = random::decode(signature).unwrap();
        changed[0] ^= 1;
        refuse(
            &format!("{message}.{}", random::encode(&changed)),
            Signature,
        );
        let payload = random::encode(br#"{"iss":"fake-replacement"}"#);
        refuse(&format!("{header}.{payload}.{signature}"), Signature);
        let invalid_json = random::encode(b"fake-payload");
        refuse(&format!("{header}.{invalid_json}.{signature}"), Signature);

        let signed = |header| fake.id_token_with(header, good.clone());
        let none = signed(json!({"alg":"none","kid":"fake-key"}));
        let (unsigned, _) = none.rsplit_once('.').unwrap();
        refuse(&format!("{unsigned}."), Algorithm);
        refuse(&signed(json!({"alg":"HS256","kid":"fake-key"})), Algorithm);
        refuse(
            &signed(json!({"alg":"RS256","kid":"fake-other"})),
            UnknownKey,
        );
        refuse(&signed(json!({"alg":"RS256"})), UnknownKey);
        refuse(&signed(json!([])), Malformed);
        for (claim, value, reason) in [
            ("nonce", json!("fake-other-nonce"), Nonce),
            ("aud", json!("fake-other-client"), Audience),
            ("aud", json!(["fake-client", "fake-other-client"]), Audience),
            ("iss", json!("https://fake-issuer.test"), Issuer),
            ("exp", json!(NOW - 120), Expired),
            ("exp", json!(NOW - 60), Expired),
            ("exp", json!("fake-time"), Expired),
        ] {
            let mut changed = good.clone();
            changed[claim] = value;
            refuse(&fake.id_token(changed), reason);
        }
        let mut missing = good.clone();
        missing.as_object_mut().unwrap().remove("sub");
        refuse(&fake.id_token(missing), Subject);
        refuse(message, Malformed);
        refuse(&format!("{token}.fake-extra"), Malformed);
        refuse(&format!("{message}.fake-invalid!"), Malformed);
        refuse(&"fake-".repeat(4096), TooLarge);

        let mut changed = good;
        changed["exp"] = json!(NOW - 30);
        check(&fake.id_token(changed.clone())).unwrap();
        changed["aud"] = json!(["fake-client"]);
        check(&fake.id_token(changed)).unwrap();
    }

    #[tokio::test]
    async fn an_email_that_is_missing_or_unprintable_is_dropped_not_refused() {
        let fake = FakeIssuer::start().await;
        let client = fake.client();
        let keys = fetch_keys(&client).await.unwrap();
        let expected = expected(client.issuer());
        let email = |claims| {
            let token = SecretString::from(fake.id_token(claims));
            verify(&token, &keys, &expected, now()).unwrap().email
        };
        let mut claims = claims(&fake);
        claims.as_object_mut().unwrap().remove("email");
        assert_eq!(email(claims.clone()), None);
        for value in [
            json!(false),
            json!("fake\n@example.test"),
            json!("fake\u{1b}@example.test"),
            json!("é".repeat(255)),
        ] {
            claims["email"] = value;
            assert_eq!(email(claims.clone()), None);
        }
        for hidden in ["\u{202e}", "\u{2066}", "\u{200b}", "\u{200d}", "\u{feff}"] {
            claims["email"] = json!(format!("fake{hidden}@example.test"));
            assert_eq!(email(claims.clone()), None, "{}", hidden.escape_unicode());
        }
        claims["email"] = json!("é".repeat(254));
        assert_eq!(email(claims.clone()), None);
        let address = format!("{}@example.test", "é".repeat(241));
        assert_eq!(address.chars().count(), 254);
        claims["email"] = json!(address);
        assert_eq!(email(claims), Some(address));
    }

    #[tokio::test]
    async fn a_null_email_has_no_address_and_only_a_true_boolean_verifies_one() {
        let fake = FakeIssuer::start().await;
        let client = fake.client();
        let keys = fetch_keys(&client).await.unwrap();
        let expected = expected(client.issuer());
        let check = |claims| {
            let token = SecretString::from(fake.id_token(claims));
            verify(&token, &keys, &expected, now()).unwrap()
        };
        let mut claims = claims(&fake);
        let original = check(claims.clone());
        assert!(original.email_present);
        assert_eq!(original.email_verified, None);
        claims["email_verified"] = json!("true");
        assert_eq!(check(claims.clone()).email_verified, Some(false));
        claims["email_verified"] = json!(true);
        assert_eq!(check(claims.clone()).email_verified, Some(true));
        claims["email"] = Value::Null;
        let missing = check(claims);
        assert!(!missing.email_present && missing.email.is_none());
    }

    #[test]
    fn blank_and_invisible_code_points_cannot_appear_in_either_identifier() {
        for range in [
            '\u{ad}'..='\u{ad}',
            '\u{34f}'..='\u{34f}',
            '\u{115f}'..='\u{1160}',
            '\u{17b4}'..='\u{17b5}',
            '\u{180b}'..='\u{180f}',
            '\u{206a}'..='\u{206f}',
            '\u{2800}'..='\u{2800}',
            '\u{3164}'..='\u{3164}',
            '\u{fe00}'..='\u{fe0f}',
            '\u{ffa0}'..='\u{ffa0}',
            '\u{fff0}'..='\u{fffb}',
            '\u{1d173}'..='\u{1d17a}',
            '\u{e0000}'..='\u{e0fff}',
        ] {
            for ch in range {
                assert!(
                    !displays_plainly(&format!("fake{ch}subject")),
                    "{}",
                    ch.escape_unicode()
                );
                assert!(
                    !display_email(&format!("fake{ch}@example.test")),
                    "{}",
                    ch.escape_unicode()
                );
            }
        }
    }

    #[tokio::test]
    async fn a_subject_that_is_too_long_or_would_not_display_plainly_is_refused() {
        let fake = FakeIssuer::start().await;
        let client = fake.client();
        let keys = fetch_keys(&client).await.unwrap();
        let expected = expected(client.issuer());
        let mut claims = claims(&fake);
        let mut subject = |value: String| {
            claims["sub"] = json!(value);
            let token = SecretString::from(fake.id_token(claims.clone()));
            verify(&token, &keys, &expected, now()).map(|claims| claims.sub)
        };
        for refused in [
            String::new(),
            "fake\nsubject".into(),
            "fake\u{1b}[2Jsubject".into(),
            "fake\u{7f}subject".into(),
            "fake\u{202e}subject".into(),
            "fake\u{2067}subject".into(),
            "fake\u{200b}subject".into(),
            "auth0|fake subject".into(),
            "fake\u{a0}subject".into(),
            "fake\u{2800}subject".into(),
            "\u{feff}fake-subject".into(),
            "x".repeat(256),
            "é".repeat(128),
        ] {
            let error = subject(refused.clone()).err().unwrap();
            assert_eq!(error, IdTokenError::Subject, "{}", refused.escape_debug());
        }
        for kept in [
            "x".repeat(255),
            "é".repeat(127),
            "auth0|fake-subject".into(),
        ] {
            assert_eq!(subject(kept.clone()).unwrap(), kept);
        }
    }

    #[tokio::test]
    async fn the_key_set_keeps_only_rsa_signing_keys_and_is_fetched_from_the_issuer() {
        let fake = FakeIssuer::start().await;
        let mut set = fake.key_set();
        let mut good = set["keys"][0].clone();
        for (name, value) in [
            ("kty", json!("EC")),
            ("use", json!("enc")),
            ("alg", json!("HS256")),
            ("alg", Value::Null),
            ("use", Value::Null),
            ("kid", json!(false)),
            ("n", json!("fake-invalid!")),
            ("e", json!("fake-invalid!")),
        ] {
            let mut key = good.clone();
            key["kid"] = json!(format!("fake-{name}-{value}"));
            key[name] = value;
            set["keys"].as_array_mut().unwrap().push(key);
        }
        let parsed = KeySet::parse(&set).unwrap();
        assert_eq!(parsed.keys.len(), 1);
        assert!(parsed.keys.contains_key("fake-key"));
        assert!(KeySet::parse(&json!({"keys":false})).is_none());

        good.as_object_mut().unwrap().remove("alg");
        good.as_object_mut().unwrap().remove("use");
        let bare = KeySet::parse(&json!({"keys":[good]})).unwrap();
        let client = fake.client();
        let fetched = fetch_keys(&client).await.unwrap();
        assert_eq!(fake.requests_to("/.well-known/jwks.json").await, 1);
        let token = SecretString::from(fake.id_token(claims(&fake)));
        // Some issuers publish the modulus with a leading zero byte.
        let mut padded = fake.key_set();
        for (name, zeros) in [("n", 1), ("e", 2)] {
            let mut bytes = vec![0; zeros];
            bytes.extend(random::decode(padded["keys"][0][name].as_str().unwrap()).unwrap());
            padded["keys"][0][name] = json!(random::encode(&bytes));
        }
        assert_ne!(padded, fake.key_set());
        let padded = KeySet::parse(&padded).unwrap();
        for keys in [parsed, bare, fetched, padded] {
            verify(&token, &keys, &expected(client.issuer()), now()).unwrap();
        }
        let other = MockServer::start().await;
        fake.with_key_set_response(
            ResponseTemplate::new(302).insert_header("location", other.uri()),
        )
        .await;
        let error = fetch_keys(&client).await.err().unwrap();
        assert_eq!(error, IdTokenError::Keys(HttpError::Redirect));
        assert!(other.received_requests().await.unwrap().is_empty());
    }
}
