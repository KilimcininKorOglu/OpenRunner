use std::path::{Path, PathBuf};

use super::*;

// The label (DockerCommandManager.cs:50-52, IOUtil.cs:60-75). Each expected
// value is the first six hex digits `shasum -a 256` gives for the text
// lower-cased the way the runner's .NET does it.

#[test]
fn the_label_is_the_start_of_the_hash_of_the_lower_cased_runner_file() {
    let runner = r#"{"AgentId":1,"AgentName":"Runner-A","PoolId":1}"#;
    // printf '{"agentid":1,"agentname":"runner-a","poolid":1}' | shasum -a 256
    assert_eq!(instance_label(runner), "714225");
}

#[test]
fn two_registrations_get_two_labels() {
    // A job's clean-up removes every container with its label
    // (ContainerOperationProvider.cs:74-91); a shared label would remove
    // the other registration's running job container.
    let a = instance_label(r#"{"AgentId":1,"AgentName":"Runner-A","PoolId":1}"#);
    let b = instance_label(r#"{"AgentId":2,"AgentName":"Runner-B","PoolId":1}"#);
    assert_eq!((a.as_str(), b.as_str()), ("714225", "861263"));
}

#[test]
fn the_label_lower_cases_like_the_runner_and_keeps_the_dotted_capital_i() {
    // Measured with the runner's .NET in its SDK image: ToLowerInvariant
    // keeps U+0130 and maps both sigmas of "ΣΑΣ" to U+03C3.
    // printf '{"agentname":"\xc4\xb0stanbul-\xcf\x83\xce\xb1\xcf\x83"}' | shasum -a 256
    assert_eq!(
        instance_label("{\"AgentName\":\"\u{130}STANBUL-\u{3A3}\u{391}\u{3A3}\"}"),
        "9e11df"
    );
}

/// What the runner's `ToLowerInvariant` changes, recorded by the probe
/// (`tools/expr-probe`, `Test lower`).
const LOWER_INVARIANT: &str = include_str!("../../../tests/fixtures/unicode/lower-invariant.txt");

fn lowered_by_the_runner() -> std::collections::HashMap<char, String> {
    let parse = |hex: &str| char::from_u32(u32::from_str_radix(hex, 16).unwrap()).unwrap();
    LOWER_INVARIANT
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let (from, to) = line.split_once(';').unwrap();
            (parse(from), to.split(' ').map(parse).collect())
        })
        .collect()
}

#[test]
fn every_character_lower_cases_as_the_runner_lower_cases_it() {
    let expected = lowered_by_the_runner();
    let differences: Vec<String> = (0..=0x10_FFFF_u32)
        .filter_map(char::from_u32)
        .filter_map(|c| {
            let want = expected.get(&c).cloned().unwrap_or_else(|| c.to_string());
            let got = lower_invariant(&c.to_string());
            (got != want).then(|| format!("U+{:04X}: {got:?} != {want:?}", u32::from(c)))
        })
        .collect();
    assert!(
        differences.is_empty(),
        "{} differences: {differences:?}",
        differences.len()
    );
}

// Sanitize (NameValidation.cs:35-57) and the names (ContainerInfo.cs:37,
// ContainerOperationProvider.cs:96).

#[test]
fn sanitize_keeps_letters_underscores_and_digits_after_the_first_kept_character() {
    // The measured official container name holds "ubuntu2404" for ubuntu:24.04.
    assert_eq!(sanitize("ubuntu:24.04"), "ubuntu2404");
    assert_eq!(sanitize("24.04-ubuntu/x"), "ubuntux");
    assert_eq!(
        sanitize("ghcr.io/owner/my-image:1.2"),
        "ghcrioownermyimage12"
    );
    assert_eq!(sanitize("_1"), "_1");
    assert_eq!(sanitize("caf\u{e9}"), "caf");
    assert_eq!(sanitize(""), "");
}

#[test]
fn the_names_have_the_measured_form() {
    let names = Names::from_ids(
        "ubuntu:24.04",
        "0123456789abcdef0123456789abcdef",
        "fedcba",
        "00112233445566778899aabbccddeeff",
    );
    assert_eq!(
        names.container,
        "0123456789abcdef0123456789abcdef_ubuntu2404_fedcba"
    );
    assert_eq!(
        names.network,
        "github_network_00112233445566778899aabbccddeeff"
    );
}

/// Docker's container name rule, `[a-zA-Z0-9][a-zA-Z0-9_.-]+`.
fn docker_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
        && name.len() > 1
}

#[test]
fn new_names_are_random_and_valid_for_docker_whatever_the_image() {
    let hostile = "../../etc/passwd\0;rm -rf /;$(id)\u{202e}";
    let first = Names::new(hostile).unwrap();
    let second = Names::new(hostile).unwrap();
    assert_ne!(first, second);
    for names in [&first, &second] {
        assert!(docker_name(&names.container), "{}", names.container);
        assert!(docker_name(&names.network), "{}", names.network);
        let (alias, rest) = names.container.split_at(32);
        assert!(
            alias
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "{alias}"
        );
        assert_eq!(&rest[..rest.len() - 6], "_etcpasswdrmrfid_");
        let network = names.network.strip_prefix("github_network_").unwrap();
        assert_eq!(network.len(), 32);
    }
}

// The directories (HostContext.cs:375-425).

fn variables<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

fn dirs(vars: &[(&str, &str)]) -> Directories {
    Directories::new(
        PathBuf::from("/srv/openrunner/work/r1"),
        PathBuf::from("/srv/openrunner/externals"),
        &variables(vars),
    )
}

#[test]
fn the_tool_cache_is_under_the_work_directory_unless_a_variable_names_it() {
    assert_eq!(dirs(&[]).tools, Path::new("/srv/openrunner/work/r1/_tool"));
    assert_eq!(
        dirs(&[("AGENT_TOOLSDIRECTORY", "/opt/tools")]).tools,
        Path::new("/opt/tools")
    );
    assert_eq!(
        dirs(&[("RUNNER_TOOLSDIRECTORY", "/b"), ("RUNNER_TOOL_CACHE", "/a")]).tools,
        Path::new("/a")
    );
    assert_eq!(
        dirs(&[("agent.ToolsDirectory", "/d")]).tools,
        Path::new("/d")
    );
}

#[test]
fn an_empty_tool_cache_variable_stops_the_search_and_gives_the_default() {
    // `??` takes the first variable that is set, empty or not; an empty
    // one then gives work/_tool (HostContext.cs:411-418).
    let tools = dirs(&[("RUNNER_TOOL_CACHE", ""), ("RUNNER_TOOLSDIRECTORY", "/b")]).tools;
    assert_eq!(tools, Path::new("/srv/openrunner/work/r1/_tool"));
}

#[test]
fn the_mounted_directories_are_the_seven_the_container_binds() {
    assert_eq!(
        dirs(&[]).mounted(),
        [
            "/srv/openrunner/work/r1",
            "/srv/openrunner/externals",
            "/srv/openrunner/work/r1/_temp",
            "/srv/openrunner/work/r1/_actions",
            "/srv/openrunner/work/r1/_tool",
            "/srv/openrunner/work/r1/_temp/_github_home",
            "/srv/openrunner/work/r1/_temp/_github_workflow",
        ]
        .map(PathBuf::from)
    );
}

// The job container: the measured `docker create` line of the official
// container job, with the user's options and variables left out.

fn container(directories: &Directories, proxies: &Proxies) -> JobContainer {
    let names = Names::from_ids("ubuntu:24.04", &"a".repeat(32), "bbbbbb", &"c".repeat(32));
    JobContainer::new(&Spec {
        image: "ubuntu:24.04",
        label: "714225",
        names: &names,
        directories,
        workspace: &directories.work.join("repo/repo"),
        proxies,
    })
}

fn proxies(vars: &[(&str, &str)]) -> Proxies {
    Proxies::from_env(&variables(vars)).0
}

fn mount(source: &str, target: &str, read_only: bool) -> Mount {
    Mount {
        source: source.to_owned(),
        target: target.to_owned(),
        read_only,
    }
}

#[test]
fn the_job_container_has_the_measured_name_label_network_and_workdir() {
    let job = container(&dirs(&[]), &Proxies::default());
    assert_eq!(job.name, format!("{}_ubuntu2404_bbbbbb", "a".repeat(32)));
    assert_eq!(job.label, "714225");
    assert_eq!(job.network, format!("github_network_{}", "c".repeat(32)));
    assert_eq!(job.image, "ubuntu:24.04");
    assert_eq!(job.workdir, "/__w/repo/repo");
}

#[test]
fn the_job_container_has_the_measured_mounts_in_order() {
    let job = container(&dirs(&[]), &Proxies::default());
    assert_eq!(
        job.mounts,
        [
            mount("/var/run/docker.sock", "/var/run/docker.sock", false),
            mount("/srv/openrunner/work/r1", "/__w", false),
            mount("/srv/openrunner/externals", "/__e", true),
            mount("/srv/openrunner/work/r1/_temp", "/__w/_temp", false),
            mount("/srv/openrunner/work/r1/_actions", "/__w/_actions", false),
            mount("/srv/openrunner/work/r1/_tool", "/__w/_tool", false),
            mount(
                "/srv/openrunner/work/r1/_temp/_github_home",
                "/github/home",
                false
            ),
            mount(
                "/srv/openrunner/work/r1/_temp/_github_workflow",
                "/github/workflow",
                false
            ),
        ]
    );
}

#[test]
fn a_tool_cache_outside_the_work_directory_is_mounted_at_t() {
    let job = container(
        &dirs(&[("RUNNER_TOOL_CACHE", "/opt/hostedtoolcache")]),
        &Proxies::default(),
    );
    assert_eq!(job.mounts[5], mount("/opt/hostedtoolcache", "/__t", false));
}

#[test]
fn the_job_container_has_the_measured_variables_in_order() {
    let proxies = proxies(&[
        ("http_proxy", "http://proxy.example:8080"),
        ("https_proxy", "http://proxy.example:8080"),
        ("no_proxy", "localhost,192.0.2.1"),
    ]);
    let job = container(&dirs(&[]), &proxies);
    assert_eq!(
        job.env,
        [
            "HTTP_PROXY=http://proxy.example:8080",
            "http_proxy=http://proxy.example:8080",
            "HTTPS_PROXY=http://proxy.example:8080",
            "https_proxy=http://proxy.example:8080",
            "NO_PROXY=localhost,192.0.2.1",
            "no_proxy=localhost,192.0.2.1",
            "HOME=/github/home",
            "GITHUB_ACTIONS=true",
            "CI=true",
        ]
    );
}

#[test]
fn debug_output_names_the_variables_without_their_values() {
    let proxies = proxies(&[("https_proxy", "http://user:s3cr3t-pass@proxy.example:3128")]);
    let job = container(&dirs(&[]), &proxies);
    let debug = format!("{job:?}");
    assert!(!debug.contains("s3cr3t-pass"), "{debug}");
    assert!(debug.contains("\"HTTPS_PROXY\""), "{debug}");
}

#[test]
fn without_a_proxy_the_job_container_gets_home_and_the_watermark() {
    let job = container(&dirs(&[]), &Proxies::default());
    assert_eq!(
        job.env,
        ["HOME=/github/home", "GITHUB_ACTIONS=true", "CI=true"]
    );
}

#[test]
fn translate_maps_whole_path_components_only() {
    // `path.StartsWith(mapping.HostPath + '/')` or an equal path
    // (ContainerInfo.cs:182-190).
    let job = container(&dirs(&[]), &Proxies::default());
    assert_eq!(job.translate(Path::new("/srv/openrunner/work/r1")), "/__w");
    assert_eq!(
        job.translate(Path::new("/srv/openrunner/work/r1/a/b")),
        "/__w/a/b"
    );
    assert_eq!(
        job.translate(Path::new("/srv/openrunner/work/r1x")),
        "/srv/openrunner/work/r1x"
    );
    assert_eq!(
        job.translate(Path::new("/srv/openrunner/externals/node")),
        "/__e/node"
    );
    assert_eq!(job.translate(Path::new("/etc/passwd")), "/etc/passwd");
}

#[test]
fn the_home_mapping_comes_before_the_work_mapping() {
    // AddPathTranslateMapping inserts at the front (ContainerInfo.cs:248-251).
    let job = container(&dirs(&[]), &Proxies::default());
    let home = Path::new("/srv/openrunner/work/r1/_temp/_github_home/.config");
    assert_eq!(job.translate(home), "/github/home/.config");
    let workflow = Path::new("/srv/openrunner/work/r1/_temp/_github_workflow/event.json");
    assert_eq!(job.translate(workflow), "/github/workflow/event.json");
}

#[test]
fn a_bind_is_source_target_then_ro_and_z() {
    // `-v "src":"target"` and `:ro` (DockerCommandManager.cs:155-174); `z`
    // only with SELinux enforcing (OpenRunner deviation).
    let rw = mount("/h/a", "/__w", false);
    let ro = mount("/h/e", "/__e", true);
    assert_eq!(rw.bind(false), "/h/a:/__w");
    assert_eq!(ro.bind(false), "/h/e:/__e:ro");
    assert_eq!(rw.bind(true), "/h/a:/__w:z");
    assert_eq!(ro.bind(true), "/h/e:/__e:ro,z");
}
