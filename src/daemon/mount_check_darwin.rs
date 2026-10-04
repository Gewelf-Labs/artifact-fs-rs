use std::path::Path;

#[allow(dead_code)] // Called by the later persisted-status reconstruction slice in M6.
pub(super) fn is_mounted(path: &Path) -> bool {
    let Ok(output) = std::process::Command::new("mount").output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    match_mount_output(
        &String::from_utf8_lossy(&output.stdout),
        &path.to_string_lossy(),
    )
}

#[allow(dead_code)]
fn match_mount_output(output: &str, path: &str) -> bool {
    let ordinary = format!(" on {path} (");
    let private_alias = format!(" on /private{path} (");
    output
        .lines()
        .any(|line| line.contains(&ordinary) || line.contains(&private_alias))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_exact_mount_and_private_alias_without_prefix_matches() {
        assert!(match_mount_output("dev on /tmp/repo (rw)", "/tmp/repo"));
        assert!(match_mount_output(
            "dev on /private/tmp/repo (rw)",
            "/tmp/repo"
        ));
        assert!(!match_mount_output(
            "dev on /tmp/repository (rw)",
            "/tmp/repo"
        ));
        assert!(!match_mount_output("dev /tmp/repo (rw)", "/tmp/repo"));
    }
}
