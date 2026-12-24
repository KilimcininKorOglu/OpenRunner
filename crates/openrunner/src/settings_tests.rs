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
        "cache_server": true,
        "cache_server_max_size": "30GB",
        "history_max_days": 30,
        "history_max_size": "1536MB",
        "max_concurrent_jobs": 2,
        "min_free_disk": "10GB",
        "fork_pull_requests_disabled": ["a", "b"],
        "auto_update": true,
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
    let formats = json!(["text", "json"]);
    for (key, values) in [
        ("execution_mode", modes),
        ("log_level", levels),
        ("log_format", formats),
    ] {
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
        cache_server: None,
        extra_env: None,
    };
    assert_eq!(shown.registrations, [none]);
}

/// The page and MCP send the variables of a registration as text with a line
/// for each, and the file has a table.
#[tokio::test(start_paused = true)]
async fn the_variables_of_a_registration_can_be_changed() {
    let text = "[registrations.a]\ncpus = 1\n\n[registrations.a.extra_env]\n# The tools.\nTOOLS = \"/old\" # here\nGONE = \"1\"\n\n[registrations.b]\ncpus = 2\n";
    let mut file = File::new(Some(text), &[]);
    let change = |value: Option<&str>| json!({ "registrations": { "a": { "extra_env": value } } });
    let shown = |file: &File| file.view().registrations[0].extra_env.clone();
    assert_eq!(shown(&file).as_deref(), Some("GONE=1\nTOOLS=/old"));

    file.change(change(Some("TOOLS=/new:/x,y;z=1\n\nEMPTY=\n")))
        .await
        .unwrap();
    let expected = "[registrations.a]\ncpus = 1\n\n[registrations.a.extra_env]\n# The tools.\nTOOLS = \"/new:/x,y;z=1\" # here\nEMPTY = \"\"\n\n[registrations.b]\ncpus = 2\n";
    assert_eq!(file.text(), expected);
    let lines = "EMPTY=\nTOOLS=/new:/x,y;z=1";
    assert_eq!(shown(&file).as_deref(), Some(lines));
    // The process is asked to take the change.
    assert!(file.requests.try_recv().is_ok());

    for wrong in ["NAME", "A=1\nB", "=1", "A=1\u{0}", "A=1\rB=2"] {
        let error = file.refused(change(Some(wrong))).await;
        assert!(
            matches!(error, SettingsError::Type(_) | SettingsError::Invalid(_)),
            "{error}"
        );
    }
    // The file holds at most 64 KiB.
    let large = format!("A={}", "x".repeat(64 * 1024));
    let error = file.refused(change(Some(&large))).await;
    assert!(matches!(error, SettingsError::TooLarge), "{error}");

    for none in [None, Some("")] {
        file.change(change(Some("A=1"))).await.unwrap();
        assert_eq!(shown(&file).as_deref(), Some("A=1"));
        file.change(change(none)).await.unwrap();
        assert_eq!(shown(&file), None);
        assert!(!file.text().contains("extra_env"), "{}", file.text());
    }
}

#[tokio::test(start_paused = true)]
async fn the_variables_that_the_environment_sets_are_locked() {
    let json = r#"{"a":{"X":"1"}}"#;
    let mut file = File::new(Some(""), &[("OPENRUNNER_REGISTRATION_EXTRA_ENV", json)]);
    let view = file.view();
    assert_eq!(view.registrations_locked, ["extra_env"]);
    assert_eq!(view.registrations[0].extra_env.as_deref(), Some("X=1"));
    let change = json!({ "registrations": { "a": { "extra_env": "X=2" } } });
    let error = file.refused(change).await;
    assert!(
        matches!(error, SettingsError::Locked("extra_env")),
        "{error}"
    );
}

/// The page and MCP send the values of a registration as texts, and the file
/// has a switch as true or false.
#[tokio::test(start_paused = true)]
async fn a_registration_can_leave_the_cache_server_and_come_back() {
    let mut file = File::new(Some("cache_server = true\n"), &[]);
    for value in ["false", "true"] {
        file.change(json!({ "registrations": { "a": { "cache_server": value } } }))
            .await
            .unwrap();
        let line = format!("cache_server = {value}\n");
        assert!(file.text().ends_with(&line), "{}", file.text());
        assert_eq!(file.view().registrations[0].cache_server, Some(value));
        // The process is asked to take each change.
        assert!(file.requests.try_recv().is_ok());
    }
    for wrong in ["", "no", "1", "true\n[b]"] {
        let change = json!({ "registrations": { "a": { "cache_server": wrong } } });
        let error = file.refused(change).await;
        assert!(
            matches!(error, SettingsError::Type("cache_server")),
            "{error}"
        );
    }
    file.change(json!({ "registrations": { "a": { "cache_server": null } } }))
        .await
        .unwrap();
    assert!(file.text().starts_with("cache_server = true\n"));
    assert!(!file.text().contains("false"), "{}", file.text());
    assert_eq!(file.text().matches("cache_server").count(), 1);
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
        "mcp_token_hash",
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
        ("max_concurrent_jobs", json!("2")),
        ("max_concurrent_jobs", json!(0.5)),
        ("min_free_disk", json!(10)),
        ("auto_update", json!("true")),
        ("auto_update", json!(1)),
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
        ("cache_server_max_size", json!("-1GB")),
        ("history_max_days", json!(0)),
        ("max_concurrent_jobs", json!(-1)),
        ("min_free_disk", json!("-1GB")),
        ("execution_mode", json!("vm")),
        ("log_level", json!("loud")),
        ("log_format", json!("xml")),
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

/// A comment right above a table is about it; one that a blank line parts
/// from it is not.
#[tokio::test(start_paused = true)]
async fn a_forgotten_registration_leaves_the_rest_of_the_file() {
    let text = "# Forks.\nfork_pull_requests_disabled = [\"a\", \"build.1\", \"b\"] # two\n\n# The machines.\n\n# The build machine.\n[registrations.\"build.1\"]\ncpus = 2 # half\nmemory = \"1g\"\n\n[registrations.\"build.10\"]\ncpus = 1\n";
    let mut file = File::new(Some(text), &[]);
    assert!(file.store.forget("build.1").unwrap());
    let expected = "# Forks.\nfork_pull_requests_disabled = [\"a\", \"b\"] # two\n\n# The machines.\n\n[registrations.\"build.10\"]\ncpus = 1\n";
    assert_eq!(file.text(), expected);
    let mode = fs::metadata(file.path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // The caller reloads when it is ready.
    assert!(file.requests.try_recv().is_err());
    // Another one is still there, and the last table goes the same way.
    assert!(file.store.forget("build.10").unwrap());
    let expected =
        "# Forks.\nfork_pull_requests_disabled = [\"a\", \"b\"] # two\n\n# The machines.\n";
    assert_eq!(file.text(), expected);
}

#[tokio::test(start_paused = true)]
async fn a_registration_is_forgotten_in_every_form_the_file_may_have() {
    for text in [
        "registrations = { a = { cpus = 1 }, b = { cpus = 2 } }\n",
        "registrations.a.cpus = 1\nregistrations.b.cpus = 2\n",
        "[registrations]\na = { cpus = 1 }\nb = { cpus = 2 }\n",
        "[registrations]\n# Small.\n[registrations.a]\ncpus = 1\n[registrations.b]\ncpus = 2\n",
    ] {
        let file = File::new(Some(text), &[]);
        assert!(file.store.forget("a").unwrap(), "{text}");
        let left = file.view().registrations;
        let left: Vec<_> = left
            .iter()
            .map(|one| (one.name.as_str(), one.cpus.as_deref()))
            .collect();
        assert_eq!(left, [("b", Some("2"))], "{text}: {}", file.text());
    }
}

#[tokio::test(start_paused = true)]
async fn a_comment_among_the_listed_names_stays() {
    let text = "fork_pull_requests_disabled = [\n    \"a\",\n    # Public.\n    \"b\",\n    \"c\",\n    # Last.\n    \"a\",\n]\n";
    let file = File::new(Some(text), &[]);
    let listed = || file.shown("fork_pull_requests_disabled").value;
    assert!(file.store.forget("a").unwrap());
    assert_eq!(listed(), json!(["b", "c"]));
    assert!(file.store.forget("b").unwrap());
    assert_eq!(listed(), json!(["c"]));
    for comment in ["# Public.\n", "# Last.\n"] {
        assert!(file.text().contains(comment), "{}", file.text());
    }
}

#[tokio::test(start_paused = true)]
async fn forgetting_a_registration_without_values_writes_nothing() {
    let file = File::new(Some(COMMENTED), &[]);
    for name in ["other", "build", "", "registrations"] {
        assert!(!file.store.forget(name).unwrap(), "{name}");
        assert_eq!(file.text(), COMMENTED, "{name}");
    }
    let without_file = File::new(None, &[]);
    assert!(!without_file.store.forget("a").unwrap());
    assert!(!without_file.path().exists());
}

#[tokio::test(start_paused = true)]
async fn a_registration_is_not_forgotten_in_a_file_that_cannot_be_used() {
    let file = File::new(Some(COMMENTED), &[]);
    let set_mode = |mode| {
        fs::set_permissions(file.dir.path(), fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o500);
    let refused = file.store.forget("build.1");
    set_mode(0o700);
    assert!(matches!(refused, Err(SettingsError::ReadOnly)));
    assert_eq!(file.text(), COMMENTED);

    let broken = format!("log_level = \"loud\"\n{COMMENTED}");
    fs::write(file.path(), &broken).unwrap();
    let refused = file.store.forget("build.1");
    assert!(matches!(refused, Err(SettingsError::Unusable(_))));
    assert_eq!(file.text(), broken);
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
