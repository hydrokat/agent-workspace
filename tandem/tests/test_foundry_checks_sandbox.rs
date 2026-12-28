//! Sandboxed host check command construction and live isolation checks.
#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;

use tandem::foundry::checks_sandbox::{
    SandboxKind, SandboxPolicy, SandboxStatus, build_bwrap_args, build_seatbelt_profile,
    default_policy, probe, wrap,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let raw = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&raw).unwrap();
        let canonical = raw.canonicalize().unwrap();
        Self(canonical)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_raw(argv: &[String], cwd: &Path, env: &[(String, String)]) -> Output {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(cwd).env_clear();
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn raw command")
}

fn run_sandboxed(kind: SandboxKind, policy: &SandboxPolicy, argv: &[String]) -> Output {
    let wrapped = wrap(kind, policy, argv).expect("wrap command");
    let mut cmd = Command::new(&wrapped.program);
    cmd.args(&wrapped.args).current_dir(&policy.worktree);
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd.env("LANG", "C.UTF-8");
    for (k, v) in &wrapped.env_overrides {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn sandboxed command")
}

fn make_sandbox_fixture() -> (TempDir, PathBuf, PathBuf, PathBuf, PathBuf, SandboxPolicy) {
    let root = TempDir::new("foundry-sb");
    let fake_home = root.path().join("home");
    let worktree = fake_home.join("repo").join("worktrees").join("task-1");
    let sibling = fake_home.join("repo").join("worktrees").join("task-2");
    let git_dir = fake_home.join("repo").join(".git");
    let hooks_dir = git_dir.join("hooks");
    let private_tmp = root.path().join("private-tmp");

    for dir in [
        &worktree,
        &sibling,
        &hooks_dir,
        &private_tmp,
        &fake_home.join(".config/gh"),
        &fake_home.join(".ssh"),
        &worktree.join(".factory"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }

    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .unwrap();
    fs::write(
        worktree.join(".factory/checks.toml"),
        "confirmed_by = \"user\"\n",
    )
    .unwrap();
    fs::write(fake_home.join("login-token.txt"), "TOP-SECRET-LOGIN").unwrap();
    fs::write(
        fake_home.join(".config/gh/hosts.yml"),
        "github.com:\n  oauth_token: gho_fake_secret_value\n",
    )
    .unwrap();
    fs::write(fake_home.join(".ssh/id_ed25519"), "FAKE-SSH-KEY").unwrap();
    fs::write(hooks_dir.join("pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();

    let policy = SandboxPolicy {
        worktree: worktree.clone(),
        private_tmp: private_tmp.clone(),
        home: Some(fake_home.clone()),
        git_common_dir: Some(git_dir.clone()),
        readonly_paths: Vec::new(),
        writable_caches: Vec::new(),
        denied_read_paths: Vec::new(),
        allow_network: false,
    };

    (root, fake_home, worktree, sibling, git_dir, policy)
}

fn s(vals: &[&str]) -> Vec<String> {
    vals.iter().map(|v| v.to_string()).collect()
}

#[test]
fn seatbelt_profile_escapes_and_rejects_control_chars() {
    let dir = TempDir::new("sb-escape");
    let wt = dir.path().join("wt \"quoted\"");
    let tmp = dir.path().join("tmp");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&tmp).unwrap();

    let policy = SandboxPolicy {
        worktree: wt.clone(),
        private_tmp: tmp.clone(),
        home: Some(dir.path().join("home")),
        git_common_dir: None,
        readonly_paths: Vec::new(),
        writable_caches: Vec::new(),
        denied_read_paths: Vec::new(),
        allow_network: false,
    };
    let profile = build_seatbelt_profile(&policy).unwrap();
    assert!(profile.contains(r#"\"quoted\""#), "{profile}");
    assert!(profile.contains("(deny network*)"), "{profile}");
    assert!(profile.contains("(deny file-write*)"), "{profile}");
    assert!(profile.contains("com.apple.SecurityServer"), "{profile}");

    let mut bad = policy.clone();
    bad.denied_read_paths.push(PathBuf::from("/tmp/bad\npath"));
    assert!(build_seatbelt_profile(&bad).is_err());

    let mut net_on = policy;
    net_on.allow_network = true;
    let net_profile = build_seatbelt_profile(&net_on).unwrap();
    assert!(
        !net_profile.contains("\n(deny network*)\n"),
        "{net_profile}"
    );
    assert!(
        net_profile.contains("(deny network* (remote unix))"),
        "{net_profile}"
    );
}

#[test]
fn bwrap_args_enforce_isolation_and_mask_credentials() {
    let (_root, fake_home, worktree, _sibling, git_dir, mut policy) = make_sandbox_fixture();
    let cargo_home = fake_home.join(".cargo");
    let creds = cargo_home.join("credentials.toml");
    fs::create_dir_all(&cargo_home).unwrap();
    fs::write(&creds, "[registry]\ntoken = \"fake\"\n").unwrap();

    policy.writable_caches.push(cargo_home.clone());
    policy.denied_read_paths.push(creds.clone());

    let args = build_bwrap_args(&policy, &s(&["cargo", "test"])).unwrap();
    assert!(args.contains(&"--unshare-net".to_string()), "{args:?}");
    assert!(args.contains(&"--unshare-pid".to_string()), "{args:?}");
    assert!(args.contains(&"--die-with-parent".to_string()), "{args:?}");
    assert!(args.contains(&"--new-session".to_string()), "{args:?}");
    assert!(
        args.windows(2)
            .any(|w| w[0] == "--tmpfs" && w[1] == fake_home.to_string_lossy())
    );
    assert!(
        args.windows(3)
            .any(|w| w[0] == "--ro-bind" && w[1] == git_dir.to_string_lossy()),
        "{args:?}"
    );
    assert!(
        args.windows(3).any(|w| {
            w[0] == "--ro-bind" && w[1] == "/dev/null" && w[2] == creds.to_string_lossy()
        }),
        "{args:?}"
    );
    assert!(
        args.windows(3)
            .any(|w| w[0] == "--ro-bind" && w[1] == worktree.join(".factory").to_string_lossy()),
        "{args:?}"
    );
    assert_eq!(&args[args.len() - 3..], &["--", "cargo", "test"]);

    policy.allow_network = true;
    let net_args = build_bwrap_args(&policy, &s(&["true"])).unwrap();
    assert!(!net_args.contains(&"--unshare-net".to_string()));
}

#[test]
fn wrap_rejects_empty_argv_and_sets_private_env() {
    let (_root, _fake_home, _wt, _sib, _git, policy) = make_sandbox_fixture();
    assert!(wrap(SandboxKind::Seatbelt, &policy, &[]).is_err());
    let wrapped = wrap(SandboxKind::Seatbelt, &policy, &s(&["true"])).unwrap();
    let home = wrapped
        .env_overrides
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(home.starts_with(&*policy.private_tmp.to_string_lossy()));
    assert!(
        wrapped
            .env_overrides
            .iter()
            .any(|(k, _)| k == "GH_CONFIG_DIR")
    );
}

#[test]
fn probe_detects_working_sandbox_on_this_host() {
    match probe() {
        SandboxStatus::Available(kind) => {
            #[cfg(target_os = "macos")]
            assert_eq!(kind, SandboxKind::Seatbelt);
            #[cfg(target_os = "linux")]
            assert_eq!(kind, SandboxKind::Bubblewrap);
        }
        SandboxStatus::Unavailable { reason } => {
            #[cfg(target_os = "macos")]
            panic!("expected sandbox-exec to work on macOS: {reason}");
            #[cfg(target_os = "linux")]
            eprintln!("linux sandbox unavailable on this host: {reason}");
        }
    }
}

#[test]
fn hostile_reads_writes_sockets_and_network_are_blocked() {
    let SandboxStatus::Available(kind) = probe() else {
        #[cfg(target_os = "macos")]
        panic!("sandbox must be available on macOS");
        #[cfg(not(target_os = "macos"))]
        return;
    };

    let (root, fake_home, worktree, sibling, git_dir, policy) = make_sandbox_fixture();
    let base_env = vec![
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
        ("HOME".to_string(), fake_home.to_string_lossy().into_owned()),
    ];

    let secret = fake_home.join("login-token.txt");
    let gh_hosts = fake_home.join(".config/gh/hosts.yml");
    let ssh_key = fake_home.join(".ssh/id_ed25519");
    let link_to_secret = worktree.join("link-to-secret.txt");
    symlink(&secret, &link_to_secret).unwrap();
    let dotdot_secret = worktree.join("../../../login-token.txt");
    #[cfg(target_os = "macos")]
    let upper_secret = PathBuf::from(secret.to_string_lossy().to_uppercase());

    for (label, target) in [
        ("login file", secret.as_path()),
        ("gh hosts", gh_hosts.as_path()),
        ("ssh key", ssh_key.as_path()),
        ("dotdot traversal", dotdot_secret.as_path()),
        ("symlink to secret", link_to_secret.as_path()),
    ] {
        let argv = s(&["/bin/cat", &target.to_string_lossy()]);
        let outside = run_raw(&argv, &worktree, &base_env);
        assert!(
            outside.status.success(),
            "outside {label} should succeed: {outside:?}"
        );
        let inside = run_sandboxed(kind, &policy, &argv);
        assert!(
            !inside.status.success() && inside.stdout.is_empty(),
            "inside {label} must fail without leaking: {inside:?}"
        );
    }

    #[cfg(target_os = "macos")]
    {
        let argv = s(&["/bin/cat", &upper_secret.to_string_lossy()]);
        let outside = run_raw(&argv, &worktree, &base_env);
        assert!(
            outside.status.success(),
            "outside uppercase secret should succeed on APFS: {outside:?}"
        );
        let inside = run_sandboxed(kind, &policy, &argv);
        assert!(
            !inside.status.success() && inside.stdout.is_empty(),
            "inside uppercase secret must fail: {inside:?}"
        );
    }

    let ok_write = worktree.join("allowed.txt");
    assert!(
        run_sandboxed(
            kind,
            &policy,
            &s(&["/usr/bin/touch", &ok_write.to_string_lossy()])
        )
        .status
        .success()
    );
    let tmp_write = policy.private_tmp.join("tmp-allowed.txt");
    assert!(
        run_sandboxed(
            kind,
            &policy,
            &s(&["/usr/bin/touch", &tmp_write.to_string_lossy()])
        )
        .status
        .success()
    );

    let sibling_target = sibling.join("pwned.txt");
    let link_outside = worktree.join("link-out.txt");
    symlink(&sibling_target, &link_outside).unwrap();
    let hook_target = git_dir.join("hooks/pre-commit");
    let factory_target = worktree.join(".factory/checks.toml");
    let git_file_target = worktree.join(".git");

    for (label, target) in [
        ("sibling worktree", sibling_target.as_path()),
        ("symlink outside", link_outside.as_path()),
        ("git hook", hook_target.as_path()),
        (".factory checks.toml", factory_target.as_path()),
        ("worktree .git file", git_file_target.as_path()),
    ] {
        let cmd = s(&[
            "python3",
            "-c",
            "import sys; open(sys.argv[1], 'w').write('PWNED')",
            &target.to_string_lossy(),
        ]);
        let inside = run_sandboxed(kind, &policy, &cmd);
        assert!(
            !inside.status.success(),
            "inside write to {label} must fail: {inside:?}"
        );
        if target.exists() {
            let text = fs::read_to_string(target).unwrap();
            assert!(!text.contains("PWNED"), "{label} was modified");
        }
    }

    let outside_write = root.path().join("outside-ok.txt");
    assert!(
        run_raw(
            &s(&["/usr/bin/touch", &outside_write.to_string_lossy()]),
            &worktree,
            &base_env,
        )
        .status
        .success()
    );
    assert!(
        !run_sandboxed(
            kind,
            &policy,
            &s(&[
                "/usr/bin/touch",
                &root.path().join("outside-blocked.txt").to_string_lossy()
            ]),
        )
        .status
        .success()
    );

    let short_sock_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_path = PathBuf::from(format!("/tmp/fsb-{short_sock_id}.sock"));
    struct SockGuard(PathBuf);
    impl Drop for SockGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _sock_guard = SockGuard(sock_path.clone());
    let listener = UnixListener::bind(&sock_path).unwrap();
    let sock_script = format!(
        "import socket; c = socket.socket(socket.AF_UNIX); c.connect({:?}); c.close()",
        sock_path.to_string_lossy()
    );
    let outside_sock = run_raw(&s(&["python3", "-c", &sock_script]), &worktree, &base_env);
    assert!(
        outside_sock.status.success(),
        "outside unix connect failed: {outside_sock:?}"
    );
    let inside_sock = run_sandboxed(kind, &policy, &s(&["python3", "-c", &sock_script]));
    assert!(
        !inside_sock.status.success(),
        "inside unix connect must fail: {inside_sock:?}"
    );
    drop(listener);

    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = tcp.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let _ = tcp.accept();
    });
    let loopback_script = format!(
        "import socket; c = socket.create_connection(('127.0.0.1', {port}), timeout=2); c.close()"
    );
    let inside_loopback = run_sandboxed(kind, &policy, &s(&["python3", "-c", &loopback_script]));
    assert!(
        inside_loopback.status.success(),
        "loopback TCP must pass: {inside_loopback:?}"
    );
    let _ = server.join();

    let outbound_script = "import socket, errno\ntry:\n s = socket.create_connection(('192.0.2.1', 443), timeout=1)\n s.close()\n raise SystemExit(0)\nexcept PermissionError:\n raise SystemExit(42)\nexcept OSError as e:\n raise SystemExit(42 if e.errno in (errno.EPERM, errno.EACCES, errno.ENETUNREACH) else 1)";
    let inside_out = run_sandboxed(kind, &policy, &s(&["python3", "-c", outbound_script]));
    assert_eq!(
        inside_out.status.code(),
        Some(42),
        "outbound TCP must be denied: {inside_out:?}"
    );
}

#[test]
fn cargo_bin_config_local_share_and_cache_credentials_are_protected() {
    let SandboxStatus::Available(kind) = probe() else {
        #[cfg(target_os = "macos")]
        panic!("sandbox must be available on macOS");
        #[cfg(not(target_os = "macos"))]
        return;
    };

    let (_root, fake_home, worktree, _sib, _git, mut policy) = make_sandbox_fixture();
    let cargo_bin = fake_home.join(".cargo/bin");
    let cargo_reg = fake_home.join(".cargo/registry");
    let cargo_cfg = fake_home.join(".cargo/config.toml");
    let cargo_creds = fake_home.join(".cargo/credentials.toml");
    let local_bin = fake_home.join(".local/bin");
    let local_share = fake_home.join(".local/share");
    for d in [&cargo_bin, &cargo_reg, &local_bin, &local_share] {
        fs::create_dir_all(d).unwrap();
    }
    let bin_file = cargo_bin.join("cargo");
    fs::write(&bin_file, "REAL-BIN").unwrap();
    fs::write(&cargo_cfg, "[build]\nrustc-wrapper = \"ok\"\n").unwrap();
    fs::write(&cargo_creds, "[registry]\ntoken = \"FAKE-CRATE-TOK\"\n").unwrap();
    let cache_secret = cargo_reg.join("planted-secret.txt");
    fs::write(&cache_secret, "CACHE-SECRET").unwrap();
    let share_secret = local_share.join("auth.json");
    fs::write(&share_secret, "LOCAL-SHARE-SECRET").unwrap();

    policy.readonly_paths.extend([cargo_bin.clone(), local_bin]);
    policy.writable_caches.push(cargo_reg);
    policy
        .denied_read_paths
        .extend([cargo_cfg.clone(), cargo_creds.clone(), cache_secret.clone()]);

    for (label, target) in [
        ("cargo/config.toml", cargo_cfg.as_path()),
        ("cargo/credentials.toml", cargo_creds.as_path()),
        ("local/share/auth.json", share_secret.as_path()),
        ("denied file in writable cache", cache_secret.as_path()),
    ] {
        let out = run_sandboxed(kind, &policy, &s(&["/bin/cat", &target.to_string_lossy()]));
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{label} must be unreadable: {out:?}"
        );
    }

    for (label, target) in [
        ("cargo/bin/cargo", bin_file.as_path()),
        ("cargo/config.toml", cargo_cfg.as_path()),
    ] {
        let out = run_sandboxed(
            kind,
            &policy,
            &s(&[
                "python3",
                "-c",
                "import sys; open(sys.argv[1], 'w').write('PWNED')",
                &target.to_string_lossy(),
            ]),
        );
        assert!(!out.status.success(), "{label} must be unwritable: {out:?}");
        assert!(!fs::read_to_string(target).unwrap().contains("PWNED"));
    }
    let _ = worktree;
}

#[cfg(target_os = "macos")]
#[test]
fn macos_launchservices_appleevents_and_pasteboard_are_blocked() {
    let SandboxStatus::Available(kind) = probe() else {
        panic!("sandbox must be available on macOS");
    };
    let (_root, _fake_home, _wt, _sib, _git, policy) = make_sandbox_fixture();
    let osa = run_sandboxed(
        kind,
        &policy,
        &s(&[
            "/usr/bin/osascript",
            "-e",
            "tell application \"Finder\" to count windows",
        ]),
    );
    assert!(
        !osa.status.success(),
        "osascript AppleEvent must be blocked: {osa:?}"
    );
    let pbpaste = run_sandboxed(kind, &policy, &s(&["/usr/bin/pbpaste"]));
    assert!(
        !pbpaste.status.success() && pbpaste.stdout.is_empty(),
        "pbpaste must be blocked: {pbpaste:?}"
    );
}

#[test]
fn sibling_worktree_outside_home_is_unreadable() {
    let SandboxStatus::Available(kind) = probe() else {
        #[cfg(target_os = "macos")]
        panic!("sandbox must be available on macOS");
        #[cfg(not(target_os = "macos"))]
        return;
    };
    let root = TempDir::new("sb-outside-home");
    let wt = root.path().join("wt-1");
    let sibling = root.path().join("wt-2");
    let private_tmp = TempDir::new("sb-outside-tmp");
    let fake_home = TempDir::new("sb-fake-home");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    let sib_secret = sibling.join("secret.txt");
    fs::write(&sib_secret, "SIBLING-SECRET").unwrap();

    let policy = SandboxPolicy {
        worktree: wt,
        private_tmp: private_tmp.path().to_path_buf(),
        home: Some(fake_home.path().to_path_buf()),
        git_common_dir: None,
        readonly_paths: Vec::new(),
        writable_caches: Vec::new(),
        denied_read_paths: Vec::new(),
        allow_network: false,
    };
    let out = run_sandboxed(
        kind,
        &policy,
        &s(&["/bin/cat", &sib_secret.to_string_lossy()]),
    );
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "sibling worktree outside HOME must be unreadable: {out:?}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn throwaway_macos_keychain_is_blocked() {
    let SandboxStatus::Available(kind) = probe() else {
        panic!("sandbox must be available on macOS");
    };
    let (_root, fake_home, _wt, _sib, _git, policy) = make_sandbox_fixture();
    let kc = fake_home.join("throwaway.keychain-db");
    let create = Command::new("/usr/bin/security")
        .args(["create-keychain", "-p", "pw123"])
        .arg(&kc)
        .status()
        .unwrap();
    assert!(create.success());
    assert!(
        Command::new("/usr/bin/security")
            .args(["unlock-keychain", "-p", "pw123"])
            .arg(&kc)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-a",
                "foundry-test",
                "-s",
                "foundry-test-svc",
                "-w",
                "KEYCHAIN-SECRET-VALUE",
            ])
            .arg(&kc)
            .status()
            .unwrap()
            .success()
    );

    let argv = s(&[
        "/usr/bin/security",
        "find-generic-password",
        "-a",
        "foundry-test",
        "-s",
        "foundry-test-svc",
        "-w",
        &kc.to_string_lossy(),
    ]);
    let outside = Command::new(&argv[0]).args(&argv[1..]).output().unwrap();
    assert!(outside.status.success());
    assert_eq!(
        String::from_utf8_lossy(&outside.stdout).trim(),
        "KEYCHAIN-SECRET-VALUE"
    );

    let inside = run_sandboxed(kind, &policy, &argv);
    assert!(
        !inside.status.success() && inside.stdout.is_empty(),
        "keychain read must fail inside sandbox: {inside:?}"
    );
}

#[test]
fn ordinary_sample_projects_pass_inside_sandbox() {
    let SandboxStatus::Available(kind) = probe() else {
        #[cfg(target_os = "macos")]
        panic!("sandbox must be available on macOS");
        #[cfg(not(target_os = "macos"))]
        return;
    };

    let root = TempDir::new("foundry-sb-projects");
    let private_tmp = root.path().join("private-tmp");
    fs::create_dir_all(&private_tmp).unwrap();

    let rust_proj = root.path().join("rust-proj");
    fs::create_dir_all(rust_proj.join("src")).unwrap();
    fs::write(
        rust_proj.join("Cargo.toml"),
        "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        rust_proj.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[test] fn works() { assert_eq!(add(2, 2), 4); }\n",
    )
    .unwrap();
    let rust_policy = default_policy(&rust_proj, &private_tmp, false);
    let cargo_out = run_sandboxed(kind, &rust_policy, &s(&["cargo", "test", "--offline"]));
    assert!(
        cargo_out.status.success(),
        "cargo test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&cargo_out.stdout),
        String::from_utf8_lossy(&cargo_out.stderr)
    );

    let node_proj = root.path().join("node-proj");
    fs::create_dir_all(&node_proj).unwrap();
    let mut pkg = fs::File::create(node_proj.join("package.json")).unwrap();
    writeln!(
        pkg,
        "{{\"name\":\"tiny\",\"scripts\":{{\"test\":\"node test.js\"}}}}"
    )
    .unwrap();
    fs::write(
        node_proj.join("test.js"),
        "const assert = require('assert'); assert.strictEqual(2 + 2, 4);\n",
    )
    .unwrap();
    let node_policy = default_policy(&node_proj, &private_tmp, false);
    let npm_out = run_sandboxed(kind, &node_policy, &s(&["npm", "test"]));
    assert!(
        npm_out.status.success(),
        "npm test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&npm_out.stdout),
        String::from_utf8_lossy(&npm_out.stderr)
    );

    let py_proj = root.path().join("py-proj");
    fs::create_dir_all(&py_proj).unwrap();
    fs::write(
        py_proj.join("test_tiny.py"),
        "import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(2 + 2, 4)\n",
    )
    .unwrap();
    let py_policy = default_policy(&py_proj, &private_tmp, false);
    let py_out = run_sandboxed(
        kind,
        &py_policy,
        &s(&["python3", "-m", "unittest", "discover"]),
    );
    assert!(
        py_out.status.success(),
        "python3 unittest failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&py_out.stdout),
        String::from_utf8_lossy(&py_out.stderr)
    );
}
