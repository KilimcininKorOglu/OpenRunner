#[cfg(unix)]
use std::fs;
use std::fs::File;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{Builder, EntryType, Header};
use tempfile::tempdir;

use super::*;

fn build_tar_gz(path: &Path, build: impl FnOnce(&mut Builder<GzEncoder<File>>)) {
    let Ok(file) = File::create(path) else {
        panic!("create tar.gz");
    };
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = Builder::new(encoder);
    builder.follow_symlinks(false);
    build(&mut builder);
    let Ok(encoder) = builder.into_inner() else {
        panic!("finish builder");
    };
    if let Err(err) = encoder.finish() {
        panic!("finish gzip: {err}");
    }
}

fn build_raw_single_entry_tar_gz(path: &Path, entry_path: &[u8], body: &[u8]) {
    let mut block = [0_u8; 512];
    let len = entry_path.len().min(100);
    block[..len].copy_from_slice(&entry_path[..len]);
    block[100..108].copy_from_slice(b"0000644\0");
    block[108..116].copy_from_slice(b"0000000\0");
    block[116..124].copy_from_slice(b"0000000\0");
    let size_oct = format!("{:011o}\0", body.len());
    block[124..136].copy_from_slice(size_oct.as_bytes());
    block[136..148].copy_from_slice(b"00000000000\0");
    block[148..156].copy_from_slice(b"        ");
    block[156] = b'0';
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
    let cksum = format!("{sum:06o}\0 ");
    block[148..156].copy_from_slice(cksum.as_bytes());

    let Ok(file) = File::create(path) else {
        panic!("create raw tar.gz");
    };
    let mut gz = GzEncoder::new(file, Compression::default());
    let mut padded = body.to_vec();
    while !padded.len().is_multiple_of(512) {
        padded.push(0);
    }
    if gz.write_all(&block).is_err()
        || gz.write_all(&padded).is_err()
        || gz.write_all(&[0_u8; 1024]).is_err()
    {
        panic!("write raw tar.gz");
    }
    if let Err(err) = gz.finish() {
        panic!("finish raw gzip: {err}");
    }
}

fn append_bytes(builder: &mut Builder<GzEncoder<File>>, path: &str, data: &[u8], mode: u32) {
    let mut header = Header::new_gnu();
    header.set_size(u64::try_from(data.len()).unwrap_or(0));
    header.set_mode(mode);
    header.set_entry_type(EntryType::Regular);
    header.set_cksum();
    if let Err(err) = builder.append_data(&mut header, path, data) {
        panic!("append_data {path}: {err}");
    }
}

#[cfg(unix)]
fn append_dir(builder: &mut Builder<GzEncoder<File>>, path: &str, mode: u32) {
    let mut header = Header::new_gnu();
    header.set_size(0);
    header.set_mode(mode);
    header.set_entry_type(EntryType::Directory);
    header.set_cksum();
    if let Err(err) = builder.append_data(&mut header, path, &[][..]) {
        panic!("append_dir {path}: {err}");
    }
}

fn append_link(
    builder: &mut Builder<GzEncoder<File>>,
    entry_type: EntryType,
    path: &str,
    target: &str,
) {
    let mut header = Header::new_gnu();
    header.set_size(0);
    header.set_mode(0o777);
    header.set_entry_type(entry_type);
    if let Err(err) = builder.append_link(&mut header, path, target) {
        panic!("append_link {path} -> {target}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn extracts_with_strip_top_dir_pax_header_and_exec_bits() {
    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let archive = dir.path().join("action.tar.gz");
    let dest = dir.path().join("out");
    build_tar_gz(&archive, |b| {
        let mut pax = Header::new_gnu();
        let comment = b"52 comment=3d3c42e5aac5ba805825da76410c181273ba90b1\n";
        pax.set_size(u64::try_from(comment.len()).unwrap_or(0));
        pax.set_mode(0o644);
        pax.set_entry_type(EntryType::XGlobalHeader);
        pax.set_cksum();
        if let Err(err) = b.append_data(&mut pax, "pax_global_header", &comment[..]) {
            panic!("pax: {err}");
        }
        append_dir(b, "owner-repo-deadbeef/", 0o755);
        append_bytes(b, "owner-repo-deadbeef/action.yml", b"name: Demo\n", 0o644);
        append_bytes(b, "owner-repo-deadbeef/bin/run.sh", b"#!/bin/sh\n", 0o755);
        append_link(
            b,
            EntryType::Symlink,
            "owner-repo-deadbeef/bin/latest.sh",
            "run.sh",
        );
    });

    if let Err(err) = extract_tar_gz(&archive, &dest, true, DEFAULT_MAX_EXTRACT_BYTES) {
        panic!("extract failed: {err}");
    }
    assert!(!dest.join("pax_global_header").exists());
    assert_eq!(
        fs::read(dest.join("action.yml")).ok().as_deref(),
        Some(&b"name: Demo\n"[..])
    );
    let Ok(meta) = fs::metadata(dest.join("bin/run.sh")) else {
        panic!("run.sh metadata");
    };
    assert_ne!(meta.permissions().mode() & 0o100, 0);
    assert_eq!(
        fs::read_link(dest.join("bin/latest.sh")).ok().as_deref(),
        Some(Path::new("run.sh"))
    );
}

#[test]
fn rejects_unsafe_paths_and_escaping_links() {
    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };

    let dotdot = dir.path().join("raw-dotdot.tar.gz");
    build_raw_single_entry_tar_gz(&dotdot, b"../escape.txt", b"bad");
    assert!(matches!(
        extract_tar_gz(
            &dotdot,
            &dir.path().join("out-dd"),
            false,
            DEFAULT_MAX_EXTRACT_BYTES
        ),
        Err(ArchiveError::UnsafePath(_))
    ));
    assert!(!dir.path().join("escape.txt").exists());

    let abs_entry = dir.path().join("raw-abs.tar.gz");
    build_raw_single_entry_tar_gz(&abs_entry, b"/etc/pwn", b"bad");
    assert!(matches!(
        extract_tar_gz(
            &abs_entry,
            &dir.path().join("out-abs"),
            false,
            DEFAULT_MAX_EXTRACT_BYTES
        ),
        Err(ArchiveError::UnsafePath(_))
    ));

    for (name, builder_fn) in [
        (
            "sym-escape.tar.gz",
            Box::new(|b: &mut Builder<GzEncoder<File>>| {
                append_link(b, EntryType::Symlink, "a/link", "../../outside");
            }) as Box<dyn FnOnce(&mut Builder<GzEncoder<File>>)>,
        ),
        (
            "abs-sym.tar.gz",
            Box::new(|b: &mut Builder<GzEncoder<File>>| {
                append_link(b, EntryType::Symlink, "link", "/etc/passwd");
            }),
        ),
        (
            "hardlink-escape.tar.gz",
            Box::new(|b: &mut Builder<GzEncoder<File>>| {
                append_link(b, EntryType::Link, "link", "../outside");
            }),
        ),
    ] {
        let archive = dir.path().join(name);
        build_tar_gz(&archive, builder_fn);
        let dest = dir.path().join(format!("out-{name}"));
        let err = extract_tar_gz(&archive, &dest, false, DEFAULT_MAX_EXTRACT_BYTES);
        assert!(err.is_err(), "{name} must be rejected");
    }
}

#[test]
fn rejects_multiple_top_dirs_and_size_overflow_and_computes_sha256() {
    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let multi = dir.path().join("multi.tar.gz");
    build_tar_gz(&multi, |b| {
        append_bytes(b, "dir-a/a.txt", b"a", 0o644);
        append_bytes(b, "dir-b/b.txt", b"b", 0o644);
    });
    assert!(matches!(
        extract_tar_gz(&multi, &dir.path().join("out-m"), true, 1024),
        Err(ArchiveError::MultipleTopDirs)
    ));

    let bomb = dir.path().join("bomb.tar.gz");
    build_tar_gz(&bomb, |b| {
        append_bytes(b, "top/big.txt", &[b'x'; 200], 0o644);
    });
    assert!(matches!(
        extract_tar_gz(&bomb, &dir.path().join("out-b"), true, 100),
        Err(ArchiveError::TooLarge { limit: 100 })
    ));

    let sample = dir.path().join("sample.bin");
    let Ok(mut f) = File::create(&sample) else {
        panic!("create sample");
    };
    if let Err(err) = f.write_all(b"abc") {
        panic!("write sample: {err}");
    }
    let Ok(hex) = sha256_file(&sample) else {
        panic!("sha256_file");
    };
    assert_eq!(
        hex,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}
