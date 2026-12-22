use std::os::unix::fs::{PermissionsExt, symlink};

use tempfile::TempDir;

use super::*;

/// The store of a process that started with `config`, without a file at
/// `path`, and that takes no request for a reload.
pub(crate) fn store(path: &Path, config: &Config) -> SettingsStore {
    let check = StartCheck::new(path, false, config, &[]);
    let (reload, _) = mpsc::channel(1);
    SettingsStore::new(path, false, &[], config.clone(), check, reload)
}

/// The config file of a process and its store.
struct File {
    dir: TempDir,
    store: SettingsStore,
    requests: mpsc::Receiver<oneshot::Sender<()>>,
}

impl File {
    /// A process that started with `text` in its config file, or without a
    /// file, and `env`.
    fn new(text: Option<&str>, env: &[(&str, &str)]) -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        if let Some(text) = text {
            fs::write(&path, text).unwrap();
        }
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let started =
            Config::parse(text.unwrap_or_default(), &path, &|name| lookup(&env, name)).unwrap();
        let check = StartCheck::new(&path, text.is_some(), &started, &env);
        let (reload, requests) = mpsc::channel(1);
        let store = SettingsStore::new(&path, text.is_some(), &env, started, check, reload);
        Self {
            dir,
            store,
            requests,
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn text(&self) -> String {
        fs::read_to_string(self.path()).unwrap()
    }

    fn view(&self) -> SettingsView {
        self.store.view(Vec::new()).unwrap()
    }

    fn shown(&self, key: &str) -> SettingView {
        let shown = self.view().settings.into_iter();
        shown
            .filter(|setting| setting.key == key)
            .collect::<Vec<_>>()
            .remove(0)
    }

    /// Makes the change `body`, on the current revision when it names none.
    async fn change(&self, mut body: Json) -> Result<(), SettingsError> {
        if body.get("revision").is_none() {
            body["revision"] = json!(self.view().revision);
        }
        self.store
            .change(&serde_json::from_value(body).unwrap())
            .await
    }

    /// Makes `body`, which must be refused and leave everything as it was.
    async fn refused(&mut self, body: Json) -> SettingsError {
        let entries = |dir: &Path| fs::read_dir(dir).unwrap().count();
        let before = (fs::read(self.path()).unwrap(), entries(self.dir.path()));
        let error = self.change(body.clone()).await.unwrap_err();
        let after = (fs::read(self.path()).unwrap(), entries(self.dir.path()));
        assert_eq!(after, before, "{body}");
        assert!(self.requests.try_recv().is_err(), "{body}");
        error
    }
}

const COMMENTED: &str = "# The host of the team.\n\ndefault_image = \"example/old:1\" # pinned\n# Room for the tools.\ncache_max_size = 1024\nunknown_key = 1\n\n# The build machine.\n[registrations.\"build.1\"]\ncpus = 2 # half\n";

#[tokio::test(start_paused = true)]
async fn a_change_keeps_everything_else_of_the_file() {
    let mut file = File::new(Some(COMMENTED), &[]);
    file.change(json!({
        "settings": { "default_image": "example/new:2", "label": "team" },
        "registrations": {
            "build.1": { "cpus": "4", "memory": "2g" },
            "other.2": { "execution_mode": "host" },
        },
    }))
    .await
    .unwrap();
    let expected = "# The host of the team.\n\ndefault_image = \"example/new:2\" # pinned\n# Room for the tools.\ncache_max_size = 1024\nunknown_key = 1\nlabel = \"team\"\n\n# The build machine.\n[registrations.\"build.1\"]\ncpus = \"4\" # half\nmemory = \"2g\"\n\n[registrations.\"other.2\"]\nexecution_mode = \"host\"\n";
    assert_eq!(file.text(), expected);
    let mode = fs::metadata(file.path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // The process is asked to take it at once.
    assert!(file.requests.try_recv().is_ok());
}

#[tokio::test(start_paused = true)]
async fn each_kind_of_setting_comes_back_as_it_was_written() {
    let file = File::new(None, &[]);
    let values = json!({
        "cache_max_size": "20GB",
        "history_max_days": 30,
        "history_max_size": "1536MB",
        "fork_pull_requests_disabled": ["a", "b"],
        "execution_mode": "container",
        "log_level": "debug",
        "web_url": "https://runner.example.com",
    });
    file.change(json!({ "settings": values })).await.unwrap();
    for (key, value) in values.as_object().unwrap() {
        assert_eq!(file.shown(key).value, *value, "{key}");
    }
    // An empty text turns an optional setting off.
    file.change(json!({ "settings": { "web_url": "" } }))
        .await
        .unwrap();
    assert_eq!(file.shown("web_url").value, "");
}

/// The documentation of the settings lists the values.
#[tokio::test(start_paused = true)]
async fn a_setting_with_fixed_values_names_each_of_them() {
    let file = File::new(None, &[]);
    let modes = json!(["auto", "host", "container"]);
    let levels = json!(["error", "warn", "info", "debug", "trace"]);
    for (key, values) in [("execution_mode", modes), ("log_level", levels)] {
        let kind = json!(file.shown(key).kind);
        assert_eq!(kind, json!({ "choice": values }), "{key}");
        for value in values.as_array().unwrap() {
            file.change(json!({ "settings": { key: value } }))
                .await
                .unwrap();
            assert_eq!(file.shown(key).value, *value, "{key}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_value_of_a_registration_can_be_removed() {
    let file = File::new(Some(COMMENTED), &[]);
    let removed = json!({ "build.1": { "cpus": null }, "unknown": { "memory": null } });
    file.change(json!({ "registrations": removed }))
        .await
        .unwrap();
    assert!(!file.text().contains("cpus"), "{}", file.text());
    assert!(!file.text().contains("unknown]"), "{}", file.text());
    let shown = file.store.view(vec!["served".to_owned()]).unwrap();
    let none = RegistrationView {
        name: "served".to_owned(),
        cpus: None,
        memory: None,
        execution_mode: None,
    };
    assert_eq!(shown.registrations, [none]);
}

/// Registrations written inline stay valid TOML.
#[tokio::test(start_paused = true)]
async fn an_inline_registration_can_be_changed() {
    let inline = "registrations = { a = { cpus = 1 } }\n";
    let file = File::new(Some(inline), &[]);
    let values = json!({ "a": { "cpus": "2" }, "b": { "memory": "1g" } });
    file.change(json!({ "registrations": values }))
        .await
        .unwrap();
    let shown = file.view().registrations;
    let shown: Vec<_> = shown
        .iter()
        .map(|one| {
            (
                one.name.as_str(),
                one.cpus.as_deref(),
                one.memory.as_deref(),
            )
        })
        .collect();
    assert_eq!(shown, [("a", Some("2"), None), ("b", None, Some("1g"))]);
}

#[tokio::test(start_paused = true)]
async fn what_the_admin_may_not_change_is_refused() {
    let mut file = File::new(Some(COMMENTED), &[]);
    for key in [
        "web_admin_user",
        "web_admin_password_hash",
        "registrations",
        "unknown_key",
        "",
    ] {
        let error = file.refused(json!({ "settings": { key: "x" } })).await;
        assert!(matches!(error, SettingsError::Unknown), "{key}: {error}");
    }
    let field = json!({ "registrations": { "build.1": { "token": "x" } } });
    assert!(matches!(file.refused(field).await, SettingsError::Unknown));
}

#[tokio::test(start_paused = true)]
async fn a_value_the_service_cannot_use_is_refused() {
    let mut file = File::new(Some(COMMENTED), &[]);
    for (key, value) in [
        ("default_image", json!(1)),
        ("default_image", json!(null)),
        ("cache_max_size", json!(1024)),
        ("history_max_days", json!("30")),
        ("history_max_days", json!(1.5)),
        ("fork_pull_requests_disabled", json!(["a", 1])),
    ] {
        let error = file.refused(json!({ "settings": { key: value } })).await;
        assert!(
            matches!(error, SettingsError::Type(wrong) if wrong == key),
            "{error}"
        );
    }
    for (key, value) in [
        ("default_image", json!("")),
        ("cache_max_size", json!("10 potatoes")),
        ("history_max_days", json!(0)),
        ("execution_mode", json!("vm")),
        ("log_level", json!("loud")),
        ("web_listen", json!("0.0.0.0:8090")),
        ("web_url", json!("javascript:alert(1)")),
        ("fork_pull_requests_disabled", json!(["../a"])),
    ] {
        let error = file.refused(json!({ "settings": { key: value } })).await;
        assert!(
            matches!(&error, SettingsError::Invalid(wrong) if wrong.key() == Some(key)),
            "{error}"
        );
    }
    for (name, value) in [("../a", "1"), ("a]\nlabel = 1\n[b", "1"), ("a", "-1")] {
        let error = file
            .refused(json!({ "registrations": { name: { "cpus": value } } }))
            .await;
        assert!(
            matches!(error, SettingsError::Invalid(_)),
            "{name}: {error}"
        );
    }
}

/// The next start would fail with these, and nothing would serve then.
#[tokio::test(start_paused = true)]
async fn a_change_the_service_could_not_start_with_is_refused() {
    let mut file = File::new(Some(""), &[]);
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = taken.local_addr().map(|address| (taken, address)).unwrap();
    for (key, value, wrong) in [
        ("metrics_listen", taken.1.to_string(), "metrics_listen"),
        ("data_dir", "/nonexistent/data".to_owned(), "data_dir"),
        (
            "web_listen",
            "127.0.0.1:0".to_owned(),
            "web_admin_password_hash",
        ),
    ] {
        let error = file.refused(json!({ "settings": { key: value } })).await;
        assert!(
            matches!(&error, SettingsError::Start(start) if start.key() == Some(wrong)),
            "{error}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_change_on_another_content_of_the_file_is_refused() {
    let mut file = File::new(Some(COMMENTED), &[]);
    let seen = file.view().revision;
    fs::write(file.path(), "label = \"edited\"\n").unwrap();
    let change = json!({ "revision": seen, "settings": { "label": "x" } });
    assert!(matches!(file.refused(change).await, SettingsError::Changed));
}

#[tokio::test(start_paused = true)]
async fn what_an_environment_variable_sets_is_locked() {
    let env = [
        ("OPENRUNNER_LABEL", "from-env"),
        ("OPENRUNNER_REGISTRATION_LIMITS", ""),
    ];
    let mut file = File::new(Some(COMMENTED), &env);
    let label = file.shown("label");
    assert_eq!((label.value, label.locked), (json!("from-env"), true));
    assert!(!file.shown("default_image").locked);
    assert_eq!(file.view().registrations_locked, ["cpus", "memory"]);
    for (change, key) in [
        (json!({ "settings": { "label": "x" } }), "label"),
        (
            json!({ "registrations": { "build.1": { "memory": "1g" } } }),
            "memory",
        ),
    ] {
        let error = file.refused(change).await;
        assert!(
            matches!(error, SettingsError::Locked(locked) if locked == key),
            "{error}"
        );
    }
    // The other field of the same registration is free.
    let mode = json!({ "registrations": { "build.1": { "execution_mode": "host" } } });
    file.change(mode).await.unwrap();
    assert_eq!(
        file.view().registrations[0].execution_mode,
        Some("host"),
        "{}",
        file.text()
    );
}

#[tokio::test(start_paused = true)]
async fn a_file_over_the_limit_is_refused() {
    // The service reads at most 64 KiB.
    let long = format!("# {}\n", "x".repeat(64 * 1024 - 10));
    let mut file = File::new(Some(&long), &[]);
    let change = json!({ "settings": { "label": "team" } });
    assert!(matches!(
        file.refused(change).await,
        SettingsError::TooLarge
    ));
}

#[tokio::test(start_paused = true)]
async fn a_directory_without_write_access_is_shown_and_refuses_a_change() {
    let mut file = File::new(Some(COMMENTED), &[]);
    assert!(file.view().writable);
    let set_mode = |mode| {
        fs::set_permissions(file.dir.path(), fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o500);
    assert!(!file.view().writable);
    let error = file.refused(json!({ "settings": { "label": "x" } })).await;
    let restored = fs::set_permissions(file.dir.path(), fs::Permissions::from_mode(0o700));
    restored.unwrap();
    assert!(matches!(error, SettingsError::ReadOnly), "{error}");
}

#[tokio::test(start_paused = true)]
async fn a_change_goes_to_the_file_behind_a_link() {
    let file = File::new(Some(""), &[]);
    let target = file.dir.path().join("target.toml");
    fs::rename(file.path(), &target).unwrap();
    symlink(&target, file.path()).unwrap();
    file.change(json!({ "settings": { "label": "team" } }))
        .await
        .unwrap();
    assert_eq!(fs::read_link(file.path()).unwrap(), target);
    assert_eq!(fs::read_to_string(target).unwrap(), "label = \"team\"\n");
}

/// The defaults in place of a lost file would drop the login of the admin.
#[tokio::test(start_paused = true)]
async fn a_lost_file_is_not_taken_for_an_empty_one() {
    let file = File::new(Some(COMMENTED), &[]);
    let seen = File::new(None, &[]).view().revision;
    fs::remove_file(file.path()).unwrap();
    let shown = file.store.view(Vec::new());
    assert!(matches!(shown, Err(SettingsError::Unusable(_))));
    let change = json!({ "revision": seen, "settings": { "label": "x" } });
    let error = file.change(change).await.unwrap_err();
    assert!(matches!(error, SettingsError::Unusable(_)), "{error}");
    assert!(!file.path().exists());
}

#[tokio::test(start_paused = true)]
async fn a_setting_only_a_start_reads_waits_for_the_restart() {
    let file = File::new(Some(""), &[]);
    assert_eq!(file.view().needs_restart, Vec::<&str>::new());
    let values = json!({ "reported_version": "3.1.0", "label": "team" });
    file.change(json!({ "settings": values })).await.unwrap();
    assert_eq!(file.view().needs_restart, ["reported_version"]);
    file.change(json!({ "settings": { "reported_version": "3.0.0" } }))
        .await
        .unwrap();
    assert_eq!(file.view().needs_restart, Vec::<&str>::new());
}
