//! Expected values are worked out by hand from the rules in the module
//! documentation.

use super::*;

fn split(text: &str) -> Vec<String> {
    split_arguments(text)
}

#[test]
fn the_oom_score_is_a_given_integer_from_minus_1000_to_1000_else_500() {
    let score =
        |value: &str| oom_score(&[("PIPELINE_JOB_OOMSCOREADJ".to_owned(), value.to_owned())]);
    assert_eq!(oom_score(&[]), 500);
    assert_eq!(score("250"), 250);
    assert_eq!(score(" \t-1000\n"), -1000);
    assert_eq!(score("+1000"), 1000);
    assert_eq!(score("0"), 0);
    for refused in ["1001", "-1001", "abc", "", "-", "1 0", "2147483648", "0x10"] {
        assert_eq!(score(refused), 500, "{refused:?}");
    }
}

#[test]
fn the_docker_commands_split_as_their_texts_are_written() {
    assert_eq!(
        split("version --format '{{.Server.APIVersion}}'"),
        ["version", "--format", "'{{.Server.APIVersion}}'"]
    );
    assert_eq!(
        split("ps --all --quiet --no-trunc --filter \"label=714225\""),
        [
            "ps",
            "--all",
            "--quiet",
            "--no-trunc",
            "--filter",
            "label=714225"
        ]
    );
    assert_eq!(
        split("ps --all --filter id=0a --no-trunc --format \"{{.ID}} {{.Status}}\""),
        [
            "ps",
            "--all",
            "--filter",
            "id=0a",
            "--no-trunc",
            "--format",
            "{{.ID}} {{.Status}}"
        ]
    );
    assert_eq!(
        split("inspect --format \"{{range .Config.Env}}{{println .}}{{end}}\" 0a"),
        [
            "inspect",
            "--format",
            "{{range .Config.Env}}{{println .}}{{end}}",
            "0a"
        ]
    );
}

#[test]
fn quoted_parts_join_the_text_around_them_and_blanks_between_arguments_vanish() {
    assert_eq!(
        split(
            "create --name n  -e \"HOME=/github/home\" -v \"/a b\":\"/c\":ro --entrypoint \"tail\" i \"-f\" \"/dev/null\""
        ),
        [
            "create",
            "--name",
            "n",
            "-e",
            "HOME=/github/home",
            "-v",
            "/a b:/c:ro",
            "--entrypoint",
            "tail",
            "i",
            "-f",
            "/dev/null",
        ]
    );
    assert_eq!(split(" \t\"a\"\t b \t"), ["a", "b"]);
}

#[test]
fn empty_quotes_give_an_empty_argument() {
    assert_eq!(split("a \"\" b"), ["a", "", "b"]);
    assert_eq!(split("\"\""), [""]);
}

#[test]
fn two_quotes_inside_a_quoted_part_give_one_quote() {
    assert_eq!(split("\"a\"\"b c\""), ["a\"b c"]);
    // Outside a quoted part the first quote opens one and the second closes it.
    assert_eq!(split("a\"\"b c"), ["ab", "c"]);
}

#[test]
fn backslashes_before_a_quote_halve_and_an_odd_one_keeps_the_quote() {
    assert_eq!(split("\\\"a"), ["\"a"]);
    assert_eq!(split("\\\\\"a b\""), ["\\a b"]);
    assert_eq!(split("\\\\\\\"a"), ["\\\"a"]);
    assert_eq!(split("\"x\\\" y\""), ["x\" y"]);
}

#[test]
fn backslashes_without_a_quote_after_them_stay() {
    assert_eq!(split("a\\\\b \"c\\d\" e\\"), ["a\\\\b", "c\\d", "e\\"]);
}

#[test]
fn a_quote_left_open_runs_to_the_end() {
    assert_eq!(split("a \"b c\td"), ["a", "b c\td"]);
    assert_eq!(split("\"b c "), ["b c "]);
}
