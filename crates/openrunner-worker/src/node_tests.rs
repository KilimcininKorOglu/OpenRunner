use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use openrunner_protocol::http;
use openrunner_testkit::TlsMock;
use tar::{Builder, Header};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::archive::sha256_file;

fn make_node_tarball(dir: &Path, top_dir: Option<&str>, content: &[u8]) -> (Vec<u8>, String) {
    let tar_path = dir.join("node.tar.gz");
    let Ok(file) = File::create(&tar_path) else {
        panic!("create tarball");
    };
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = Builder::new(encoder);
    let entry_path = match top_dir {
        Some(prefix) => format!("{prefix}/bin/node"),
        None => "bin/node".to_owned(),
    };
    let mut header = Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    if let Err(err) = builder.append_data(&mut header, &entry_path, content) {
        panic!("append tar entry: {err}");
    }
    let Ok(encoder) = builder.into_inner() else {
        panic!("flush tar");
    };
    if let Err(err) = encoder.finish() {
        panic!("finish gzip: {err}");
    }
    let Ok(digest) = sha256_file(&tar_path) else {
        panic!("hash tarball");
    };
    let Ok(bytes) = fs::read(&tar_path) else {
        panic!("read tarball");
    };
    (bytes, digest)
}

fn assert_resolved(
    requested: &str,
    workflow: &[(String, String)],
    system: &[(String, String)],
    use_node24_by_default: bool,
    require_node24: bool,
    expected_major: NodeMajor,
    expected_warning: Option<&str>,
) {
    let Ok(actual) = resolve_node_major(
        requested,
        workflow,
        system,
        use_node24_by_default,
        require_node24,
    ) else {
        panic!("expected resolution for {requested}");
    };
    assert_eq!(actual.major, expected_major);
    match expected_warning {
        Some(needle) => assert!(
            actual
                .warning
                .as_deref()
                .is_some_and(|w| w.contains(needle)),
            "unexpected warning: {:?}",
            actual.warning
        ),
        None => assert_eq!(actual.warning, None),
    }
}

fn build_tls_client(tls: &TlsMock) -> Client {
    let Ok(client) = tls.trusting(http::client_builder()).build() else {
        panic!("build client");
    };
    client
}

#[test]
fn pinned_bundle_table_has_all_eight_valid_entries() {
    let combinations = [
        (
            NodeMajor::Node20,
            NodeArch::X64,
            ContainerLibc::Glibc,
            "node20",
            true,
        ),
        (
            NodeMajor::Node20,
            NodeArch::Arm64,
            ContainerLibc::Glibc,
            "node20",
            true,
        ),
        (
            NodeMajor::Node24,
            NodeArch::X64,
            ContainerLibc::Glibc,
            "node24",
            true,
        ),
        (
            NodeMajor::Node24,
            NodeArch::Arm64,
            ContainerLibc::Glibc,
            "node24",
            true,
        ),
        (
            NodeMajor::Node20,
            NodeArch::X64,
            ContainerLibc::Musl,
            "node20_alpine",
            false,
        ),
        (
            NodeMajor::Node24,
            NodeArch::X64,
            ContainerLibc::Musl,
            "node24_alpine",
            false,
        ),
        (
            NodeMajor::Node20,
            NodeArch::Arm64,
            ContainerLibc::Musl,
            "node20_alpine",
            true,
        ),
        (
            NodeMajor::Node24,
            NodeArch::Arm64,
            ContainerLibc::Musl,
            "node24_alpine",
            true,
        ),
    ];
    for (major, arch, libc, dir_name, strip_top_dir) in combinations {
        let spec = bundle_spec(major, arch, libc);
        assert_eq!(spec.major, major);
        assert_eq!(spec.arch, arch);
        assert_eq!(spec.libc, libc);
        assert_eq!(spec.dir_name, dir_name);
        assert_eq!(spec.strip_top_dir, strip_top_dir);
        assert!(spec.url.starts_with("https://"), "{}", spec.url);
        assert_eq!(spec.sha256.len(), 64);
        assert!(spec.sha256.chars().all(|c| c.is_ascii_hexdigit()));
    }
}

#[test]
fn resolve_node_major_follows_migration_rules_and_rejects_unknown() {
    let empty: Vec<(String, String)> = Vec::new();
    let force = vec![(
        "FORCE_JAVASCRIPT_ACTIONS_TO_NODE24".to_owned(),
        "true".to_owned(),
    )];
    let allow = vec![(
        "ACTIONS_ALLOW_USE_UNSECURE_NODE_VERSION".to_owned(),
        "true".to_owned(),
    )];
    let both = [force.clone(), allow.clone()].concat();

    assert_resolved(
        "node12",
        &empty,
        &empty,
        false,
        false,
        NodeMajor::Node20,
        None,
    );
    assert_resolved(
        "node16",
        &empty,
        &force,
        false,
        false,
        NodeMajor::Node24,
        None,
    );
    assert_resolved(
        "node20",
        &empty,
        &both,
        false,
        false,
        NodeMajor::Node20,
        Some("Both"),
    );
    assert_resolved(
        "node20",
        &allow,
        &force,
        true,
        false,
        NodeMajor::Node20,
        None,
    );
    assert_resolved("node20", &both, &empty, true, true, NodeMajor::Node24, None);
    assert_resolved(
        "node24",
        &allow,
        &empty,
        false,
        false,
        NodeMajor::Node24,
        None,
    );

    assert!(matches!(
        resolve_node_major("python3", &empty, &empty, false, false),
        Err(NodeError::UnsupportedRuntime(ref s)) if s == "python3"
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn ensure_node_downloads_verifies_extracts_and_reuses_cache() {
    let Ok(work) = tempdir() else {
        panic!("tempdir");
    };
    let (bytes, sha256) =
        make_node_tarball(work.path(), Some("node-v20-linux"), b"#!/bin/sh\necho ok\n");
    let sha_static: &'static str = Box::leak(sha256.into_boxed_str());

    let tls = TlsMock::start().await;
    let url_static: &'static str = Box::leak(tls.url("/node.tar.gz").into_boxed_str());
    Mock::given(method("GET"))
        .and(path("/node.tar.gz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(tls.server())
        .await;

    let client = build_tls_client(&tls);
    let externals = work.path().join("externals");
    let spec = NodeBundleSpec {
        major: NodeMajor::Node20,
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Glibc,
        dir_name: "node20",
        url: url_static,
        sha256: sha_static,
        strip_top_dir: true,
    };
    let locks = NodeLocks::default();

    let Ok(bin) = ensure_node(&externals, &spec, &client, &locks, |_| Duration::ZERO).await else {
        panic!("first ensure_node");
    };
    assert_eq!(bin, externals.join("node20/bin/node"));
    assert!(externals.join("node20/.completed").is_file());
    let Ok(meta) = fs::metadata(&bin) else {
        panic!("bin metadata");
    };
    assert_ne!(meta.permissions().mode() & 0o111, 0);

    let Ok(cached) = ensure_node(&externals, &spec, &client, &locks, |_| Duration::ZERO).await
    else {
        panic!("second ensure_node");
    };
    assert_eq!(cached, bin);
    let Some(reqs) = tls.server().received_requests().await else {
        panic!("received requests");
    };
    assert_eq!(reqs.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn ensure_node_extracts_musl_without_stripping_and_refuses_bad_checksum() {
    let Ok(work) = tempdir() else {
        panic!("tempdir");
    };
    let (bytes, sha256) = make_node_tarball(work.path(), None, b"musl-node");
    let sha_static: &'static str = Box::leak(sha256.into_boxed_str());

    let tls = TlsMock::start().await;
    let ok_url: &'static str = Box::leak(tls.url("/alpine.tar.gz").into_boxed_str());
    Mock::given(method("GET"))
        .and(path("/alpine.tar.gz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(tls.server())
        .await;

    let client = build_tls_client(&tls);
    let externals = work.path().join("externals");
    let locks = NodeLocks::default();

    let bad_spec = NodeBundleSpec {
        major: NodeMajor::Node24,
        arch: NodeArch::X64,
        libc: ContainerLibc::Musl,
        dir_name: "node24_alpine",
        url: ok_url,
        sha256: "0000000000000000000000000000000000000000000000000000000000000000",
        strip_top_dir: false,
    };
    let err = ensure_node(&externals, &bad_spec, &client, &locks, |_| Duration::ZERO).await;
    assert!(matches!(err, Err(NodeError::ChecksumMismatch { .. })));
    assert!(!externals.join("node24_alpine").exists());

    let good_spec = NodeBundleSpec {
        sha256: sha_static,
        ..bad_spec
    };
    let Ok(bin) = ensure_node(&externals, &good_spec, &client, &locks, |_| Duration::ZERO).await
    else {
        panic!("good alpine ensure_node");
    };
    assert_eq!(bin, externals.join("node24_alpine/bin/node"));
}

#[test]
fn parse_libc_probe_output_distinguishes_musl_and_glibc() {
    assert_eq!(
        parse_libc_probe_output(&["musl".to_owned()]),
        ContainerLibc::Musl
    );
    assert_eq!(
        parse_libc_probe_output(&["  musl ".to_owned()]),
        ContainerLibc::Musl
    );
    assert_eq!(
        parse_libc_probe_output(&["glibc".to_owned()]),
        ContainerLibc::Glibc
    );
    assert_eq!(parse_libc_probe_output(&[]), ContainerLibc::Glibc);
}
