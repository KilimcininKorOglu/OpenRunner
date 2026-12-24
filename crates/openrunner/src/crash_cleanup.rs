//! Startup cleanup run before registration polling begins, while the web
//! interface already answers.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use openrunner_protocol::config_refresh::ConfigType;
use openrunner_worker::container::{Directories, instance_label};
use openrunner_worker::containers::{
    StaleCleanup, ToolsOwner, ToolsRepair, cleanup_stale, repair_tools_owner, tools_owner,
};
use openrunner_worker::prepare;
use openrunner_worker::which;

use crate::cache_store;
use crate::command::Terminal;
use crate::config::{ExecutionPolicy, LogLevel};
use crate::registrations;
use crate::serve::Served;
use crate::setup::JobSettings;

/// The directories of downloaded runtimes that no action uses any more.
const OLD_RUNTIMES: [&str; 3] = ["node20", "node20_alpine", "node20_darwin"];

/// Written before the part of the clean-up that can take minutes.
const CLEANING: &str = "Cleaning up what earlier jobs left and checking the owner of the tool cache. \
                        No job is taken until this is done.\n";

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

/// Cleans leftover `pages/` blocks, old runtimes and per-registration stale
/// containers, networks, `_temp` folders and workspaces before serving begins, then
/// gives the tool cache entries another user owns back to the service.
///
/// # Errors
///
/// Returns an I/O error if writing cleanup warnings to `terminal` fails.
pub async fn run<T: Terminal>(
    served: &[Served],
    jobs: &JobSettings,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<StartupCleanupReport> {
    let tools = Directories::with_tools(
        jobs.work.clone(),
        jobs.externals.clone(),
        jobs.cache.tools_dir(),
        &|name| jobs.variable(name),
    )
    .tools;
    run_with_mode(served, jobs, terminal, None, tools_owner(&tools)).await
}

/// Cleans what an earlier registration of the same name left, before one
/// that was added while the process serves starts. The pages and the tool
/// cache are left alone, since running jobs use them.
///
/// # Errors
///
/// Returns an I/O error if writing cleanup warnings to `terminal` fails.
pub async fn run_for_added<T: Terminal>(
    served: &Served,
    jobs: &JobSettings,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<StartupCleanupReport> {
    let mut report = StartupCleanupReport::default();
    let served = std::slice::from_ref(served);
    let targets = registration_targets(served, &jobs.work, &mut report);
    let selinux = selinux_enforcing(jobs);
    clean_targets(&targets, jobs, None, selinux, &mut report).await;
    write_warnings(&report, terminal)?;
    Ok(report)
}

/// The docker path found in the job `PATH`.
pub(crate) fn find_docker(jobs: &JobSettings) -> Option<String> {
    which::find_docker(jobs.variable("PATH").as_deref(), &jobs.cwd, &|name| {
        jobs.variable(name)
    })
    .ok()
}

struct CleanupTarget {
    work_name: String,
    label: String,
    reg_work: PathBuf,
}

fn cleanup_flags(
    jobs: &JobSettings,
    work_name: &str,
    forced: Option<(bool, bool)>,
) -> (bool, bool) {
    if let Some(flags) = forced {
        return flags;
    }
    match jobs.execution_policy(work_name) {
        ExecutionPolicy::Host => (true, true),
        ExecutionPolicy::Auto => (false, true),
        ExecutionPolicy::Container => (false, false),
    }
}

async fn run_with_mode<T: Terminal>(
    served: &[Served],
    jobs: &JobSettings,
    terminal: &Rc<RefCell<T>>,
    forced: Option<(bool, bool)>,
    tools: Option<ToolsOwner<'_>>,
) -> io::Result<StartupCleanupReport> {
    let (pages, externals) = (jobs.pages.clone(), jobs.externals.clone());
    let caches = jobs.cache_server.server.as_ref();
    let caches = caches.map(|server| server.dir().to_path_buf());
    let mut report = tokio::task::spawn_blocking(move || {
        let mut report = clean_pages(&pages);
        report.warnings.extend(remove_old_runtimes(&externals));
        let kept = caches.as_deref().and_then(remove_uploads);
        report.warnings.extend(kept);
        report
    })
    .await
    .map_err(io::Error::other)?;
    let targets = registration_targets(served, &jobs.work, &mut report);
    if !targets.is_empty() {
        terminal.borrow_mut().write(CLEANING)?;
        let selinux = selinux_enforcing(jobs);
        clean_targets(&targets, jobs, forced, selinux, &mut report).await;
        let repair = ToolsRepair {
            owner: tools,
            cwd: Path::new(&jobs.cwd),
            env: &jobs.env,
            waits: jobs.docker_waits,
            image: &jobs.image,
            selinux,
        };
        let warnings = repair_tools_owner(&repair, &|| find_docker(jobs)).await;
        report.warnings.extend(warnings);
    }
    write_warnings(&report, terminal)?;
    Ok(report)
}

/// Removes the cache entries in `caches` that an earlier process did not
/// complete; returns why that failed.
fn remove_uploads(caches: &Path) -> Option<String> {
    let error = cache_store::remove_uploads(caches).err()?;
    let dir = caches.display();
    Some(format!(
        "Cannot remove the incomplete caches in '{dir}': {error}"
    ))
}

fn selinux_enforcing(jobs: &JobSettings) -> bool {
    !cfg!(target_os = "macos")
        && matches!(prepare::enforces(fs::read(&jobs.selinux_enforce)), Ok(true))
}

fn write_warnings<T: Terminal>(
    report: &StartupCleanupReport,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    let mut terminal = terminal.borrow_mut();
    report
        .warnings
        .iter()
        .try_for_each(|warning| terminal.log(LogLevel::Warn, warning))
}

/// Cleans the stale containers, networks, `_temp` folder and workspaces of
/// each of `targets`.
async fn clean_targets(
    targets: &[CleanupTarget],
    jobs: &JobSettings,
    forced: Option<(bool, bool)>,
    selinux: bool,
    report: &mut StartupCleanupReport,
) {
    let needs_docker = targets
        .iter()
        .any(|target| !cleanup_flags(jobs, &target.work_name, forced).0);
    let docker = if needs_docker {
        find_docker(jobs)
    } else {
        None
    };
    for target in targets {
        let (host_only, quiet_docker_errors) = cleanup_flags(jobs, &target.work_name, forced);
        let target_docker = if host_only { None } else { docker.as_deref() };
        let worker_report = cleanup_stale(&StaleCleanup {
            docker: target_docker,
            cwd: Path::new(&jobs.cwd),
            env: &jobs.env,
            waits: jobs.docker_waits,
            label: &target.label,
            reg_work: &target.reg_work,
            image: &jobs.image,
            selinux: !host_only && selinux,
            host_only,
            quiet_docker_errors,
        })
        .await;
        merge_worker_report(report, worker_report);
    }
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
) -> Vec<CleanupTarget> {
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
        targets.push(CleanupTarget {
            label: instance_label(&runner_text),
            reg_work: work_root.join(&work_name),
            work_name,
        });
    }
    targets
}

/// Removes what is in `pages`; the report holds nothing else.
fn clean_pages(pages: &Path) -> StartupCleanupReport {
    let mut report = StartupCleanupReport::default();
    let entries = match fs::read_dir(pages) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return report,
        Err(error) => {
            report.warnings.push(format!(
                "Cannot list pages directory '{}': {error}",
                pages.display()
            ));
            return report;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        match remove_entry(&entry.path()) {
            Ok(()) => report.pages_removed += 1,
            Err(error) => report.warnings.push(format!(
                "Cannot remove stale page '{}': {error}",
                entry.path().display()
            )),
        }
    }
    report
}

/// Removes the old runtimes in `externals`; returns a warning for each one
/// that stays.
fn remove_old_runtimes(externals: &Path) -> Vec<String> {
    OLD_RUNTIMES
        .iter()
        .map(|name| externals.join(name))
        .filter_map(|path| match remove_entry(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Some(format!(
                "Cannot remove the old runtime '{}': {error}",
                path.display()
            )),
            _ => None,
        })
        .collect()
}

/// Removes a file, a link or a directory with its content; the target of a
/// link stays.
pub(crate) fn remove_entry(path: &Path) -> io::Result<()> {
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
        let Ok(report) =
            run_with_mode(&served, &settings, &terminal, Some((false, false)), None).await
        else {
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

    /// They go without a registration too. The runtime in use and what only
    /// has a similar name stay, and so does the target of a link.
    #[tokio::test(flavor = "current_thread")]
    async fn startup_cleanup_removes_the_runtimes_that_are_not_used_any_more() {
        let root = tempfile::tempdir().unwrap();
        let settings = crate::setup::tests::settings(root.path());
        let kept = ["node24", "node24_alpine", "node20_mine", ".tmp"];
        for name in ["node20", "node20_alpine"].iter().chain(&kept) {
            let bin = settings.externals.join(name).join("bin");
            fs::create_dir_all(&bin).unwrap();
            fs::write(bin.join("node"), "node").unwrap();
        }
        let target = root.path().join("elsewhere");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("file"), "text").unwrap();
        std::os::unix::fs::symlink(&target, settings.externals.join("node20_darwin")).unwrap();

        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let report = run(&[], &settings, &terminal).await.unwrap();
        assert_eq!(report.warnings, [] as [String; 0]);
        let mut left: Vec<String> = fs::read_dir(&settings.externals)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, [".tmp", "node20_mine", "node24", "node24_alpine"]);
        assert!(settings.externals.join("node24/bin/node").is_file());
        assert!(target.join("file").is_file());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_added_registration_is_cleaned_and_the_files_of_running_jobs_stay() {
        let root = tempfile::tempdir().unwrap();
        let settings = JobSettings {
            execution_mode: ExecutionPolicy::Container,
            ..with_docker(root.path())
        };
        let docker_log = install_fake_docker(root.path());
        // The log blocks and the workspace of a job of another registration.
        let page = settings.pages.join("running/block.txt");
        let workspace = settings.work.join("reg-b/repo/repo/a");
        let stale = settings.work.join("reg-a/repo/repo/a");
        for file in [&page, &workspace, &stale] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "text").unwrap();
        }
        let served = make_reg(root.path(), "reg-a", 11);
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let report = run_for_added(&served, &settings, &terminal).await.unwrap();
        assert!(!stale.exists());
        assert!(page.is_file());
        assert!(workspace.is_file());
        assert_eq!(report.workspaces_removed, 1);
        assert_eq!(report.pages_removed, 0);
        let calls = fs::read_to_string(&docker_log).unwrap();
        assert!(calls.contains("rm --force ctr-stale"), "{calls}");
    }

    /// With two registrations the tool cache repair runs once, after the
    /// stale containers of both are removed.
    #[tokio::test(flavor = "current_thread")]
    async fn startup_cleanup_repairs_the_tool_cache_once_after_the_registrations() {
        use std::os::unix::fs::MetadataExt;

        let Ok(root) = tempfile::tempdir() else {
            panic!("temp dir");
        };
        let settings = with_docker(root.path());
        let docker_log = install_fake_docker(root.path());
        let tools = root.path().join("tools");
        let locked = tools.join("go");
        assert!(fs::create_dir_all(&locked).is_ok());
        let Ok(meta) = fs::metadata(root.path()) else {
            panic!("read temp dir owner");
        };
        let owner = ToolsOwner {
            dir: &tools,
            uid: meta.uid(),
            gid: meta.gid(),
        };
        let served = [
            make_reg(root.path(), "reg-a", 1),
            make_reg(root.path(), "reg-b", 2),
        ];
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        assert!(fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).is_ok());
        let result = run_with_mode(
            &served,
            &settings,
            &terminal,
            Some((false, false)),
            Some(owner),
        )
        .await;
        assert!(fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).is_ok());
        let Ok(report) = result else {
            panic!("cleanup run failed");
        };
        let Ok(calls) = fs::read_to_string(&docker_log) else {
            panic!("read docker log");
        };
        let lines: Vec<&str> = calls.lines().collect();
        let repairs: Vec<usize> = (0..lines.len())
            .filter(|&index| lines[index].starts_with("run --rm --user 0 -v "))
            .collect();
        assert_eq!(repairs.len(), 1, "{calls}");
        let last_rm = lines
            .iter()
            .rposition(|line| line.starts_with("rm --force"));
        assert!(last_rm.is_some_and(|rm| rm < repairs[0]), "{calls}");
        // The fake docker changes no owner, so the entry stays foreign.
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.ends_with("still has entries another user owns.")),
            "{:?}",
            report.warnings
        );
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
        let Ok(report) =
            run_with_mode(&served, &settings, &terminal, Some((false, false)), None).await
        else {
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
        let Ok(broken_report) = run_with_mode(
            &broken,
            &settings,
            &terminal_broken,
            Some((false, false)),
            None,
        )
        .await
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
        let Ok(report) =
            run_with_mode(&served, &settings, &terminal, Some((true, false)), None).await
        else {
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

    /// A process that does not own the data directory has no cache server, and
    /// the service beside it may write the upload.
    #[tokio::test(flavor = "current_thread")]
    async fn startup_cleanup_removes_incomplete_caches_of_the_own_data_directory_only() {
        let root = tempfile::tempdir().unwrap();
        let caches = root.path().join("caches");
        let upload = caches.join("uploads/one");
        let entry = caches.join("1/whole");
        for dir in [&upload, &entry] {
            fs::create_dir_all(dir).unwrap();
        }
        let mut settings = crate::setup::tests::settings(root.path());
        let served = [make_reg(root.path(), "reg", 3)];
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let host = Some((true, false));
        let report = run_with_mode(&served, &settings, &terminal, host, None).await;
        assert_eq!(report.unwrap().warnings, [] as [String; 0]);
        assert!(upload.exists());
        let own = crate::cache_server::CacheServer::new(caches, 1000);
        settings.cache_server.server = Some(own);
        let report = run_with_mode(&served, &settings, &terminal, host, None).await;
        assert_eq!(report.unwrap().warnings, [] as [String; 0]);
        assert!(!upload.exists());
        assert!(entry.exists());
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
        let Ok(quiet_report) =
            run_with_mode(&served, &no_docker, &quiet_term, Some((false, true)), None).await
        else {
            panic!("quiet cleanup run failed");
        };
        assert_eq!(quiet_report.warnings, [] as [String; 0]);
        assert_eq!(quiet_term.borrow().errors(), [] as [String; 0]);
        assert_eq!(quiet_report.temps_cleaned, 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_cleanup_honors_per_registration_execution_policy() {
        let Ok(root) = tempfile::tempdir() else {
            panic!("temp dir");
        };
        let mut settings = with_docker(root.path());
        let docker_log = install_fake_docker(root.path());
        settings.execution_mode = crate::config::ExecutionPolicy::Auto;
        settings
            .registration_execution_modes
            .insert("reg-host".to_owned(), crate::config::ExecutionPolicy::Host);
        settings.registration_execution_modes.insert(
            "reg-ctr".to_owned(),
            crate::config::ExecutionPolicy::Container,
        );

        let served = [
            make_reg(root.path(), "reg-host", 1),
            make_reg(root.path(), "reg-auto", 2),
            make_reg(root.path(), "reg-ctr", 3),
        ];
        for name in ["reg-host", "reg-auto", "reg-ctr"] {
            assert!(fs::create_dir_all(settings.work.join(name).join("_temp/x")).is_ok());
        }
        let terminal = Rc::new(RefCell::new(Recorder::default()));
        let Ok(report) = run(&served, &settings, &terminal).await else {
            panic!("cleanup run failed");
        };
        // Host registration skips Docker while auto and container registrations clean 1 each.
        assert_eq!(report.containers_removed, 2, "{report:?}");
        assert_eq!(report.networks_removed, 2, "{report:?}");
        assert_eq!(report.temps_cleaned, 3);
        assert_eq!(report.warnings, [] as [String; 0]);
        let calls = fs::read_to_string(&docker_log).unwrap_or_default();
        assert_eq!(calls.matches("rm --force ctr-stale").count(), 2, "{calls}");

        // Without Docker CLI, only Container policy emits a warning; Host and Auto stay silent.
        let mut missing_docker = settings;
        missing_docker.env.clear();
        let term_no_docker = Rc::new(RefCell::new(Recorder::default()));
        let Ok(no_docker_report) = run(&served[..2], &missing_docker, &term_no_docker).await else {
            panic!("host/auto without docker failed");
        };
        assert_eq!(no_docker_report.warnings, [] as [String; 0]);

        let term_ctr = Rc::new(RefCell::new(Recorder::default()));
        let Ok(ctr_report) = run(&served[2..], &missing_docker, &term_ctr).await else {
            panic!("container without docker failed");
        };
        assert_eq!(ctr_report.warnings.len(), 1, "{ctr_report:?}");
    }
}
