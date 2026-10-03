use std::{
    io,
    os::unix::process::CommandExt,
    process::{Child, Command},
};
pub(super) fn configure(command: &mut Command) {
    command.process_group(0);
}
pub(super) fn kill_group(child: &mut Child) -> io::Result<()> {
    let id = child.id() as i32;
    // Always target the direct child first. It may have changed its process
    // group after spawn, in which case signalling the original group misses it.
    let child_result = child.kill();
    // SAFETY: the command was configured with this child's PID as its process group.
    let group_result = if unsafe { libc::kill(-id, libc::SIGKILL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    };

    match group_result {
        Ok(()) => Ok(()),
        Err(group_error) if group_error.raw_os_error() == Some(libc::ESRCH) => match child_result {
            Ok(()) => Ok(()),
            Err(child_error) if child_error.kind() == io::ErrorKind::InvalidInput => Ok(()),
            Err(child_error) => Err(child_error),
        },
        Err(group_error) => match child_result {
            Ok(()) => Err(group_error),
            Err(child_error) => Err(io::Error::other(format!(
                "failed to kill Git child ({child_error}) and process group ({group_error})"
            ))),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::kill_group;
    use std::process::Command;

    #[test]
    fn kills_direct_child_outside_target_process_group() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let id = child.id() as i32;
        // SAFETY: getpgid only inspects the process spawned by this test.
        let process_group = unsafe { libc::getpgid(id) };
        assert!(process_group >= 0);
        assert_ne!(
            process_group, id,
            "fixture child unexpectedly leads a group"
        );

        kill_group(&mut child).unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
    }
}
