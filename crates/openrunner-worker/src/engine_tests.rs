use super::*;

/// The docker CLI's output for the runner's commands and the engine API
/// exchanges behind them, recorded on the test machine.
const COMMANDS: &str = include_str!("../../../tests/fixtures/docker/commands.jsonl");
const EXCHANGES: &str = include_str!("../../../tests/fixtures/docker/exchanges.jsonl");

/// The recorded command whose arguments start with `docker` and `words`.
fn command(words: &[&str]) -> serde_json::Value {
    COMMANDS
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("a JSON line"))
        .find(|command| {
            let args = command["args"].as_array().expect("args");
            args.iter()
                .skip(1)
                .zip(words)
                .all(|(arg, word)| arg == word)
        })
        .expect("the command is recorded")
}

/// The body of the first recorded answer to a `GET` whose path `wanted`
/// accepts.
fn answer(wanted: impl Fn(&str) -> bool) -> serde_json::Value {
    EXCHANGES
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("a JSON line"))
        .find(|exchange| {
            let request = &exchange["request"];
            request["method"] == "GET" && wanted(request["path"].as_str().expect("path"))
        })
        .expect("the exchange is recorded")["response"]["body"]
        .clone()
}

fn lines(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

// The version check (DockerCommandManager.cs:55-89,
// ContainerOperationProvider.cs:584-603).

#[test]
fn the_version_output_is_what_the_cli_printed_for_the_runner() {
    let api_version = answer(|path| path.ends_with("/version"))["ApiVersion"].clone();
    let output = version_output(api_version.as_str().expect("ApiVersion"));
    let recorded = command(&["version", "--format", "'{{.Server.APIVersion}}'"]);
    assert_eq!(output, recorded["stdout"]);
}

#[test]
fn the_log_lines_are_the_official_runner_lines() {
    // Measured in the official runner's job log: the output line, then the
    // daemon line, for server and client.
    let kept = kept_lines(&version_output("1.57"));
    assert_eq!(kept, ["'1.57'"]);
    let server = server_line(&kept).expect("a line");
    assert_eq!(daemon_line(server), "Docker daemon API version: '1.57'");
    assert_eq!(
        client_line(Some(server)),
        "Docker client API version: '1.57'"
    );
}

#[test]
fn a_missing_client_line_prints_as_empty_text() {
    // C# string interpolation writes null as nothing.
    assert_eq!(client_line(None), "Docker client API version: ");
}

#[test]
fn no_output_line_is_refused_before_the_client_is_asked() {
    for output in ["", "\n", "\r\n\n"] {
        let kept = kept_lines(output);
        assert_eq!(server_line(&kept), Err(VersionError::NoServerVersion));
    }
    assert_eq!(
        VersionError::NoServerVersion.to_string(),
        "Value cannot be null. (Parameter 'Docker.Server.Version')"
    );
}

#[test]
fn the_minimum_version_passes_and_the_one_before_is_refused() {
    let found = check_version("'1.35'", "/usr/bin/docker").expect("accepted");
    assert_eq!(found.to_string(), "1.35");
    let refused = check_version("'1.34'", "/usr/bin/docker").expect_err("refused");
    assert_eq!(
        refused.to_string(),
        "Min required docker engine API server version is '1.35', your docker ('/usr/bin/docker') server version is '1.34'"
    );
}

#[test]
fn parts_compare_as_numbers_not_as_text_or_decimals() {
    // 1.9 is older than 1.35, though "1.9" sorts after "1.35" as text;
    // 1.100 is newer, though 1.100 is less than 1.35 as a decimal.
    assert!(check_version("'1.9'", "docker").is_err());
    assert!(check_version("'1.100'", "docker").is_ok());
}

#[test]
fn leading_zeros_are_read_as_numbers_and_dropped_in_the_message() {
    assert!(check_version("'1.035'", "docker").is_ok());
    let refused = check_version("'01.034'", "docker").expect_err("refused");
    assert!(refused.to_string().ends_with("server version is '1.34'"));
}

#[test]
fn a_build_part_is_kept() {
    let refused = check_version("'1.34.99'", "docker").expect_err("refused");
    assert!(refused.to_string().ends_with("server version is '1.34.99'"));
    let found = check_version("1.40.0.7", "docker").expect("accepted");
    assert_eq!(found.to_string(), "1.40.0");
}

#[test]
fn the_first_match_counts_even_when_a_later_one_is_newer() {
    assert!(check_version("1.2 and 1.40", "docker").is_err());
}

#[test]
fn a_text_without_a_version_is_unreadable() {
    for text in ["'abc'", "'1.'", "'.35'", "'1'"] {
        assert_eq!(
            check_version(text, "docker"),
            Err(VersionError::Unreadable),
            "{text}"
        );
    }
    assert_eq!(
        VersionError::Unreadable.to_string(),
        "Value cannot be null. (Parameter 'ServerVersion')"
    );
}

#[test]
fn a_part_above_int32_is_unreadable() {
    assert!(check_version("'1.2147483647'", "docker").is_ok());
    assert_eq!(
        check_version("'1.2147483648'", "docker"),
        Err(VersionError::Unreadable)
    );
}

#[test]
fn other_decimal_digits_match_but_do_not_parse() {
    // `\d` matches the Arabic-Indic digits; `Version.TryParse` reads ASCII
    // digits only.
    assert_eq!(
        check_version("'\u{661}.\u{664}\u{660}' 1.40", "docker"),
        Err(VersionError::Unreadable)
    );
}

#[test]
fn digits_outside_the_basic_plane_are_no_digits() {
    // .NET sees a surrogate pair, which `\d` does not match, so the search
    // goes on to 1.40.
    assert!(check_version("\u{1D7CF}.\u{1D7D2}\u{1D7CE} 1.40", "docker").is_ok());
}

// The container check (ContainerOperationProvider.cs:552-556).

#[test]
fn a_docker_cgroup_line_means_the_runner_is_in_a_container() {
    assert!(runs_in_container(b"12:pids:/docker/0123abcd\n"));
    assert!(runs_in_container(b"0::/\n1:name=systemd:/DOCKER/x"));
    assert!(!runs_in_container(b"0::/\n"));
    assert!(!runs_in_container(b"0::/docker\n"));
    assert!(!runs_in_container(b"1:x:/dockerx/\n"));
    assert!(!runs_in_container(b""));
}

#[test]
fn the_kelvin_sign_is_no_k() {
    // OrdinalIgnoreCase compares invariant upper cases; U+212A stays U+212A.
    assert!(!runs_in_container("1:x:/doc\u{212A}er/\n".as_bytes()));
}

#[test]
fn a_utf16_cgroup_file_is_decoded_first() {
    // File.ReadLines detects the byte order mark as the output reader does.
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "1:x:/docker/a\n".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    assert!(runs_in_container(&bytes));
    assert_eq!(
        IN_CONTAINER,
        "Container feature is not supported when runner is already running inside container."
    );
}

// The container's PATH (DockerUtil.cs:39-51).

#[test]
fn the_env_output_is_what_the_cli_printed_and_gives_the_path() {
    // `docker inspect` asks for /containers/{id}/json, not the list.
    let container = answer(|path| {
        path.contains("/containers/")
            && path.ends_with("/json")
            && !path.ends_with("/containers/json")
    });
    let env: Vec<String> = container["Config"]["Env"]
        .as_array()
        .expect("Env")
        .iter()
        .map(|entry| entry.as_str().expect("text").to_owned())
        .collect();
    let output = env_output(&env);
    let recorded = command(&["inspect", "--format"]);
    assert_eq!(output, recorded["stdout"]);
    assert_eq!(
        path_from_env(&kept_lines(&output)),
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
    );
}

#[test]
fn the_first_exact_path_entry_wins() {
    let env = lines(&["path=/lower", "PATHX=/x", "PATH", "PATH==/a", "PATH=/b"]);
    assert_eq!(path_from_env(&env), "=/a");
    assert_eq!(path_from_env(&lines(&["HOME=/github/home"])), "");
}

#[test]
fn a_line_end_inside_a_value_splits_it_as_in_the_runner() {
    let env = lines(&["NOTE=a\nPATH=/from/a/value", "PATH=/usr/bin"]);
    assert_eq!(
        path_from_env(&kept_lines(&env_output(&env))),
        "/from/a/value"
    );
}
