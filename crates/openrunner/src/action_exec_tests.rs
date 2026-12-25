use tempfile::TempDir;
use tokio::task::LocalSet;

use super::*;
use crate::cache_server::CacheServer;
use crate::cache_server::tests::of_main;

const SERVICE: &str = "https://cache.example.com/";

fn value<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let found = env.iter().find(|(key, _)| key == name);
    found.map(|(_, value)| value.as_str())
}

/// The variables that the message of a job gives to its actions, and `more`.
fn of_message(more: &[(&str, &str)]) -> Vec<(String, String)> {
    let own = [
        ("ACTIONS_CACHE_URL", SERVICE),
        ("ACTIONS_CACHE_SERVICE_V2", "True"),
    ];
    let all = own.iter().chain(more);
    all.map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

#[test]
fn an_input_that_is_too_long_warns_on_windows_when_the_action_starts_a_program() {
    let node = ActionRuns::Node(NodeRuns {
        using: "node24".to_owned(),
        main: "main.js".to_owned(),
        pre: None,
        pre_if: "always()".to_owned(),
        post: None,
        post_if: "always()".to_owned(),
    });
    let composite = ActionRuns::Composite(openrunner_template::CompositeRuns { steps: Vec::new() });
    let inputs = [("my value".to_owned(), "x".repeat(32_767))];
    for (runs, warnings) in [(node, usize::from(cfg!(windows))), (composite, 0)] {
        let mut log = crate::script::tests::Lines::default();
        let mut env = Vec::new();
        add_inputs(&runs, &inputs, &mut env, &mut log);
        assert_eq!(value(&env, "INPUT_MY_VALUE").unwrap().len(), 32_767);
        assert_eq!(log.lines.len(), warnings);
        let named = |line: &String| line.contains("'INPUT_MY_VALUE'");
        assert!(log.lines.iter().all(named));
    }
}

/// The upper cases are those of `tests/fixtures/unicode/upper-invariant.txt`.
#[test]
fn the_variable_of_an_input_has_every_letter_in_upper_case() {
    let composite = ActionRuns::Composite(openrunner_template::CompositeRuns { steps: Vec::new() });
    let inputs = [("\u{15F}ehir \u{E7}i".to_owned(), "value".to_owned())];
    let mut log = crate::script::tests::Lines::default();
    let mut env = Vec::new();
    add_inputs(&composite, &inputs, &mut env, &mut log);
    assert_eq!(
        env,
        [("INPUT_\u{15E}EHIR_\u{C7}I".to_owned(), "value".to_owned())]
    );
}

/// A job whose settings have the use of a server on the loopback address.
async fn with_lease(root: &TempDir) -> JobSettings {
    let mut settings = crate::setup::tests::settings(root.path());
    let server = CacheServer::new(root.path().join("caches"), 1000);
    match server.open(&of_main("1"), None, &settings.env).await {
        Ok(lease) => settings.cache_server.lease = Some(std::rc::Rc::new(lease)),
        Err(error) => panic!("{error}"),
    }
    settings
}

/// A client speaks the second version of the protocol, which the local server
/// does not know, whenever its variable is set.
#[tokio::test(flavor = "current_thread")]
async fn a_job_with_the_local_cache_server_gets_its_address_and_no_second_version() {
    let run = async {
        let root = TempDir::new().unwrap();
        let mut settings = with_lease(&root).await;
        let mut env = of_message(&[]);
        use_cache_server(&settings, false, &mut env);
        let lease = settings.cache_server.lease.take().unwrap();
        let own = lease.url("127.0.0.1");
        assert_eq!(value(&env, "ACTIONS_CACHE_URL"), Some(own.as_str()));
        assert_eq!(value(&env, "ACTIONS_CACHE_SERVICE_V2"), None);
        assert_eq!(value(&env, "no_proxy"), None);

        let mut env = of_message(&[]);
        use_cache_server(&settings, false, &mut env);
        assert_eq!(env, of_message(&[]));
    };
    LocalSet::new().run_until(run).await;
}

/// The loopback address of a container is not the one of the host.
#[tokio::test(flavor = "current_thread")]
async fn a_container_that_cannot_reach_the_server_keeps_the_cache_of_the_message() {
    let run = async {
        let root = TempDir::new().unwrap();
        let settings = with_lease(&root).await;
        let mut env = of_message(&[]);
        use_cache_server(&settings, true, &mut env);
        if cfg!(target_os = "macos") {
            let url = value(&env, "ACTIONS_CACHE_URL").unwrap();
            assert!(url.starts_with("http://host.docker.internal:"), "{url}");
        } else {
            assert_eq!(env, of_message(&[]));
        }
    };
    LocalSet::new().run_until(run).await;
}

/// The requests carry the token of the job.
#[tokio::test(flavor = "current_thread")]
async fn a_proxy_does_not_get_the_requests_to_the_local_cache_server() {
    let run = async {
        let root = TempDir::new().unwrap();
        let mut settings = with_lease(&root).await;
        let proxy = ("https_proxy", "http://proxy.example.com:3128");
        for (more, direct) in [
            (vec![proxy], "127.0.0.1"),
            (
                vec![proxy, ("NO_PROXY", "internal.example.com")],
                "internal.example.com,127.0.0.1",
            ),
        ] {
            let mut env = of_message(&more);
            use_cache_server(&settings, false, &mut env);
            for name in ["no_proxy", "NO_PROXY"] {
                assert_eq!(EnvNames::HOST.get(&env, name).as_deref(), Some(direct));
            }
        }
        // The proxy of the service itself reaches a job on the host too.
        let (name, address) = proxy;
        settings.env.push((name.to_owned(), address.to_owned()));
        let mut env = of_message(&[]);
        use_cache_server(&settings, false, &mut env);
        assert_eq!(value(&env, "no_proxy"), Some("127.0.0.1"));
    };
    LocalSet::new().run_until(run).await;
}
