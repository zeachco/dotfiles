// The version stamp: the crate version plus the git describe of the tree the
// binary was built from, and the build time. The daemon reports all three in
// every `status` reply; the TUI compares them with its own to spot a daemon
// running an older build (and offers ^u to restart it). The stamp is baked at
// compile time: a binary that has not been recompiled keeps the stamp of the
// sources it was built from, which is exactly what the TUI needs to tell.

use std::process::Command;

fn main() {
    // Any source change re-runs this, so the stamp moves with every rebuild.
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let describe = Command::new("git")
        .args(["describe", "--always", "--dirty", "--abbrev=7"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".into());
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=LOS_GIT={describe}");
    println!("cargo:rustc-env=LOS_BUILD_SECS={secs}");
}
