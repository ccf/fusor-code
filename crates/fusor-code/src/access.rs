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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignIn {
    #[default]
    Missing,
    None,
    SignedIn,
    Ended,
    SignedOut,
}

/// The account can outlive its grant. Only a signed-in record can grant usage.
#[derive(Default)]
pub(crate) struct Snapshot {
    pub state: SignIn,
    pub sub: Option<String>,
    pub email: Option<String>,
    pub plan_usage: bool,
    pub usable_client: bool,
    pub refresh_issued_at: Option<Timestamp>,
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
    pub snapshot: Snapshot,
}

impl Selection {
    pub fn launch_sub(&self) -> Option<&str> {
        if self.access == Some(Access::ChatGpt) && self.snapshot.state == SignIn::SignedIn {
            self.snapshot.sub.as_deref()
        } else {
            None
        }
    }
}

#[derive(Debug)]
pub(crate) enum SelectError {
    Unreadable(String),
    InvalidAuth,
}

impl SelectError {
    pub fn message(&self, paths: &ConfigPaths) -> String {
        match self {
            Self::Unreadable(remedy) => remedy.clone(),
            Self::InvalidAuth => {
                let dir = if paths.fusor_dir == paths.home.join(".fusor") {
                    Path::new("~/.fusor")
                } else {
                    &paths.fusor_dir
                };
                format!(
                    r#"providers.openai.auth in {} must be "chatgpt" or "apiKey"."#,
                    fusor_tui::shown_safely(&dir.join("settings.json").display().to_string())
                )
            }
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
        snapshot,
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::DirBuilderExt;

    use super::*;
    use fusor_config::{StdFs, TrustState, load_settings};

    #[test]
    fn a_sign_in_wins_over_a_key_and_the_setting_reverses_it() {
        use Access::{ApiKey, ChatGpt};
        let signed_in = || Snapshot {
            state: SignIn::SignedIn,
            sub: Some("test-sub".into()),
            plan_usage: true,
            usable_client: true,
            ..Snapshot::default()
        };
        let selected = select(None, OpenAiSettings::default(), Ok(signed_in()), true).unwrap();
        assert_eq!(selected.access, Some(ChatGpt));
        assert_eq!(selected.launch_sub(), Some("test-sub"));
        assert_eq!(selected.reason, Reason::SignIn);
        assert!(selected.has_key);

        let home = tempfile::TempDir::new().unwrap();
        let env = [("HOME".into(), home.path().display().to_string())].into();
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, home.path(), &fs);
        paths.managed_dir = None;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&paths.fusor_dir)
            .unwrap();
        let setting = |value| {
            let json = serde_json::json!({"providers": {"openai": {"auth": value}}});
            std::fs::write(paths.fusor_dir.join("settings.json"), json.to_string()).unwrap();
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
            assert_eq!(
                chosen.launch_sub(),
                (choice == ChatGpt).then_some("test-sub")
            );
            let forced = select(Some(opposite), home, Ok(signed_in()), true).unwrap();
            assert_eq!(
                (forced.access, forced.reason),
                (Some(opposite), Reason::Flag)
            );
            for flag in [None, Some(opposite)] {
                let missing = select(flag, home, Ok(Snapshot::default()), false).unwrap();
                assert_eq!(missing.access, flag.or(Some(choice)));
                assert!(!missing.has_key && missing.launch_sub().is_none());
            }
        }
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
