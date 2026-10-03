use std::{
    io,
    process::{Child, Command},
};
pub(super) fn configure(_: &mut Command) {}
pub(super) fn kill_group(child: &mut Child) -> io::Result<()> {
    child.kill()
}
