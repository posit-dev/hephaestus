fn main() {
    // The About panel's build number: the commit the binary was built
    // from. Absent in a source tarball — a build without git simply has
    // no build hash.
    if let Ok(output) = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
    {
        if output.status.success() {
            let hash = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !hash.is_empty() {
                println!("cargo:rustc-env=HEPHAESTUS_GIT_HASH={hash}");
            }
        }
    }
    tauri_build::build();
}
