// Windows does not launch a Python script by its shebang. Use the same test
// engine as Unix, under the executable name required by the built-in manifest.
use std::{env, process::Command};

fn main() -> std::io::Result<()> {
    let script = env::current_exe()?.with_file_name("fake-engine");
    let status = Command::new("python").arg(script).args(env::args_os().skip(1)).status()?;
    std::process::exit(status.code().unwrap_or(1));
}
