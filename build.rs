// Embeds the git revision so `--version` tells which build is installed.
use std::process::Command;

fn main() {
    // A packaging script can pin the revision: makepkg rewrites pkgver= in the PKGBUILD
    // before building, which would otherwise always make the tree look "-dirty".
    let pinned = std::env::var("ENVY_GIT").ok().filter(|s| !s.is_empty());
    let git = pinned.unwrap_or_else(|| Command::new("git")
        .args(["describe", "--always", "--dirty", "--abbrev=7"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into()));
    println!("cargo:rustc-env=ENVY_GIT={git}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ENVY_GIT");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/logs/HEAD");
    println!("cargo:rerun-if-changed=.git/index");
    println!("cargo:rerun-if-changed=src");
}
