use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `security`'s exit code for an item that does not exist.
const NOT_FOUND: i32 = 44;

struct Answer {
    code: Option<i32>,
    out: String,
}

/// Runs macOS's `security`. What `input` holds is never visible in the process list.
fn security(args: &[&str], input: Option<&str>, timeout: Duration) -> Result<Answer, String> {
    let mut child = Command::new("/usr/bin/security")
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
        let _ = pipe.write_all(input.as_bytes());
    }
    let started = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => {
                let out = child.wait_with_output().map_err(|e| e.to_string())?;
                return Ok(Answer {
                    code: status.code(),
                    out: String::from_utf8_lossy(&out.stdout).into_owned(),
                });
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

/// Reads one macOS keychain generic password by service name. The caller validates
/// `service`; the secret only ever travels over the child's stdout pipe.
pub fn find_generic_password(service: &str, timeout: Duration) -> Result<Option<String>, String> {
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let answer = security(
        &["find-generic-password", "-s", service, "-w"],
        None,
        timeout,
    )?;
    Ok((answer.code == Some(0)).then_some(answer.out))
}

/// One secret of tandem's own in the macOS keychain.
#[derive(Debug, Clone)]
pub struct KeychainItem {
    service: &'static str,
    /// The keychain file to use instead of the user's default one.
    keychain: Option<PathBuf>,
}

const ACCOUNT: &str = "tandem";
const TIMEOUT: Duration = Duration::from_secs(20);

impl KeychainItem {
    pub fn new(service: &'static str) -> Self {
        Self {
            service,
            keychain: None,
        }
    }

    pub fn in_keychain(mut self, keychain: PathBuf) -> Self {
        self.keychain = Some(keychain);
        self
    }

    fn run(&self, command: &str) -> Result<Answer, String> {
        let keychain = self.keychain.as_ref().map(|path| path.to_string_lossy());
        let mut args = vec![command, "-a", ACCOUNT, "-s", self.service];
        if command == "find-generic-password" {
            args.push("-w");
        }
        args.extend(keychain.as_deref());
        security(&args, None, TIMEOUT)
    }

    pub fn read(&self) -> Result<Option<String>, String> {
        let answer = self.run("find-generic-password")?;
        match answer.code {
            Some(0) => Ok(Some(answer.out.trim_end_matches('\n').to_string())),
            Some(NOT_FOUND) => Ok(None),
            _ => Err("the keychain did not give access to it".to_string()),
        }
    }

    /// Saves `secret`, which must hold nothing `security` could read as more than one word.
    pub fn save(&self, secret: &str) -> Result<(), String> {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        if secret.is_empty() || !secret.chars().all(plain) {
            return Err("it holds characters that cannot be saved".to_string());
        }
        let keychain = match &self.keychain {
            Some(path) => {
                let text = path.display().to_string();
                if text.contains(['\n', '\r']) {
                    return Err("the keychain path contains invalid characters".to_string());
                }
                let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
                format!(" \"{escaped}\"")
            }
            None => String::new(),
        };
        let line = format!(
            "add-generic-password -U -a {ACCOUNT} -s {} -w {secret}{keychain}\n",
            self.service
        );
        security(&["-i"], Some(&line), TIMEOUT)?;
        // `security -i` does not report a command that failed.
        if self.read()?.as_deref() == Some(secret) {
            Ok(())
        } else {
            Err("the keychain did not save it".to_string())
        }
    }

    pub fn remove(&self) -> Result<(), String> {
        match self.run("delete-generic-password")?.code {
            Some(0 | NOT_FOUND) => Ok(()),
            _ => Err("the keychain did not remove it".to_string()),
        }
    }
}
