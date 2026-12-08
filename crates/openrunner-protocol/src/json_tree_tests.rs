use super::*;

fn tree(text: &str) -> Node {
    serde_json::from_str(text).unwrap()
}

fn object_members(node: Node) -> Vec<(String, Node)> {
    match node {
        Node::Object(members) => members,
        other => panic!("expected an object, found {}", other.kind()),
    }
}

#[test]
fn a_member_is_found_in_any_case() {
    // The converters look members up with
    // JObject.TryGetValue(name, StringComparison.OrdinalIgnoreCase).
    let mut fields = Fields::new(object_members(tree(r#"{"Type": 2, "Key": "k"}"#))).unwrap();
    assert_eq!(fields.take("type"), Some(Node::Number(Number::from(2))));
    assert_eq!(fields.take("KEY"), Some(Node::String("k".to_owned())));
    assert_eq!(fields.take("type"), None);
}

#[test]
fn a_name_written_twice_in_two_cases_is_refused() {
    // A case-blind lookup cannot tell `type` from `TYPE`; the reader refuses
    // the object rather than pick one of them.
    let members = object_members(tree(r#"{"type": 0, "lit": "a", "TYPE": 3}"#));
    assert_eq!(Fields::new(members).err(), Some("TYPE".to_owned()));
}

#[test]
fn every_member_of_an_object_is_kept_in_order_duplicates_included() {
    let members = object_members(tree(r#"{"b": 1, "a": true, "b": null}"#));
    let names: Vec<&str> = members.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["b", "a", "b"]);
}

#[test]
fn an_exact_comparison_keeps_names_that_differ_only_in_case() {
    // CaseSensitiveDictionaryContextData compares keys exactly.
    let pairs = vec![("a".to_owned(), 1), ("A".to_owned(), 2)];
    assert_eq!(unique(pairs.clone(), str::to_owned), Ok(pairs.clone()));
    // DictionaryContextData compares them without case
    // (IndexLookup, StringComparer.OrdinalIgnoreCase).
    assert_eq!(unique(pairs, str::to_ascii_lowercase), Err("A".to_owned()));
}

#[test]
fn every_json_kind_is_read() {
    let node = tree(r#"[null, false, -1, 2.5, 18446744073709551615, "s", [], {}]"#);
    let expected = Node::Array(vec![
        Node::Null,
        Node::Bool(false),
        Node::Number(Number::from(-1)),
        Node::Number(Number::from_f64(2.5).unwrap()),
        Node::Number(Number::from(u64::MAX)),
        Node::String("s".to_owned()),
        Node::Array(Vec::new()),
        Node::Object(Vec::new()),
    ]);
    assert_eq!(node, expected);
}
