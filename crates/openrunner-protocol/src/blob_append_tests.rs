//! The upload of a log longer than one block. The SDK requests are compared
//! with the recorded append blob upload (`put-root-201-appendblob`,
//! `put-root-201-appendblock`, `put-root-200-seal`), the plain ones with the
//! runner's own client (`tests/fixtures/blob/plain-upload.jsonl`).

use wiremock::matchers::{query_param, query_param_is_missing};

use super::*;

const CREATE: &str =
    include_str!("../../../tests/fixtures/protocol/official/put-root-201-appendblob.json");
const APPEND: &str =
    include_str!("../../../tests/fixtures/protocol/official/put-root-201-appendblock.json");
const SEAL: &str = include_str!("../../../tests/fixtures/protocol/official/put-root-200-seal.json");
const PLAIN: &str = include_str!("../../../tests/fixtures/blob/plain-upload.jsonl");

/// A signed query whose escaped bytes must reach the server unchanged.
const ESCAPED: &str = "sp=cw&sig=a%2Bb%2Fc%3D";

/// Headers that a request carries only where the runner sends them.
const WATCHED: [&str; 6] = [
    "if-none-match",
    "x-ms-blob-type",
    "x-ms-blob-content-type",
    "content-type",
    "x-ms-blob-sealed",
    "authorization",
];

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn recorded_url(recorded: &Value) -> Url {
    Url::parse(recorded["request"]["url"].as_str().unwrap()).unwrap()
}

/// A server that answers a create (no `comp`), an append and a seal.
async fn serving(create: u16, append: u16, seal: u16) -> TlsMock {
    let tls = TlsMock::start().await;
    for (matcher, status) in [("appendblock", append), ("seal", seal)] {
        Mock::given(method("PUT"))
            .and(query_param("comp", matcher))
            .respond_with(ResponseTemplate::new(status))
            .mount(tls.server())
            .await;
    }
    Mock::given(method("PUT"))
        .and(query_param_is_missing("comp"))
        .respond_with(ResponseTemplate::new(create))
        .mount(tls.server())
        .await;
    tls
}

async fn append(
    tls: &TlsMock,
    target: &LogUpload,
    use_sdk: bool,
    block: Block<'_>,
    place: Place,
) -> Result<(), ResultsError> {
    let client = tls.trusting_client();
    upload_log_block(
        &client,
        target,
        use_sdk,
        block,
        place,
        vss::CONNECTION,
        no_pause,
    )
    .await
}

fn status_of(error: &ResultsError) -> Option<u16> {
    match error {
        ResultsError::Status { status, .. } => Some(status.as_u16()),
        _ => None,
    }
}

fn values<'a>(request: &'a wiremock::Request, name: &str) -> Vec<&'a str> {
    request
        .headers
        .get_all(name)
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect()
}

/// Every header of `recorded` is sent with its value, and a watched header
/// the recording lacks is not sent.
fn assert_sends_recorded_headers(request: &wiremock::Request, recorded: &Value) {
    let headers = recorded["request"]["headers"].as_object().unwrap();
    for (name, value) in headers {
        match name.as_str() {
            "User-Agent" => {}
            "x-ms-client-request-id" => assert!(is_guid_v4(header(request, name).unwrap())),
            _ => assert_eq!(values(request, name), [value.as_str().unwrap()], "{name}"),
        }
    }
    for name in WATCHED {
        if !headers.keys().any(|key| key.eq_ignore_ascii_case(name)) {
            assert_eq!(header(request, name), None, "{name}");
        }
    }
}

/// The kind of each request: its `comp`, else its blob type.
fn kinds(requests: &[wiremock::Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| {
            let comp = request.url.query_pairs().find(|(key, _)| key == "comp");
            comp.map_or_else(
                || {
                    header(request, "x-ms-blob-type")
                        .unwrap_or("none")
                        .to_owned()
                },
                |(_, value)| value.into_owned(),
            )
        })
        .collect()
}

// The SDK path.

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_append_sends_what_the_runner_sends() {
    let (create, block, seal) = (fixture(CREATE), fixture(APPEND), fixture(SEAL));
    let created = recorded_url(&create);
    let signed = created.query().unwrap();
    // The recorded append and seal put their comp before the signed query.
    assert_eq!(
        recorded_url(&block).query(),
        Some(format!("comp=appendblock&{signed}").as_str())
    );
    assert!(
        recorded_url(&seal)
            .query()
            .unwrap()
            .starts_with("comp=seal&")
    );

    let tls = serving(201, 201, 200).await;
    let target = upload_to(
        &tls.url(&format!("{}?{signed}", created.path())),
        Some(AZURE),
    );
    append(&tls, &target, true, LOG, Place::First)
        .await
        .unwrap();
    append(&tls, &target, true, LOG, Place::Last).await.unwrap();
    let requests = received(&tls).await;
    assert_eq!(
        kinds(&requests),
        ["AppendBlob", "appendblock", "appendblock", "seal"]
    );

    assert_eq!(requests[0].url.query(), Some(signed));
    assert_sends_recorded_headers(&requests[0], &create);
    assert_eq!(requests[0].body, b"");
    for request in &requests[1..3] {
        assert_eq!(request.url.query(), recorded_url(&block).query());
        assert_sends_recorded_headers(request, &block);
        assert_eq!(request.body, CONTENT);
    }
    assert_eq!(
        requests[3].url.query(),
        Some(format!("comp=seal&{signed}").as_str())
    );
    assert_sends_recorded_headers(&requests[3], &seal);
    assert_eq!(requests[3].body, b"");
}

#[tokio::test(flavor = "current_thread")]
async fn each_place_sends_the_requests_of_its_block() {
    // UploadLogFile (ResultsHttpClient.cs:424-451): firstBlock creates,
    // finalize seals, the one and only block is a block blob.
    let cases = [
        (Place::Only, vec!["BlockBlob"]),
        (Place::First, vec!["AppendBlob", "appendblock"]),
        (Place::Middle, vec!["appendblock"]),
        (Place::Last, vec!["appendblock", "seal"]),
    ];
    for (place, expected) in cases {
        let tls = serving(201, 201, 200).await;
        append(&tls, &planted_at(&tls, Some(AZURE)), true, LOG, place)
            .await
            .unwrap();
        assert_eq!(kinds(&received(&tls).await), expected, "{place:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn each_sdk_operation_has_its_own_request_id_kept_over_retries() {
    let tls = TlsMock::start().await;
    Mock::given(method("PUT"))
        .and(query_param("comp", "appendblock"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(tls.server())
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201))
        .mount(tls.server())
        .await;
    // The seal takes only 200; it is answered apart.
    Mock::given(method("PUT"))
        .and(query_param("comp", "seal"))
        .respond_with(ResponseTemplate::new(200))
        .with_priority(1)
        .mount(tls.server())
        .await;
    let target = planted_at(&tls, Some(AZURE));
    append(&tls, &target, true, LOG, Place::First)
        .await
        .unwrap();
    append(&tls, &target, true, LOG, Place::Last).await.unwrap();
    let requests = received(&tls).await;
    assert_eq!(
        kinds(&requests),
        [
            "AppendBlob",
            "appendblock",
            "appendblock",
            "appendblock",
            "seal"
        ]
    );
    let ids: Vec<&str> = requests
        .iter()
        .map(|request| header(request, "x-ms-client-request-id").unwrap())
        .collect();
    // The answered 503 is sent again with the same id.
    assert_eq!(ids[1], ids[2]);
    let mut distinct = vec![ids[0], ids[1], ids[3], ids[4]];
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), 4);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_create_sends_no_append() {
    // 409 is what a create under If-None-Match * gets for a blob that
    // exists; the SDK does not retry it.
    let tls = serving(409, 201, 200).await;
    let error = append(
        &tls,
        &planted_at(&tls, Some(AZURE)),
        true,
        LOG,
        Place::First,
    )
    .await
    .unwrap_err();
    assert_eq!(status_of(&error), Some(409), "{error}");
    assert_hides_planted(&error);
    assert_eq!(kinds(&received(&tls).await), ["AppendBlob"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_append_sends_no_seal() {
    // 500 is retried: the first attempt and three retries.
    let tls = serving(201, 500, 200).await;
    let error = append(&tls, &planted_at(&tls, Some(AZURE)), true, LOG, Place::Last)
        .await
        .unwrap_err();
    assert_eq!(status_of(&error), Some(500), "{error}");
    assert_hides_planted(&error);
    assert_eq!(kinds(&received(&tls).await), ["appendblock"; 4]);
}

#[tokio::test(flavor = "current_thread")]
async fn each_sdk_operation_takes_only_its_own_success() {
    // AppendBlobRestClient.cs:339-345 and :660-666: an append takes 201, a
    // seal 200.
    for (append_status, seal_status, expected, sent) in [
        (200, 200, 200, vec!["appendblock"]),
        (201, 201, 201, vec!["appendblock", "seal"]),
    ] {
        let tls = serving(201, append_status, seal_status).await;
        let error = append(&tls, &planted_at(&tls, Some(AZURE)), true, LOG, Place::Last)
            .await
            .unwrap_err();
        assert_eq!(status_of(&error), Some(expected), "{error}");
        assert_eq!(kinds(&received(&tls).await), sent);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_signed_query_reaches_the_server_byte_for_byte() {
    let tls = serving(201, 201, 200).await;
    let sdk = upload_to(
        &tls.url(&format!("/container/blob?{ESCAPED}#part")),
        Some(AZURE),
    );
    append(&tls, &sdk, true, LOG, Place::Last).await.unwrap();
    append(&tls, &sdk, false, LOG, Place::Last).await.unwrap();
    let queries: Vec<Option<String>> = received(&tls)
        .await
        .iter()
        .map(|request| request.url.query().map(str::to_owned))
        .collect();
    // The fragment is never sent, so it cannot hide the comp.
    assert_eq!(
        queries,
        [
            Some(format!("comp=appendblock&{ESCAPED}")),
            Some(format!("comp=seal&{ESCAPED}")),
            Some(format!("{ESCAPED}&comp=appendblock&seal=true")),
        ]
    );
}

// The plain path.

/// The cases of the runner's own client that sent a blob request.
fn plain_cases() -> Vec<(Value, Value)> {
    PLAIN
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|case| {
            let put = case["requests"]
                .as_array()
                .unwrap()
                .iter()
                .find(|request| request["method"] == "PUT")
                .cloned();
            put.map(|put| (case, put))
        })
        .collect()
}

fn place_of(case: &Value) -> Place {
    match (
        case["first_block"].as_bool().unwrap(),
        case["finalize"].as_bool().unwrap(),
    ) {
        (true, true) => Place::Only,
        (true, false) => Place::First,
        (false, false) => Place::Middle,
        (false, true) => Place::Last,
    }
}

/// The plain request sends the content headers the runner's client set, and
/// no other watched header.
fn assert_sends_plain_headers(request: &wiremock::Request, put: &Value) {
    let pairs = put["content_headers"].as_array().unwrap();
    for pair in pairs {
        let (name, value) = (pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
        assert_eq!(values(request, name), [value], "{name}");
    }
    for name in WATCHED {
        if !pairs
            .iter()
            .any(|pair| pair[0].as_str().unwrap().eq_ignore_ascii_case(name))
        {
            assert_eq!(header(request, name), None, "{name}");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_plain_upload_sends_what_the_runners_client_sends() {
    let cases = plain_cases();
    // Six of the eight cases send a blob request; the two first blocks of
    // several end before it (the create, see below).
    assert_eq!(cases.len(), 6);
    for (case, put) in cases {
        let place = place_of(&case);
        let url = Url::parse(put["url"].as_str().unwrap()).unwrap();
        let query = url.query().unwrap();
        let signed = query
            .split_once("&comp=")
            .map_or(query, |(signed, _)| signed);
        let storage = case["storage"].as_str().unwrap();
        let body = put["body"].as_str().unwrap().as_bytes();
        let block = Block {
            content: body,
            content_type: Some(ContentType::TextPlain),
        };
        let tls = serving(201, 201, 200).await;
        let target = upload_to(&tls.url(&format!("{}?{signed}", url.path())), Some(storage));
        append(&tls, &target, false, block, place).await.unwrap();
        let requests = received(&tls).await;
        assert_eq!(requests.len(), 1, "{case}");
        assert_eq!(requests[0].url.query(), Some(query), "{case}");
        assert_eq!(requests[0].body, body, "{case}");
        assert_sends_plain_headers(&requests[0], &put);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_plain_create_sends_the_request_the_runner_builds() {
    // The runner's create throws before it sends (plain-upload.jsonl); the
    // owner chose to send the request ResultsHttpClient.cs:327-341 builds,
    // with the log's content type in place of the default one.
    for (storage, blob_type) in [(Some(AZURE), Some("AppendBlob")), (None, None)] {
        let tls = serving(201, 201, 200).await;
        let target = planted_at(&tls, storage);
        append(&tls, &target, false, LOG, Place::First)
            .await
            .unwrap();
        let requests = received(&tls).await;
        assert_eq!(kinds(&requests)[1], "appendblock");
        let create = &requests[0];
        assert_eq!(create.url.query(), target.url.expose().query());
        assert_eq!(create.body, b"");
        assert_eq!(values(create, "content-length"), ["0"]);
        assert_eq!(values(create, "content-type"), ["text/plain"]);
        assert_eq!(header(create, "x-ms-blob-type"), blob_type);
        for name in [
            "if-none-match",
            "x-ms-blob-content-type",
            "x-ms-blob-sealed",
            "authorization",
        ] {
            assert_eq!(header(create, name), None, "{name}");
        }
    }
    // Without a content type the default of StringContent("") stays.
    let tls = serving(201, 201, 200).await;
    append(
        &tls,
        &planted_at(&tls, Some(AZURE)),
        false,
        BARE,
        Place::First,
    )
    .await
    .unwrap();
    let requests = received(&tls).await;
    assert_eq!(
        values(&requests[0], "content-type"),
        ["text/plain; charset=utf-8"]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_variable_without_an_azure_blob_takes_the_plain_path() {
    // ResultsHttpClient.cs:291-395 takes the SDK only for an Azure blob, on
    // create and append alike; the plain requests are those of
    // plain-upload.jsonl and the owner's create.
    let tls = serving(201, 201, 200).await;
    let target = planted_at(&tls, None);
    append(&tls, &target, true, LOG, Place::First)
        .await
        .unwrap();
    append(&tls, &target, true, LOG, Place::Last).await.unwrap();
    let requests = received(&tls).await;
    let signed = target.url.expose().query().unwrap();
    let queries: Vec<Option<&str>> = requests.iter().map(|request| request.url.query()).collect();
    assert_eq!(
        queries,
        [
            Some(signed.to_owned()),
            Some(format!("{signed}&comp=appendblock")),
            Some(format!("{signed}&comp=appendblock&seal=true")),
        ]
        .iter()
        .map(Option::as_deref)
        .collect::<Vec<_>>()
    );
    for request in &requests {
        for name in [
            "x-ms-blob-type",
            "x-ms-blob-sealed",
            "x-ms-version",
            "x-ms-client-request-id",
            "if-none-match",
        ] {
            assert_eq!(header(request, name), None, "{name}");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_plain_request_stops_the_block() {
    // 400 is not retried by the results client.
    let tls = serving(400, 201, 200).await;
    let error = append(
        &tls,
        &planted_at(&tls, Some(AZURE)),
        false,
        LOG,
        Place::First,
    )
    .await
    .unwrap_err();
    assert_eq!(status_of(&error), Some(400), "{error}");
    assert_hides_planted(&error);
    assert_eq!(kinds(&received(&tls).await), ["AppendBlob"]);
}
