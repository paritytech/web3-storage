// SPDX-License-Identifier: GPL-3.0-only

use std::process::Command;

fn git(arguments: &[&str]) -> Result<String, String> {
    let command = format!("git {}", arguments.join(" "));
    let output = Command::new("git")
        .args(arguments)
        .output()
        .map_err(|error| format!("failed to run '{command}': {error}"))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "'{command}' failed: {}",
            reason.lines().next().unwrap_or_default()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn main() {
    if let Ok(head_reflog) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        println!("cargo:rerun-if-changed={head_reflog}");
    }
    let commit = git(&["rev-parse", "--short=11", "HEAD"]).unwrap_or_else(|error| {
        println!("cargo:warning={error}; the node reports its commit as 'unknown'");
        "unknown".to_owned()
    });
    println!("cargo:rustc-env=PROVIDER_NODE_COMMIT={commit}");
}
