use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Reads one macOS keychain generic password by service name. The caller validates
/// `service`; the secret only ever travels over the child's stdout pipe.
pub fn find_generic_password(service: &str, timeout: Duration) -> Result<Option<String>, String> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let mut child = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-w"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let started = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => {
                let out = child.wait_with_output().map_err(|e| e.to_string())?;
                return Ok(status
                    .success()
                    .then(|| String::from_utf8_lossy(&out.stdout).into_owned()));
            }
            None if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("security timed out after {}s", timeout.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}
