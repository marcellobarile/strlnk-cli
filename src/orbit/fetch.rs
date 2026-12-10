use std::path::{Path, PathBuf};

pub const CELESTRAK_URL: &str =
    "https://celestrak.org/NORAD/elements/gp.php?GROUP=STARLINK&FORMAT=json";
const MIN_INTERVAL_S: f64 = 7200.0;
const POLICY_FILE: &str = "celestrak.json";
const OMM_CACHE_FILE: &str = "starlink.json";
const HTTP_TIMEOUT_S: u64 = 30;

/// Minimal blocking HTTP GET: returns the status code and the body text,
/// or an error string when no response arrived at all.
pub trait Http {
    fn get(&self, url: &str) -> Result<(u16, String), String>;
}

/// `Http` over a blocking reqwest client that identifies as
/// `strlnk/<version>`.
pub struct ReqwestHttp {
    client: reqwest::blocking::Client,
}

impl ReqwestHttp {
    pub fn new() -> Result<Self, String> {
        let client = reqwest::blocking::Client::builder()
            .user_agent(concat!("strlnk/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(HTTP_TIMEOUT_S))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(ReqwestHttp { client })
    }
}

impl Http for ReqwestHttp {
    fn get(&self, url: &str) -> Result<(u16, String), String> {
        let resp = self.client.get(url).send().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.text().map_err(|e| e.to_string())?;
        Ok((status, body))
    }
}

/// The user cache directory for strlnk, e.g. `~/Library/Caches/strlnk`.
pub fn cache_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "strlnk").map(|d| d.cache_dir().to_path_buf())
}

/// Writes `contents` to `path` through a sibling temp file and a rename, so
/// a crash never leaves a half-written file behind.
pub(crate) fn write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, contents)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// At most one CelesTrak request per 2 h, whatever its outcome.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RefreshPolicy {
    pub last_attempt: Option<f64>,
}

impl RefreshPolicy {
    pub fn may_request(&self, now: f64) -> bool {
        self.last_attempt.is_none_or(|t| now - t >= MIN_INTERVAL_S)
    }

    pub fn record_attempt(&mut self, now: f64) {
        self.last_attempt = Some(now);
    }
}

/// What one CelesTrak response means for the cache.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    NewData(String),
    NotUpdated,
    Failed(String),
}

/// 200 is new data; 403 "not updated" means the cache is already current;
/// anything else is a failure.
pub fn classify(status: u16, body: &str) -> Outcome {
    match status {
        200 => Outcome::NewData(body.to_string()),
        403 if body.to_ascii_lowercase().contains("not updated") => Outcome::NotUpdated,
        _ => Outcome::Failed(format!("HTTP {status}")),
    }
}

/// Contents of `celestrak.json`: the refresh policy plus when the OMM cache
/// was last written.
#[derive(Debug, Default)]
struct State {
    policy: RefreshPolicy,
    written_at: Option<f64>,
}

impl State {
    /// `None` when the file exists but cannot be read or holds no numeric
    /// `last_attempt`; a missing file is a first run.
    fn load(dir: &Path) -> Option<State> {
        let text = match std::fs::read_to_string(dir.join(POLICY_FILE)) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(State::default()),
            Err(_) => return None,
        };
        let v = serde_json::from_str::<serde_json::Value>(&text).ok()?;
        Some(State {
            policy: RefreshPolicy {
                last_attempt: Some(v["last_attempt"].as_f64()?),
            },
            written_at: v["written_at"].as_f64(),
        })
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        let v = serde_json::json!({
            "last_attempt": self.policy.last_attempt,
            "written_at": self.written_at,
        });
        write_atomic(&dir.join(POLICY_FILE), &v.to_string())
    }
}

/// The cached Starlink OMM JSON and its age in seconds, refreshed from
/// CelesTrak first when the 2 h policy allows. The attempt is persisted
/// before the request goes out; if that fails, no request is made. A
/// corrupt `celestrak.json` counts as an attempt now: it is rewritten and
/// no request is made, and the cache age is unknown until the next write.
pub fn load_or_refresh(
    cache_dir: &Path,
    now: f64,
    http: &dyn Http,
) -> (Option<String>, Option<f64>) {
    let cache_path = cache_dir.join(OMM_CACHE_FILE);
    let mut cached = std::fs::read_to_string(&cache_path).ok();
    let Some(mut state) = State::load(cache_dir) else {
        let _ = record(&mut State::default(), cache_dir, now);
        return (cached, None);
    };

    if state.policy.may_request(now) && record(&mut state, cache_dir, now).is_ok() {
        let outcome = match http.get(CELESTRAK_URL) {
            Ok((status, body)) => classify(status, &body),
            Err(e) => Outcome::Failed(e),
        };
        if let Outcome::NewData(json) = outcome {
            if is_omm_array(&json) && write_atomic(&cache_path, &json).is_ok() {
                state.written_at = Some(now);
                let _ = state.save(cache_dir);
                cached = Some(json);
            }
        }
    }

    let age = cached
        .as_ref()
        .and(state.written_at)
        .map(|t| (now - t).max(0.0));
    (cached, age)
}

fn record(state: &mut State, dir: &Path, now: f64) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    state.policy.record_attempt(now);
    state.save(dir)
}

fn is_omm_array(json: &str) -> bool {
    serde_json::from_str::<Vec<serde_json::Value>>(json).is_ok_and(|v| !v.is_empty())
}

#[cfg(test)]
pub(crate) mod fake {
    use super::Http;
    use std::cell::RefCell;

    /// Scripted `Http`: answers every call with `reply` and records the URLs.
    pub struct FakeHttp {
        reply: Result<(u16, String), String>,
        pub urls: RefCell<Vec<String>>,
    }

    impl FakeHttp {
        pub fn new(reply: Result<(u16, String), String>) -> Self {
            FakeHttp {
                reply,
                urls: RefCell::new(Vec::new()),
            }
        }

        pub fn calls(&self) -> usize {
            self.urls.borrow().len()
        }
    }

    impl Http for FakeHttp {
        fn get(&self, url: &str) -> Result<(u16, String), String> {
            self.urls.borrow_mut().push(url.to_string());
            self.reply.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeHttp;
    use super::*;

    const OMM: &str = r#"[{"OBJECT_NAME":"STARLINK-1007","NORAD_CAT_ID":44713}]"#;
    const NOT_UPDATED: &str =
        "GP data has not updated since your last successful download of GROUP=STARLINK";

    fn ok(body: &str) -> FakeHttp {
        FakeHttp::new(Ok((200, body.to_string())))
    }

    #[test]
    fn policy_one_request_per_two_hours() {
        let mut p = RefreshPolicy::default();
        assert!(p.may_request(0.0));
        p.record_attempt(0.0);
        assert!(!p.may_request(7199.0));
        assert!(p.may_request(7200.0));
    }

    #[test]
    fn classify_403_not_updated() {
        assert_eq!(classify(403, NOT_UPDATED), Outcome::NotUpdated);
        assert_eq!(classify(200, OMM), Outcome::NewData(OMM.to_string()));
        assert!(matches!(classify(403, "Forbidden"), Outcome::Failed(_)));
        assert!(matches!(classify(500, ""), Outcome::Failed(_)));
    }

    #[test]
    fn first_load_fetches_and_caches() {
        let dir = tempfile::tempdir().unwrap();
        let http = ok(OMM);
        let (json, age) = load_or_refresh(dir.path(), 1000.0, &http);
        assert_eq!(http.calls(), 1);
        assert_eq!(http.urls.borrow()[0], CELESTRAK_URL);
        assert_eq!(json.as_deref(), Some(OMM));
        assert_eq!(age, Some(0.0));
    }

    #[test]
    fn refresh_failure_still_waits() {
        let dir = tempfile::tempdir().unwrap();
        let down = FakeHttp::new(Err("connection refused".into()));
        assert_eq!(load_or_refresh(dir.path(), 1000.0, &down), (None, None));
        assert_eq!(down.calls(), 1);

        let http = ok(OMM);
        assert_eq!(
            load_or_refresh(dir.path(), 1000.0 + 7199.0, &http),
            (None, None)
        );
        assert_eq!(http.calls(), 0);
        load_or_refresh(dir.path(), 1000.0 + 7200.0, &http);
        assert_eq!(http.calls(), 1);
    }

    #[test]
    fn not_updated_keeps_cache_and_waits() {
        let dir = tempfile::tempdir().unwrap();
        load_or_refresh(dir.path(), 1000.0, &ok(OMM));

        let stale = FakeHttp::new(Ok((403, NOT_UPDATED.to_string())));
        let (json, age) = load_or_refresh(dir.path(), 9000.0, &stale);
        assert_eq!(stale.calls(), 1);
        assert_eq!(json.as_deref(), Some(OMM));
        assert_eq!(age, Some(8000.0));

        let http = ok(OMM);
        load_or_refresh(dir.path(), 9100.0, &http);
        assert_eq!(http.calls(), 0);
    }

    #[test]
    fn cache_used_when_offline() {
        let dir = tempfile::tempdir().unwrap();
        load_or_refresh(dir.path(), 1000.0, &ok(OMM));

        let http = FakeHttp::new(Err("offline".into()));
        let (json, age) = load_or_refresh(dir.path(), 2000.0, &http);
        assert_eq!(http.calls(), 0);
        assert_eq!(json.as_deref(), Some(OMM));
        assert_eq!(age, Some(1000.0));
    }

    #[test]
    fn invalid_body_does_not_replace_cache() {
        let dir = tempfile::tempdir().unwrap();
        load_or_refresh(dir.path(), 1000.0, &ok(OMM));

        let garbage = ok("<html>maintenance</html>");
        let (json, age) = load_or_refresh(dir.path(), 9000.0, &garbage);
        assert_eq!(garbage.calls(), 1);
        assert_eq!(json.as_deref(), Some(OMM));
        assert_eq!(age, Some(8000.0));
    }

    #[test]
    fn unwritable_cache_dir_makes_no_request() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "").unwrap();
        let http = ok(OMM);
        assert_eq!(
            load_or_refresh(&blocker.join("sub"), 1000.0, &http),
            (None, None)
        );
        assert_eq!(http.calls(), 0);
    }

    #[test]
    fn corrupt_policy_file_counts_as_attempt() {
        for garbage in ["", "{not json", r#"{"last_attempt":"soon"}"#, "{}"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(POLICY_FILE), garbage).unwrap();
            let http = ok(OMM);
            assert_eq!(load_or_refresh(dir.path(), 5000.0, &http), (None, None));
            assert_eq!(http.calls(), 0, "requested with {garbage:?}");
            let state = State::load(dir.path()).expect("policy file rewritten");
            assert_eq!(state.policy.last_attempt, Some(5000.0));

            load_or_refresh(dir.path(), 5000.0 + 7199.0, &http);
            assert_eq!(http.calls(), 0);
        }
    }

    #[test]
    fn redirect_is_a_failure() {
        assert!(matches!(classify(301, ""), Outcome::Failed(_)));
    }
}
