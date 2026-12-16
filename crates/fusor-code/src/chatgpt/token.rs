//! ChatGPT token requests and refresh token revocation.

use std::fmt;
use std::time::{Duration, UNIX_EPOCH};

use fusor_protocol::Timestamp;
use fusor_secrets::Scanner;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use time::SignedDuration;

use super::issuer::{DiscoveryError, HttpError, IssuerClient};

// OpenAI's sign-in page, read 2026-12-15. Confirm on the first live run.
pub(crate) const RESOURCE: &str = "https://api.openai.com/v1";

pub(crate) struct Grant {
    pub(crate) access_token: SecretString,
    pub(crate) refresh_token: Option<SecretString>,
    pub(crate) id_token: Option<SecretString>,
    pub(crate) expires_in: u64,
    pub(crate) scope: Option<String>,
    pub(crate) earliest_refresh_at: Option<Timestamp>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Refusal {
    InvalidGrant,
    InvalidClient,
    Other(String),
}

impl Refusal {
    fn from_code(code: &str, scanner: &Scanner) -> Self {
        match code {
            "invalid_grant" => Self::InvalidGrant,
            "invalid_client" => Self::InvalidClient,
            _ if (1..=64).contains(&code.len())
                && code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                && scanner.known_hits(code).is_empty() =>
            {
                Self::Other(code.to_owned())
            }
            _ => Self::Other("unknown".to_owned()),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum TokenError {
    Refused(Refusal),
    Transient(HttpError),
    Malformed,
}

impl TokenError {
    pub(crate) fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Transient(_) | Self::Malformed | Self::Refused(Refusal::Other(_))
        )
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transient(error) => error.fmt(f),
            Self::Malformed => {
                f.write_str("the sign-in server returned a malformed token response")
            }
            Self::Refused(reason) => {
                let code = match reason {
                    Refusal::InvalidGrant => "invalid_grant",
                    Refusal::InvalidClient => "invalid_client",
                    Refusal::Other(code) => code,
                };
                write!(f, "the sign-in server refused the token request ({code})")
            }
        }
    }
}

// A malformed grant can still contain a usable refresh token. Its caller must
// be able to release the record lock before attempting revocation.
#[must_use]
pub(crate) struct Leftover {
    refresh_token: Option<SecretString>,
    client_id: String,
}

impl Leftover {
    pub(crate) async fn revoke(self, client: &IssuerClient) {
        if let Some(token) = self.refresh_token {
            let _ = revoke(client, &token, &self.client_id).await;
        }
    }
}

async fn request(
    client: &IssuerClient,
    scanner: &Scanner,
    client_id: &str,
    pairs: &[(&str, &str)],
) -> Result<Grant, (TokenError, Leftover)> {
    let leftover = |refresh_token: Option<SecretString>| Leftover {
        client_id: if refresh_token.is_some() {
            client_id.to_owned()
        } else {
            String::new()
        },
        refresh_token,
    };
    let failure = |error| (error, leftover(None));
    let endpoints = client.discover().await.map_err(|error| {
        failure(match error {
            DiscoveryError::Http(error) => TokenError::Transient(error),
            _ => TokenError::Malformed,
        })
    })?;
    let (status, body) = client
        .post_form(endpoints.token(), pairs)
        .await
        .map_err(|error| failure(TokenError::Transient(error)))?;
    let answer = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);

    // Learn even a partial answer, before checking the status or any required field.
    let text = |key: &str| answer.get(key).and_then(Value::as_str);
    let learn = |key, name| {
        text(key).map(|value| {
            scanner.learn(name, value);
            SecretString::from(value)
        })
    };
    let access_token = learn("access_token", "chatgpt access token");
    let refresh_token = learn("refresh_token", "chatgpt refresh token");
    let id_token = learn("id_token", "chatgpt id token");

    if (400..=499).contains(&status)
        && let Some(code) = text("error")
    {
        return Err(failure(TokenError::Refused(Refusal::from_code(
            code, scanner,
        ))));
    }
    if status != 200 {
        return Err(failure(TokenError::Transient(HttpError::Status(status))));
    }
    let expires_in = answer.get("expires_in").and_then(Value::as_u64);
    let (Some(access_token), Some(expires_in)) = (access_token, expires_in) else {
        return Err((TokenError::Malformed, leftover(refresh_token)));
    };
    Ok(Grant {
        access_token,
        refresh_token,
        id_token,
        expires_in,
        scope: text("scope").map(str::to_owned),
        earliest_refresh_at: answer.get("earliest_refresh_at").and_then(refresh_time),
    })
}

fn refresh_time(value: &Value) -> Option<Timestamp> {
    if let Some(seconds) = value.as_i64() {
        return Timestamp::from(UNIX_EPOCH).checked_add(SignedDuration::seconds(seconds));
    }
    // Timestamp also accepts older log formats. Require RFC 3339 field widths
    // and a zone here, then let Timestamp check the calendar and range.
    let text = value.as_str()?;
    let (date_time, mut zone) = text.split_at_checked(19)?;
    let matches = date_time
        .bytes()
        .zip(b"0000-00-00T00:00:00")
        .all(|(b, &pattern)| {
            if pattern == b'0' {
                b.is_ascii_digit()
            } else {
                b.eq_ignore_ascii_case(&pattern)
            }
        });
    if !matches {
        return None;
    }
    if let Some(fraction) = zone.strip_prefix('.') {
        zone = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
        if zone.len() == fraction.len() {
            return None;
        }
    }
    match zone.as_bytes() {
        [b'Z' | b'z'] | [b'+' | b'-', _, _, b':', _, _] => text.parse().ok(),
        _ => None,
    }
}

pub(crate) async fn exchange(
    client: &IssuerClient,
    scanner: &Scanner,
    code: &SecretString,
    verifier: &SecretString,
    redirect_uri: &str,
    client_id: &str,
) -> Result<Grant, TokenError> {
    let pairs = [
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("code", code.expose_secret()),
        ("code_verifier", verifier.expose_secret()),
        ("redirect_uri", redirect_uri),
        ("resource", RESOURCE),
    ];
    match request(client, scanner, client_id, &pairs).await {
        Ok(grant) => Ok(grant),
        Err((error, leftover)) => {
            leftover.revoke(client).await;
            Err(error)
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Revoked {
    Yes,
    No,
}

pub(crate) async fn revoke(
    client: &IssuerClient,
    refresh_token: &SecretString,
    client_id: &str,
) -> Revoked {
    revoke_with(client, refresh_token, client_id, Duration::from_millis(250)).await
}

async fn revoke_with(
    client: &IssuerClient,
    refresh_token: &SecretString,
    client_id: &str,
    first_wait: Duration,
) -> Revoked {
    let Ok(endpoints) = client.discover().await else {
        return Revoked::No;
    };
    let pairs = [
        ("token", refresh_token.expose_secret()),
        ("token_type_hint", "refresh_token"),
        ("client_id", client_id),
    ];
    let mut delay = first_wait;
    for attempt in 1..=4 {
        match client.post_form(endpoints.revocation(), &pairs).await {
            Ok((200, _)) => return Revoked::Yes,
            Ok((500..=599, _))
            | Err(HttpError::Timeout | HttpError::Connect | HttpError::Other)
                if attempt < 4 =>
            {
                tokio::time::sleep(delay).await;
                delay = delay.saturating_mul(2);
            }
            _ => return Revoked::No,
        }
    }
    Revoked::No
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chatgpt::{fake::FakeIssuer, issuer::Issuer};
    use serde_json::json;
    use wiremock::{MockServer, ResponseTemplate};

    const CODE: &str = "fake-code+1&2";
    const VERIFIER: &str = "fake-verifier";
    const REDIRECT: &str = "http://127.0.0.1:45321/auth/callback";
    const CLIENT: &str = "fake-client";
    const ACCESS: &str = "fake-access-1";
    const REFRESH: &str = "fake-refresh-1";
    const ID: &str = "fake-id-token";

    async fn attempt(fake: &FakeIssuer, scanner: &Scanner) -> Result<Grant, TokenError> {
        exchange(
            &fake.client(),
            scanner,
            &SecretString::from(CODE),
            &SecretString::from(VERIFIER),
            REDIRECT,
            CLIENT,
        )
        .await
    }

    fn check_form(form: &[(String, String)], expected: &[(&str, &str)]) {
        assert_eq!(form.len(), expected.len());
        for &(key, value) in expected {
            assert!(form.iter().any(|(k, v)| k == key && v == value), "{key}");
        }
    }

    fn check_revocation(form: &[(String, String)]) {
        check_form(
            form,
            &[
                ("token", REFRESH),
                ("token_type_hint", "refresh_token"),
                ("client_id", CLIENT),
            ],
        );
    }

    fn check_learned(scanner: &Scanner, token: &str, kind: &str) {
        assert!(scanner.redact(token).text == format!("[redacted: chatgpt {kind} token]"));
    }

    fn check_error(error: &TokenError) {
        for text in [error.to_string(), format!("{error:?}")] {
            for secret in [CODE, VERIFIER, ACCESS, REFRESH, ID] {
                assert!(!text.contains(secret));
            }
        }
    }

    #[tokio::test]
    async fn an_exchange_sends_the_form_and_learns_every_token_before_returning() {
        let fake = FakeIssuer::start().await;
        let claims = json!({"sub": "fake-subject"});
        let id = fake.id_token(claims.clone());
        fake.token_answers(vec![fake.grant(claims, "fake-scope")])
            .await;
        let scanner = Scanner::empty();
        let grant = attempt(&fake, &scanner).await.unwrap();
        let forms = fake.token_bodies().await;
        assert_eq!(forms.len(), 1);
        check_form(
            &forms[0],
            &[
                ("grant_type", "authorization_code"),
                ("client_id", CLIENT),
                ("code", CODE),
                ("code_verifier", VERIFIER),
                ("redirect_uri", REDIRECT),
                ("resource", "https://api.openai.com/v1"),
            ],
        );
        assert!(grant.access_token.expose_secret() == ACCESS);
        assert!(grant.refresh_token.unwrap().expose_secret() == REFRESH);
        assert!(grant.id_token.unwrap().expose_secret() == id);
        assert_eq!(grant.expires_in, 3600);
        assert_eq!(grant.scope.as_deref(), Some("fake-scope"));
        check_learned(&scanner, ACCESS, "access");
        check_learned(&scanner, REFRESH, "refresh");
        check_learned(&scanner, &id, "id");
    }

    #[tokio::test]
    async fn a_refusal_keeps_only_a_clean_code() {
        use Refusal::*;
        for (code, expected) in [
            ("invalid_grant", InvalidGrant),
            ("invalid_client", InvalidClient),
            (
                "subscription_sharing_x",
                Other("subscription_sharing_x".into()),
            ),
            (&"a".repeat(64), Other("a".repeat(64))),
            ("bad code", Other("unknown".into())),
            ("Uppercase", Other("unknown".into())),
            ("", Other("unknown".into())),
            (&"a".repeat(100), Other("unknown".into())),
        ] {
            let fake = FakeIssuer::start().await;
            fake.token_answers(vec![ResponseTemplate::new(400).set_body_json(json!({
                "error": code, "error_description": ACCESS,
            }))])
            .await;
            let error = attempt(&fake, &Scanner::empty()).await.err().unwrap();
            check_error(&error);
            assert_eq!(error.is_transient(), matches!(expected, Other(_)));
            assert_eq!(error, TokenError::Refused(expected));
        }
        // An echoed token can have the same alphabet as an error code.
        let fake = FakeIssuer::start().await;
        let echoed = "fake_secret_1";
        fake.token_answers(vec![ResponseTemplate::new(400).set_body_json(json!({
            "error": echoed, "access_token": echoed,
        }))])
        .await;
        let scanner = Scanner::empty();
        let error = attempt(&fake, &scanner).await.err().unwrap();
        check_learned(&scanner, echoed, "access");
        assert_eq!(error, TokenError::Refused(Other("unknown".into())));
    }

    #[tokio::test]
    async fn a_token_answer_that_is_not_a_grant_is_transient_and_prints_nothing() {
        let other = MockServer::start().await;
        for response in [
            ResponseTemplate::new(500).set_body_json(json!({
                "error": "invalid_grant", "error_description": ACCESS,
            })),
            ResponseTemplate::new(200).set_body_string(ACCESS),
            ResponseTemplate::new(200).set_body_json(json!({"id_token": ID, "expires_in": 60})),
            ResponseTemplate::new(400).set_body_json(json!({"error": false})),
            ResponseTemplate::new(302).insert_header("location", other.uri()),
        ] {
            let fake = FakeIssuer::start().await;
            fake.token_answers(vec![response]).await;
            let error = attempt(&fake, &Scanner::empty()).await.err().unwrap();
            assert!(error.is_transient());
            assert!(!matches!(error, TokenError::Refused(_)));
            check_error(&error);
            assert_eq!(fake.token_bodies().await.len(), 1);
        }
        assert!(other.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_form_checks_ownership_and_caps_the_response() {
        let fake = FakeIssuer::start().await;
        let other = FakeIssuer::start().await;
        let client = fake.client();
        let foreign = other.client();
        let url = foreign.discover().await.unwrap().token();
        assert!(client.post_form(url, &[("code", CODE)]).await.is_err());
        assert!(other.token_bodies().await.is_empty());

        fake.token_answers(vec![
            ResponseTemplate::new(200)
                .insert_header("transfer-encoding", "chunked")
                .set_body_bytes(vec![b' '; 65537]),
        ])
        .await;
        let error = attempt(&fake, &Scanner::empty()).await.err().unwrap();
        assert_eq!(error, TokenError::Transient(HttpError::TooLarge));
    }

    fn malformed_answers() -> [Value; 2] {
        [
            json!({"access_token": ACCESS, "refresh_token": REFRESH, "id_token": ID}),
            json!({"refresh_token": REFRESH}),
        ]
    }

    #[tokio::test]
    async fn tokens_in_a_malformed_answer_are_learned_all_the_same() {
        for body in malformed_answers() {
            let fake = FakeIssuer::start().await;
            fake.token_answers(vec![ResponseTemplate::new(200).set_body_json(&body)])
                .await;
            fake.revocation_answers(vec![200]).await;
            let scanner = Scanner::empty();
            let client = fake.client();
            let (error, leftover) = request(&client, &scanner, CLIENT, &[("client_id", CLIENT)])
                .await
                .err()
                .unwrap();
            assert_eq!(error, TokenError::Malformed);
            check_learned(&scanner, REFRESH, "refresh");
            if body.get("access_token").is_some() {
                check_learned(&scanner, ACCESS, "access");
                check_learned(&scanner, ID, "id");
            }
            assert!(fake.revocation_bodies().await.is_empty());
            leftover.revoke(&client).await;
            let forms = fake.revocation_bodies().await;
            assert_eq!(forms.len(), 1);
            check_revocation(&forms[0]);
        }
    }

    #[tokio::test]
    async fn a_refresh_token_in_a_malformed_answer_is_revoked() {
        for body in malformed_answers() {
            for status in [200, 400] {
                let fake = FakeIssuer::start().await;
                fake.token_answers(vec![ResponseTemplate::new(200).set_body_json(&body)])
                    .await;
                fake.revocation_answers(vec![status]).await;
                let error = attempt(&fake, &Scanner::empty()).await.err().unwrap();
                check_error(&error);
                assert_eq!(error, TokenError::Malformed);
                let forms = fake.revocation_bodies().await;
                assert_eq!(forms.len(), 1);
                check_revocation(&forms[0]);
            }
        }

        let fake = FakeIssuer::start().await;
        fake.token_answers(vec![
            ResponseTemplate::new(200).set_body_json(json!({"access_token": ACCESS})),
            fake.grant(json!({}), "fake-scope"),
            ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})),
            ResponseTemplate::new(500),
        ])
        .await;
        let scanner = Scanner::empty();
        assert!(matches!(
            attempt(&fake, &scanner).await,
            Err(TokenError::Malformed)
        ));
        attempt(&fake, &scanner).await.unwrap();
        assert!(matches!(
            attempt(&fake, &scanner).await,
            Err(TokenError::Refused(Refusal::InvalidGrant))
        ));
        assert!(matches!(
            attempt(&fake, &scanner).await,
            Err(TokenError::Transient(_))
        ));
        assert!(fake.revocation_bodies().await.is_empty());
    }

    #[test]
    fn the_leftover_holder_cannot_be_printed_or_copied() {
        let source = include_str!("token.rs").replace("\r\n", "\n");
        let (code, _) = source.rsplit_once("#[cfg(test)]\nmod tests").unwrap();
        let (before, _) = code.split_once("pub(crate) struct Leftover").unwrap();
        let mut lines = before
            .lines()
            .rev()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        assert!(lines.next().unwrap().starts_with("#[must_use"));
        assert!(!lines.next().unwrap().starts_with("#["));
        assert!(!code.contains("for Leftover"));

        let (_, request) = code.split_once("async fn request(").unwrap();
        let (request, _) = request.split_once("fn ").unwrap_or((request, ""));
        let literals = code.match_indices("Leftover {").filter(|(offset, _)| {
            let prefix = code[..*offset].trim_end();
            !prefix.ends_with("struct") && !prefix.ends_with("impl")
        });
        assert!(request.contains("Leftover {"));
        assert_eq!(literals.count(), request.matches("Leftover {").count());
    }

    #[tokio::test]
    async fn the_earliest_refresh_time_is_read_in_either_form_or_left_out() {
        let fake = FakeIssuer::start().await;
        let time: Timestamp = "2023-11-14T22:13:20Z".parse().unwrap();
        let cases = [
            (json!({"earliest_refresh_at": 1_700_000_000}), Some(time)),
            (
                json!({"earliest_refresh_at": "2023-11-14T22:13:20Z"}),
                Some(time),
            ),
            (
                json!({"earliest_refresh_at": "2023-11-14T23:13:20+01:00"}),
                Some(time),
            ),
            (json!({}), None),
            (json!({"earliest_refresh_at": true}), None),
            (json!({"earliest_refresh_at": "not a time"}), None),
            (
                json!({"earliest_refresh_at": "2023-11-14T22:13:20UTC"}),
                None,
            ),
            (json!({"earliest_refresh_at": 1.5}), None),
            (json!({"earliest_refresh_at": i64::MAX}), None),
            (json!({"earliest_refresh_at": u64::MAX}), None),
        ];
        let answers = cases
            .iter()
            .map(|(extra, _)| fake.grant_with(json!({}), "fake-scope", extra.clone()))
            .collect();
        fake.token_answers(answers).await;
        for (i, (_, expected)) in cases.into_iter().enumerate() {
            let grant = attempt(&fake, &Scanner::empty()).await.unwrap();
            assert_eq!(grant.earliest_refresh_at, expected);
            assert!(grant.access_token.expose_secret() == format!("fake-access-{}", i + 1));
        }
    }

    #[tokio::test]
    async fn revocation_retries_a_5xx_three_times_then_gives_up() {
        use Revoked::*;
        let token = SecretString::from(REFRESH);
        let wait = Duration::from_millis(1);
        for (answers, expected) in [
            (vec![503, 503, 200], Yes),
            (vec![503; 4], No),
            (vec![400], No),
            (vec![302], No),
            (vec![200], Yes),
        ] {
            let fake = FakeIssuer::start().await;
            let count = answers.len();
            fake.revocation_answers(answers).await;
            assert_eq!(
                revoke_with(&fake.client(), &token, CLIENT, wait).await,
                expected
            );
            let forms = fake.revocation_bodies().await;
            assert_eq!(forms.len(), count);
            for form in forms {
                check_revocation(&form);
            }
        }
        let fake = FakeIssuer::start().await;
        fake.revocation_response(ResponseTemplate::new(200).set_body_string("already invalid"))
            .await;
        assert_eq!(revoke(&fake.client(), &token, CLIENT).await, Yes);
        assert_eq!(fake.revocation_bodies().await.len(), 1);

        // Only the status matters, even if the body exceeds the token response limit.
        let oversized = FakeIssuer::start().await;
        for status in [503, 200] {
            oversized
                .revocation_response(ResponseTemplate::new(status).set_body_bytes(vec![0; 65537]))
                .await;
        }
        assert_eq!(
            revoke_with(&oversized.client(), &token, CLIENT, wait).await,
            Yes
        );
        assert_eq!(oversized.revocation_bodies().await.len(), 2);

        // Serve discovery once, then shut down each connection without an HTTP response.
        // Count the connections directly, without relying on elapsed backoff time.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let uri = format!("http://{}", listener.local_addr().unwrap());
        let client = IssuerClient::new(Issuer::fake(&uri)).unwrap();
        let document = fake.discovery().to_string().replace(&fake.uri(), &uri);
        let serve = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{document}",
                document.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        };
        let (discovery, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(client.discover(), serve)
        })
        .await
        .unwrap();
        discovery.unwrap();
        let request = revoke_with(&client, &token, CLIENT, wait);
        tokio::pin!(request);
        let mut attempts = 0;
        let result = loop {
            tokio::select! {
                result = &mut request => break result,
                connection = listener.accept() => {
                    drop(connection.unwrap());
                    attempts += 1;
                }
            }
        };
        assert_eq!(result, No);
        assert_eq!(attempts, 4);
        drop(listener);
        assert_eq!(revoke_with(&client, &token, CLIENT, wait).await, No);
    }
}
