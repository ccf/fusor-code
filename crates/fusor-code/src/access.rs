//! OpenAI access for one launch. Selection uses only the person's inputs and
//! the local sign-in snapshot. It never opens a provider or falls back on error.

use std::path::Path;
use std::sync::Arc;

use fusor_config::{ConfigPaths, OpenAiAuthChoice, OpenAiSettings};
use fusor_protocol::Timestamp;
use fusor_secrets::Scanner;

use crate::launch::OpenedPlan;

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
    None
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    ChatGpt,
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
}

impl Selection {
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

impl SelectError {
    pub fn message(&self, paths: &ConfigPaths) -> String {
        let settings_file = || {
            let dir = if paths.fusor_dir == paths.home.join(".fusor") {
                Path::new("~/.fusor")
            } else {
                &paths.fusor_dir
            };
            fusor_tui::shown_safely(&dir.join("settings.json").display().to_string())
        };
        match self {
            Self::Unreadable(remedy) => remedy.clone(),
            Self::InvalidAuth => format!(
                r#"providers.openai.auth in {} must be "chatgpt" or "apiKey"."#,
                settings_file()
            ),
            Self::UnreadableSettings => format!(
                "Could not load {}. Fix it or pass --openai-auth chatgpt or --openai-auth api-key.",
                settings_file()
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
    let (access, reason) = match (flag, home.auth) {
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
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    use super::*;
    use fusor_config::{StdFs, TrustState, load_settings};

    fn signed_in() -> Snapshot {
        Snapshot {
            state: SignIn::SignedIn,
            sub: Some("test-sub".into()),
            plan_usage: true,
            usable_client: true,
            ..Snapshot::missing()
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

    #[test]
    fn unreadable_home_settings_stop_automatic_access_with_or_without_a_sign_in() {
        let (_home, fs, paths) = home_settings();
        let file = paths.fusor_dir.join("settings.json");
        let check = || {
            let (settings, report) = load_settings(&paths, &fs, TrustState::Untrusted, None);
            assert_eq!(report.file_errors.len(), 1);
            assert_eq!(report.file_errors[0].0, file);
            let home = settings.openai_settings();
            assert_eq!(home.auth, OpenAiAuthChoice::Unreadable);
            for snapshot in [signed_in(), Snapshot::missing()] {
                let error = select(None, home, Ok(snapshot), true)
                    .err()
                    .expect("must stop");
                let message = error.message(&paths);
                assert!(message.contains("~/.fusor/settings.json"));
                assert!(message.contains("Fix") && message.contains("--openai-auth"));
            }
            assert!(home.base_url_set);
            for flag in [Access::ApiKey, Access::ChatGpt] {
                let selected = select(Some(flag), home, Ok(signed_in()), true).unwrap();
                assert_eq!(selected.access, Some(flag));
                assert!(selected.base_url_set);
                assert!(selected.launch_sub().is_none());
            }
        };
        for text in [
            r#"{"providers":{"openai":{"auth":"apiKey"}},}"#,
            r#"{"providers":{"openai":{"auth":"chatgpt"}},}"#,
            "[]",
        ] {
            fs::write(&file, text).unwrap();
            check();
        }
        fs::write(&file, "{}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        check();
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        check();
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
