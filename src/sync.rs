use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

use crate::config::ResolvedConfig;
use crate::remote::quote_remote_path;

/// Formats a remote path for `rsync` with `--protect-args` (`-s`):
/// no shell quoting is needed, and a leading `~/` is stripped because
/// `rsync` resolves relative remote paths from the user's home directory.
fn rsync_remote_path(path: &str) -> String {
    if path == "~" {
        ".".to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        if rest.is_empty() {
            ".".to_string()
        } else {
            rest.to_string()
        }
    } else {
        path.to_string()
    }
}

pub fn check_reachable(cfg: &ResolvedConfig) -> Result<String> {
    let target = cfg.ssh_target();
    let mut cmd = Command::new("ssh");
    cmd.args(["-o", "ConnectTimeout=3", "-o", "BatchMode=yes"]);
    cmd.args(cfg.ssh_identity_args());
    let out = cmd
        .args([&target, "uname -m"])
        .output()
        .context("running ssh connectivity check")?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let reason = stderr.lines().last().unwrap_or("connection failed").trim();
        bail!("remote host '{target}' is unreachable ({reason})");
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn upload_sources(
    cfg: &ResolvedConfig,
    remote_sync_dir: &str,
    local_sync_root: &Path,
) -> Result<()> {
    let target = cfg.ssh_target();
    let q_remote_sync_dir = quote_remote_path(remote_sync_dir);
    let mut ssh_cmd = Command::new("ssh");
    ssh_cmd.args(cfg.ssh_identity_args());
    let status = ssh_cmd
        .args([&target, &format!("mkdir -p {q_remote_sync_dir}")])
        .status()
        .context("running ssh mkdir")?;
    if !status.success() {
        bail!("failed to create remote directory on {target}");
    }

    let src = format!("{}/", local_sync_root.display());
    let dst = format!("{target}:{}/", rsync_remote_path(remote_sync_dir));

    let mut rsync_cmd = Command::new("rsync");
    if let Some(rsh) = cfg.rsync_rsh() {
        rsync_cmd.args(["-e", &rsh]);
    }
    let status = rsync_cmd
        .args([
            "-azs",
            "--delete",
            "--filter=:- .gitignore",
            "--exclude=.git",
            "--exclude=/target",
            &src,
            &dst,
        ])
        .status()
        .context("running rsync upload")?;

    if !status.success() {
        bail!("rsync upload to {target} failed");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferProgress {
    pub transferred_bytes: u64,
    pub percent: u8,
}

pub fn download_file(cfg: &ResolvedConfig, remote_path: &str, local_path: &Path) -> Result<()> {
    if let Some(parent) = local_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating directory {}", parent.display()))?;
    }
    let target = cfg.ssh_target();
    let src = format!("{target}:{}", rsync_remote_path(remote_path));
    let mut rsync_cmd = Command::new("rsync");
    if let Some(rsh) = cfg.rsync_rsh() {
        rsync_cmd.args(["-e", &rsh]);
    }
    let status = rsync_cmd
        .args(["-azs", &src, &local_path.to_string_lossy()])
        .status()
        .with_context(|| format!("downloading {src}"))?;
    if !status.success() {
        bail!("rsync failed downloading {src}");
    }
    Ok(())
}

fn new_progress_rsync_command(cfg: &ResolvedConfig) -> Command {
    let has_stdbuf = Command::new("stdbuf")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());

    let mut rsync_cmd = if has_stdbuf {
        let mut cmd = Command::new("stdbuf");
        cmd.args(["-o0", "rsync"]);
        cmd
    } else {
        Command::new("rsync")
    };

    if let Some(rsh) = cfg.rsync_rsh() {
        rsync_cmd.args(["-e", &rsh]);
    }
    rsync_cmd
}

pub fn download_file_with_progress(
    cfg: &ResolvedConfig,
    remote_path: &str,
    local_path: &Path,
    on_progress: impl FnMut(TransferProgress),
) -> Result<()> {
    if let Some(parent) = local_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating directory {}", parent.display()))?;
    }
    let target = cfg.ssh_target();
    let src = format!("{target}:{}", rsync_remote_path(remote_path));
    let mut rsync_cmd = new_progress_rsync_command(cfg);
    rsync_cmd.args([
        "-azs",
        "--info=progress2",
        &src,
        &local_path.to_string_lossy(),
    ]);
    run_rsync_with_progress(&mut rsync_cmd, &format!("downloading {src}"), on_progress)
}

pub fn download_target_dir_with_progress(
    cfg: &ResolvedConfig,
    remote_workspace_dir: &str,
    local_workspace_dir: &Path,
    on_progress: impl FnMut(TransferProgress),
) -> Result<()> {
    let target = cfg.ssh_target();
    let src = format!(
        "{target}:{}/target/",
        rsync_remote_path(remote_workspace_dir)
    );
    let dst = format!("{}/target/", local_workspace_dir.display());
    std::fs::create_dir_all(local_workspace_dir.join("target"))?;

    let mut rsync_cmd = new_progress_rsync_command(cfg);
    rsync_cmd.args(["-azs", "--delete", "--info=progress2", &src, &dst]);
    run_rsync_with_progress(
        &mut rsync_cmd,
        &format!("downloading target directory from {target}"),
        on_progress,
    )
}

fn run_rsync_with_progress(
    rsync_cmd: &mut Command,
    context_msg: &str,
    on_progress: impl FnMut(TransferProgress),
) -> Result<()> {
    let mut child = rsync_cmd
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| context_msg.to_string())?;

    if let Some(stdout) = child.stdout.take() {
        stream_rsync_progress(stdout, on_progress);
    }

    let status = child.wait().with_context(|| context_msg.to_string())?;
    if !status.success() {
        bail!("rsync failed {context_msg}");
    }
    Ok(())
}

fn stream_rsync_progress<R: Read, F: FnMut(TransferProgress)>(mut reader: R, mut on_progress: F) {
    let mut buf = [0u8; 4096];
    let mut current = Vec::new();
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == b'\r' || b == b'\n' {
                        if !current.is_empty() {
                            if let Ok(line) = std::str::from_utf8(&current) {
                                if let Some(progress) = parse_rsync_progress2_line(line) {
                                    on_progress(progress);
                                }
                            }
                            current.clear();
                        }
                    } else {
                        current.push(b);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if !current.is_empty() {
        if let Ok(line) = std::str::from_utf8(&current) {
            if let Some(progress) = parse_rsync_progress2_line(line) {
                on_progress(progress);
            }
        }
    }
}

fn parse_rsync_progress2_line(line: &str) -> Option<TransferProgress> {
    let mut parts = line.split_whitespace();
    let bytes_token = parts.next()?;
    let pct_token = parts.next()?;
    let pct_str = pct_token.strip_suffix('%')?;

    let bytes_raw = bytes_token.strip_suffix('B').unwrap_or(bytes_token);
    if !bytes_raw
        .chars()
        .all(|c| c.is_ascii_digit() || c == ',' || c == '.')
    {
        return None;
    }
    let digits: String = bytes_raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }

    let transferred_bytes = digits.parse::<u64>().ok()?;
    let percent = pct_str.parse::<u8>().ok()?.min(100);

    Some(TransferProgress {
        transferred_bytes,
        percent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rsync_remote_paths_without_shell_quotes() {
        assert_eq!(rsync_remote_path("~"), ".");
        assert_eq!(
            rsync_remote_path("~/remote-builds/abc"),
            "remote-builds/abc"
        );
        assert_eq!(rsync_remote_path("~/my builds/abc"), "my builds/abc");
        assert_eq!(
            rsync_remote_path("/tmp/my builds/abc"),
            "/tmp/my builds/abc"
        );
    }

    #[test]
    fn parses_rsync_progress2_lines() {
        assert_eq!(
            parse_rsync_progress2_line("     1,234,567  52%   12.34MB/s    0:00:01"),
            Some(TransferProgress {
                transferred_bytes: 1_234_567,
                percent: 52,
            })
        );
        assert_eq!(
            parse_rsync_progress2_line("     1.234.567  52%   12.34MB/s    0:00:01"),
            Some(TransferProgress {
                transferred_bytes: 1_234_567,
                percent: 52,
            })
        );
        assert_eq!(
            parse_rsync_progress2_line(
                "     20.971.520B 100%   1,31GB/s    0:00:00 (xfr#1, to-chk=0/1)"
            ),
            Some(TransferProgress {
                transferred_bytes: 20_971_520,
                percent: 100,
            })
        );
        assert_eq!(
            parse_rsync_progress2_line("32768 100% 45.67MB/s 0:00:00 (xfr#1, to-chk=0/1)"),
            Some(TransferProgress {
                transferred_bytes: 32_768,
                percent: 100,
            })
        );
        assert_eq!(parse_rsync_progress2_line(""), None);
        assert_eq!(
            parse_rsync_progress2_line("sending incremental file list"),
            None
        );
    }

    #[test]
    fn streams_cr_separated_rsync_progress() {
        let data = b"         32,768   10%    1.00MB/s    0:00:02\r      1,048,576  100%   20.00MB/s    0:00:00\n";
        let mut updates = Vec::new();
        stream_rsync_progress(&data[..], |p| updates.push(p));
        assert_eq!(
            updates,
            vec![
                TransferProgress {
                    transferred_bytes: 32_768,
                    percent: 10,
                },
                TransferProgress {
                    transferred_bytes: 1_048_576,
                    percent: 100,
                },
            ]
        );
    }
}
