use std::io::Write;
use std::process::Command;
use std::time::Duration;

use super::*;

#[test]
fn stored_zip_roundtrips_with_standard_reader() {
    let modified = UNIX_EPOCH + Duration::from_secs(1_796_667_413);
    let entries = [
        ZipEntry {
            name: "Worker_20261207-181653-utc.log",
            data: b"2026-12-07T18:16:53.0000000Z diag line\n",
            modified,
        },
        ZipEntry {
            name: "nested/utf8-\u{00fc}.txt",
            data: b"hello",
            modified,
        },
    ];
    let Ok(bytes) = build_stored_zip(&entries) else {
        panic!("build_stored_zip failed");
    };
    assert_eq!(&bytes[..4], b"PK\x03\x04");

    let py = "import io, sys, zipfile\nwith zipfile.ZipFile(io.BytesIO(sys.stdin.buffer.read())) as z:\n    assert z.testzip() is None\n    assert z.namelist() == ['Worker_20261207-181653-utc.log', 'nested/utf8-\\u00fc.txt']\n    assert z.read('Worker_20261207-181653-utc.log') == b'2026-12-07T18:16:53.0000000Z diag line\\n'\n    assert z.read('nested/utf8-\\u00fc.txt') == b'hello'\n";
    let Ok(mut child) = Command::new("python3")
        .arg("-c")
        .arg(py)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    else {
        panic!("failed to spawn python3");
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(&bytes).is_err()
    {
        panic!("failed to write zip bytes");
    }
    let Ok(output) = child.wait_with_output() else {
        panic!("python3 wait failed");
    };
    assert!(
        output.status.success(),
        "python3 failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn stored_zip_rejects_traversal_and_invalid_names() {
    let modified = UNIX_EPOCH;
    for bad in ["", "/abs.log", "../escape.log", "a//b", "a\\b", "a\0b", "."] {
        let entries = [ZipEntry {
            name: bad,
            data: b"x",
            modified,
        }];
        assert_eq!(
            build_stored_zip(&entries),
            Err(ZipError::InvalidPath(bad.to_owned())),
            "{bad}"
        );
    }
}
