use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tempfile::TempDir;

use package_update::adapters::{
    apt_candidate, github_candidate, parse_antigravity_hub_manifest, resolve_candidate,
};
use package_update::cli::{parse_args, Command, ParseOutcome};
use package_update::http::UpstreamFetcher;
use package_update::model::{
    decode_sri, https_url, sri_from_hex, version_key, Candidate, PackageEntry,
    PrimaryRuntimeCandidate, PrimaryRuntimeLock, SourceLock, SourceStatus, UpdateError,
};
use package_update::repo::{
    build_packages, flake_diff, inventory, load_metadata, package_rows, prefetch, source_status,
    update_all_sources, update_lock, update_sources, CommandRunner,
};

const SHA256: &str = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const URL: &str = "https://example.com/pkg-1.0.tar.gz";

fn sha512_zeros() -> String {
    format!("sha512-{}==", "A".repeat(86))
}

fn entry_github() -> PackageEntry {
    let v = json!({
        "kind": "release",
        "adapter": "github-release",
        "api": "https://api.github.com/repos/vendor/tool/releases/latest",
        "tagPrefix": "rust-v",
        "asset": "package.tar.gz"
    });
    v.as_object().unwrap().clone()
}

fn release_json(version: &str, tag_override: Option<&str>, prerelease: bool, draft: bool, assets: Option<Value>) -> Value {
    let tag = tag_override
        .map(str::to_string)
        .unwrap_or_else(|| format!("rust-v{version}"));
    let default_assets = json!([{
        "name": "package.tar.gz",
        "browser_download_url": format!("https://example.com/{version}.tar.gz")
    }]);
    json!({
        "tag_name": tag,
        "draft": draft,
        "prerelease": prerelease,
        "assets": assets.unwrap_or(default_assets)
    })
}

enum MockResponse {
    Text(Result<String, UpdateError>),
    Binary(Result<Vec<u8>, UpdateError>),
}

struct MockFetcher {
    responses: Mutex<Vec<MockResponse>>,
    calls: Mutex<Vec<String>>,
}

impl MockFetcher {
    fn from_texts(items: Vec<Result<String, UpdateError>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(items.into_iter().map(MockResponse::Text).collect()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn from_binaries(items: Vec<Result<Vec<u8>, UpdateError>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(items.into_iter().map(MockResponse::Binary).collect()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl UpstreamFetcher for MockFetcher {
    fn fetch_text<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, UpdateError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(url.to_string());
            let mut guard = self.responses.lock().unwrap();
            if guard.is_empty() {
                return Err(UpdateError::new(format!("Unexpected fetch_text call: {url}")));
            }
            match guard.remove(0) {
                MockResponse::Text(res) => res,
                MockResponse::Binary(_) => panic!("expected text response"),
            }
        })
    }

    fn fetch_binary<'a>(
        &'a self,
        url: &'a str,
        _limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, UpdateError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(url.to_string());
            let mut guard = self.responses.lock().unwrap();
            if guard.is_empty() {
                return Err(UpdateError::new(format!("Unexpected fetch_binary call: {url}")));
            }
            match guard.remove(0) {
                MockResponse::Binary(res) => res,
                MockResponse::Text(_) => panic!("expected binary response"),
            }
        })
    }
}

#[derive(Default)]
struct MockRunner {
    prefetch_responses: Mutex<Vec<Result<String, UpdateError>>>,
    prefetch_calls: Mutex<Vec<(String, String)>>,
    build_calls: Mutex<Vec<(PathBuf, Vec<String>)>>,
}

impl CommandRunner for MockRunner {
    fn prefetch_file(&self, algorithm: &str, url: &str) -> Result<String, UpdateError> {
        self.prefetch_calls
            .lock()
            .unwrap()
            .push((algorithm.to_string(), url.to_string()));
        let mut guard = self.prefetch_responses.lock().unwrap();
        if guard.is_empty() {
            Ok(json!({ "hash": SHA256 }).to_string())
        } else {
            guard.remove(0)
        }
    }

    fn nix_build(&self, root: &Path, targets: &[String]) -> Result<(), UpdateError> {
        self.build_calls
            .lock()
            .unwrap()
            .push((root.to_path_buf(), targets.to_vec()));
        Ok(())
    }
}

struct RepoFixture {
    _temp: TempDir,
    root: PathBuf,
    sources_path: PathBuf,
    original: Vec<u8>,
    config_json: Value,
    sources_json: BTreeMap<String, SourceLock>,
}

impl RepoFixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir_all(root.join("pkgs")).unwrap();
        let state = temp.path().join("state");
        std::env::set_var("XDG_STATE_HOME", &state);

        let entry = entry_github();
        let config_json = json!({
            "schemaVersion": 1,
            "excludedRecipes": { "default.nix": "entrypoint" },
            "packages": { "one": entry, "two": entry }
        });
        let mut sources_json = BTreeMap::new();
        for name in ["one", "two"] {
            sources_json.insert(
                name.to_string(),
                SourceLock {
                    build_id: None,
                    checksum: None,
                    hash: SHA256.to_string(),
                    primary_runtime: None,
                    url: URL.to_string(),
                    version: "1.0".to_string(),
                },
            );
        }
        for name in ["one", "two", "local-app", "default"] {
            fs::write(root.join("pkgs").join(format!("{name}.nix")), "{}").unwrap();
        }
        fs::write(
            root.join("pkgs/update-config.json"),
            serde_json::to_vec(&config_json).unwrap(),
        )
        .unwrap();
        let sources_path = root.join("pkgs/sources.json");
        let original = format!("{}\n", serde_json::to_string_pretty(&sources_json).unwrap()).into_bytes();
        fs::write(&sources_path, &original).unwrap();

        Self {
            _temp: temp,
            root,
            sources_path,
            original,
            config_json,
            sources_json,
        }
    }
}

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn github_selects_latest_stable_with_matching_tag() {
    let data = Value::Array(vec![
        release_json("1.9", None, false, false, None),
        release_json("1.10", None, false, false, None),
        release_json("2.0", None, true, false, None),
        release_json("3.0", None, false, true, None),
        release_json("9.0", Some("js-v9.0"), false, false, None),
        release_json("8.0-alpha.1", None, false, false, None),
    ]);
    assert_eq!(github_candidate(&data, &entry_github(), None).unwrap().version, "1.10");
}

#[test]
fn github_exact_version_and_digest() {
    let mut data = release_json("1.2", None, false, false, None);
    data["assets"][0]["digest"] = Value::String(format!("sha256:{}", "00".repeat(32)));
    let cand = github_candidate(&data, &entry_github(), Some("1.2")).unwrap();
    assert_eq!(cand.hash.as_deref(), Some(SHA256));
    assert!(github_candidate(&data, &entry_github(), Some("1.3")).is_err());
}

#[test]
fn github_missing_or_duplicate_assets_fail() {
    let empty = release_json("1", None, false, false, Some(json!([])));
    assert!(github_candidate(&empty, &entry_github(), None).is_err());
    let dup = release_json(
        "1",
        None,
        false,
        false,
        Some(json!([
            { "name": "package.tar.gz", "browser_download_url": "https://example.com/a.tar.gz" },
            { "name": "package.tar.gz", "browser_download_url": "https://example.com/b.tar.gz" }
        ])),
    );
    assert!(github_candidate(&dup, &entry_github(), None).is_err());
}

#[tokio::test]
async fn github_explicit_tag_endpoint() {
    let body = release_json("1.2", None, false, false, None).to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok(body)]);
    resolve_candidate(&entry_github(), Some("1.2"), fetcher.as_ref())
        .await
        .unwrap();
    assert_eq!(
        fetcher.calls(),
        vec!["https://api.github.com/repos/vendor/tool/releases/tags/rust-v1.2"]
    );
}

#[test]
fn apt_selects_package_architecture_and_numeric_latest() {
    let entry: PackageEntry = json!({
        "package": "tool",
        "architecture": "amd64",
        "baseUrl": "https://example.com/apt/"
    })
    .as_object()
    .unwrap()
    .clone();
    let stanzas: Vec<String> = [
        ("other", "amd64", "999"),
        ("tool", "arm64", "999"),
        ("tool", "amd64", "1.9"),
        ("tool", "amd64", "1.10"),
    ]
    .iter()
    .map(|(name, arch, ver)| {
        format!(
            "Package: {name}\nArchitecture: {arch}\nVersion: {ver}\nFilename: pool/{ver}.deb\nSHA256: {}\n Description continuation",
            "00".repeat(32)
        )
    })
    .collect();
    let text = stanzas.join("\n\n");
    assert_eq!(
        apt_candidate(&text, &entry, None).unwrap(),
        Candidate {
            version: "1.10".to_string(),
            url: "https://example.com/apt/pool/1.10.deb".to_string(),
            hash: Some(SHA256.to_string()),
            build_id: None,
            primary_runtime: None,
        }
    );
    assert_eq!(apt_candidate(&text, &entry, Some("1.9")).unwrap().version, "1.9");
}

#[test]
fn apt_rejects_escaping_or_malformed_metadata() {
    let entry: PackageEntry = json!({
        "package": "tool",
        "architecture": "amd64",
        "baseUrl": "https://example.com/apt/"
    })
    .as_object()
    .unwrap()
    .clone();
    for filename in [
        "//evil.example/a",
        "../a",
        "https://evil.example/a",
        "/a",
        "pool/../../a",
    ] {
        let text = format!(
            "Package: tool\nArchitecture: amd64\nVersion: 1.0\nFilename: {filename}\nSHA256: {}",
            "00".repeat(32)
        );
        assert!(apt_candidate(&text, &entry, None).is_err(), "{filename}");
    }
    assert!(apt_candidate("Package: tool\nPackage: tool", &entry, None).is_err());
}

#[tokio::test]
async fn claude_check_only_reads_latest_and_uses_zst() {
    let entry: PackageEntry = json!({
        "adapter": "claude-code",
        "latest": "https://example.com/latest",
        "baseUrl": "https://example.com/releases"
    })
    .as_object()
    .unwrap()
    .clone();
    let fetcher = MockFetcher::from_texts(vec![Ok("2.1.3\n".to_string())]);
    let result = resolve_candidate(&entry, None, fetcher.as_ref()).await.unwrap();
    assert_eq!(fetcher.calls(), vec!["https://example.com/latest"]);
    assert_eq!(
        result,
        Candidate {
            version: "2.1.3".to_string(),
            url: "https://example.com/releases/2.1.3/linux-x64/claude.zst".to_string(),
            hash: None,
            build_id: None,
            primary_runtime: None,
        }
    );
}

#[tokio::test]
async fn antigravity_manifest_and_sha512() {
    let entry: PackageEntry = json!({
        "adapter": "antigravity",
        "manifest": "https://example.com/manifest"
    })
    .as_object()
    .unwrap()
    .clone();
    let manifest = json!({
        "version": "1.2.3",
        "url": URL,
        "sha512": "00".repeat(64)
    })
    .to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok(manifest.clone()), Ok(manifest)]);
    assert_eq!(
        resolve_candidate(&entry, None, fetcher.as_ref())
            .await
            .unwrap()
            .hash
            .as_deref(),
        Some(sha512_zeros().as_str())
    );
    assert!(resolve_candidate(&entry, Some("1.0"), fetcher.as_ref())
        .await
        .is_err());
}

#[tokio::test]
async fn android_cli_version_and_hash_come_from_the_launcher_binary() {
    let entry: PackageEntry = json!({
        "adapter": "android-cli",
        "latest": "https://example.com/cli/latest/linux_x86_64/android",
        "baseUrl": "https://example.com/cli"
    })
    .as_object()
    .unwrap()
    .clone();
    let mut binary = vec![b'x'; 100_000];
    binary.extend_from_slice(b"version=1.2.3");
    binary.extend_from_slice(&vec![b'y'; 100_000]);
    let fetcher = MockFetcher::from_binaries(vec![Ok(binary.clone()), Ok(binary.clone())]);
    let result = resolve_candidate(&entry, None, fetcher.as_ref()).await.unwrap();
    assert_eq!(result.version, "1.2.3");
    assert_eq!(result.url, "https://example.com/cli/1.2.3/linux_x86_64/android");
    assert_eq!(
        fetcher.calls(),
        vec![
            "https://example.com/cli/latest/linux_x86_64/android",
            "https://example.com/cli/1.2.3/linux_x86_64/android"
        ]
    );
    assert!(result.hash.is_some());
}

#[tokio::test]
async fn android_cli_explicit_version_is_verified_against_the_asset() {
    let entry: PackageEntry = json!({
        "adapter": "android-cli",
        "latest": "https://example.com/cli/latest/linux_x86_64/android",
        "baseUrl": "https://example.com/cli/"
    })
    .as_object()
    .unwrap()
    .clone();
    let mut binary = vec![b'x'; 100_000];
    binary.extend_from_slice(b"version=1.2.3");
    let fetcher = MockFetcher::from_binaries(vec![Ok(binary.clone()), Ok(binary.clone())]);
    let res = resolve_candidate(&entry, Some("1.1"), fetcher.as_ref())
        .await
        .unwrap();
    assert_eq!(res.url, "https://example.com/cli/1.1/linux_x86_64/android");

    let mut other = vec![b'x'; 100_000];
    other.extend_from_slice(b"version=1.1");
    let fetcher2 = MockFetcher::from_binaries(vec![Ok(binary), Ok(other)]);
    let err = resolve_candidate(&entry, Some("1.1"), fetcher2.as_ref())
        .await
        .unwrap_err();
    assert!(err.message.contains("latest and versioned assets differ"));
}

#[tokio::test]
async fn android_cli_requires_embedded_version_string() {
    let entry: PackageEntry = json!({
        "adapter": "android-cli",
        "latest": "https://example.com/cli/latest/linux_x86_64/android",
        "baseUrl": "https://example.com/cli"
    })
    .as_object()
    .unwrap()
    .clone();
    let fetcher = MockFetcher::from_binaries(vec![Ok(vec![b'x'; 100_000])]);
    let err = resolve_candidate(&entry, None, fetcher.as_ref())
        .await
        .unwrap_err();
    assert!(err.message.contains("no embedded version string"));
}

#[test]
fn prefetch_claude_uses_compressed_hash_and_rejects_wrong_hash() {
    let runner = MockRunner::default();
    let cand = Candidate {
        version: "2.1.3".to_string(),
        url: "https://example.com/2.1.3/linux-x64/claude.zst".to_string(),
        hash: None,
        build_id: None,
        primary_runtime: None,
    };
    let entry: PackageEntry = json!({ "adapter": "claude-code" })
        .as_object()
        .unwrap()
        .clone();
    let source = prefetch(&cand, &entry, &runner).unwrap();
    assert_eq!(source.checksum.as_deref(), Some("00".repeat(32).as_str()));
    assert_eq!(source.hash, SHA256);
    assert_eq!(
        runner.prefetch_calls.lock().unwrap().as_slice(),
        &[("sha256".to_string(), cand.url.clone())]
    );

    let wrong = Candidate {
        version: "1".to_string(),
        url: URL.to_string(),
        hash: Some(sha512_zeros()),
        build_id: None,
        primary_runtime: None,
    };
    assert!(prefetch(&wrong, &entry_github(), &runner).is_err());
}

#[test]
fn https_version_and_hash_validation() {
    for bad_url in [
        "http://example.com",
        "file:///tmp/a",
        "https://a:b@example.com",
        "https:example.com",
        "https:///example.com",
        "https://@example.com",
        "https://example.com/\na",
    ] {
        assert!(https_url(bad_url).is_err(), "{bad_url}");
    }
    for bad_ver in ["1.0;touch /tmp/pwn", "1.0-beta", "$(id)", ""] {
        assert!(version_key(bad_ver).is_err(), "{bad_ver}");
    }
    for bad_sri in ["sha256-xxx", "md5-AAAA", ""] {
        assert!(decode_sri(bad_sri).is_err(), "{bad_sri}");
    }
    assert_eq!(sri_from_hex(&"00".repeat(32), "sha256").unwrap(), SHA256);
}

#[test]
fn same_version_changed_digest_fails() {
    let current = SourceLock {
        build_id: None,
        checksum: None,
        hash: SHA256.to_string(),
        primary_runtime: None,
        url: URL.to_string(),
        version: "1".to_string(),
    };
    assert_eq!(
        source_status(
            &current,
            &Candidate {
                version: "1".to_string(),
                url: URL.to_string(),
                hash: None,
                build_id: None,
                primary_runtime: None,
            }
        )
        .unwrap(),
        SourceStatus::Current
    );
    assert!(source_status(
        &current,
        &Candidate {
            version: "1".to_string(),
            url: URL.to_string(),
            hash: Some(sha512_zeros()),
            build_id: None,
            primary_runtime: None,
        }
    )
    .is_err());
}

#[test]
fn inventory_discovers_new_recipe_without_registration() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let (config, sources) = load_metadata(&fix.root).unwrap();
    assert_eq!(inventory(&fix.root, &config).unwrap(), vec!["local-app", "one", "two"]);
    let rows = package_rows(&fix.root, &config, &sources).unwrap();
    assert_eq!(rows[0]["kind"], "manual");
    assert!(rows[0]["note"].as_str().unwrap().contains("レビュー"));
}

#[tokio::test]
async fn noop_does_not_prefetch_rewrite_or_backup() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let body = release_json("1.0", None, false, false, Some(json!([{"name": "package.tar.gz", "browser_download_url": URL}]))).to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok(body.clone()), Ok(body)]);
    let runner = MockRunner::default();
    let (changes, backup) = update_sources(
        &fix.root,
        &["one".to_string(), "two".to_string()],
        4,
        None,
        fetcher,
        &runner,
    )
    .await
    .unwrap();
    assert!(changes.is_empty());
    assert!(backup.is_none());
    assert!(runner.prefetch_calls.lock().unwrap().is_empty());
    assert_eq!(fs::read(&fix.sources_path).unwrap(), fix.original);
}

#[tokio::test]
async fn success_is_one_write_and_backup_contains_original() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let body = release_json("2.0", None, false, false, None).to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok(body.clone()), Ok(body)]);
    let runner = MockRunner::default();
    let (changes, backup) = update_sources(
        &fix.root,
        &["one".to_string(), "two".to_string()],
        4,
        None,
        fetcher,
        &runner,
    )
    .await
    .unwrap();
    assert_eq!(changes, vec!["one", "two"]);
    let backup_path = backup.unwrap();
    assert_eq!(fs::read(&backup_path).unwrap(), fix.original);
    let updated: BTreeMap<String, SourceLock> =
        serde_json::from_slice(&fs::read(&fix.sources_path).unwrap()).unwrap();
    assert_eq!(updated["one"].version, "2.0");
    assert_eq!(updated["two"].version, "2.0");
}

#[tokio::test]
async fn updating_one_package_preserves_other_recipes_lock_fields() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let mut original: Value = serde_json::from_slice(&fix.original).unwrap();
    original["two"]["platforms"] = json!({"x86_64-linux": {"enabled": true}});
    fs::write(&fix.sources_path, serde_json::to_vec(&original).unwrap()).unwrap();
    let body = release_json("2.0", None, false, false, None).to_string();
    let (changes, _) = update_sources(
        &fix.root, &["one".to_string()], 4, None,
        MockFetcher::from_texts(vec![Ok(body)]), &MockRunner::default(),
    )
    .await
    .unwrap();
    assert_eq!(changes, vec!["one"]);
    let updated: Value = serde_json::from_slice(&fs::read(&fix.sources_path).unwrap()).unwrap();
    assert_eq!(updated["one"]["version"], "2.0");
    assert_eq!(updated["two"], original["two"]);
}

#[tokio::test]
async fn second_failed_fetch_leaves_entire_lock_unchanged() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let body = release_json("2.0", None, false, false, None).to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok(body.clone()), Ok(body)]);
    let runner = MockRunner {
        prefetch_responses: Mutex::new(vec![
            Ok(json!({ "hash": SHA256 }).to_string()),
            Err(UpdateError::new("download failed")),
        ]),
        ..Default::default()
    };
    assert!(update_sources(
        &fix.root,
        &["one".to_string(), "two".to_string()],
        4,
        None,
        fetcher,
        &runner,
    )
    .await
    .is_err());
    assert_eq!(fs::read(&fix.sources_path).unwrap(), fix.original);
}

#[tokio::test]
async fn candidate_failure_does_not_prefetch() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let fetcher = MockFetcher::from_texts(vec![Err(UpdateError::new("network"))]);
    let runner = MockRunner::default();
    let err = update_sources(
        &fix.root,
        &["one".to_string()],
        4,
        None,
        fetcher,
        &runner,
    )
    .await
    .unwrap_err();
    assert!(err.message.contains("one: network"));
    assert!(runner.prefetch_calls.lock().unwrap().is_empty());
    assert_eq!(fs::read(&fix.sources_path).unwrap(), fix.original);
}

#[tokio::test]
async fn external_edit_and_config_edit_abort_without_overwriting() {
    struct EditingRunner {
        target: PathBuf,
        content: &'static str,
    }
    impl CommandRunner for EditingRunner {
        fn prefetch_file(&self, _: &str, _: &str) -> Result<String, UpdateError> {
            fs::write(&self.target, self.content).unwrap();
            Ok(json!({ "hash": SHA256 }).to_string())
        }
        fn nix_build(&self, _: &Path, _: &[String]) -> Result<(), UpdateError> {
            Ok(())
        }
    }

    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let body = release_json("2.0", None, false, false, None).to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok(body.clone())]);
    let runner = EditingRunner {
        target: fix.sources_path.clone(),
        content: "{\"external\": true}\n",
    };
    let err = update_sources(&fix.root, &["one".to_string()], 4, None, fetcher, &runner)
        .await
        .unwrap_err();
    assert!(err.message.contains("changed during update"));
    assert_eq!(
        fs::read_to_string(&fix.sources_path).unwrap(),
        "{\"external\": true}\n"
    );

    let fix2 = RepoFixture::new();
    let fetcher2 = MockFetcher::from_texts(vec![Ok(body)]);
    let runner2 = EditingRunner {
        target: fix2.root.join("pkgs/update-config.json"),
        content: "{}",
    };
    let err2 = update_sources(&fix2.root, &["one".to_string()], 4, None, fetcher2, &runner2)
        .await
        .unwrap_err();
    assert!(err2.message.contains("update-config.json changed"));
    assert_eq!(fs::read(&fix2.sources_path).unwrap(), fix2.original);
}

#[test]
fn concurrent_update_rejected() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let _lock = update_lock(&fix.root).unwrap();
    let err = match update_lock(&fix.root) {
        Ok(_) => panic!("second lock acquisition should fail"),
        Err(err) => err,
    };
    assert!(err.message.contains("Another package update"));
}

#[tokio::test]
async fn explicit_names_single_version_and_downgrade_checks() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let runner = MockRunner::default();
    let fetcher = MockFetcher::from_texts(vec![]);
    assert!(update_sources(&fix.root, &[], 4, None, fetcher.clone(), &runner)
        .await
        .is_err());

    let err = update_sources(
        &fix.root,
        &["one".to_string(), "two".to_string()],
        4,
        Some("2.0"),
        fetcher,
        &runner,
    )
    .await
    .unwrap_err();
    assert!(err.message.contains("exactly one"));

    let old_body = release_json("0.9", None, false, false, None).to_string();
    let old_fetcher = MockFetcher::from_texts(vec![Ok(old_body)]);
    let err2 = update_sources(&fix.root, &["one".to_string()], 4, None, old_fetcher, &runner)
        .await
        .unwrap_err();
    assert!(err2.message.contains("older than"));
    assert!(runner.prefetch_calls.lock().unwrap().is_empty());
}

#[test]
fn build_has_one_argument_vector_and_rejects_shell_payload() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let (config, _) = load_metadata(&fix.root).unwrap();
    let runner = MockRunner::default();
    build_packages(
        &fix.root,
        &["one".to_string(), "two".to_string(), "one".to_string()],
        &config,
        &runner,
    )
    .unwrap();
    let calls = runner.build_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].1,
        vec![
            ".#packages.x86_64-linux.one",
            ".#packages.x86_64-linux.two"
        ]
    );
    assert!(build_packages(
        &fix.root,
        &["one;touch /tmp/pwn".to_string()],
        &config,
        &runner
    )
    .is_err());
}

#[test]
fn adapter_urls_and_malformed_lock_validated_offline() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let mut cfg = fix.config_json.clone();
    cfg["packages"]["one"]["api"] = Value::String("http://example.com/releases/latest".to_string());
    fs::write(
        fix.root.join("pkgs/update-config.json"),
        serde_json::to_vec(&cfg).unwrap(),
    )
    .unwrap();
    let err = load_metadata(&fix.root).unwrap_err();
    assert!(err.message.contains("HTTPS"));

    let fix2 = RepoFixture::new();
    let mut bad_src = fix2.sources_json.clone();
    bad_src.get_mut("one").unwrap().hash = "not-a-hash".to_string();
    fs::write(&fix2.sources_path, serde_json::to_vec(&bad_src).unwrap()).unwrap();
    assert!(load_metadata(&fix2.root).is_err());

    let fix3 = RepoFixture::new();
    let mut cfg3 = fix3.config_json.clone();
    cfg3["packages"]["one"] = json!({
        "kind": "release",
        "adapter": "claude-code",
        "latest": "https://example.com/latest",
        "baseUrl": "https://example.com/"
    });
    fs::write(
        fix3.root.join("pkgs/update-config.json"),
        serde_json::to_vec(&cfg3).unwrap(),
    )
    .unwrap();
    let mut src3 = fix3.sources_json.clone();
    src3.insert(
        "one".to_string(),
        SourceLock {
            build_id: None,
            checksum: Some("ff".repeat(32)),
            hash: SHA256.to_string(),
            primary_runtime: None,
            url: "https://example.com/2.1.3/linux-x64/claude.zst".to_string(),
            version: "2.1.3".to_string(),
        },
    );
    fs::write(&fix3.sources_path, serde_json::to_vec(&src3).unwrap()).unwrap();
    let err3 = load_metadata(&fix3.root).unwrap_err();
    assert!(err3.message.contains("compressed asset SHA256"));
}

#[test]
fn cli_parsing_and_flake_diff_work_accurately() {
    match parse_args(&["validate".to_string()]).unwrap() {
        ParseOutcome::Parsed(cli) => assert_eq!(cli.command, Command::Validate),
        _ => panic!("expected parsed"),
    }
    assert!(parse_args(&["check".to_string(), "--jobs".to_string(), "17".to_string()]).is_err());

    let temp = TempDir::new().unwrap();
    let old = temp.path().join("old.lock");
    let new = temp.path().join("new.lock");
    fs::write(
        &old,
        json!({
            "nodes": {
                "nixpkgs": { "locked": { "rev": "0123456789abcdef" } },
                "home-manager": { "locked": { "rev": "fedcba9876543210" } }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        &new,
        json!({
            "nodes": {
                "nixpkgs": { "locked": { "rev": "aaaaabbbbbccccc1" } },
                "home-manager": { "locked": { "rev": "1111122222333334" } }
            }
        })
        .to_string(),
    )
    .unwrap();
    let diff = flake_diff(&old, &new).unwrap();
    assert_eq!(
        diff,
        "  nixpkgs: 0123456789ab → aaaaabbbbbcc\n  home-manager: fedcba987654 → 111112222233"
    );
}

#[tokio::test]
async fn update_all_sources_validates_updates_newer_and_skips_older() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let newer = release_json("2.0", None, false, false, None).to_string();
    let older = release_json("0.9", None, false, false, None).to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok(newer), Ok(older)]);
    let runner = MockRunner::default();

    let (pkg_count, rows, changes, backup) =
        update_all_sources(&fix.root, 2, fetcher, &runner)
            .await
            .unwrap();
    assert_eq!(pkg_count, 3);
    assert_eq!(rows.len(), 2);
    assert_eq!(changes.len(), 1);
    assert!(backup.is_some());
    assert_eq!(runner.prefetch_calls.lock().unwrap().len(), 1);

    // Reject conflicting --all flags in CLI parsing.
    assert!(parse_args(&["update".to_string(), "--all".to_string(), "one".to_string()]).is_err());
    assert!(parse_args(&[
        "update".to_string(),
        "--all".to_string(),
        "--version".to_string(),
        "1.0".to_string(),
    ])
    .is_err());
    match parse_args(&["update".to_string(), "--all".to_string()]).unwrap() {
        ParseOutcome::Parsed(cli) => assert_eq!(
            cli.command,
            Command::Update {
                names: vec![],
                all: true,
                jobs: 4,
                version: None,
                build: false,
            }
        ),
        _ => panic!("expected parsed update --all"),
    }
}

#[tokio::test]
async fn claude_code_with_manifest_file_verifies_checksum() {
    let entry: PackageEntry = json!({
        "adapter": "claude-code",
        "latest": "https://example.com/latest",
        "baseUrl": "https://example.com/releases",
        "manifestFile": "manifest.zst.json"
    })
    .as_object()
    .unwrap()
    .clone();
    let manifest = json!({
        "version": "2.1.360",
        "platforms": {
            "linux-x64": {
                "binary": "claude.zst",
                "checksum": "00".repeat(32)
            }
        }
    })
    .to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok("2.1.360\n".to_string()), Ok(manifest)]);
    let res = resolve_candidate(&entry, None, fetcher.as_ref()).await.unwrap();
    assert_eq!(res.version, "2.1.360");
    assert_eq!(res.hash.as_deref(), Some(SHA256));
    assert_eq!(
        fetcher.calls(),
        vec![
            "https://example.com/latest",
            "https://example.com/releases/2.1.360/manifest.zst.json"
        ]
    );
}

#[tokio::test]
async fn antigravity_hub_yaml_parses_build_id_and_rejects_malformed() {
    let entry: PackageEntry = json!({
        "adapter": "antigravity-hub",
        "manifest": "https://example.com/manifest/latest-x64-linux.yml",
        "baseUrl": "https://example.com/hub",
        "asset": "linux-x64/Antigravity.tar.gz"
    })
    .as_object()
    .unwrap()
    .clone();
    let yml = "\
version: '2.43.1'
files:
  - url: https://example.com/hub/2.43.1-4643048328658944/linux-x64/Antigravity.AppImage
    sha512: deadbeef
path: Antigravity.AppImage
";
    let fetcher = MockFetcher::from_texts(vec![Ok(yml.to_string()), Ok(yml.to_string())]);
    let cand = resolve_candidate(&entry, None, fetcher.as_ref()).await.unwrap();
    assert_eq!(cand.version, "2.43.1");
    assert_eq!(cand.build_id.as_deref(), Some("4643048328658944"));
    assert_eq!(
        cand.url,
        "https://example.com/hub/2.43.1-4643048328658944/linux-x64/Antigravity.tar.gz"
    );
    assert!(cand.hash.is_none());

    assert!(resolve_candidate(&entry, Some("2.42.0"), fetcher.as_ref())
        .await
        .is_err());
    assert!(parse_antigravity_hub_manifest("version: 2.43.1\n").is_err());
    assert!(parse_antigravity_hub_manifest(
        "version: 2.43.1\nfiles:\n  - url: https://example.com/hub/2.43.1-notdigits/a.AppImage\n"
    )
    .is_err());
}

#[tokio::test]
async fn antigravity_cli_manifest_and_sha512() {
    let entry: PackageEntry = json!({
        "adapter": "antigravity-cli",
        "latest": "https://example.com/cli/latest",
        "baseUrl": "https://example.com/cli",
        "platform": "linux-x64"
    })
    .as_object()
    .unwrap()
    .clone();
    let manifest = json!({
        "version": "1.6.6",
        "platforms": {
            "linux-x64": {
                "url": "https://example.com/cli/1.6.6-524/linux-x64/cli_linux_x64.tar.gz",
                "sha512": "00".repeat(64)
            }
        }
    })
    .to_string();
    let fetcher = MockFetcher::from_texts(vec![Ok("1.6.6\n".to_string()), Ok(manifest)]);
    let cand = resolve_candidate(&entry, None, fetcher.as_ref()).await.unwrap();
    assert_eq!(cand.version, "1.6.6");
    assert_eq!(cand.hash.as_deref(), Some(sha512_zeros().as_str()));
    assert_eq!(
        fetcher.calls(),
        vec![
            "https://example.com/cli/latest",
            "https://example.com/cli/1.6.6/manifest.json"
        ]
    );

    let bad_fetcher = MockFetcher::from_texts(vec![
        Ok("1.6.6\n".to_string()),
        Ok(json!({ "version": "1.6.6", "platforms": {} }).to_string()),
    ]);
    assert!(resolve_candidate(&entry, None, bad_fetcher.as_ref())
        .await
        .is_err());
}

#[tokio::test]
async fn chatgpt_apt_tracks_primary_runtime_updates_and_rejects_bad_format() {
    let _guard = ENV_LOCK.lock().unwrap();
    let fix = RepoFixture::new();
    let mut cfg = fix.config_json.clone();
    cfg["packages"]["one"] = json!({
        "kind": "release",
        "adapter": "chatgpt-apt",
        "index": "https://example.com/apt/Packages.gz",
        "baseUrl": "https://example.com/apt/",
        "package": "chatgpt",
        "architecture": "amd64",
        "primaryRuntimeManifest": "https://example.com/runtime/LATEST.json"
    });
    fs::write(
        fix.root.join("pkgs/update-config.json"),
        serde_json::to_vec(&cfg).unwrap(),
    )
    .unwrap();
    let mut src = fix.sources_json.clone();
    src.insert(
        "one".to_string(),
        SourceLock {
            build_id: None,
            checksum: None,
            hash: SHA256.to_string(),
            primary_runtime: Some(PrimaryRuntimeLock {
                hash: SHA256.to_string(),
                url: "https://example.com/runtime/26.1.0.tar.xz".to_string(),
                version: "26.1.0".to_string(),
            }),
            url: "https://example.com/apt/pool/chatgpt_1.0_amd64.deb".to_string(),
            version: "1.0".to_string(),
        },
    );
    fs::write(&fix.sources_path, serde_json::to_vec(&src).unwrap()).unwrap();

    let apt_text = format!(
        "Package: chatgpt\nArchitecture: amd64\nVersion: 1.0\nFilename: pool/chatgpt_1.0_amd64.deb\nSHA256: {}\n",
        "00".repeat(32)
    );
    let pr_newer = json!({
        "bundleVersion": "26.2.0",
        "archiveUrl": "https://example.com/runtime/26.2.0.tar.xz",
        "archiveSha256": "00".repeat(32),
        "format": "tar.xz"
    })
    .to_string();

    let fetcher = MockFetcher::from_texts(vec![Ok(apt_text.clone()), Ok(pr_newer)]);
    let runner = MockRunner::default();
    let (changes, _) = update_sources(&fix.root, &["one".to_string()], 4, None, fetcher, &runner)
        .await
        .unwrap();
    assert_eq!(changes, vec!["one"]);
    assert_eq!(runner.prefetch_calls.lock().unwrap().len(), 2);

    let updated: BTreeMap<String, SourceLock> =
        serde_json::from_slice(&fs::read(&fix.sources_path).unwrap()).unwrap();
    assert_eq!(
        updated["one"].primary_runtime.as_ref().unwrap().version,
        "26.2.0"
    );

    let pr_bad_fmt = json!({
        "bundleVersion": "26.3.0",
        "archiveUrl": "https://example.com/runtime/26.3.0.zip",
        "archiveSha256": "00".repeat(32),
        "format": "zip"
    })
    .to_string();
    let bad_fetcher = MockFetcher::from_texts(vec![Ok(apt_text), Ok(pr_bad_fmt)]);
    assert!(
        update_sources(&fix.root, &["one".to_string()], 4, None, bad_fetcher, &runner)
            .await
            .is_err()
    );

    // Older primary runtime with same main version must report Older.
    let current = &updated["one"];
    let cand_older_pr = Candidate {
        version: "1.0".to_string(),
        url: current.url.clone(),
        hash: Some(SHA256.to_string()),
        build_id: None,
        primary_runtime: Some(PrimaryRuntimeCandidate {
            version: "26.1.0".to_string(),
            url: "https://example.com/runtime/26.1.0.tar.xz".to_string(),
            hash: Some(SHA256.to_string()),
        }),
    };
    assert_eq!(source_status(current, &cand_older_pr).unwrap(), SourceStatus::Older);
}
