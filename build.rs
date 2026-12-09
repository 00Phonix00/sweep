use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=SWEEP_GIT_COMMIT");
    println!("cargo:rerun-if-env-changed=SWEEP_RUSTC_VERSION");

    // Track git HEAD (and its symbolic ref if any) across both regular clones and worktrees.
    if let Ok(output) = Command::new("git")
        .args(["rev-parse", "--git-path", "HEAD"])
        .output()
        && output.status.success()
    {
        let head_path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !head_path.is_empty() && Path::new(&head_path).exists() {
            println!("cargo:rerun-if-changed={head_path}");
            if let Ok(head_contents) = std::fs::read_to_string(&head_path)
                && let Some(ref_name) = head_contents.trim().strip_prefix("ref: ")
                && let Ok(ref_out) = Command::new("git")
                    .args(["rev-parse", "--git-path", ref_name])
                    .output()
                && ref_out.status.success()
            {
                let ref_path = String::from_utf8_lossy(&ref_out.stdout).trim().to_string();
                if !ref_path.is_empty() && Path::new(&ref_path).exists() {
                    println!("cargo:rerun-if-changed={ref_path}");
                }
            }
        }
    }

    if let Ok(val) = std::env::var("SWEEP_GIT_COMMIT") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            println!("cargo:rustc-env=SWEEP_GIT_COMMIT={trimmed}");
        }
    } else if let Ok(output) = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        && output.status.success()
    {
        let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !commit.is_empty() {
            println!("cargo:rustc-env=SWEEP_GIT_COMMIT={commit}");
        }
    }

    if let Ok(val) = std::env::var("SWEEP_RUSTC_VERSION") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            println!("cargo:rustc-env=SWEEP_RUSTC_VERSION={trimmed}");
        }
    } else {
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        if let Ok(output) = Command::new(rustc).arg("--version").output()
            && output.status.success()
        {
            let ver = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !ver.is_empty() {
                println!("cargo:rustc-env=SWEEP_RUSTC_VERSION={ver}");
            }
        }
    }
}
