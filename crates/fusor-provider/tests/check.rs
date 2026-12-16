//! `Provider::check`: the models a key can use, from each provider's free model-list or key
//! endpoint, served by a mock. No test calls a live API.

use fusor_protocol::ErrorClass;
use fusor_provider::Provider;
use fusor_provider::anthropic::AnthropicProvider;
use fusor_provider::openai::OpenAiProvider;
use fusor_provider::openrouter::OpenRouterProvider;
use secrecy::SecretString;
use serde_json::json;
use url::Url;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "test-key-for-check";

async fn serve(route: &str, auth: (&str, String), body: serde_json::Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(route))
        .and(header(auth.0, auth.1.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    // Anything else, a wrong key included, is refused as a bad key is.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "type": "error",
            "error": {"type": "authentication_error", "message": "invalid x-api-key"}
        })))
        .with_priority(10)
        .mount(&server)
        .await;
    server
}

fn url(server: &MockServer, suffix: &str) -> Url {
    Url::parse(&format!("{}{suffix}", server.uri())).unwrap()
}

fn plan_models() -> serde_json::Value {
    json!({"models": [
        {"slug": "gpt-6-luna", "display_name": "Luna", "visibility": "list"},
        {"slug": "hidden-one", "display_name": "H", "visibility": "hide"},
        {"slug": "no-visibility"}
    ]})
}

#[tokio::test]
async fn anthropic_check_lists_the_keys_models() {
    let server = serve(
        "/v1/models",
        ("x-api-key", KEY.to_owned()),
        json!({"data": [{"id": "claude-opus-5-5"}, {"id": "claude-haiku-5-5"}], "has_more": false}),
    )
    .await;
    let p = AnthropicProvider::new(url(&server, ""), SecretString::from(KEY));
    assert_eq!(
        p.check().await.unwrap(),
        Some(vec!["claude-opus-5-5".into(), "claude-haiku-5-5".into()])
    );
    let bad = AnthropicProvider::new(url(&server, ""), SecretString::from("wrong"));
    let e = bad.check().await.unwrap_err();
    assert_eq!(e.class, ErrorClass::Auth, "{e}");
    assert_eq!(e.status, Some(401));

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(plan_models()))
        .with_priority(1)
        .mount(&server)
        .await;
    assert_eq!(p.check().await.unwrap(), Some(vec![]));
}

#[tokio::test]
async fn openai_check_lists_the_keys_models() {
    let server = serve(
        "/v1/models",
        ("authorization", format!("Bearer {KEY}")),
        json!({"object": "list", "data": [{"id": "gpt-6-luna", "object": "model"}]}),
    )
    .await;
    let p = OpenAiProvider::new(url(&server, ""), SecretString::from(KEY));
    assert_eq!(p.check().await.unwrap(), Some(vec!["gpt-6-luna".into()]));
    let bad = OpenAiProvider::new(url(&server, ""), SecretString::from("wrong"));
    assert_eq!(bad.check().await.unwrap_err().class, ErrorClass::Auth);
}

#[tokio::test]
async fn the_model_list_reads_both_shapes() {
    let data = json!([{"id": "first"}, {"id": "second"}]);
    for (body, expected) in [
        (json!({"data": data}), vec!["first", "second"]),
        (plan_models(), vec!["gpt-6-luna"]),
        (
            json!({"data": data, "models": plan_models()["models"]}),
            vec!["first", "second"],
        ),
        (
            json!({"data": [], "models": plan_models()["models"]}),
            vec![],
        ),
        (
            json!({"data": null, "models": plan_models()["models"]}),
            vec!["gpt-6-luna"],
        ),
        (json!({}), vec![]),
    ] {
        let server = serve(
            "/v1/models",
            ("authorization", format!("Bearer {KEY}")),
            body,
        )
        .await;
        let p = OpenAiProvider::new(url(&server, ""), SecretString::from(KEY));
        assert_eq!(p.check().await.unwrap().unwrap(), expected);
    }
}

#[tokio::test]
async fn openrouter_check_tests_the_key_then_lists_models() {
    let server = serve(
        "/api/v1/key",
        ("authorization", format!("Bearer {KEY}")),
        json!({"data": {"label": "sk-or-v1-abc...", "limit": null}}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
            {"id": "anthropic/claude-opus-5.5"}, {"id": "openai/gpt-6-luna"}
        ]})))
        .mount(&server)
        .await;
    let p = OpenRouterProvider::new(url(&server, "/api"), SecretString::from(KEY), false);
    assert_eq!(
        p.check().await.unwrap(),
        Some(vec![
            "anthropic/claude-opus-5.5".into(),
            "openai/gpt-6-luna".into()
        ])
    );
    let bad = OpenRouterProvider::new(url(&server, "/api"), SecretString::from("wrong"), false);
    assert_eq!(bad.check().await.unwrap_err().class, ErrorClass::Auth);

    Mock::given(method("GET"))
        .and(path("/api/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(plan_models()))
        .with_priority(1)
        .mount(&server)
        .await;
    assert_eq!(p.check().await.unwrap(), Some(vec![]));
}

/// A server that answers one request with HTTP 200 and then hangs up partway through the
/// body it promised.
fn cut_off_server() -> Url {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
            line.clear();
        }
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n\
              {\"data\": [",
        );
        let _ = stream.shutdown(std::net::Shutdown::Both);
    });
    Url::parse(&format!("http://{addr}")).unwrap()
}

#[tokio::test]
async fn a_body_that_cannot_be_read_is_dropped_not_refused() {
    let p = AnthropicProvider::new(cut_off_server(), SecretString::from(KEY));
    let e = p.check().await.unwrap_err();
    assert_eq!(e.class, ErrorClass::Dropped, "{e}");
    assert_eq!(e.status, None, "{e}");
}
