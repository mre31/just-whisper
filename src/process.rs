use std::{os::unix::process::CommandExt, process::Command};

/// A microphone recorder or downloader must not outlive the application.
pub fn stop_with_parent(command: &mut Command) {
    let parent = unsafe { libc::getpid() };
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                libc::raise(libc::SIGTERM);
            }
            Ok(())
        });
    }
}

/// Bound both pipe I/O and completion. wl-copy leaves a clipboard owner
/// running, so its stdout/stderr must never be captured by the parent.
pub fn bounded(
    program: &str,
    args: &[&str],
    input: Option<&[u8]>,
    limit: std::time::Duration,
) -> anyhow::Result<std::process::Output> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let started = std::time::Instant::now();
    trace!(
        "helper.start program={program} op={}",
        args.first().unwrap_or(&"")
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        tokio::time::timeout(limit, async {
            let mut cmd = tokio::process::Command::new(program);
            cmd.args(args).kill_on_drop(true);
            if let Some(bytes) = input {
                let mut child = cmd
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::inherit())
                    .spawn()?;
                child.stdin.take().unwrap().write_all(bytes).await?;
                child.wait_with_output().await
            } else {
                cmd.stdin(Stdio::null()).output().await
            }
        })
        .await
    });
    trace!(
        "helper.end program={program} elapsed_ms={} timeout={} ok={}",
        started.elapsed().as_millis(),
        result.is_err(),
        matches!(&result, Ok(Ok(out)) if out.status.success())
    );
    Ok(result.map_err(|_| anyhow::anyhow!("{program} zaman aşımına uğradı"))??)
}

#[cfg(test)]
mod tests {
    #[test]
    fn stuck_helper_cannot_block_on_input_or_exit() {
        use std::time::{Duration, Instant};
        for input in [None, Some(&vec![0; 1024 * 1024][..])] {
            let start = Instant::now();
            let error =
                super::bounded("sleep", &["10"], input, Duration::from_millis(60)).unwrap_err();
            assert!(error.to_string().contains("zaman aşımı"));
            assert!(start.elapsed() < Duration::from_secs(2));
        }
    }
}
