//! Confinement of `exec` commands.
//!
//! The `exec` tool does not run `sh` directly: it starts this same binary as
//! `openclaw __exec-sandbox <workspace> <command>`, with an empty environment except a fixed
//! allowlist. On Linux that process restricts itself with Landlock before it becomes `sh -c`:
//! read and execute under the system directories, read and write only under the workspace and the
//! temporary directories. Everything else (the state directory with the Gateway token, `.env` and
//! the database, the app access files, home directories) is out of reach, and a Landlock-confined
//! process cannot read `/proc/<pid>/environ` or memory of processes outside its domain.

use anyhow::{Context, Result, bail};
use std::path::Path;

/// Hidden first argument that turns the `openclaw` binary into the sandbox launcher.
pub const SANDBOX_ARG: &str = "__exec-sandbox";

/// Printed on stderr by the launcher when the kernel cannot enforce the rules.
pub const NOT_ENFORCED: &str = "openclaw: sandbox not enforced";

/// System locations a command may read and execute.
const READ_ONLY: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/etc",
    "/opt",
    "/proc",
    "/sys",
    "/run/systemd/resolve",
];

/// Locations a command may also write, besides the workspace.
const READ_WRITE: &[&str] = &["/tmp", "/var/tmp", "/dev"];

/// Environment variables passed through from the agent; everything else (API keys, tokens) is dropped.
pub const PASSED_ENV: &[&str] = &["LANG", "LC_ALL", "LC_CTYPE", "TZ"];

/// PATH for commands.
pub const SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Entry point of `openclaw __exec-sandbox <workspace> <command>`: confine, then exec `sh -c`.
/// Returns only on error.
pub fn launcher_main(args: &[String]) -> Result<()> {
    let [workspace, command] = args else {
        bail!("usage: openclaw {SANDBOX_ARG} <workspace> <command>");
    };
    let workspace = Path::new(workspace);
    if !confine(workspace)? {
        eprintln!("{NOT_ENFORCED} (kernel without Landlock)");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(command)
            .current_dir(workspace)
            .exec();
        Err(error).context("cannot start /bin/sh")
    }
    #[cfg(not(unix))]
    {
        let _ = command;
        bail!("the exec sandbox needs a Unix system")
    }
}

/// Restrict the current process. `Ok(true)`: enforced (on an older Landlock ABI, without the newest
/// rights such as device ioctl); `Ok(false)`: the kernel enforces nothing.
#[cfg(target_os = "linux")]
pub fn confine(workspace: &Path) -> Result<bool> {
    use landlock::{
        ABI, Access, AccessFs, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
        path_beneath_rules,
    };
    let abi = ABI::V5;
    let existing = |paths: &[&str]| -> Vec<std::path::PathBuf> {
        paths
            .iter()
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
            .collect()
    };
    let mut writable = existing(READ_WRITE);
    writable.push(
        workspace
            .canonicalize()
            .with_context(|| format!("workspace {} is missing", workspace.display()))?,
    );
    let status = Ruleset::default()
        .handle_access(AccessFs::from_all(abi))?
        .create()?
        .add_rules(path_beneath_rules(
            existing(READ_ONLY),
            AccessFs::from_read(abi),
        ))?
        .add_rules(path_beneath_rules(writable, AccessFs::from_all(abi)))?
        .restrict_self()
        .context("cannot apply the Landlock ruleset")?;
    Ok(status.ruleset != RulesetStatus::NotEnforced)
}

#[cfg(not(target_os = "linux"))]
pub fn confine(_workspace: &Path) -> Result<bool> {
    Ok(false)
}
