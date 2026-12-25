use std::fs;
use std::rc::Rc;

use tempfile::TempDir;

use super::*;
use crate::setup::JobSettings;

/// A directory of programs with Git in it, and the directory of the programs
/// that Git brings.
fn with_git() -> (TempDir, String) {
    let root = TempDir::new().unwrap();
    let directory = root.path().join("Git").join("usr").join("bin");
    fs::create_dir_all(&directory).unwrap();
    let directory = directory.to_str().unwrap().to_owned();
    (root, directory)
}

fn env(root: &TempDir, path: &str) -> Vec<(String, String)> {
    let programs = root.path().to_str().unwrap().to_owned();
    vec![
        ("PROGRAMFILES".to_owned(), programs),
        ("PATH".to_owned(), path.to_owned()),
    ]
}

#[test]
fn the_programs_of_git_come_after_those_of_the_system() {
    let (root, directory) = with_git();
    for (held, expected) in [
        (
            r"C:\Windows\system32",
            format!(r"C:\Windows\system32;{directory}"),
        ),
        (r"C:\Windows;", format!(r"C:\Windows;{directory}")),
        ("", directory.clone()),
    ] {
        let path = search_path(&env(&root, held), EnvNames::IgnoreCase);
        assert_eq!(path, Some(expected));
    }
}

#[test]
fn a_search_path_that_has_the_directory_stays() {
    let (root, directory) = with_git();
    for held in [
        directory.clone(),
        format!(r"{}\;C:\Windows", directory.to_uppercase()),
    ] {
        let path = search_path(&env(&root, &held), EnvNames::IgnoreCase);
        assert_eq!(path, None, "{held}");
    }
}

#[test]
fn a_machine_without_git_keeps_its_search_path() {
    let root = TempDir::new().unwrap();
    assert_eq!(search_path(&env(&root, "x"), EnvNames::IgnoreCase), None);
    assert_eq!(search_path(&[], EnvNames::IgnoreCase), None);
    let relative = [("ProgramFiles".to_owned(), ".".to_owned())];
    assert_eq!(search_path(&relative, EnvNames::IgnoreCase), None);
}

#[test]
fn every_job_on_windows_finds_the_programs_of_git() {
    let (root, directory) = with_git();
    let mut settings = crate::setup::tests::settings(root.path());
    settings.env = env(&root, "first");
    let own = JobSettings::for_registration(Rc::new(settings), "repo");
    let expected = if cfg!(windows) {
        format!("first;{directory}")
    } else {
        "first".to_owned()
    };
    assert_eq!(own.variable("PATH"), Some(expected));
}
