use super::super::tests::cases;
use super::*;
use crate::api::tests::decode;

/// The parts written to `out`, each with its stream.
type Parts = Vec<(Stream, Vec<u8>)>;

/// The parts `Frames` writes for `chunks` given one after another, and how
/// the reading ended.
fn split(chunks: &[&[u8]]) -> (Parts, Result<(), Vec<u8>>) {
    let mut frames = Frames::default();
    let mut parts = Vec::new();
    for chunk in chunks {
        let pushed = frames.push(chunk, &mut |stream, part| {
            parts.push((stream, part.to_vec()));
        });
        if pushed.is_err() {
            return (parts, pushed);
        }
    }
    (parts, Ok(()))
}

/// The multiplexed bodies the probe's engine answered to `logs` and to the
/// exec start.
fn multiplexed_bodies() -> Vec<Vec<u8>> {
    let mut all = cases("logs");
    all.extend(cases("exec"));
    all.iter()
        .flat_map(|case| case["requests"].as_array().expect("requests").clone())
        .map(|request| request["answer"].clone())
        .filter(|answer| answer["content_type"] == "application/vnd.docker.multiplexed-stream")
        .map(|answer| decode(&answer["body"]))
        .collect()
}

#[test]
fn a_stream_read_byte_by_byte_prints_what_it_prints_read_whole() {
    // `StdCopy` writes a frame once all of it is in, however the reads
    // split it.
    let bodies = multiplexed_bodies();
    assert_eq!(bodies.len(), 50);
    for body in &bodies {
        let bytes: Vec<&[u8]> = body.chunks(1).collect();
        assert_eq!(split(&bytes), split(&[body]), "{body:?}");
    }
}

#[test]
fn an_unknown_stream_fails_before_its_payload_comes() {
    // `stdcopy.go:78-95`: the stream is checked once the header is in.
    let (parts, ended) = split(&[&[4, 0, 0, 0, 0, 0, 0, 5]]);
    assert_eq!(parts, []);
    assert_eq!(ended, Err(b"unrecognized stream: 4".to_vec()));
}

#[test]
fn a_cut_error_frame_ends_without_an_error() {
    // `stdcopy.go:108-127`: the error of a `Systemerr` frame is returned
    // only once the whole frame is in; a cut one ends the copy with nil.
    let (parts, ended) = split(&[&[
        1, 0, 0, 0, 0, 0, 0, 2, b'a', b'\n', 3, 0, 0, 0, 0, 0, 0, 5, b'b',
    ]]);
    assert_eq!(parts, [(Stream::Stdout, b"a\n".to_vec())]);
    assert_eq!(ended, Ok(()));
}

/// A stdout header that names `size`.
fn sized(kind: u8, size: u32) -> Vec<u8> {
    let mut header = vec![kind, 0, 0, 0];
    header.extend_from_slice(&size.to_be_bytes());
    header
}

#[test]
fn a_frame_past_the_limit_is_refused_from_its_header() {
    let limit = u32::try_from(ANSWER_LIMIT).expect("a limit");
    let refused = error_text(&DaemonError::TooLarge);
    assert_eq!(
        split(&[&sized(1, u32::MAX)]),
        (Vec::new(), Err(refused.clone()))
    );
    assert_eq!(split(&[&sized(2, limit + 1)]), (Vec::new(), Err(refused)));
    assert_eq!(split(&[&sized(1, limit)]), (Vec::new(), Ok(())));
    // The stream is checked before the size, as `StdCopy` checks it.
    let unknown = split(&[&sized(9, u32::MAX)]);
    assert_eq!(
        unknown,
        (Vec::new(), Err(b"unrecognized stream: 9".to_vec()))
    );
}
