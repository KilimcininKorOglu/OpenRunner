//! Links the static ICU4C archives that `tools/icu/build.sh` builds.
//!
//! The archives of a target are in `$OPENRUNNER_ICU_DIR/<target>/lib`
//! (default `~/.cache/openrunner-icu/<target>/lib`). The build stops when they
//! are missing or were built by another version of the script or the data
//! filter. It never fetches or compiles ICU itself.

use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let tools = manifest.join("../../tools/icu");
    let target = env::var("TARGET")?;
    let dir = icu_dir()?.join(&target);
    let recipe = Recipe::of(&target);

    println!("cargo:rerun-if-env-changed=OPENRUNNER_ICU_DIR");
    for file in recipe.files {
        println!("cargo:rerun-if-changed={}", tools.join(file).display());
    }
    println!("cargo:rerun-if-changed={}", dir.join("build.sh").display());
    recipe.check(&tools, &dir, &target)?;

    println!(
        "cargo:rustc-link-search=native={}",
        dir.join("lib").display()
    );
    for library in ["icui18n", "icuuc", "icudata"] {
        println!("cargo:rustc-link-lib=static={library}");
    }
    println!("cargo:rustc-link-lib={}", system_library()?);
    Ok(())
}

fn icu_dir() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(dir) = env::var_os("OPENRUNNER_ICU_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let home = env::home_dir().ok_or("no home directory; set OPENRUNNER_ICU_DIR")?;
    Ok(home.join(".cache/openrunner-icu"))
}

/// How the archives of a target are built.
struct Recipe {
    /// What the archives come from, the script to run first. The build leaves
    /// a copy of each beside the archives.
    files: &'static [&'static str],
    /// The data archive, which the build writes last.
    data: &'static str,
}

impl Recipe {
    fn of(target: &str) -> Self {
        if target.ends_with("-windows-msvc") {
            Self {
                files: &["build-msvc.sh", "build.sh", "filter.json"],
                data: "lib/icudata.lib",
            }
        } else {
            Self {
                files: &["build.sh", "filter.json"],
                data: "lib/libicudata.a",
            }
        }
    }

    /// Refuses archives that are missing or that another script or filter
    /// built.
    fn check(&self, tools: &Path, dir: &Path, target: &str) -> Result<(), Box<dyn Error>> {
        let advice = format!("run tools/icu/{} {target}", self.files[0]);
        if !dir.join(self.data).is_file() {
            return Err(format!("no ICU archives in {}; {advice}", dir.display()).into());
        }
        for file in self.files {
            let built = fs::read(dir.join(file)).unwrap_or_default();
            if built != fs::read(tools.join(file))? {
                return Err(format!(
                    "the ICU archives in {} were built by another {file}; {advice}",
                    dir.display()
                )
                .into());
            }
        }
        Ok(())
    }
}

/// The library of the system the archives need. It is the C++ runtime:
/// libstdc++ where the system compiler is GCC (Linux with glibc), libc++ for
/// Apple clang and for zig (musl). The libraries of Visual C++ name their
/// runtime themselves, and the time zone code reads the registry.
fn system_library() -> Result<&'static str, Box<dyn Error>> {
    let os = env::var("CARGO_CFG_TARGET_OS")?;
    let target_env = env::var("CARGO_CFG_TARGET_ENV")?;
    match (os.as_str(), target_env.as_str()) {
        ("linux", "gnu") => Ok("stdc++"),
        ("linux", "musl") | ("macos", _) => Ok("c++"),
        ("windows", "msvc") => Ok("advapi32"),
        _ => Err(format!("no ICU build is defined for {os} {target_env}").into()),
    }
}
