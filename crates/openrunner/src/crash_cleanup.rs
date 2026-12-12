//! Startup cleanup run before registration polling begins.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use openrunner_protocol::config_refresh::ConfigType;
use openrunner_worker::container::instance_label;
use openrunner_worker::containers::{StaleCleanup, cleanup_stale};
use openrunner_worker::prepare;
use openrunner_worker::which;

use crate::command::Terminal;
use crate::registrations;
use crate::serve::Served;
use crate::setup::JobSettings;

/// Aggregate counters and warnings emitted by startup crash cleanup.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StartupCleanupReport {
    pub pages_removed: u64,
    pub containers_removed: u64,
    pub networks_removed: u64,
    pub workspaces_removed: u64,
    pub temps_cleaned: u64,
    pub warnings: Vec<String>,
}

impl StartupCleanupReport {
    /// Total number of individual artifacts cleaned at startup.
    #[must_use]
    pub const fn cleaned_items(&self) -> u64 {
        self.pages_removed
            + self.containers_removed
            + self.networks_removed
            + self.workspaces_removed
            + self.temps_cleaned
    }
}

/// Cleans leftover `pages/` blocks and per-registration stale containers,
/// networks, `_temp` folders and workspaces before serving begins.
///
/// # Errors
///
/// Returns an I/O error if writing cleanup warnings to `terminal` fails.
pub async fn run<T: Terminal>(
    served: &[Served],
    jobs: &JobSettings,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<StartupCleanupReport> {
    run_with_mode(served, jobs, terminal, false, cfg!(target_os = "macos")).await
}

async fn run_with_mode<T: Terminal>(
    served: &[Served],
    jobs: &JobSettings,
    terminal: &Rc<RefCell<T>>,
    host_only: bool,
    quiet_docker_errors: bool,
) -> io::Result<StartupCleanupReport> {
    let mut report = StartupCleanupReport::default();
    clean_pages(&jobs.pages, &mut report);
    let targets = registration_targets(served, &jobs.work, &mut report);
    if !targets.is_empty() {
        let docker = if host_only {
            None
        } else {
            which::find_docker(jobs.variable("PATH").as_deref(), &jobs.cwd, &|name| {
                jobs.variable(name)
            })
            .ok()
        };
        let selinux = !host_only
            && !cfg!(target_os = "macos")
            && matches!(prepare::enforces(fs::read(&jobs.selinux_enforce)), Ok(true));
        let cwd = PathBuf::from(&jobs.cwd);
        for (label, reg_work) in &targets {
            let worker_report = cleanup_stale(&StaleCleanup {
                docker: docker.as_deref(),
                cwd: &cwd,
                env: &jobs.env,
                waits: jobs.docker_waits,
                label,
                reg_work,
                image: &jobs.image,
                selinux,
                host_only,
                quiet_docker_errors,
            })
            .await;
            merge_worker_report(&mut report, worker_report);
        }
    }
    for warning in &report.warnings {
        terminal.borrow_mut().write_error(warning)?;
    }
    Ok(report)
}

fn merge_worker_report(
    report: &mut StartupCleanupReport,
    worker: openrunner_worker::containers::CleanupReport,
) {
    report.containers_removed += worker.containers_removed;
    report.networks_removed += worker.networks_removed;
    report.workspaces_removed += worker.workspaces_removed;
    report.temps_cleaned += u64::from(worker.temp_cleaned);
    for warning in worker.warnings {
        if !report.warnings.contains(&warning) {
            report.warnings.push(warning);
        }
    }
}

fn registration_targets(
    served: &[Served],
    work_root: &Path,
    report: &mut StartupCleanupReport,
) -> Vec<(String, PathBuf)> {
    let mut targets = Vec::new();
    for entry in served {
        let Ok(reg) = &entry.registration else {
            continue;
        };
        let Ok(runner_text) = entry.store.original_text(ConfigType::Runner) else {
            continue;
        };
        let work_name = entry.store.dir().and_then(Path::file_name).map_or_else(
            || reg.settings.agent_name.clone(),
            |name| name.to_string_lossy().into_owned(),
        );
        if let Err(error) = registrations::check_name(&work_name) {
            report.warnings.push(error.to_string());
            continue;
        }
        targets.push((instance_label(&runner_text), work_root.join(work_name)));
    }
    targets
}

fn clean_pages(pages: &Path, report: &mut StartupCleanupReport) {
    let entries = match fs::read_dir(pages) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            report.warnings.push(format!(
                "Cannot list pages directory '{}': {error}",
                pages.display()
            ));
            return;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        match remove_page_entry(&entry.path()) {
            Ok(()) => report.pages_removed += 1,
            Err(error) => report.warnings.push(format!(
                "Cannot remove stale page '{}': {error}",
                entry.path().display()
            )),
        }
    }
}

fn remove_page_entry(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return fs::remove_file(path);
    }
    fs::remove_dir_all(path)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::rc::Rc;

    use super::*;
    use crate::command::Terminal;
    use crate::config_store::ConfigStore;
    use crate::registration::{RegistrationDir, RegistrationError};
    use crate::setup::tests::with_docker;

    #[derive(Clone, Default)]
    struct Recorder(Rc<RefCell<Vec<String>>>);

    impl Recorder {
        fn errors(&self) -> Vec<String> {
            self.0.borrow().clone()
        }
    }

    impl Terminal for Recorder {
        fn write(&mut self, _text: &str) -> io::Result<()> {
            Ok(())
        }

        fn write_error(&mut self, line: &str) -> io::Result<()> {
            self.0.borrow_mut().push(line.to_owned());
            Ok(())
        }

        fn read_line(&mut self) -> io::Result<Option<String>> {
            Ok(None)
        }

        fn read_secret(&mut self) -> io::Result<Option<String>> {
            Ok(None)
        }
    }

    fn make_reg(root: &Path, name: &str, agent_id: u64) -> Served {
        let dir = root.join("registrations").join(name);
        assert!(fs::create_dir_all(&dir).is_ok());
        assert!(fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).is_ok());
        let runner_json = format!(
            "{{\"agentId\":{agent_id},\"agentName\":\"{name}\",\"poolId\":1,\"serverUrl\":\"https://example.invalid\",\"gitHubUrl\":\"https://example.invalid\"}}"
        );
        let cred_json = "{\"scheme\":\"OAuth\",\"data\":{\"clientId\":\"id\",\"authorizationUrl\":\"https://example.invalid\",\"requireFipsCryptography\":\"False\"}}";
        let rsa_json = "{\"d\":\"AQ==\",\"dp\":\"AQ==\",\"dq\":\"AQ==\",\"exponent\":\"AQAB\",\"inverseQ\":\"AQ==\",\"modulus\":\"AQ==\",\"p\":\"AQ==\",\"q\":\"AQ==\"}";
        for (file, body) in [
            (".runner", runner_json.as_str()),
            (".credentials", cred_json),
            (".credentials_rsaparams", rsa_json),
        ] {
            let path = dir.join(file);
            assert!(fs::write(&path, body).is_ok());
            assert!(fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).is_ok());
        }
        let registration = RegistrationDir::new(&dir).load();
        assert!(registration.is_ok(), "{registration:?}");
        Served {
            name: name.to_owned(),
            registration,
            store: ConfigStore::Dir(dir),
        }
    }

    fn install_fake_docker(root: &Path) -> std::path::PathBuf {
        let log = root.join("docker.calls");
        assert!(fs::write(&log, "").is_ok());
        let docker = root.join("bin/docker");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1\" in\n  ps) printf 'ctr-stale\\n' ;;\n  rm) exit 0 ;;\n  network)\n    if [ \"$2\" = \"ls\" ]; then printf 'net-stale\\n'; fi\n    exit 0\n    ;;\nesac\nexit 0\n",
            log.display()
        );
        assert!(fs::write(&docker, script).is_ok());
        assert!(fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).is_ok());
        log
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_cleanup_removes_pages_containers_networks_temp_and_workspaces() {
        let Ok(root) = tempfile::tempdir() else {
            panic!("temp dir");
        };
        let settings = with_docker(root.path());
        let docker_log = install_fake_docker(root.path());
        assert!(fs::create_dir_all(settings.pages.join("job-1")).is_ok());
        assert!(fs::write(settings.pages.join("job-1/block.txt"), "log").is_ok());

        let reg_work = settings.work.join("reg-a");
        assert!(fs::create_dir_all(reg_work.join("_temp/nested")).is_ok());
        assert!(fs::write(reg_work.join("_temp/nested/file"), "tmp").is_ok());
        assert!(fs::create_dir_all(reg_work.join("stale-repo/stale-repo")).is_ok());
        assert!(fs::write(reg_work.join("stale-repo/stale-repo/a"), "repo").is_ok());
        assert!(fs::create_dir_all(reg_work.join("_actions/org/act")).is_ok());
        assert!(fs::write(reg_work.join("_actions/org/act/main.js"), "keep").is_ok());
        assert!(fs::create_dir_all(reg_work.join("_tool/go")).is_ok());
        assert!(fs::write(reg_work.join("_tool/go/bin"), "keep").is_ok());

        let served = [make_reg(root.path(), "reg-a", 11)];
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let Ok(report) = run_with_mode(&served, &settings, &terminal, false, false).await else {
            panic!("cleanup run failed");
        };

        assert_eq!(report.pages_removed, 1);
        assert_eq!(report.containers_removed, 1);
        assert_eq!(report.networks_removed, 1);
        assert_eq!(report.workspaces_removed, 1);
        assert_eq!(report.temps_cleaned, 1);
        assert_eq!(report.cleaned_items(), 5);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert!(settings.pages.is_dir());
        assert!(!settings.pages.join("job-1").exists());
        assert!(!reg_work.join("stale-repo").exists());
        assert!(reg_work.join("_temp").is_dir());
        assert!(reg_work.join("_actions/org/act/main.js").is_file());
        assert!(reg_work.join("_tool/go/bin").is_file());
        let Ok(calls) = fs::read_to_string(&docker_log) else {
            panic!("read docker log");
        };
        assert!(calls.contains("rm --force ctr-stale"), "{calls}");
        assert!(calls.contains("network rm net-stale"), "{calls}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_cleanup_warns_once_without_docker_and_skips_broken_registrations() {
        let Ok(root) = tempfile::tempdir() else {
            panic!("temp dir");
        };
        let mut settings = with_docker(root.path());
        settings.env.clear();
        assert!(fs::create_dir_all(settings.pages.join("job-2")).is_ok());
        assert!(fs::create_dir_all(settings.work.join("reg-1/_temp/x")).is_ok());
        assert!(fs::create_dir_all(settings.work.join("reg-1/repo")).is_ok());

        let served = [
            make_reg(root.path(), "reg-1", 1),
            make_reg(root.path(), "reg-2", 2),
        ];
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let Ok(report) = run_with_mode(&served, &settings, &terminal, false, false).await else {
            panic!("cleanup run failed");
        };

        assert_eq!(report.pages_removed, 1);
        assert_eq!(report.temps_cleaned, 1);
        assert_eq!(report.workspaces_removed, 1);
        assert_eq!(
            terminal.borrow().errors().len(),
            1,
            "{:?}",
            terminal.borrow().errors()
        );

        let broken = vec![Served {
            name: "broken".to_owned(),
            registration: Err(RegistrationError::Invalid {
                path: root.path().join(".runner"),
                reason: "bad json".to_owned(),
            }),
            store: ConfigStore::Dir(root.path().join("missing")),
        }];
        let terminal_broken = Rc::new(RefCell::new(Recorder::default()));
        let Ok(broken_report) =
            run_with_mode(&broken, &settings, &terminal_broken, false, false).await
        else {
            panic!("cleanup run failed");
        };
        assert_eq!(broken_report, StartupCleanupReport::default());
        assert_eq!(terminal_broken.borrow().errors(), [] as [String; 0]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_cleanup_host_only_cleans_temp_and_workspaces_without_docker_warning() {
        let Ok(root) = tempfile::tempdir() else {
            panic!("temp dir");
        };
        let settings = crate::setup::tests::settings(root.path());
        assert!(fs::create_dir_all(settings.pages.join("job-host")).is_ok());
        let reg_work = settings.work.join("reg-mac");
        assert!(fs::create_dir_all(reg_work.join("_temp/nested")).is_ok());
        assert!(fs::create_dir_all(reg_work.join("stale-repo")).is_ok());
        assert!(fs::create_dir_all(reg_work.join("_actions/a")).is_ok());
        assert!(fs::write(reg_work.join("_actions/a/index.js"), "keep").is_ok());
        assert!(fs::create_dir_all(reg_work.join("_tool/n")).is_ok());
        assert!(fs::write(reg_work.join("_tool/n/bin"), "keep").is_ok());

        let served = [make_reg(root.path(), "reg-mac", 3)];
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let Ok(report) = run_with_mode(&served, &settings, &terminal, true, false).await else {
            panic!("host cleanup run failed");
        };
        assert_eq!(report.pages_removed, 1);
        assert_eq!(report.containers_removed, 0);
        assert_eq!(report.networks_removed, 0);
        assert_eq!(report.temps_cleaned, 1);
        assert_eq!(report.workspaces_removed, 1);
        assert_eq!(report.warnings, [] as [String; 0]);
        assert_eq!(terminal.borrow().errors(), [] as [String; 0]);
        assert!(!reg_work.join("stale-repo").exists());
        assert!(reg_work.join("_actions/a/index.js").is_file());
        assert!(reg_work.join("_tool/n/bin").is_file());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_cleanup_run_cleans_docker_when_available_and_silences_missing_daemon() {
        let Ok(root) = tempfile::tempdir() else {
            panic!("temp dir");
        };
        let settings = with_docker(root.path());
        install_fake_docker(root.path());
        assert!(fs::create_dir_all(settings.work.join("reg-a/_temp/nested")).is_ok());
        let served = [make_reg(root.path(), "reg-a", 11)];
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let Ok(report) = run(&served, &settings, &terminal).await else {
            panic!("cleanup run failed");
        };
        assert_eq!(report.containers_removed, 1);
        assert_eq!(report.networks_removed, 1);
        assert_eq!(report.temps_cleaned, 1);
        assert_eq!(report.warnings, [] as [String; 0]);

        let mut no_docker = crate::setup::tests::settings(root.path());
        no_docker.env.clear();
        assert!(fs::create_dir_all(no_docker.work.join("reg-a/_temp/nested")).is_ok());
        let quiet_term = Rc::new(RefCell::new(Recorder::default()));
        let Ok(quiet_report) = run_with_mode(&served, &no_docker, &quiet_term, false, true).await
        else {
            panic!("quiet cleanup run failed");
        };
        assert_eq!(quiet_report.warnings, [] as [String; 0]);
        assert_eq!(quiet_term.borrow().errors(), [] as [String; 0]);
        assert_eq!(quiet_report.temps_cleaned, 1);
    }
}
