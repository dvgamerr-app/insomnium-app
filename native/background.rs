use std::{ffi::OsStr, os::windows::process::CommandExt, process::Command};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    // Redirected pipes alone still let Windows allocate a terminal for a GUI parent's child.
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW.0);
    command
}
