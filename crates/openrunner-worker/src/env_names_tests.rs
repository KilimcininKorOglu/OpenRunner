use super::EnvNames;

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn a_name_in_another_case_is_one_variable_only_without_case() {
    let held = env(&[("Path", "a"), ("ÇAY", "b")]);
    let any_case = |name| EnvNames::IgnoreCase.get(&held, name);
    assert_eq!(any_case("PATH").as_deref(), Some("a"));
    assert_eq!(any_case("çay").as_deref(), Some("b"));
    assert_eq!(EnvNames::Exact.get(&held, "PATH"), None);
    assert_eq!(EnvNames::Exact.get(&held, "Path").as_deref(), Some("a"));
}

#[test]
fn a_new_value_keeps_the_place_and_the_spelling_of_the_name() {
    let mut held = env(&[("Path", "a"), ("Other", "b")]);
    EnvNames::IgnoreCase.set(&mut held, "PATH".to_owned(), "c".to_owned());
    assert_eq!(held, env(&[("Path", "c"), ("Other", "b")]));
    EnvNames::Exact.set(&mut held, "PATH".to_owned(), "d".to_owned());
    assert_eq!(held, env(&[("Path", "c"), ("Other", "b"), ("PATH", "d")]));
}
