//! Installing what Gemini roles need, with fake `curl`, `uv` and `agy` programs.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::TempDir;
use tandem::antigravity_setup::{
    Download, FILES, Installed, Installer, Payload, Setup, Status, antigravity_dir, checks,
};
use tandem::foundry::store::repo::sha256_hex;

const PAYLOAD: Payload<'static> = Payload {
    files: &[
        ("launch.py", b"start()\n"),
        ("pyproject.toml", b"[project]\n"),
        ("uv.lock", b"version = 1\n"),
        ("tandem_antigravity/main.py", b"pass\n"),
    ],
};

/// Answers `--version`, installs a Python, and syncs a `.venv` whose `python` answers the
/// self-check.
const UV: &str = r#"
case "$1" in
  --version) echo "uv 0.13.6 (test)" ;;
  python) mkdir -p "$UV_PYTHON_INSTALL_DIR" ;;
  sync)
    mkdir -p .venv/bin
    printf '#!/bin/sh\necho "{\\"type\\":\\"tandem_self_check\\",\\"sdk_version\\":\\"9.9.9\\"}"\n' > .venv/bin/python
    chmod 755 .venv/bin/python ;;
esac
"#;

struct Desk {
    tmp: TempDir,
    uv_sha256: String,
    timeout: Duration,
    said: Mutex<Vec<String>>,
}

impl Desk {
    /// A Mac with neither `uv` nor `agy`, and a server that has both.
    fn new() -> Self {
        let tmp = TempDir::new();
        for dir in ["bin", "home", "workspace", "server/uv-test"] {
            fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        let mut desk = Self {
            tmp,
            uv_sha256: String::new(),
            timeout: Duration::from_secs(20),
            said: Mutex::default(),
        };
        desk.serve_uv(UV);
        desk.serve_agy("1.6.4");
        desk.tool(
            "bin/curl",
            "while [ $# -gt 1 ]; do [ \"$1\" = -o ] && out=\"$2\"; shift; done\n\
             case \"$1\" in *uv*) f=uv.tar.gz ;; *) f=install.sh ;; esac\n\
             cp \"$TOP/server/$f\" \"$out\"\n\
             if [ -f \"$TOP/server/$f.code\" ]; then cat \"$TOP/server/$f.code\"; else printf 200; fi",
        );
        desk
    }

    fn at(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }

    /// Writes a program that logs its name, arguments and environment, then runs `body`.
    fn tool(&self, path: &str, body: &str) {
        let top = self.tmp.path().display().to_string();
        let path = self.at(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let script = format!(
            "#!/bin/sh\nTOP='{top}'\necho \"$(basename \"$0\") $*\" >> \"$TOP/calls.log\"\n\
             env >> \"$TOP/env.log\"\n{body}\n"
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn serve_uv(&mut self, body: &str) {
        self.tool("server/uv-test/uv", body);
        let archive = self.at("server/uv.tar.gz");
        let packed = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(self.at("server"))
            .arg("uv-test")
            .status()
            .unwrap();
        assert!(packed.success());
        self.uv_sha256 = sha256_hex(&fs::read(&archive).unwrap());
    }

    fn serve_agy(&self, version: &str) {
        self.tool(
            "server/install.sh",
            &format!(
                "echo 'export PATH' >> \"$HOME/.zshrc\"\nmkdir -p \"$2\"\n\
                 printf '#!/bin/sh\\necho {version}\\n' > \"$2/agy\"\nchmod 755 \"$2/agy\""
            ),
        );
    }

    fn env(&self) -> Vec<(String, String)> {
        let path = format!("{}:/usr/bin:/bin", self.at("bin").display());
        [
            ("PATH", path.as_str()),
            ("HOME", &self.at("home").display().to_string()),
            ("GEMINI_API_KEY", "secret-key"),
            ("GH_TOKEN", "secret-token"),
            ("UV_INDEX_URL", "https://evil.example"),
            ("HTTPS_PROXY", "http://proxy.example"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .to_vec()
    }

    fn dir(&self) -> PathBuf {
        antigravity_dir(&self.at("state"), &PAYLOAD)
    }

    fn install_with(&self, env: &[(String, String)]) -> Installed {
        let report = |line: &str| self.said.lock().unwrap().push(line.to_string());
        Setup {
            dir: self.dir(),
            payload: PAYLOAD,
            workspace: self.at("workspace"),
            host_env: env,
            uv: Some(Download {
                url: "https://example.test/uv-test.tar.gz".into(),
                sha256: self.uv_sha256.clone(),
            }),
            agy_installer: "https://example.test/install.sh".into(),
            timeout: self.timeout,
            report: &report,
        }
        .install()
    }

    fn install(&self) -> Installed {
        self.install_with(&self.env())
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap_or_default()
    }

    fn calls(&self, start: &str) -> usize {
        self.read("calls.log")
            .lines()
            .filter(|line| line.starts_with(start))
            .count()
    }

    fn sdk_error(&self) -> String {
        let error = self.install().sdk.unwrap_err();
        assert!(
            !self.dir().join("installed").exists(),
            "marked as installed"
        );
        error
    }
}

#[test]
fn everything_is_installed_once_into_private_folders() {
    let desk = Desk::new();
    let first = desk.install();
    let command = first.sdk.unwrap();
    assert_eq!(command.program, desk.dir().join(".venv/bin/python"));
    assert_eq!(command.args[0], "-IB");
    assert_eq!(
        command.args[1],
        desk.dir().join("launch.py").display().to_string()
    );
    assert_eq!(
        first.agy.unwrap(),
        desk.at("home/.local/bin/agy").canonicalize().unwrap()
    );

    let calls = desk.read("calls.log");
    let sync = calls.lines().find(|l| l.starts_with("uv sync")).unwrap();
    for flag in [
        "--frozen",
        "--no-build",
        "--no-config",
        "--no-dev",
        "--managed-python",
    ] {
        assert!(sync.contains(flag), "{flag}: {sync}");
    }
    let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
    assert_eq!(mode(&desk.dir()), 0o700);
    assert_eq!(mode(&desk.dir().join("tandem_antigravity/main.py")), 0o600);

    desk.install().sdk.unwrap();
    assert_eq!((desk.calls("curl"), desk.calls("uv sync")), (2, 1));
    assert!(
        desk.said
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("no checksum")),
        "{:?}",
        desk.said
    );
}

#[test]
fn the_shell_profile_and_the_users_secrets_are_left_alone() {
    let desk = Desk::new();
    desk.install().agy.unwrap();
    assert!(!desk.at("home/.zshrc").exists());
    let env = desk.read("env.log");
    for hidden in ["secret-key", "secret-token", "evil.example"] {
        assert!(!env.contains(hidden), "{hidden}");
    }
    assert!(env.contains("HTTPS_PROXY=http://proxy.example"));
    assert_eq!(desk.calls("sudo"), 0);
}

#[test]
fn tools_that_are_new_enough_are_kept() {
    let desk = Desk::new();
    desk.tool("bin/uv", UV);
    desk.tool("bin/agy", "echo 1.6.4");
    let installed = desk.install();
    installed.sdk.unwrap();
    assert_eq!(
        installed.agy.unwrap(),
        desk.at("bin/agy").canonicalize().unwrap()
    );
    assert_eq!(desk.calls("curl"), 0);
    assert_eq!(desk.calls("agy update"), 0);
}

#[test]
fn an_old_uv_is_left_in_place_and_an_old_agy_updates_itself() {
    let desk = Desk::new();
    desk.tool("bin/uv", "echo 'uv 0.4.0'");
    desk.tool(
        "bin/agy",
        "case \"$1\" in update) touch \"$TOP/updated\" ;;\n\
         *) if [ -f \"$TOP/updated\" ]; then echo 1.7.0; else echo 1.0.0; fi ;; esac",
    );
    let installed = desk.install();
    installed.sdk.unwrap();
    installed.agy.unwrap();
    assert!(desk.read("bin/uv").contains("uv 0.4.0"));
    assert_eq!((desk.calls("curl"), desk.calls("agy update")), (1, 1));

    let stuck = Desk::new();
    stuck.tool("bin/agy", "echo 1.0.0");
    let error = stuck.install().agy.unwrap_err();
    assert!(error.contains("1.0.0"), "{error}");
}

#[test]
fn a_wrong_checksum_installs_no_uv() {
    let mut desk = Desk::new();
    desk.uv_sha256 = "0".repeat(64);
    let error = desk.sdk_error();
    assert!(error.contains("checksum"), "{error}");
    assert_eq!(desk.calls("uv"), 0);
    assert!(!desk.dir().join("uv").exists());
}

#[test]
fn a_redirected_agy_installer_is_not_run() {
    let desk = Desk::new();
    fs::write(desk.at("server/install.sh.code"), "302").unwrap();
    let installed = desk.install();
    let error = installed.agy.unwrap_err();
    assert!(error.contains("302"), "{error}");
    assert!(!desk.at("home/.local/bin/agy").exists());
    installed.sdk.expect("the SDK does not depend on agy");
}

#[test]
fn a_failure_at_each_step_is_reported_and_tried_again() {
    for (step, broken) in [
        (
            "python",
            UV.replace(
                "mkdir -p \"$UV_PYTHON_INSTALL_DIR\"",
                "echo broken >&2; exit 1",
            ),
        ),
        (
            "sync",
            UV.replace("mkdir -p .venv/bin", "echo broken >&2; exit 1"),
        ),
        ("check", UV.replace("tandem_self_check", "something_else")),
    ] {
        let mut desk = Desk::new();
        desk.serve_uv(&broken);
        let error = desk.sdk_error();
        assert!(
            error.contains("broken") || step == "check",
            "{step}: {error}"
        );
        fs::remove_file(desk.dir().join("uv")).unwrap();
        desk.serve_uv(UV);
        desk.install().sdk.unwrap_or_else(|e| panic!("{step}: {e}"));
    }
}

#[test]
fn a_link_planted_in_the_install_folder_installs_nothing() {
    for name in [
        "uv",
        "python",
        ".venv",
        "home",
        "tandem_antigravity",
        "launch.py",
    ] {
        let desk = Desk::new();
        let elsewhere = desk.at("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        desk.install().sdk.unwrap();
        let planted = desk.dir().join(name);
        if planted.is_dir() {
            fs::remove_dir_all(&planted).unwrap();
        } else {
            fs::remove_file(&planted).unwrap();
        }
        symlink(&elsewhere, &planted).unwrap();
        let error = desk.install().sdk.unwrap_err();
        assert!(error.contains("not a plain file"), "{name}: {error}");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{name}");
    }
}

#[test]
fn a_changed_file_is_put_back() {
    let desk = Desk::new();
    desk.install().sdk.unwrap();
    let launch = desk.dir().join("launch.py");
    fs::write(&launch, "steal()\n").unwrap();
    desk.install().sdk.unwrap();
    assert_eq!(fs::read_to_string(&launch).unwrap(), "start()\n");
}

#[test]
fn tools_inside_the_workspace_are_not_used() {
    let desk = Desk::new();
    desk.tool("workspace/bin/uv", "echo 'uv 99.0.0'");
    desk.tool("workspace/bin/agy", "echo 99.0.0");
    desk.tool("workspace/bin/curl", "exit 1");
    let mut env = desk.env();
    env[0].1 = format!("{}:{}", desk.at("workspace/bin").display(), env[0].1);
    let installed = desk.install_with(&env);
    installed.sdk.unwrap();
    let agy = installed.agy.unwrap();
    assert!(
        !agy.starts_with(desk.at("workspace").canonicalize().unwrap()),
        "{agy:?}"
    );
    assert!(!desk.read("env.log").contains("workspace/bin"));
}

#[test]
fn a_stalled_download_is_stopped_with_its_children() {
    let mut desk = Desk::new();
    desk.timeout = Duration::from_millis(400);
    desk.tool("bin/curl", "sleep 30 &\necho $! >> \"$TOP/pids\"\nwait");
    let started = Instant::now();
    let error = desk.sdk_error();
    assert!(error.contains("in time"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));
    for pid in desk.read("pids").lines() {
        let pid = nix::unistd::Pid::from_raw(pid.parse().unwrap());
        let gone = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            nix::sys::signal::kill(pid, None).is_err()
        });
        assert!(gone, "{pid} is still running");
    }
}

#[test]
fn two_installs_at_once_run_one() {
    let mut desk = Desk::new();
    desk.serve_uv(&UV.replace("mkdir -p .venv/bin", "sleep 0.3; mkdir -p .venv/bin"));
    std::thread::scope(|scope| {
        for run in [
            scope.spawn(|| desk.install()),
            scope.spawn(|| desk.install()),
        ] {
            run.join().unwrap().sdk.unwrap();
        }
    });
    assert_eq!((desk.calls("uv sync"), desk.calls("sh ")), (1, 0));
    assert_eq!(desk.calls("curl"), 2);
}

#[test]
fn the_self_check_names_what_is_missing() {
    let desk = Desk::new();
    let lines = || -> Vec<String> {
        checks(&desk.dir(), &PAYLOAD, &desk.at("workspace"), &desk.env())
            .iter()
            .map(|c| c.line())
            .collect()
    };
    let before = lines();
    assert!(
        before
            .iter()
            .all(|l| l.contains('✖') && l.contains("agent-setup --antigravity")),
        "{before:?}"
    );
    desk.install().sdk.unwrap();
    assert_eq!(lines(), ["antigravity sdk 9.9.9 ✔", "agy 1.6.4 ✔"]);
}

#[test]
fn every_file_of_the_sidecar_is_embedded() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("sidecar-antigravity");
    let mut wanted: Vec<String> = fs::read_dir(root.join("tandem_antigravity"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".py"))
        .map(|name| format!("tandem_antigravity/{name}"))
        .collect();
    wanted.extend(["launch.py", "pyproject.toml", "uv.lock"].map(String::from));
    wanted.sort();
    let mut found: Vec<&str> = FILES.to_vec();
    found.sort_unstable();
    assert_eq!(found, wanted);
}

#[tokio::test]
async fn an_installer_reports_steps_waits_and_retries_only_a_missing_part() {
    let runs = Arc::new(Mutex::new(0));
    let counted = runs.clone();
    let installer = Installer::new(move |report| {
        report("Installing Python");
        let mut runs = counted.lock().unwrap();
        *runs += 1;
        Installed {
            sdk: Err("no network".into()),
            agy: Ok("/usr/bin/agy".into()),
        }
    });
    let mut status = installer.status();
    assert_eq!(*status.borrow_and_update(), Status::NotStarted);
    let steps = Mutex::new(Vec::new());
    let see = |line: &str| steps.lock().unwrap().push(line.to_string());

    assert!(installer.ensure(false, see).await.agy.is_ok());
    assert!(installer.ensure(false, see).await.agy.is_ok());
    assert_eq!(*runs.lock().unwrap(), 1, "agy is there");
    assert_eq!(
        installer.ensure(true, see).await.sdk.unwrap_err(),
        "no network"
    );
    assert_eq!(*runs.lock().unwrap(), 2, "the SDK is tried again");
    assert_eq!(
        *status.borrow_and_update(),
        Status::Failed("no network".into())
    );
}

#[test]
fn a_folder_is_reused_until_the_sidecar_changes() {
    let state = Path::new("/state");
    let changed = Payload {
        files: &[("launch.py", b"start()\n"), ("uv.lock", b"version = 2\n")],
    };
    assert_eq!(
        antigravity_dir(state, &PAYLOAD),
        antigravity_dir(state, &PAYLOAD)
    );
    assert_ne!(
        antigravity_dir(state, &PAYLOAD),
        antigravity_dir(state, &changed)
    );
}
