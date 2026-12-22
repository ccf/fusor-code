//! OpenAI access for one launch. Selection uses only the person's inputs and
//! the local sign-in snapshot. Preparation checks the selected plan separately.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use fusor_config::{ConfigPaths, OpenAiAuthChoice, OpenAiSettings};
use fusor_protocol::{ErrorClass, ModelRef, ProviderId, Timestamp};
use fusor_provider::pairing::PlanModels;
use fusor_provider::{Provider, ProviderError};
use fusor_secrets::Scanner;

use crate::headless::ProviderKeys;
use crate::launch::OpenedPlan;
use crate::output::SignInFix;

pub(crate) trait Backend: Send + Sync {
    fn snapshot(&self, dir: &Path, scanner: &Scanner) -> Result<Snapshot, String>;

    fn open_plan(
        &self,
        dir: &Path,
        scanner: &Arc<Scanner>,
        sub: &str,
        base_url_set: bool,
    ) -> Result<OpenedPlan, String>;
}

pub(crate) fn installed() -> Option<Arc<dyn Backend>> {
    let backend: Arc<dyn Backend> = Arc::new(crate::chatgpt::bridge::Bridge);
    #[cfg(all(feature = "test-rig", debug_assertions))]
    let backend = crate::signin_rig::install(backend);
    Some(backend)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignIn {
    Missing,
    None,
    SignedIn,
    Ended,
    SignedOut,
}

/// The account can outlive its grant. Only a signed-in record can grant usage.
pub(crate) struct Snapshot {
    pub state: SignIn,
    pub sub: Option<String>,
    pub email: Option<String>,
    pub plan_usage: bool,
    pub usable_client: bool,
    pub refresh_issued_at: Option<Timestamp>,
}

impl Snapshot {
    pub fn missing() -> Self {
        Self {
            state: SignIn::Missing,
            sub: None,
            email: None,
            plan_usage: false,
            usable_client: false,
            refresh_issued_at: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Access {
    #[value(name = "chatgpt")]
    ChatGpt,
    #[value(name = "api-key")]
    ApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    Flag,
    Setting,
    SignIn,
    NoSignIn,
    NoCredentials,
}

pub(crate) struct Selection {
    pub access: Option<Access>,
    pub reason: Reason,
    pub has_key: bool,
    pub base_url_set: bool,
    pub snapshot: Snapshot,
    ignored_settings: bool,
    models: Option<Result<(Vec<String>, Scanner), String>>,
}

const LIST_FAILED: &str = "Could not check the ChatGPT plan model list. Try again later.";

fn safe_slug(id: &str, scanner: &Scanner) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
        && scanner.scan(id).is_empty()
}

/// Project a launch without a run flag using only the local sign-in record.
pub(crate) fn for_launch(
    paths: &ConfigPaths,
    keys: &ProviderKeys,
    scanner: &Scanner,
    home: impl FnOnce() -> OpenAiSettings,
) -> Result<Selection, String> {
    with_backend(paths, keys, scanner, None, home(), installed().as_deref())
}

pub(crate) fn with_backend(
    paths: &ConfigPaths,
    keys: &ProviderKeys,
    scanner: &Scanner,
    flag: Option<Access>,
    home: OpenAiSettings,
    backend: Option<&dyn Backend>,
) -> Result<Selection, String> {
    let backend = backend.ok_or("No OpenAI access backend installed.")?;
    select(
        flag,
        home,
        backend.snapshot(&paths.fusor_dir, scanner),
        keys.get(ProviderId::OpenAi).is_some(),
    )
    .map_err(|e| e.message(paths))
}

impl Selection {
    pub fn settings_warning(&self, paths: &ConfigPaths) -> Option<String> {
        self.ignored_settings.then(|| {
            format!(
                "warning: could not read {}. Ignoring its settings.",
                settings_file(paths)
            )
        })
    }

    /// Failed checks stay on the selection for a later /model. Only hand
    /// a checked client to launch, even when neither initial role is direct.
    pub async fn open_checked(
        &mut self,
        backend: &dyn Backend,
        dir: &Path,
        scanner: &Arc<Scanner>,
    ) -> Option<OpenedPlan> {
        let sub = self.launch_sub()?;
        let opened = match backend.open_plan(dir, scanner, sub, self.base_url_set) {
            Ok(opened) => opened,
            Err(reason) => {
                self.models = Some(Err(reason));
                return None;
            }
        };
        self.check_models(opened.provider.as_ref(), scanner, || {
            backend.snapshot(dir, scanner)?;
            Ok(opened.source.sign_in_fix())
        })
        .await;
        if matches!(self.models, Some(Ok(_))) {
            Some(opened)
        } else {
            crate::headless::finish_plan(Some(opened.source)).await;
            None
        }
    }

    pub fn blocked_reason(&self) -> Option<String> {
        self.local_stop()
            .map(|stop| stop_text(stop, self.has_key))
            .or_else(|| self.models.as_ref()?.as_ref().err().cloned())
    }

    pub fn label(&self) -> fusor_tui::OpenAiLabel {
        use fusor_tui::OpenAiLabel::*;
        match self.access {
            Some(Access::ChatGpt) => Plan,
            Some(Access::ApiKey)
                if matches!(self.snapshot.state, SignIn::SignedIn | SignIn::Ended) =>
            {
                Key
            }
            _ => Plain,
        }
    }

    pub fn uses_plan(&self, provider: ProviderId) -> bool {
        provider == ProviderId::OpenAi && self.access == Some(Access::ChatGpt)
    }

    /// Keep the payer selected at launch even when a spare key exists.
    pub fn payer(&self, provider: ProviderId) -> fusor_protocol::Access {
        if self.uses_plan(provider) {
            fusor_protocol::Access::Plan
        } else {
            fusor_protocol::Access::Metered
        }
    }

    pub fn available(&self, keys: &ProviderKeys) -> BTreeSet<ProviderId> {
        let mut available = keys.available();
        // Even a blocked plan must win the direct pairing before it stops.
        if self.uses_plan(ProviderId::OpenAi) {
            available.insert(ProviderId::OpenAi);
        }
        available
    }

    pub fn plan_unchecked(&self) -> bool {
        self.launch_sub().is_some() && self.models.is_none()
    }

    /// Check the scanned client once per launch. Keep failures too, so that a
    /// later role or a new answer cannot turn a refusal into a different payer.
    /// On SignInEnded the caller supplies the source's fix or the store's own error.
    pub async fn check_models(
        &mut self,
        provider: &dyn Provider,
        scanner: &Scanner,
        ended: impl FnOnce() -> Result<SignInFix, String>,
    ) {
        if self.plan_unchecked() {
            if provider.access() != fusor_provider::Access::Plan {
                self.models = Some(Err(LIST_FAILED.into()));
                return;
            }
            self.record_models(provider.check().await, scanner, ended);
        }
    }

    fn record_models(
        &mut self,
        result: Result<Option<Vec<String>>, ProviderError>,
        scanner: &Scanner,
        ended: impl FnOnce() -> Result<SignInFix, String>,
    ) {
        self.models = Some(match result {
            Ok(Some(mut ids)) => {
                let empty = ids.is_empty();
                ids.retain(|id| safe_slug(id, scanner));
                if !empty && ids.is_empty() {
                    Err(LIST_FAILED.into())
                } else {
                    Ok((ids, scanner.clone()))
                }
            }
            Err(e) if e.class == ErrorClass::PlanLimit => Err(
                "ChatGPT plan limit reached. Manage usage: https://chatgpt.com/settings/usage."
                    .into(),
            ),
            Err(e) if e.class == ErrorClass::SignInEnded => Err(match ended() {
                Err(remedy) => remedy,
                Ok(SignInFix::Reconsent) => stop_text(Stop::NoUsage, self.has_key),
                Ok(SignInFix::OtherAccount) => {
                    "The ChatGPT account changed. Start a new session.".into()
                }
                Ok(SignInFix::Login) => stop_text(Stop::Ended, self.has_key),
            }),
            _ => Err(LIST_FAILED.into()),
        });
    }

    /// Distinguish a known omission from a failed list check. Neither
    /// allows a role on the selected plan to use a spare key.
    pub fn plan_omits(&self, model: &ModelRef) -> bool {
        self.uses_plan(model.provider)
            && matches!(&self.models, Some(Ok((ids, scanner))) if safe_slug(&model.model, scanner) && !ids.contains(&model.model))
    }

    /// The plan's list as suggestions see it, with a failed check kept apart from a short list.
    pub fn plan_models(&self) -> PlanModels<'_> {
        if !self.uses_plan(ProviderId::OpenAi) {
            return PlanModels::Unused;
        }
        match &self.models {
            Some(Ok((ids, _))) if self.local_stop().is_none() => PlanModels::Listed(ids),
            _ => PlanModels::Failed,
        }
    }

    /// A report can check the grant and the requested name locally. Launch
    /// must also verify that the plan lists this exact ID in `check_role`.
    pub fn check_role_offline(&self, model: &ModelRef, scanner: &Scanner) -> Result<(), String> {
        if !self.uses_plan(model.provider) {
            return Ok(());
        }
        if let Some(stop) = self.local_stop() {
            return Err(stop_text(stop, self.has_key));
        }
        if !safe_slug(&model.model, scanner) {
            return Err("The requested ChatGPT plan model name is not valid.".into());
        }
        Ok(())
    }

    pub fn check_role(&self, role: &str, model: &ModelRef) -> Result<(), String> {
        if !self.uses_plan(model.provider) {
            return Ok(());
        }
        let Some(Ok((ids, scanner))) = &self.models else {
            return Err(self.blocked_reason().unwrap_or_else(|| LIST_FAILED.into()));
        };
        self.check_role_offline(model, scanner)?;
        let slug = &model.model;
        if ids.contains(slug) {
            return Ok(());
        }
        let list = if ids.is_empty() {
            "none".into()
        } else {
            // The scanner can learn more secrets after the list was read.
            let shown: Vec<_> = ids
                .iter()
                .map(String::as_str)
                .filter(|id| scanner.scan(id).is_empty())
                .collect();
            if shown.is_empty() {
                return Err(LIST_FAILED.into());
            }
            shown.join(", ")
        };
        Err(format!(
            "Your ChatGPT plan does not list {role} {slug}. Available models: {list}."
        ))
    }

    pub fn launch_sub(&self) -> Option<&str> {
        if self.access == Some(Access::ChatGpt)
            && self.snapshot.state == SignIn::SignedIn
            && self.snapshot.plan_usage
            && self.snapshot.usable_client
            && !self.base_url_set
        {
            self.snapshot.sub.as_deref()
        } else {
            None
        }
    }
}

pub(crate) enum Stop {
    Missing,
    Ended,
    NoUsage,
    BaseUrl,
}

impl Selection {
    pub fn local_stop(&self) -> Option<Stop> {
        if self.access != Some(Access::ChatGpt) {
            return None;
        }
        match self.snapshot.state {
            SignIn::Missing | SignIn::None | SignIn::SignedOut => Some(Stop::Missing),
            SignIn::Ended => Some(Stop::Ended),
            SignIn::SignedIn if !self.snapshot.usable_client => Some(Stop::Ended),
            SignIn::SignedIn if !self.snapshot.plan_usage => Some(Stop::NoUsage),
            SignIn::SignedIn if self.base_url_set => Some(Stop::BaseUrl),
            SignIn::SignedIn => None,
        }
    }
}

pub(crate) fn key_clause(has_key: bool) -> &'static str {
    if has_key {
        ", or pass --openai-auth api-key to use your API key."
    } else {
        "."
    }
}

pub(crate) fn stop_text(reason: Stop, has_key: bool) -> String {
    let line = match reason {
        Stop::Missing => "No ChatGPT sign-in. Run fusor login",
        Stop::Ended => "ChatGPT sign-in ended. Run fusor login",
        Stop::NoUsage => "ChatGPT sign-in does not include plan usage. Run fusor login --reconsent",
        Stop::BaseUrl => {
            let set = if has_key {
                ""
            } else {
                "set an OpenAI API key and "
            };
            return format!(
                "providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting, or {set}pass --openai-auth api-key to keep the gateway on the key."
            );
        }
    };
    format!("{line}{}", key_clause(has_key))
}

#[derive(Debug)]
pub(crate) enum SelectError {
    Unreadable(String),
    InvalidAuth,
    UnreadableSettings,
}

fn settings_file(paths: &ConfigPaths) -> String {
    let dir = if paths.fusor_dir == paths.home.join(".fusor") {
        Path::new("~/.fusor")
    } else {
        &paths.fusor_dir
    };
    fusor_tui::shown_safely(&dir.join("settings.json").display().to_string())
}

impl SelectError {
    pub fn message(&self, paths: &ConfigPaths) -> String {
        match self {
            Self::Unreadable(remedy) => remedy.clone(),
            Self::InvalidAuth => format!(
                r#"providers.openai.auth in {} must be "chatgpt" or "apiKey"."#,
                settings_file(paths)
            ),
            Self::UnreadableSettings => format!(
                "Could not load {}. Fix it or pass --openai-auth chatgpt or --openai-auth api-key.",
                settings_file(paths)
            ),
        }
    }
}

/// A forced choice stays selected even when its credential is unavailable.
/// `has_key` is the presence of OpenAI in the launch's real provider keys.
pub(crate) fn select(
    flag: Option<Access>,
    home: OpenAiSettings,
    snapshot: Result<Snapshot, String>,
    has_key: bool,
) -> Result<Selection, SelectError> {
    let snapshot = snapshot.map_err(SelectError::Unreadable)?;
    // Even an ended or signed-out record means the file may say who pays.
    let ignored_settings =
        home.auth == OpenAiAuthChoice::Unreadable && snapshot.state == SignIn::Missing;
    let auth = if ignored_settings {
        OpenAiAuthChoice::Auto
    } else {
        home.auth
    };
    let (access, reason) = match (flag, auth) {
        (Some(choice), _) => (Some(choice), Reason::Flag),
        (_, OpenAiAuthChoice::ChatGpt) => (Some(Access::ChatGpt), Reason::Setting),
        (_, OpenAiAuthChoice::ApiKey) => (Some(Access::ApiKey), Reason::Setting),
        (_, OpenAiAuthChoice::Invalid) => return Err(SelectError::InvalidAuth),
        (_, OpenAiAuthChoice::Unreadable) => return Err(SelectError::UnreadableSettings),
        (_, OpenAiAuthChoice::Auto) => match snapshot.state {
            SignIn::SignedIn | SignIn::Ended => (Some(Access::ChatGpt), Reason::SignIn),
            _ if has_key => (Some(Access::ApiKey), Reason::NoSignIn),
            _ => (None, Reason::NoCredentials),
        },
    };
    Ok(Selection {
        access,
        reason,
        has_key,
        base_url_set: home.base_url_set,
        snapshot,
        ignored_settings,
        models: None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    use super::*;
    use fusor_config::{StdFs, TrustState, load_settings};

    pub(crate) fn signed_in() -> Snapshot {
        Snapshot {
            state: SignIn::SignedIn,
            sub: Some("test-sub".into()),
            plan_usage: true,
            usable_client: true,
            ..Snapshot::missing()
        }
    }

    pub(crate) fn scripted(snapshot: Snapshot, has_key: bool, list: &[&str]) -> Selection {
        let mut s = select(None, Default::default(), Ok(snapshot), has_key).unwrap();
        s.record_models(
            Ok(Some(list.iter().map(|s| s.to_string()).collect())),
            &Scanner::empty(),
            || unreachable!(),
        );
        s
    }

    /// A sign-in whose plan list could not be read.
    pub(crate) fn failed(snapshot: Snapshot, has_key: bool) -> Selection {
        let mut s = select(None, Default::default(), Ok(snapshot), has_key).unwrap();
        s.record_models(Ok(None), &Scanner::empty(), || unreachable!());
        s
    }

    fn direct(slug: &str) -> ModelRef {
        ModelRef {
            provider: ProviderId::OpenAi,
            model: slug.into(),
        }
    }

    fn selected(has_key: bool) -> Selection {
        select(None, OpenAiSettings::default(), Ok(signed_in()), has_key).unwrap()
    }

    #[test]
    fn the_launch_stop_offers_the_key_only_when_one_is_present() {
        use crate::{credentials, headless::provider_keys};
        use ProviderId::OpenAi;
        let (_home, _, paths) = home_settings();
        let lead = direct("gpt-6-luna");
        for (environment, saved, present) in [
            (Some("fake-env-key"), "", true),
            (None, "fake-file-key", true),
            (Some(""), "", false),
            (None, "", false),
        ] {
            let env = environment
                .map(|k| ("OPENAI_API_KEY".into(), k.into()))
                .into_iter()
                .collect();
            credentials::store(
                &paths.fusor_dir,
                &credentials::Keys([(OpenAi, saved.into())].into()),
            )
            .unwrap();
            let keys = provider_keys(&env, &credentials::load(&paths.fusor_dir).unwrap());
            let key = keys.get(OpenAi).is_some();
            assert_eq!(key, present);
            let suffix = if present {
                ", or pass --openai-auth api-key to use your API key."
            } else {
                "."
            };
            let mut ended = signed_in();
            ended.state = SignIn::Ended;
            let mut dropped = signed_in();
            dropped.usable_client = false;
            let mut withdrawn = signed_in();
            withdrawn.plan_usage = false;
            let login = "ChatGPT sign-in ended. Run fusor login";
            for (snapshot, text) in [
                (Snapshot::missing(), "No ChatGPT sign-in. Run fusor login"),
                (ended, login),
                (dropped, login),
                (
                    withdrawn,
                    "ChatGPT sign-in does not include plan usage. Run fusor login --reconsent",
                ),
            ] {
                let s =
                    select(Some(Access::ChatGpt), Default::default(), Ok(snapshot), key).unwrap();
                assert_eq!(s.check_role("lead", &lead), Err(format!("{text}{suffix}")));
            }
            let mut s = selected(key);
            s.base_url_set = true;
            let set = if present {
                ""
            } else {
                "set an OpenAI API key and "
            };
            assert_eq!(
                s.check_role("lead", &lead),
                Err(format!(
                    "providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting, or {set}pass --openai-auth api-key to keep the gateway on the key."
                ))
            );
        }
    }

    #[tokio::test]
    async fn plan_access_with_any_base_url_set_refuses_to_launch() {
        use serde_json::json;
        let (home, fs, mut paths) = home_settings();
        paths.project_root = home.path().join("repo");
        let folder = paths.project_root.join(".fusor");
        std::fs::create_dir_all(&folder).unwrap();
        let model = direct("gpt-6-luna");
        let gateway = |url| json!({"providers":{"openai":{"baseUrl":url}}});
        for url in [
            json!(false),
            json!(null),
            json!("?"),
            json!("https://api.openai.com"),
            json!("https://example.test"),
        ] {
            for personal in [true, false] {
                for (dir, set) in [(&paths.fusor_dir, personal), (&folder, !personal)] {
                    let value = if set {
                        gateway(url.clone())
                    } else {
                        json!({"providers":{"openai":{}}})
                    };
                    std::fs::write(dir.join("settings.json"), value.to_string()).unwrap();
                }
                let settings = load_settings(&paths, &fs, TrustState::Trusted, None).0;
                let mut s =
                    select(None, settings.openai_settings(), Ok(signed_in()), true).unwrap();
                assert_eq!(s.launch_sub().is_none(), personal);
                if personal {
                    let client = fusor_agent::FakeProvider::default()
                        .with_id(ProviderId::OpenAi)
                        .on_plan();
                    s.check_models(&client, &Scanner::empty(), || unreachable!())
                        .await;
                    assert_eq!(
                        s.check_role("lead", &model),
                        Err(stop_text(Stop::BaseUrl, true))
                    );
                    assert!(s.models.is_none());
                }
            }
        }
    }

    async fn list_server(body: serde_json::Value) -> (wiremock::MockServer, Arc<dyn Provider>) {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let url = Some(server.uri().parse().unwrap());
        let client =
            crate::launch::build_provider(ProviderId::OpenAi, url, "fake-list-key".into(), false)
                .unwrap();
        (server, client)
    }

    #[tokio::test]
    async fn only_a_plan_provider_can_supply_the_list() {
        let scanner = Scanner::empty();
        let mut s = selected(true);
        let (server, client) = list_server(serde_json::json!({"data":[{"id":"gpt-6-luna"}]})).await;
        s.check_models(client.as_ref(), &scanner, || unreachable!())
            .await;
        assert!(server.received_requests().await.unwrap().is_empty());
        assert_eq!(
            s.check_role("lead", &direct("gpt-6-luna")),
            Err(LIST_FAILED.into())
        );
        for plan in [true, false] {
            let fake = fusor_agent::FakeProvider::default().with_id(ProviderId::OpenAi);
            let provider = if plan { fake.on_plan() } else { fake };
            let mut s = selected(true);
            s.check_models(&provider, &scanner, || unreachable!()).await;
            assert!(matches!(s.models, Some(Err(e)) if e == LIST_FAILED));
            assert!(provider.requests().is_empty());
        }
    }

    #[tokio::test]
    async fn both_list_shapes_are_checked_once_for_both_roles() {
        use serde_json::json;
        let fake = fusor_agent::FakeProvider::default()
            .with_id(ProviderId::OpenAi)
            .on_plan();
        for body in [
            json!({"data":[{"id":"gpt-6-luna"}],"models":[{"slug":"hidden","visibility":"list"}]}),
            json!({"models":[{"slug":"gpt-6-luna","visibility":"list"},{"slug":"hidden","visibility":"hide"}]}),
        ] {
            // Exercise the common wire reader separately from the plan-only access gate.
            let (server, client) = list_server(body).await;
            let mut s = selected(true);
            let scanner = Scanner::empty();
            s.record_models(client.check().await, &scanner, || unreachable!());
            s.check_models(&fake, &scanner, || unreachable!()).await;
            s.check_role("lead", &direct("gpt-6-luna")).unwrap();
            let reason =
                "Your ChatGPT plan does not list sidekick hidden. Available models: gpt-6-luna.";
            assert_eq!(
                s.check_role("sidekick", &direct("hidden")),
                Err(reason.into())
            );
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
        }
    }

    #[test]
    fn a_model_the_plan_does_not_list_stops_launch_with_the_list() {
        for (ids, name) in [
            (&["gpt-6"][..], "gpt-6-luna"),
            (&["gpt-6-luna"], "gpt-6"),
            (&["GPT-6-Luna"], "gpt-6-luna"),
            (&[], "gpt-6"),
        ] {
            let s = scripted(signed_in(), true, ids);
            let list = ids.first().copied().unwrap_or("none");
            let reason =
                format!("Your ChatGPT plan does not list lead {name}. Available models: {list}.");
            assert_eq!(s.check_role("lead", &direct(name)), Err(reason));
        }
    }

    #[test]
    fn invalid_requests_and_bad_list_entries_have_distinct_remedies() {
        let scanner = Scanner::empty();
        scanner.learn("test", "private-model-id");
        for bad in ["bad\nslug", &"a".repeat(129), "private-model-id", ""] {
            let mut s = selected(true);
            let mut load = |ids: &[&str]| {
                s.record_models(
                    Ok(Some(ids.iter().map(|s| s.to_string()).collect())),
                    &scanner,
                    || unreachable!(),
                );
                s.check_role("lead", &direct("other"))
            };
            assert_eq!(load(&[bad]), Err(LIST_FAILED.into()));
            assert_eq!(
                load(&["z", bad, "a"]),
                Err("Your ChatGPT plan does not list lead other. Available models: z, a.".into())
            );
            s.check_role("lead", &direct("z")).unwrap();
            assert_eq!(
                s.check_role("lead", &direct(bad)),
                Err("The requested ChatGPT plan model name is not valid.".into())
            );
        }
    }

    #[test]
    fn list_errors_never_become_key_failures_or_expose_the_response() {
        use ErrorClass::{Dropped, PlanLimit, SignInEnded};
        use SignInFix::{Login, OtherAccount, Reconsent};
        let lead = direct("gpt-6-luna");
        let limit = "ChatGPT plan limit reached. Manage usage: https://chatgpt.com/settings/usage.";
        let changed = "The ChatGPT account changed. Start a new session.";
        let remedy = "test record: error reading the file";
        for (class, fix, expected) in [
            (Dropped, Ok(Login), LIST_FAILED.into()),
            (PlanLimit, Ok(Login), limit.into()),
            (SignInEnded, Ok(Login), stop_text(Stop::Ended, true)),
            (SignInEnded, Ok(Reconsent), stop_text(Stop::NoUsage, true)),
            (SignInEnded, Ok(OtherAccount), changed.into()),
            (SignInEnded, Err(remedy.into()), remedy.into()),
        ] {
            let mut s = selected(true);
            let error = ProviderError {
                class,
                status: None,
                message: "private".into(),
                usage: None,
            };
            s.record_models(Err(error), &Scanner::empty(), || fix);
            assert_eq!(s.check_role("lead", &lead), Err(expected));
        }
    }

    fn home_settings() -> (tempfile::TempDir, StdFs, ConfigPaths) {
        let home = tempfile::TempDir::new().unwrap();
        let env = [("HOME".into(), home.path().display().to_string())].into();
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, home.path(), &fs);
        paths.managed_dir = None;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&paths.fusor_dir)
            .unwrap();
        (home, fs, paths)
    }

    fn with_unreadable_home_settings(check: impl Fn(&ConfigPaths, OpenAiSettings)) {
        let (_home, fs, paths) = home_settings();
        let file = paths.fusor_dir.join("settings.json");
        let load = || {
            let (settings, report) = load_settings(&paths, &fs, TrustState::Untrusted, None);
            assert_eq!(report.file_errors.len(), 1);
            assert_eq!(report.file_errors[0].0, file);
            let home = settings.openai_settings();
            assert_eq!(home.auth, OpenAiAuthChoice::Unreadable);
            assert!(home.base_url_set);
            check(&paths, home);
        };
        for text in [
            r#"{"providers":{"openai":{"auth":"apiKey"}},}"#,
            r#"{"providers":{"openai":{"auth":"chatgpt"}},}"#,
            "[]",
        ] {
            fs::write(&file, text).unwrap();
            load();
        }
        fs::write(&file, "{}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        load();
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        load();
    }

    #[test]
    fn unreadable_home_settings_warn_without_a_sign_in_record() {
        with_unreadable_home_settings(|paths, home| {
            for (has_key, access, reason) in [
                (true, Some(Access::ApiKey), Reason::NoSignIn),
                (false, None, Reason::NoCredentials),
            ] {
                let selected = select(None, home, Ok(Snapshot::missing()), has_key).unwrap();
                assert_eq!((selected.access, selected.reason), (access, reason));
                assert_eq!(
                    selected.settings_warning(paths).as_deref(),
                    Some("warning: could not read ~/.fusor/settings.json. Ignoring its settings.")
                );
            }
        });
    }

    #[test]
    fn unreadable_home_settings_stop_automatic_access_with_any_sign_in_record() {
        with_unreadable_home_settings(|paths, home| {
            for snapshot in [
                signed_in(),
                Snapshot {
                    state: SignIn::Ended,
                    ..signed_in()
                },
                Snapshot {
                    state: SignIn::SignedOut,
                    ..signed_in()
                },
                Snapshot {
                    state: SignIn::None,
                    ..Snapshot::missing()
                },
                Snapshot {
                    plan_usage: false,
                    ..signed_in()
                },
                Snapshot {
                    usable_client: false,
                    ..signed_in()
                },
            ] {
                let error = select(None, home, Ok(snapshot), true)
                    .err()
                    .expect("must stop");
                assert!(matches!(error, SelectError::UnreadableSettings));
                let message = error.message(paths);
                assert!(message.contains("~/.fusor/settings.json"));
                assert!(message.contains("Fix") && message.contains("--openai-auth"));
            }
            for flag in [Access::ApiKey, Access::ChatGpt] {
                let selected = select(Some(flag), home, Ok(signed_in()), true).unwrap();
                assert_eq!(selected.access, Some(flag));
                assert!(selected.base_url_set);
                assert!(selected.launch_sub().is_none());
                assert!(selected.settings_warning(paths).is_none());
            }
            for flag in [None, Some(Access::ApiKey), Some(Access::ChatGpt)] {
                assert!(matches!(
                    select(flag, home, Err("damaged record".into()), true),
                    Err(SelectError::Unreadable(reason)) if reason == "damaged record"
                ));
            }
        });
    }

    #[test]
    fn a_sign_in_wins_over_a_key_and_the_setting_reverses_it() {
        use Access::{ApiKey, ChatGpt};
        let selected = select(None, OpenAiSettings::default(), Ok(signed_in()), true).unwrap();
        assert_eq!(selected.access, Some(ChatGpt));
        assert!(selected.launch_sub() == Some("test-sub"));
        assert_eq!(selected.reason, Reason::SignIn);
        assert!(!selected.base_url_set);
        assert!(selected.has_key);

        let (home, fs, mut paths) = home_settings();
        let setting = |value| {
            let json = serde_json::json!({"providers": {"openai": {"auth": value}}});
            fs::write(paths.fusor_dir.join("settings.json"), json.to_string()).unwrap();
            load_settings(&paths, &fs, TrustState::Untrusted, None)
                .0
                .openai_settings()
        };
        for (name, choice, opposite) in [("apiKey", ApiKey, ChatGpt), ("chatgpt", ChatGpt, ApiKey)]
        {
            let home = setting(name);
            let chosen = select(None, home, Ok(signed_in()), true).unwrap();
            assert_eq!(
                (chosen.access, chosen.reason),
                (Some(choice), Reason::Setting)
            );
            assert!(chosen.launch_sub() == (choice == ChatGpt).then_some("test-sub"));
            let forced = select(Some(opposite), home, Ok(signed_in()), true).unwrap();
            assert_eq!(
                (forced.access, forced.reason),
                (Some(opposite), Reason::Flag)
            );
            for flag in [None, Some(opposite)] {
                let missing = select(flag, home, Ok(Snapshot::missing()), false).unwrap();
                assert_eq!(missing.access, flag.or(Some(choice)));
                assert!(!missing.has_key && missing.launch_sub().is_none());
            }
            let flag = (choice != ChatGpt).then_some(ChatGpt);
            for snapshot in [
                Snapshot::missing(),
                Snapshot {
                    state: SignIn::Ended,
                    ..signed_in()
                },
            ] {
                let forced = select(flag, home, Ok(snapshot), true).unwrap();
                assert_eq!(forced.access, Some(ChatGpt));
                assert!(forced.has_key && forced.launch_sub().is_none());
            }
        }
        let mut gateway = setting("chatgpt");
        gateway.base_url_set = true;
        let blocked = select(None, gateway, Ok(signed_in()), true).unwrap();
        assert_eq!(blocked.access, Some(ChatGpt));
        assert!(blocked.base_url_set);
        assert!(blocked.launch_sub().is_none());
        let bad = setting("ChatGPT");
        let error = select(None, bad, Ok(signed_in()), true).err().unwrap();
        assert_eq!(
            error.message(&paths),
            r#"providers.openai.auth in ~/.fusor/settings.json must be "chatgpt" or "apiKey"."#
        );
        paths.fusor_dir = home.path().join("custom");
        assert_eq!(
            error.message(&paths),
            format!(
                r#"providers.openai.auth in {}/custom/settings.json must be "chatgpt" or "apiKey"."#,
                home.path().display()
            )
        );
        assert_eq!(
            select(Some(ApiKey), bad, Ok(signed_in()), true)
                .unwrap()
                .access,
            Some(ApiKey)
        );
    }
}
