use std::{path::Path, process::Command};

#[allow(dead_code)] // Called by the later persisted-status reconstruction slice in M6.
pub(super) fn is_mounted(path: &Path) -> bool {
    let rendered = path.to_string_lossy();
    match std::fs::read_to_string("/proc/mounts") {
        Ok(contents) => match_proc_mounts(&contents, &rendered),
        Err(_) => Command::new("mount")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .is_some_and(|output| {
                match_mount_output(&String::from_utf8_lossy(&output.stdout), &rendered)
            }),
    }
}

#[allow(dead_code)]
fn match_proc_mounts(output: &str, path: &str) -> bool {
    output
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(path))
}

#[allow(dead_code)]
fn match_mount_output(output: &str, path: &str) -> bool {
    let delimiter = format!(" on {path} type ");
    output.lines().any(|line| line.contains(&delimiter))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_mount_parser_matches_only_exact_mountpoint_field() {
        let data = "dev /mnt/repo fuse rw 0 0\ndev /mnt/repo2 fuse rw 0 0\nshort\n";
        assert!(match_proc_mounts(data, "/mnt/repo"));
        assert!(!match_proc_mounts(data, "/mnt/rep"));
        assert!(!match_proc_mounts(
            "dev /mnt/repo2 fuse rw 0 0",
            "/mnt/repo"
        ));
    }

    #[test]
    fn mount_fallback_requires_exact_mount_delimiter() {
        let data = "dev on /mnt/repo type fuse (rw)\ndev on /mnt/repository type fuse (rw)";
        assert!(match_mount_output(data, "/mnt/repo"));
        assert!(!match_mount_output(data, "/mnt/rep"));
        assert!(!match_mount_output("dev /mnt/repo fuse rw", "/mnt/repo"));
    }
}
