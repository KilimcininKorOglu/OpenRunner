use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use openrunner_testkit::TlsMock;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
#[cfg(unix)]
use crate::test_files::symlink;
use crate::test_files::{bin_link, installed_binary, link_binary, linked_binary};

#[derive(Clone, Default)]
struct TestTerminal {
    out: Rc<RefCell<String>>,
    err: Rc<RefCell<Vec<String>>>,
}

impl TestTerminal {
    fn output(&self) -> String {
        self.out.borrow().clone()
    }
}

impl Terminal for TestTerminal {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.out.borrow_mut().push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.err.borrow_mut().push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

pub(crate) struct TestSigner {
    pair: Ed25519KeyPair,
    key_id: [u8; 8],
    pub(crate) pub_b64: String,
}

impl TestSigner {
    pub(crate) fn new(seed: [u8; 32], key_id: [u8; 8]) -> Self {
        let Ok(pair) = Ed25519KeyPair::from_seed_unchecked(&seed) else {
            panic!("test ed25519 seed");
        };
        let mut raw_pub = Vec::with_capacity(42);
        raw_pub.extend_from_slice(b"Ed");
        raw_pub.extend_from_slice(&key_id);
        raw_pub.extend_from_slice(pair.public_key().as_ref());
        let pub_b64 = STANDARD.encode(raw_pub);
        Self {
            pair,
            key_id,
            pub_b64,
        }
    }

    fn sign(&self, payload: &[u8], comment: &str) -> Vec<u8> {
        let prehash = blake2b_512(payload);
        let sig = self.pair.sign(&prehash);
        let sig_bytes = sig.as_ref();

        let mut line1 = Vec::with_capacity(74);
        line1.extend_from_slice(b"ED");
        line1.extend_from_slice(&self.key_id);
        line1.extend_from_slice(sig_bytes);

        let mut global_msg = Vec::with_capacity(64 + comment.len());
        global_msg.extend_from_slice(sig_bytes);
        global_msg.extend_from_slice(comment.as_bytes());
        let global_sig = self.pair.sign(&global_msg);

        format!(
            "untrusted comment: test key signature\n{}\ntrusted comment: {comment}\n{}\n",
            STANDARD.encode(line1),
            STANDARD.encode(global_sig.as_ref()),
        )
        .into_bytes()
    }
}

fn blake2b_512(data: &[u8]) -> [u8; 64] {
    const IV: [u64; 8] = [
        0x6a09_e667_f3bc_c908,
        0xbb67_ae85_84ca_a73b,
        0x3c6e_f372_fe94_f82b,
        0xa54f_f53a_5f1d_36f1,
        0x510e_527f_ade6_82d1,
        0x9b05_688c_2b3e_6c1f,
        0x1f83_d9ab_fb41_bd6b,
        0x5be0_cd19_137e_2179,
    ];
    let mut h = IV;
    h[0] ^= 0x0101_0040;
    let mut off = 0usize;
    let mut t = 0u128;
    while data.len() - off > 128 {
        let mut block = [0u8; 128];
        block.copy_from_slice(&data[off..off + 128]);
        t += 128;
        blake2b_compress(&mut h, &block, t, false);
        off += 128;
    }
    let rem = data.len() - off;
    let mut last = [0u8; 128];
    last[..rem].copy_from_slice(&data[off..]);
    t += rem as u128;
    blake2b_compress(&mut h, &last, t, true);

    let mut out = [0u8; 64];
    for (idx, word) in h.iter().enumerate() {
        out[idx * 8..idx * 8 + 8].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn blake2b_compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
    const IV: [u64; 8] = [
        0x6a09_e667_f3bc_c908,
        0xbb67_ae85_84ca_a73b,
        0x3c6e_f372_fe94_f82b,
        0xa54f_f53a_5f1d_36f1,
        0x510e_527f_ade6_82d1,
        0x9b05_688c_2b3e_6c1f,
        0x1f83_d9ab_fb41_bd6b,
        0x5be0_cd19_137e_2179,
    ];
    const SIGMA: [[usize; 16]; 12] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
        [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
        [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
        [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
        [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
        [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
        [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
        [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
        [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    ];
    let mut m = [0u64; 16];
    for (idx, word) in m.iter_mut().enumerate() {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&block[idx * 8..idx * 8 + 8]);
        *word = u64::from_le_bytes(bytes);
    }
    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&IV);
    let t_bytes = t.to_le_bytes();
    let (mut t_lo_b, mut t_hi_b) = ([0u8; 8], [0u8; 8]);
    t_lo_b.copy_from_slice(&t_bytes[..8]);
    t_hi_b.copy_from_slice(&t_bytes[8..]);
    v[12] ^= u64::from_le_bytes(t_lo_b);
    v[13] ^= u64::from_le_bytes(t_hi_b);
    if last {
        v[14] = !v[14];
    }
    for s in SIGMA {
        blake2b_mix(&mut v, (0, 4, 8, 12), m[s[0]], m[s[1]]);
        blake2b_mix(&mut v, (1, 5, 9, 13), m[s[2]], m[s[3]]);
        blake2b_mix(&mut v, (2, 6, 10, 14), m[s[4]], m[s[5]]);
        blake2b_mix(&mut v, (3, 7, 11, 15), m[s[6]], m[s[7]]);
        blake2b_mix(&mut v, (0, 5, 10, 15), m[s[8]], m[s[9]]);
        blake2b_mix(&mut v, (1, 6, 11, 12), m[s[10]], m[s[11]]);
        blake2b_mix(&mut v, (2, 7, 8, 13), m[s[12]], m[s[13]]);
        blake2b_mix(&mut v, (3, 4, 9, 14), m[s[14]], m[s[15]]);
    }
    for idx in 0..8 {
        h[idx] ^= v[idx] ^ v[idx + 8];
    }
}

fn blake2b_mix(
    state: &mut [u64; 16],
    (ia, ib, ic, id): (usize, usize, usize, usize),
    x0: u64,
    y0: u64,
) {
    state[ia] = state[ia].wrapping_add(state[ib]).wrapping_add(x0);
    state[id] = (state[id] ^ state[ia]).rotate_right(32);
    state[ic] = state[ic].wrapping_add(state[id]);
    state[ib] = (state[ib] ^ state[ic]).rotate_right(24);
    state[ia] = state[ia].wrapping_add(state[ib]).wrapping_add(y0);
    state[id] = (state[id] ^ state[ia]).rotate_right(16);
    state[ic] = state[ic].wrapping_add(state[id]);
    state[ib] = (state[ib] ^ state[ic]).rotate_right(63);
}

pub(crate) fn sample_signer() -> TestSigner {
    TestSigner::new([0x11; 32], [0x22; 8])
}

fn fake_elf(tag: &[u8]) -> Vec<u8> {
    let mut out = b"\x7fELF\x02\x01\x01\x00".to_vec();
    out.extend_from_slice(tag);
    out
}

fn fake_macho(tag: &[u8]) -> Vec<u8> {
    let mut out = vec![0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01];
    out.extend_from_slice(tag);
    out
}

fn fake_pe(tag: &[u8]) -> Vec<u8> {
    let mut out = b"MZ\x90\x00".to_vec();
    out.extend_from_slice(tag);
    out
}

fn release_json(tag: &str, assets: &[(&str, String)]) -> String {
    let list: Vec<serde_json::Value> = assets
        .iter()
        .map(|(name, url)| {
            serde_json::json!({
                "name": name,
                "browser_download_url": url,
            })
        })
        .collect();
    serde_json::json!({
        "tag_name": tag,
        "assets": list,
    })
    .to_string()
}

pub(crate) fn trust_client(tls: &TlsMock) -> Client {
    let Ok(client) = tls.trusting(http::download_builder(MAX_REDIRECTS)).build() else {
        panic!("build trusting download client");
    };
    client
}

struct TempLayout {
    _dir: tempfile::TempDir,
    data_dir: PathBuf,
    bin_link: PathBuf,
    old_bin: PathBuf,
}

fn setup_installed_v010() -> TempLayout {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("tempdir");
    };
    let data_dir = dir.path().join("data");
    let old_bin = installed_binary(&data_dir, "0.1.0");
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(old_bin.parent().unwrap()).unwrap();
    let Ok(()) = fs::create_dir_all(&bin_dir) else {
        panic!("create bin_dir");
    };
    let Ok(()) = fs::write(&old_bin, b"\x7fELF-old") else {
        panic!("write old_bin");
    };
    let bin_link = bin_link(&bin_dir, "openrunner");
    link_binary(&old_bin, &bin_link);
    TempLayout {
        _dir: dir,
        data_dir,
        bin_link,
        old_bin,
    }
}

async fn mount_valid_release(tls: &TlsMock, signer: &TestSigner, tag: &str, bin: &[u8]) {
    let sha = hex_lower(digest(&SHA256, bin).as_ref());
    let sums = format!("{sha}  openrunner-linux-arm64\n").into_bytes();
    let sums_sig = signer.sign(&sums, "sums");
    let bin_sig = signer.sign(bin, "bin");
    let meta = release_json(
        tag,
        &[
            ("SHA256SUMS", tls.url("/dl/SHA256SUMS")),
            ("SHA256SUMS.minisig", tls.url("/dl/SHA256SUMS.minisig")),
            ("openrunner-linux-arm64", tls.url("/dl/bin-redirect")),
            (
                "openrunner-linux-arm64.minisig",
                tls.url("/dl/openrunner-linux-arm64.minisig"),
            ),
        ],
    );
    Mock::given(method("GET"))
        .and(path("/releases/latest"))
        .respond_with(ResponseTemplate::new(200).set_body_string(meta.clone()))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/releases/tags/{tag}")))
        .respond_with(ResponseTemplate::new(200).set_body_string(meta))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/SHA256SUMS"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(sums))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/SHA256SUMS.minisig"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(sums_sig))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/openrunner-linux-arm64.minisig"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bin_sig))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/bin-redirect"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", tls.url("/dl/openrunner-linux-arm64")),
        )
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/openrunner-linux-arm64"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bin.to_vec()))
        .mount(tls.server())
        .await;
}

async fn mount_custom_assets(
    tls: &TlsMock,
    sums: &[u8],
    sums_sig: &[u8],
    bin: &[u8],
    bin_sig: &[u8],
) {
    let meta = release_json(
        "v0.1.1",
        &[
            ("SHA256SUMS", tls.url("/s")),
            ("SHA256SUMS.minisig", tls.url("/ss")),
            ("openrunner-linux-arm64", tls.url("/b")),
            ("openrunner-linux-arm64.minisig", tls.url("/bs")),
        ],
    );
    Mock::given(method("GET"))
        .and(path("/releases/latest"))
        .respond_with(ResponseTemplate::new(200).set_body_string(meta))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/s"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(sums.to_vec()))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/ss"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(sums_sig.to_vec()))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/bs"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bin_sig.to_vec()))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/b"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bin.to_vec()))
        .mount(tls.server())
        .await;
}

fn default_opts(layout: &TempLayout, url: String) -> Options {
    Options {
        current_version: "0.1.0".to_owned(),
        os: "linux".to_owned(),
        arch: "aarch64".to_owned(),
        update_url: url,
        data_dir: layout.data_dir.clone(),
        bin_link: layout.bin_link.clone(),
        check_only: false,
        target_version: None,
        force: false,
    }
}

#[test]
fn embedded_release_public_key_decodes() {
    assert!(PublicKey::from_base64(RELEASE_PUBLIC_KEY).is_ok());
}

#[test]
fn test_blake2b_512_matches_rfc7693_empty_vector_prefix() {
    let empty = blake2b_512(&[]);
    assert!(hex_lower(&empty).starts_with("786a02f742015903"));
}

#[tokio::test(flavor = "current_thread")]
async fn valid_release_installs_new_version_and_updates_symlink() {
    let signer = sample_signer();
    let tls = TlsMock::start().await;
    let payload = fake_elf(b"v0.1.1");
    mount_valid_release(&tls, &signer, "v0.1.1", &payload).await;

    let layout = setup_installed_v010();
    let mut term = TestTerminal::default();
    let opts = default_opts(&layout, tls.url("/releases"));
    let Ok(()) = run_with_key(&trust_client(&tls), &opts, &signer.pub_b64, &mut term).await else {
        panic!("expected update to succeed");
    };

    let installed = installed_binary(&layout.data_dir, "0.1.1");
    assert_eq!(
        fs::read(&installed).ok().as_deref(),
        Some(payload.as_slice())
    );
    // Elsewhere a program has the access list of its directory.
    #[cfg(unix)]
    assert_eq!(crate::test_files::mode(&installed), 0o755);
    assert_eq!(linked_binary(&layout.bin_link), installed);
    assert!(term.output().contains("Updated openrunner to 0.1.1"));
}

#[tokio::test(flavor = "current_thread")]
async fn check_only_reports_availability_without_changing_files() {
    let signer = sample_signer();
    let tls = TlsMock::start().await;
    mount_valid_release(&tls, &signer, "v0.1.1", &fake_elf(b"new")).await;

    let layout = setup_installed_v010();
    let mut opts = default_opts(&layout, tls.url("/releases"));
    opts.check_only = true;
    let mut term = TestTerminal::default();
    let Ok(()) = run_with_key(&trust_client(&tls), &opts, &signer.pub_b64, &mut term).await else {
        panic!("check_only succeeded");
    };

    assert_eq!(term.output(), "Update available: 0.1.0 -> 0.1.1\n");
    assert!(!layout.data_dir.join("versions/0.1.1").exists());
    assert_eq!(linked_binary(&layout.bin_link), layout.old_bin);
}

#[tokio::test(flavor = "current_thread")]
async fn same_version_skips_unless_forced_and_downgrade_requires_force() {
    let signer = sample_signer();
    let tls = TlsMock::start().await;
    let payload = fake_elf(b"reinstall");
    mount_valid_release(&tls, &signer, "v0.1.0", &payload).await;
    mount_valid_release(&tls, &signer, "v0.0.9", &payload).await;

    let layout = setup_installed_v010();
    let client = trust_client(&tls);
    let mut term = TestTerminal::default();
    let same = default_opts(&layout, tls.url("/releases"));
    let Ok(()) = run_with_key(&client, &same, &signer.pub_b64, &mut term).await else {
        panic!("same version no-op");
    };
    assert_eq!(term.output(), "Already on version 0.1.0.\n");

    let mut down = default_opts(&layout, tls.url("/releases"));
    down.target_version = Some("0.0.9".to_owned());
    let err = run_with_key(&client, &down, &signer.pub_b64, &mut term).await;
    assert!(matches!(err, Err(UpdateError::Downgrade { .. })));

    down.force = true;
    let Ok(()) = run_with_key(&client, &down, &signer.pub_b64, &mut term).await else {
        panic!("forced downgrade");
    };
    assert_eq!(
        linked_binary(&layout.bin_link),
        installed_binary(&layout.data_dir, "0.0.9")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn corrupt_signatures_and_bad_checksum_fail_without_changing_symlink() {
    let signer = sample_signer();
    let other = TestSigner::new([0x99; 32], [0x33; 8]);
    let layout = setup_installed_v010();
    let bin = fake_elf(b"good");
    let sha = hex_lower(digest(&SHA256, &bin).as_ref());
    let sums = format!("{sha}  openrunner-linux-arm64\n").into_bytes();
    let mut term = TestTerminal::default();

    let tls = TlsMock::start().await;
    mount_custom_assets(
        &tls,
        &sums,
        &signer.sign(&sums, "s"),
        &bin,
        &other.sign(&bin, "bad"),
    )
    .await;
    let opts = default_opts(&layout, tls.url("/releases"));
    let res = run_with_key(&trust_client(&tls), &opts, &signer.pub_b64, &mut term).await;
    assert!(matches!(res, Err(UpdateError::Signature(_))), "{res:?}");
    assert!(!installed_binary(&layout.data_dir, "0.1.1").exists());
    assert_eq!(linked_binary(&layout.bin_link), layout.old_bin);

    let tls2 = TlsMock::start().await;
    mount_custom_assets(
        &tls2,
        &sums,
        &other.sign(&sums, "bad"),
        &bin,
        &signer.sign(&bin, "b"),
    )
    .await;
    let opts2 = default_opts(&layout, tls2.url("/releases"));
    let res2 = run_with_key(&trust_client(&tls2), &opts2, &signer.pub_b64, &mut term).await;
    assert!(matches!(res2, Err(UpdateError::Signature(_))), "{res2:?}");
    let seen = tls2.server().received_requests().await;
    assert!(
        seen.as_deref()
            .is_some_and(|r| r.iter().all(|x| x.url.path() != "/b"))
    );

    let tls3 = TlsMock::start().await;
    let wrong_sums = format!("{}  openrunner-linux-arm64\n", "0".repeat(64)).into_bytes();
    mount_custom_assets(
        &tls3,
        &wrong_sums,
        &signer.sign(&wrong_sums, "s"),
        &bin,
        &signer.sign(&bin, "b"),
    )
    .await;
    let opts3 = default_opts(&layout, tls3.url("/releases"));
    let res3 = run_with_key(&trust_client(&tls3), &opts3, &signer.pub_b64, &mut term).await;
    assert!(
        matches!(res3, Err(UpdateError::ChecksumMismatch { .. })),
        "{res3:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn non_elf_oversized_http_url_and_dir_link_fail() {
    let signer = sample_signer();
    let layout = setup_installed_v010();
    let mut term = TestTerminal::default();

    let tls = TlsMock::start().await;
    mount_valid_release(&tls, &signer, "v0.1.1", b"#!/bin/sh\necho hi\n").await;
    let opts = default_opts(&layout, tls.url("/releases"));
    let res = run_with_key(&trust_client(&tls), &opts, &signer.pub_b64, &mut term).await;
    assert!(matches!(res, Err(UpdateError::NotElf)), "{res:?}");

    let tls2 = TlsMock::start().await;
    mount_custom_assets(
        &tls2,
        &vec![b'a'; MAX_SHA256SUMS_BYTES + 1],
        b"sig",
        &[],
        b"sig",
    )
    .await;
    let opts2 = default_opts(&layout, tls2.url("/releases"));
    let res2 = run_with_key(&trust_client(&tls2), &opts2, &signer.pub_b64, &mut term).await;
    assert!(
        matches!(res2, Err(UpdateError::Http(HttpError::TooLarge { .. }))),
        "{res2:?}"
    );

    let tls3 = TlsMock::start().await;
    let meta3 = release_json(
        "v0.1.1",
        &[
            ("SHA256SUMS", "http://example.invalid/SHA256SUMS".to_owned()),
            ("SHA256SUMS.minisig", tls3.url("/ss")),
            ("openrunner-linux-arm64", tls3.url("/b")),
            ("openrunner-linux-arm64.minisig", tls3.url("/bs")),
        ],
    );
    Mock::given(method("GET"))
        .and(path("/releases/latest"))
        .respond_with(ResponseTemplate::new(200).set_body_string(meta3))
        .mount(tls3.server())
        .await;
    let opts3 = default_opts(&layout, tls3.url("/releases"));
    assert!(matches!(
        run_with_key(&trust_client(&tls3), &opts3, &signer.pub_b64, &mut term).await,
        Err(UpdateError::InvalidAssetUrl(_))
    ));

    let tls4 = TlsMock::start().await;
    mount_valid_release(&tls4, &signer, "v0.1.1", &fake_elf(b"new")).await;
    let mut opts4 = default_opts(&layout, tls4.url("/releases"));
    opts4.bin_link = layout.data_dir.clone();
    assert!(matches!(
        run_with_key(&trust_client(&tls4), &opts4, &signer.pub_b64, &mut term).await,
        Err(UpdateError::LinkIsDirectory(_))
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn bad_tags_missing_asset_and_arch_errors_are_reported() {
    let layout = setup_installed_v010();
    let mut term = TestTerminal::default();

    for bad in ["../0.2.0", "v0.2.0/evil", "0.2", "v1.2.x", ""] {
        assert!(matches!(
            SemVer::parse(bad),
            Err(UpdateError::InvalidVersion(_))
        ));
    }
    assert_eq!(asset_name("x86_64").ok(), Some("openrunner-linux-x64"));
    assert_eq!(asset_name("aarch64").ok(), Some("openrunner-linux-arm64"));
    assert!(matches!(
        asset_name("riscv64"),
        Err(UpdateError::UnsupportedArch(_))
    ));

    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/releases/latest"))
        .respond_with(ResponseTemplate::new(200).set_body_string(release_json("../bad", &[])))
        .mount(tls.server())
        .await;
    let opts = default_opts(&layout, tls.url("/releases"));
    assert!(matches!(
        run_with_key(&trust_client(&tls), &opts, "ignored", &mut term).await,
        Err(UpdateError::InvalidVersion(_))
    ));

    let tls2 = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/releases/tags/v0.2.0"))
        .respond_with(ResponseTemplate::new(200).set_body_string(release_json("v0.1.1", &[])))
        .mount(tls2.server())
        .await;
    let mut opts2 = default_opts(&layout, tls2.url("/releases"));
    opts2.target_version = Some("0.2.0".to_owned());
    assert!(matches!(
        run_with_key(&trust_client(&tls2), &opts2, "ignored", &mut term).await,
        Err(UpdateError::TagMismatch { .. })
    ));

    let tls3 = TlsMock::start().await;
    let partial = release_json("v0.1.1", &[("SHA256SUMS", tls3.url("/s"))]);
    Mock::given(method("GET"))
        .and(path("/releases/latest"))
        .respond_with(ResponseTemplate::new(200).set_body_string(partial))
        .mount(tls3.server())
        .await;
    let opts3 = default_opts(&layout, tls3.url("/releases"));
    assert!(matches!(
        run_with_key(&trust_client(&tls3), &opts3, "ignored", &mut term).await,
        Err(UpdateError::MissingAsset(_))
    ));
}

async fn mount_named_release(
    tls: &TlsMock,
    signer: &TestSigner,
    tag: &str,
    asset: &str,
    bin: &[u8],
) {
    let sha = hex_lower(digest(&SHA256, bin).as_ref());
    let sums = format!("{sha}  {asset}\n").into_bytes();
    let sums_sig = signer.sign(&sums, "sums");
    let bin_sig = signer.sign(bin, "bin");
    let sig_name = format!("{asset}.minisig");
    let meta = release_json(
        tag,
        &[
            ("SHA256SUMS", tls.url("/m/SHA256SUMS")),
            ("SHA256SUMS.minisig", tls.url("/m/SHA256SUMS.minisig")),
            (asset, tls.url("/m/bin")),
            (&sig_name, tls.url("/m/bin.minisig")),
        ],
    );
    for at in [
        "/releases/latest".to_owned(),
        format!("/releases/tags/{tag}"),
    ] {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_string(meta.clone()))
            .mount(tls.server())
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/m/SHA256SUMS"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(sums))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/m/SHA256SUMS.minisig"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(sums_sig))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/m/bin.minisig"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bin_sig))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/m/bin"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bin.to_vec()))
        .mount(tls.server())
        .await;
}

/// Puts out the release `tag` for the machine of the test and returns its
/// binary.
pub(crate) async fn mount_here(tls: &TlsMock, tag: &str, signer: &TestSigner) -> Vec<u8> {
    let os = std::env::consts::OS;
    let asset = asset_name_for(os, std::env::consts::ARCH).unwrap();
    let binary = match os {
        "macos" => fake_macho(tag.as_bytes()),
        "windows" => fake_pe(tag.as_bytes()),
        _ => fake_elf(tag.as_bytes()),
    };
    mount_named_release(tls, signer, tag, asset, &binary).await;
    binary
}

/// Updates an install whose link points to `through`, another link beside
/// the data directory or in it. Returns the install and that link.
#[cfg(unix)]
async fn updated_through(through: &str) -> (TempLayout, PathBuf) {
    let signer = sample_signer();
    let tls = TlsMock::start().await;
    mount_valid_release(&tls, &signer, "v0.1.1", &fake_elf(b"new")).await;
    let layout = setup_installed_v010();
    let through = layout.data_dir.parent().unwrap().join(through);
    symlink(&layout.old_bin, &through).unwrap();
    fs::remove_file(&layout.bin_link).unwrap();
    symlink(&through, &layout.bin_link).unwrap();
    let options = default_opts(&layout, tls.url("/releases"));
    let mut terminal = TestTerminal::default();
    run_with_key(
        &trust_client(&tls),
        &options,
        &signer.pub_b64,
        &mut terminal,
    )
    .await
    .unwrap();
    (layout, through)
}

/// The service can write there, and the link that users call stays.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn the_link_in_the_versions_directory_is_replaced_when_the_given_one_points_to_it() {
    let (layout, own) = updated_through("data/versions/openrunner").await;
    let installed = layout.data_dir.join("versions/0.1.1/openrunner");
    assert_eq!(fs::read_link(&layout.bin_link).unwrap(), own);
    assert_eq!(fs::read_link(&own).unwrap(), installed);
}

/// What another link shows may belong to another program.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn no_other_link_is_replaced_instead_of_the_given_one() {
    for name in ["data/current", "data/versions/other", "bin/other"] {
        let (layout, other) = updated_through(name).await;
        let installed = layout.data_dir.join("versions/0.1.1/openrunner");
        assert_eq!(fs::read_link(&layout.bin_link).unwrap(), installed);
        assert_eq!(fs::read_link(&other).unwrap(), layout.old_bin, "{name}");
    }
}

/// Installs the version 0.1.1 with the content `binary` for Windows.
async fn updated_on_windows(layout: &TempLayout, binary: &[u8]) -> Result<(), UpdateError> {
    let asset = "openrunner-windows-arm64.exe";
    let signer = sample_signer();
    let tls = TlsMock::start().await;
    mount_named_release(&tls, &signer, "v0.1.1", asset, binary).await;
    let mut options = default_opts(layout, tls.url("/releases"));
    options.os = "windows".to_owned();
    let mut terminal = TestTerminal::default();
    run_with_key(
        &trust_client(&tls),
        &options,
        &signer.pub_b64,
        &mut terminal,
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn a_windows_update_takes_only_a_windows_executable() {
    for (arch, asset) in [
        ("x86_64", Some("openrunner-windows-x64.exe")),
        ("aarch64", Some("openrunner-windows-arm64.exe")),
        ("x86", None),
    ] {
        assert_eq!(asset_name_for("windows", arch).ok(), asset, "{arch}");
    }
    let layout = setup_installed_v010();
    let installed = installed_binary(&layout.data_dir, "0.1.1");
    for other in [fake_elf(b"elf"), fake_macho(b"mach-o"), b"M".to_vec()] {
        let refused = updated_on_windows(&layout, &other).await;
        assert!(matches!(refused, Err(UpdateError::NotPe)), "{refused:?}");
        assert!(!installed.exists());
        assert_eq!(linked_binary(&layout.bin_link), layout.old_bin);
    }
    let binary = fake_pe(b"v0.1.1");
    updated_on_windows(&layout, &binary).await.unwrap();
    assert_eq!(fs::read(&installed).unwrap(), binary);
    assert_eq!(linked_binary(&layout.bin_link), installed);
}

/// The file of a program that runs cannot be replaced: the same version can
/// still be installed again, and another content under its name cannot.
#[cfg(windows)]
#[tokio::test(flavor = "current_thread")]
async fn a_version_that_still_runs_can_be_installed_again() {
    use std::process::{Command, Stdio};
    let system = std::env::var("SystemRoot").unwrap();
    let binary = fs::read(format!(r"{system}\System32\cmd.exe")).unwrap();
    let layout = setup_installed_v010();
    updated_on_windows(&layout, &binary).await.unwrap();
    // It waits for the input that this test holds.
    let mut program = Command::new(&layout.bin_link)
        .args(["/D", "/C", "set /p line="])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    link_binary(&layout.old_bin, &layout.bin_link);
    let other = updated_on_windows(&layout, &fake_pe(b"other")).await;
    let after_other = linked_binary(&layout.bin_link);
    let again = updated_on_windows(&layout, &binary).await;
    drop(program.stdin.take());
    program.wait().unwrap();
    assert!(matches!(other, Err(UpdateError::Io { .. })), "{other:?}");
    assert_eq!(after_other, layout.old_bin);
    again.unwrap();
    let installed = installed_binary(&layout.data_dir, "0.1.1");
    assert_eq!(linked_binary(&layout.bin_link), installed);
    assert_eq!(fs::read(&installed).unwrap(), binary);
    let files = fs::read_dir(installed.parent().unwrap()).unwrap();
    assert_eq!(files.count(), 1, "no temporary file stays");
}

#[tokio::test(flavor = "current_thread")]
async fn macos_arm64_update_verifies_macho_and_refuses_elf_and_macos_x64() {
    assert_eq!(
        asset_name_for("macos", "aarch64").ok(),
        Some("openrunner-darwin-arm64")
    );
    assert!(matches!(
        asset_name_for("macos", "x86_64"),
        Err(UpdateError::UnsupportedArch(_))
    ));

    let signer = sample_signer();
    let tls = TlsMock::start().await;
    let macho = fake_macho(b"v0.1.1-mac");
    mount_named_release(&tls, &signer, "v0.1.1", "openrunner-darwin-arm64", &macho).await;

    let layout = setup_installed_v010();
    let mut term = TestTerminal::default();
    let mut opts = default_opts(&layout, tls.url("/releases"));
    opts.os = "macos".to_owned();
    let Ok(()) = run_with_key(&trust_client(&tls), &opts, &signer.pub_b64, &mut term).await else {
        panic!("expected macOS arm64 update with Mach-O payload to succeed");
    };
    let installed = installed_binary(&layout.data_dir, "0.1.1");
    assert_eq!(fs::read(&installed).ok().as_deref(), Some(macho.as_slice()));
    assert_eq!(linked_binary(&layout.bin_link), installed);

    let tls_elf = TlsMock::start().await;
    let elf = fake_elf(b"not-macho");
    mount_named_release(&tls_elf, &signer, "v0.1.2", "openrunner-darwin-arm64", &elf).await;
    let mut opts_elf = default_opts(&layout, tls_elf.url("/releases"));
    opts_elf.os = "macos".to_owned();
    opts_elf.current_version = "0.1.1".to_owned();
    assert!(matches!(
        run_with_key(
            &trust_client(&tls_elf),
            &opts_elf,
            &signer.pub_b64,
            &mut term
        )
        .await,
        Err(UpdateError::NotMachO)
    ));

    let mut opts_x64 = default_opts(&layout, tls_elf.url("/releases"));
    opts_x64.os = "macos".to_owned();
    opts_x64.arch = "x86_64".to_owned();
    assert!(matches!(
        run_with_key(
            &trust_client(&tls_elf),
            &opts_x64,
            &signer.pub_b64,
            &mut term
        )
        .await,
        Err(UpdateError::UnsupportedArch(_))
    ));
}
