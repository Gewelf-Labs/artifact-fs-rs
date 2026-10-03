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
    // SAFETY: the command was configured with this child's PID as its process group.
    if unsafe { libc::kill(-id, libc::SIGKILL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
