//! The chat's daily release check.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use fusor_provider::retry::Clock;
use semver::Version;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::credentials::write_whole;
use crate::launch::LaunchMode;

pub(crate) const INDEX: &str = "https://index.crates.io/fu/so/fusor-code";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

pub(crate) fn enabled(mode: LaunchMode, setting: bool, switch: Option<&OsStr>) -> bool {
    mode == LaunchMode::Interactive && setting && switch.is_none_or(OsStr::is_empty)
}

/// Publish the cached line, then replace it if the index has changed. Even the
/// file reads and writes run off the chat's input path.
pub(crate) fn start(
    dir: &Path,
    clock: &dyn Clock,
    index: &str,
    enabled: bool,
) -> watch::Receiver<Option<String>> {
    let index = index.to_owned();
    start_with(dir, clock, enabled, async move { fetch(&index).await })
}

fn start_with(
    dir: &Path,
    clock: &dyn Clock,
    enabled: bool,
    request: impl Future<Output = Option<Option<Version>>> + Send + 'static,
) -> watch::Receiver<Option<String>> {
    let (tx, rx) = watch::channel(None);
    if enabled {
        let path = dir.join("update.json");
        let now = clock.utc_now().timestamp_millis();
        // A blocking DNS lookup can outlive the request timeout. Keep it off
        // the chat's runtime so quitting never waits for it.
        let _ = std::thread::Builder::new().spawn(move || {
            let Some(lock) = reserve(&path, now, tx.clone()) else {
                return;
            };
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let result = rt.block_on(request);
            rt.shutdown_background();
            if let Some(latest) = result {
                let _ = save(&path, now, latest.as_ref());
                drop(lock);
                tx.send_replace(notice(latest.as_ref()));
            }
        });
    }
    rx
}

struct CheckLock(File);

impl Drop for CheckLock {
    fn drop(&mut self) {
        // A forked child can still hold a duplicate descriptor (Ruling 88).
        let _ = self.0.unlock();
    }
}

/// Claim the day before sending the request. A timeout or an early exit still
/// counts as an attempt, and a second chat can read the last good result.
fn reserve(path: &Path, now: i64, tx: watch::Sender<Option<String>>) -> Option<CheckLock> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path.with_extension("lock"))
        .ok()?;
    let held = lock.try_lock().ok().map(|()| CheckLock(lock));
    let cached: Value = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(_) => return None,
    };
    let latest = cached["latest"].as_str().and_then(stable);
    if let Some(line) = notice(latest.as_ref()) {
        tx.send_replace(Some(line));
    }
    let lock = held?;
    if cached["checked_ms"]
        .as_i64()
        .is_some_and(|t| (0..DAY_MS).contains(&now.saturating_sub(t)))
    {
        return None;
    }
    save(path, now, latest.as_ref())?;
    Some(lock)
}

fn save(path: &Path, now: i64, latest: Option<&Version>) -> Option<()> {
    let data = json!({"checked_ms": now, "latest": latest.map(Version::to_string)});
    write_whole(path, data.to_string().as_bytes(), 0o600).ok()
}

fn stable(s: &str) -> Option<Version> {
    if s.len() > 64 {
        return None;
    }
    let mut version = Version::parse(s).ok()?;
    version.build = semver::BuildMetadata::EMPTY;
    version.pre.is_empty().then_some(version)
}

fn notice(latest: Option<&Version>) -> Option<String> {
    let latest = latest?;
    latest
        .cmp_precedence(&Version::parse(VERSION).ok()?)
        .is_gt()
        .then(|| format!("fusor {latest} is out (you have {VERSION}) · cargo install fusor-code"))
}

/// A failed request leaves the cached result intact. A successful check
/// can clear it, for example when the latest release has been yanked.
async fn fetch(index: &str) -> Option<Option<Version>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .user_agent(format!("fusor-code/{VERSION}"))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .ok()?;
    let mut response = client.get(index).send().await.ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return None;
    }
    let mut latest = None;
    for line in std::str::from_utf8(&bytes).ok()?.lines() {
        let row: Value = serde_json::from_str(line).ok()?;
        if !row["yanked"].as_bool()?
            && let Some(version) = stable(row["vers"].as_str()?)
        {
            latest = latest.max(Some(version));
        }
    }
    Some(latest)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use fusor_provider::retry::FakeClock;
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const INDEX_ROWS: &str = r#"{"vers":"0.9.0","yanked":false}
{"vers":"4.0.0","yanked":true}
{"vers":"3.0.0-rc.1","yanked":false}
{"vers":"0.10.0","yanked":false}
{"vers":"0.8.1","yanked":false}"#;

    fn expected() -> String {
        format!("fusor 0.10.0 is out (you have {VERSION}) · cargo install fusor-code")
    }

    struct Fixture {
        dir: TempDir,
        clock: FakeClock,
        server: MockServer,
    }

    impl Fixture {
        async fn new(response: ResponseTemplate) -> Self {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/fu/so/fusor-code"))
                .respond_with(response)
                .mount(&server)
                .await;
            Self {
                dir: tempfile::tempdir().unwrap(),
                clock: FakeClock::new(),
                server,
            }
        }

        async fn releases() -> Self {
            Self::new(ResponseTemplate::new(200).set_body_string(INDEX_ROWS)).await
        }

        fn index(&self) -> String {
            format!("{}/fu/so/fusor-code", self.server.uri())
        }

        fn launch(&self, mode: LaunchMode, switch: &str) -> watch::Receiver<Option<String>> {
            start(
                self.dir.path(),
                &self.clock,
                &self.index(),
                enabled(mode, true, Some(OsStr::new(switch))),
            )
        }

        async fn check(&self) -> Option<String> {
            finish(self.launch(LaunchMode::Interactive, "")).await
        }

        async fn requests(&self) -> usize {
            self.server.received_requests().await.unwrap().len()
        }
    }

    async fn finish(mut notices: watch::Receiver<Option<String>>) -> Option<String> {
        while notices.changed().await.is_ok() {}
        notices.borrow().clone()
    }

    #[tokio::test]
    async fn yanked_and_prerelease_versions_are_ignored() {
        let f = Fixture::releases().await;
        assert_eq!(f.check().await, Some(expected()));
        let requests = f.server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.headers["user-agent"], format!("fusor-code/{VERSION}"));
        assert!(req.body.is_empty() && req.url.query().is_none());
        for name in req.headers.keys() {
            assert!(
                matches!(name.as_str(), "host" | "accept" | "user-agent"),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn the_check_runs_at_most_once_a_day() {
        let f = Fixture::releases().await;
        let (a, b) = tokio::join!(f.check(), f.check());
        assert!(a.is_some() || b.is_some());
        f.clock.sleep(Duration::from_secs(86_399)).await;
        f.check().await;
        assert_eq!(f.requests().await, 1);
        f.clock.sleep(Duration::from_secs(1)).await;
        f.check().await;
        assert_eq!(f.requests().await, 2);
    }

    #[test]
    fn quitting_does_not_wait_for_a_blocked_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (started, blocked) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        // Model the resolver's getaddrinfo on the request runtime's blocking pool.
        let request = async move {
            tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = wait.recv_timeout(Duration::from_secs(5));
            })
            .await
            .unwrap();
            None
        };
        let _notices = rt.block_on(async {
            let notices = start_with(dir.path(), &FakeClock::new(), true, request);
            blocked.await.unwrap();
            notices
        });
        drop(rt);
        release
            .send(())
            .expect("the lookup should still be blocked after quitting");
    }

    #[test]
    fn golden_update_cache_milliseconds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        save(&path, 1_794_225_600_123, Some(&Version::new(0, 10, 0))).unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            r#"{"checked_ms":1794225600123,"latest":"0.10.0"}"#,
        );
    }

    #[test]
    fn a_check_time_in_the_future_is_not_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        save(&path, 1, None).unwrap();
        assert!(reserve(&path, 0, watch::channel(None).0).is_some());
    }

    #[tokio::test]
    async fn the_check_uses_the_configured_proxy() {
        // Only the child gets a proxy, so other tests can keep using their own servers.
        const CHILD: &str = "FUSOR_TEST_UPDATE_PROXY";
        if std::env::var_os(CHILD).is_some() {
            let latest = fetch("http://127.0.0.1:0/fu/so/fusor-code").await;
            assert_eq!(latest, Some(Some(Version::new(0, 10, 0))));
            return;
        }
        let proxy = Fixture::releases().await;
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "update::tests::the_check_uses_the_configured_proxy",
            ])
            .env(CHILD, "1")
            .env("HTTP_PROXY", proxy.server.uri())
            .env("NO_PROXY", "")
            .env_remove("REQUEST_METHOD")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(proxy.requests().await, 1);
    }

    #[tokio::test]
    async fn a_chunked_index_is_limited_to_two_mib() {
        let limit = 2 * 1024 * 1024;
        for size in [limit, limit + 1] {
            // Padding keeps the last JSON row valid even one byte past the limit.
            let mut body = INDEX_ROWS.as_bytes().to_vec();
            body.resize(size, b' ');
            let response = ResponseTemplate::new(200)
                .insert_header("transfer-encoding", "chunked")
                .set_body_bytes(body);
            let f = Fixture::new(response).await;
            let result = fetch(&f.index()).await;
            assert_eq!(
                result,
                (size == limit).then_some(Some(Version::new(0, 10, 0)))
            );
        }
    }

    #[tokio::test]
    async fn a_redirect_to_another_host_is_not_followed() {
        let target = Fixture::releases().await;
        let location = target.index().replace("127.0.0.1", "localhost");
        let source =
            Fixture::new(ResponseTemplate::new(302).insert_header("location", location)).await;
        assert_eq!(fetch(&source.index()).await, None);
        assert_eq!(source.requests().await, 1);
        assert_eq!(target.requests().await, 0);
    }

    #[tokio::test]
    async fn an_oversized_version_is_ignored() {
        let oversized = format!("99.0.0+{}", "x".repeat(58));
        let row = json!({"vers": oversized, "yanked": false});
        let rows = format!("{INDEX_ROWS}\n{row}");
        let f = Fixture::new(ResponseTemplate::new(200).set_body_string(rows)).await;
        assert_eq!(f.check().await, Some(expected()));

        let cache =
            json!({"checked_ms": f.clock.utc_now().timestamp_millis(), "latest": oversized});
        fs::write(f.dir.path().join("update.json"), cache.to_string()).unwrap();
        assert_eq!(f.check().await, None);
        assert_eq!(f.requests().await, 1);
    }

    #[tokio::test]
    async fn build_metadata_is_neither_shown_nor_saved() {
        let version = format!("0.10.0+{}", "x".repeat(57));
        let row = json!({"vers": version, "yanked": false});
        let f = Fixture::new(ResponseTemplate::new(200).set_body_string(row.to_string())).await;
        assert_eq!(f.check().await, Some(expected()));
        let bytes = fs::read(f.dir.path().join("update.json")).unwrap();
        let cache: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(cache["latest"], "0.10.0");
    }

    #[test]
    fn a_child_cannot_keep_the_update_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        let lock = reserve(&path, 0, watch::channel(None).0).unwrap();
        let _inherited = lock.0.try_clone().unwrap();
        drop(lock);
        assert!(reserve(&path, DAY_MS, watch::channel(None).0).is_some());
    }

    #[tokio::test]
    async fn a_cached_newer_version_shows_without_a_request() {
        let f = Fixture::releases().await;
        assert_eq!(f.check().await, Some(expected()));
        let path = f.dir.path().join("update.json");
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        f.server.reset().await;
        assert_eq!(f.check().await, Some(expected()));
        assert_eq!(f.requests().await, 0);
    }

    #[tokio::test]
    async fn an_empty_response_does_not_erase_a_known_release() {
        let f = Fixture::releases().await;
        assert_eq!(f.check().await, Some(expected()));
        f.clock.sleep(Duration::from_secs(86_400)).await;
        f.server.reset().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&f.server)
            .await;
        assert_eq!(f.check().await, Some(expected()));
        assert_eq!(f.check().await, Some(expected()));
        assert_eq!(f.requests().await, 1);
    }

    #[tokio::test]
    async fn an_installed_release_never_gets_a_notice() {
        let row = json!({"vers": format!("{VERSION}+local"), "yanked": false});
        let f = Fixture::new(ResponseTemplate::new(200).set_body_string(row.to_string())).await;
        assert_eq!(f.check().await, None);
        assert_eq!(f.check().await, None);
        assert_eq!(f.requests().await, 1);
    }

    #[tokio::test]
    async fn the_env_switch_makes_no_request() {
        let f = Fixture::releases().await;
        for switch in ["1", "0", "off"] {
            assert!(!enabled(
                LaunchMode::Interactive,
                true,
                Some(OsStr::new(switch))
            ));
            assert_eq!(
                finish(f.launch(LaunchMode::Interactive, switch)).await,
                None
            );
        }
        assert_eq!(f.requests().await, 0);
        assert_eq!(f.check().await, Some(expected()));
        assert_eq!(finish(f.launch(LaunchMode::Interactive, "1")).await, None);
    }

    #[tokio::test]
    async fn print_mode_makes_no_request() {
        let f = Fixture::releases().await;
        assert!(!enabled(LaunchMode::Print, true, None));
        assert_eq!(finish(f.launch(LaunchMode::Print, "")).await, None);
        assert_eq!(f.requests().await, 0);
        assert_eq!(f.check().await, Some(expected()));
        assert_eq!(finish(f.launch(LaunchMode::Print, "")).await, None);
    }

    #[tokio::test]
    async fn a_failed_check_is_silent_and_does_not_delay_startup() {
        let f =
            Fixture::new(ResponseTemplate::new(503).set_delay(Duration::from_millis(200))).await;
        let mut notices = f.launch(LaunchMode::Interactive, "");
        // The caller has control while the request is still outstanding.
        assert!(matches!(notices.has_changed(), Ok(false)));
        assert!(notices.changed().await.is_err());
        assert_eq!(f.check().await, None);
        assert_eq!(f.requests().await, 1);
    }
}
