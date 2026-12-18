//! Project only what launch and status need from the sign-in record.

use std::{fs, io, path::Path, sync::Arc};

use fusor_secrets::Scanner;

use super::store::{self, State, StoreError};
use crate::access::{Backend, SignIn, Snapshot};
use crate::launch::OpenedPlan;

pub(crate) struct Bridge;

/// Refuse automatic key selection if a record appeared since the missing read.
fn check_missing(dir: &Path) -> Result<Snapshot, String> {
    let path = store::path(dir);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Snapshot::missing()),
        Err(error) => Err(StoreError::Io { path, error }.to_string()),
        Ok(meta) if !meta.is_file() => Err(store::non_regular(dir, &meta).to_string()),
        Ok(_) => Err("The ChatGPT sign-in changed. Try again.".into()),
    }
}

impl Backend for Bridge {
    fn snapshot(&self, dir: &Path, scanner: &Scanner) -> Result<Snapshot, String> {
        // A plain unlocked read is safe because writers replace the whole file atomically.
        let Some(record) = store::load(dir).map_err(|error| error.to_string())? else {
            return check_missing(dir);
        };
        // A first prompt is scanned before the provider asks for its bearer.
        // A key override may never ask for one at all.
        if let Some(tokens) = &record.tokens {
            scanner.learn("chatgpt access token", &tokens.access_token);
            scanner.learn("chatgpt refresh token", &tokens.refresh_token);
        }
        let state = match record.state {
            State::None => SignIn::None,
            State::SignedOut => SignIn::SignedOut,
            State::SignedIn => SignIn::SignedIn,
            // As in refresh, only the store names the remaining, refused state.
            _ => SignIn::Ended,
        };
        let (sub, email) = match record.account {
            None => (None, None),
            Some(account) => (
                Some(account.sub),
                account.email.filter(|s| {
                    (1..=254).contains(&s.chars().count()) && fusor_tui::shown_safely(s) == *s
                }),
            ),
        };
        let usable_client = sub
            .as_ref()
            .and_then(|sub| record.clients.get(sub))
            .is_some_and(|id| !id.is_empty());
        Ok(Snapshot {
            state,
            sub,
            email,
            plan_usage: state == SignIn::SignedIn && record.plan_usage,
            usable_client,
            refresh_issued_at: record.tokens.map(|tokens| tokens.refresh_issued_at),
        })
    }

    fn open_plan(
        &self,
        dir: &Path,
        scanner: &Arc<Scanner>,
        sub: &str,
        base_url_set: bool,
    ) -> Result<OpenedPlan, String> {
        let (provider, source) = super::source::plan_openai(dir, scanner, sub, base_url_set)
            .map_err(|error| error.to_string())?;
        Ok(OpenedPlan { provider, source })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::access::{Access, Reason, SelectError, select};
    use crate::chatgpt::flow::{PLAN_SCOPE, empty_record};
    use fusor_config::{OpenAiAuthChoice, OpenAiSettings};
    use fusor_protocol::{ProviderId, Timestamp};

    #[test]
    fn only_a_sign_out_no_record_or_a_never_signed_in_record_lets_the_key_be_chosen() {
        let dir = tempfile::TempDir::new().unwrap();
        let dir = dir.path();
        let scanner = Scanner::empty();
        let read = || Bridge.snapshot(dir, &scanner);
        let automatic = |state, usage, client| {
            for key in [false, true] {
                let chosen = select(None, OpenAiSettings::default(), read(), key).unwrap();
                let snapshot = &chosen.snapshot;
                assert_eq!(snapshot.state, state);
                assert_eq!(snapshot.plan_usage, usage);
                assert_eq!(snapshot.usable_client, client);
                assert_eq!(chosen.has_key, key);
                let expected = match state {
                    SignIn::SignedIn | SignIn::Ended => (Some(Access::ChatGpt), Reason::SignIn),
                    _ if key => (Some(Access::ApiKey), Reason::NoSignIn),
                    _ => (None, Reason::NoCredentials),
                };
                assert_eq!((chosen.access, chosen.reason), expected);
                let usable = state == SignIn::SignedIn && usage && client;
                assert!(chosen.launch_sub() == usable.then_some("test-sub"));
            }
        };
        automatic(SignIn::Missing, false, false);
        let locked = store::lock(dir).unwrap();
        locked.set_pending_client("fake-pending").unwrap();
        automatic(SignIn::None, false, false);
        let mut pending = locked.load().unwrap().unwrap();
        pending.plan_usage = true;
        locked.write(&pending).unwrap();
        automatic(SignIn::None, false, false);
        let time: Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
        let mut record = store::Record {
            state: State::SignedIn,
            account: Some(store::Account {
                sub: "test-sub".into(),
                email: Some("test@example.test".into()),
            }),
            plan_usage: true,
            clients: [("test-sub".into(), "fake-client".into())].into(),
            tokens: Some(store::Tokens {
                access_token: "fake-access".into(),
                refresh_token: "fake-refresh".into(),
                scope: PLAN_SCOPE.into(),
                expires_at: time,
                earliest_refresh_at: time,
                refresh_issued_at: time,
            }),
            ..empty_record()
        };
        locked.write(&record).unwrap();
        automatic(SignIn::SignedIn, true, true);
        // A writer may have installed this file between a missing read and
        // the check for a dangling link. Never advise forgetting it.
        assert!(check_missing(dir).err().unwrap().contains("Try again"));
        let snapshot = read().unwrap();
        assert_eq!(snapshot.email.as_deref(), Some("test@example.test"));
        assert_eq!(snapshot.refresh_issued_at, Some(time));
        locked.sign_out().unwrap();
        automatic(SignIn::SignedOut, false, true);
        assert!(read().unwrap().refresh_issued_at.is_none());
        for drop_client in [false, true] {
            locked.write(&record).unwrap();
            assert!(locked.end_if_holds("fake-refresh", drop_client).unwrap());
            automatic(SignIn::Ended, false, !drop_client);
        }
        record.plan_usage = false;
        record.account.as_mut().unwrap().email = Some("hidden\u{202e}@example.test".into());
        locked.write(&record).unwrap();
        automatic(SignIn::SignedIn, false, true);
        assert!(read().unwrap().email.is_none());
        record.plan_usage = true;
        record.clients.insert("test-sub".into(), String::new());
        locked.write(&record).unwrap();
        automatic(SignIn::SignedIn, true, false);

        let file = store::path(dir);
        let unreadable = |remedy: &str| {
            for auth in [
                OpenAiAuthChoice::Auto,
                OpenAiAuthChoice::ChatGpt,
                OpenAiAuthChoice::ApiKey,
            ] {
                let home = OpenAiSettings {
                    auth,
                    base_url_set: false,
                };
                for flag in [None, Some(Access::ApiKey), Some(Access::ChatGpt)] {
                    let result = select(flag, home, read(), true);
                    let Err(SelectError::Unreadable(message)) = result else {
                        panic!("unreadable sign-in did not stop selection");
                    };
                    assert!(message.contains(remedy), "{message}");
                    assert!(message.contains(&file.display().to_string()));
                    assert!(!message.contains("fake-"));
                }
            }
        };
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        unreadable("chmod 600");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&file, r#"{"version":2}"#).unwrap();
        unreadable("upgrade Fusor");
        fs::write(&file, r#"{"version":1,"issuer":"fake-issuer"}"#).unwrap();
        unreadable("another issuer");
        fs::write(&file, "bad fake-secret").unwrap();
        unreadable("logout --forget");
        fs::remove_file(&file).unwrap();
        symlink("fake-missing", &file).unwrap();
        unreadable("logout --forget");
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        unreadable("logout --forget");
    }

    #[test]
    fn a_directory_that_appears_during_load_gets_the_same_remedy() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = store::path(dir.path());
        fs::create_dir(&file).unwrap();
        fs::write(file.join("keep"), "untouched").unwrap();
        let remedy = check_missing(dir.path()).err().unwrap();
        assert!(remedy.contains("directory with contents"));
        assert_eq!(
            Bridge
                .snapshot(dir.path(), &Scanner::empty())
                .err()
                .unwrap(),
            remedy
        );
    }

    #[test]
    fn the_public_entry_points_are_closed() {
        // Only a direct call here can open the bridge. Construction needs
        // neither a token fetch nor a model check.
        assert!(crate::access::installed().is_none());
        let dir = tempfile::TempDir::new().unwrap();
        let scanner = Arc::new(Scanner::empty());
        let open = |base| Bridge.open_plan(dir.path(), &scanner, "test-sub", base);
        assert!(
            open(true)
                .err()
                .unwrap()
                .contains("providers.openai.baseUrl")
        );
        let opened = open(false).unwrap();
        assert_eq!(opened.provider.id(), ProviderId::OpenAi);
        assert!(opened.source.cause().is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
