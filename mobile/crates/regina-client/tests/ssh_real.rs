//! The ssh transport through a REAL sshd and the real `ssh` binary, both
//! scratch: a throwaway host key, a throwaway client key, an sshd on a
//! loopback port that only accepts that key, and a `ssh` shim first on PATH
//! that adds `-F /dev/null -i <that key> -o UserKnownHostsFile=<scratch>` so
//! nothing of the person's own keys, agent, config or known_hosts is read or
//! written. The remote end is the scratch regina-core (`regina-core connect`
//! found on the login shell's PATH, as on a real machine).
//!
//! One test in this file, on purpose: it changes PATH for its process, which
//! is only safe while no other thread reads the environment. It skips (loudly)
//! where sshd cannot run unprivileged (no sshd, no ssh-keygen).

mod common;

use common::*;
use regina_client::*;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(30);

struct Sshd(Child);

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn tool(name: &str) -> Option<PathBuf> {
    ["/usr/bin", "/usr/sbin", "/bin", "/usr/local/bin"].iter().map(|d| Path::new(d).join(name)).find(|p| p.exists())
}

fn free_loopback_port() -> u16 {
    // An ephemeral loopback port: the listener is dropped at once and sshd
    // takes it a moment later (one test in this process, nothing else binds).
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a free loopback port");
    listener.local_addr().unwrap().port()
}

fn run(cmd: &mut Command) -> bool {
    cmd.stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

#[test]
fn a_real_ssh_reaches_the_core_with_the_users_agentless_key_and_runs_a_shell() {
    let (Some(sshd), Some(keygen), Some(ssh)) = (tool("sshd"), tool("ssh-keygen"), tool("ssh")) else {
        eprintln!("SKIP: no sshd/ssh-keygen/ssh here");
        return;
    };
    let core = Core::start();
    let dir = core.root.join("ssh");
    std::fs::create_dir_all(&dir).unwrap();
    let (host_key, user_key) = (dir.join("host_ed25519"), dir.join("user_ed25519"));
    for key in [&host_key, &user_key] {
        assert!(run(Command::new(&keygen).args(["-q", "-t", "ed25519", "-N", ""]).arg("-f").arg(key)), "ssh-keygen");
    }
    std::fs::copy(dir.join("user_ed25519.pub"), dir.join("authorized_keys")).unwrap();
    let port = free_loopback_port();
    // The sandbox clears the environment: ask for the user's name.
    let user = Command::new("id").arg("-un").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let user = user.ok().filter(|u| !u.is_empty()).expect("the user's name");
    let bin = core.root.join("bin");
    // What a login on "the other machine" has: regina-core on PATH and this
    // scratch core's folders (sshd hands its sessions only what SetEnv says).
    let remote_env = format!(
        "PATH={}:/usr/bin:/bin XDG_STATE_HOME={} XDG_CONFIG_HOME={} XDG_RUNTIME_DIR={}",
        bin.display(),
        core.root.join("state").display(),
        core.root.join("config").display(),
        core.root.join("run").display(),
    );
    let config = format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\n\
         PasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nStrictModes no\nLogLevel ERROR\n\
         AllowUsers {user}\nSetEnv {remote_env}\n",
        host_key.display(),
        dir.join("pid").display(),
        dir.join("authorized_keys").display(),
    );
    std::fs::write(dir.join("sshd_config"), config).unwrap();
    let child = Command::new(&sshd)
        .args(["-D", "-e", "-f"])
        .arg(dir.join("sshd_config"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(child) = child else {
        eprintln!("SKIP: sshd cannot start here");
        return;
    };
    let mut sshd = Sshd(child);
    let up = until("sshd to listen", Duration::from_secs(10), || {
        if let Ok(Some(status)) = sshd.0.try_wait() {
            return Some(Err(status));
        }
        std::net::TcpStream::connect(("127.0.0.1", port)).ok().map(|_| Ok(()))
    });
    if let Err(status) = up {
        let mut why = String::new();
        if let Some(mut err) = sshd.0.stderr.take() {
            use std::io::Read;
            let _ = err.read_to_string(&mut why);
        }
        eprintln!("SKIP: sshd exited ({status}) before listening: {}", why.trim());
        return;
    }

    // The ssh shim: every option that keeps the person's own ssh out of it.
    std::fs::create_dir_all(&bin).unwrap();
    let shim = bin.join("ssh");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nexec '{}' -F /dev/null -i '{}' -o IdentitiesOnly=yes -o IdentityAgent=none \
             -o UserKnownHostsFile='{}' -o StrictHostKeyChecking=no \"$@\"\n",
            ssh.display(),
            user_key.display(),
            dir.join("known_hosts").display()
        ),
    )
    .unwrap();
    let _ = std::fs::remove_file(bin.join("regina-core"));
    std::os::unix::fs::symlink(&core.bin, bin.join("regina-core")).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // The client side only needs its own PATH to find the ssh shim.
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    // SAFETY: the only test of this process, and no other thread is running.
    unsafe {
        std::env::set_var("PATH", &path);
    }

    let host = Host {
        name: "loopback".into(),
        ssh: Some(SshRoute {
            target: format!("ssh://{user}@127.0.0.1:{port}"),
            via: false,
            session: Some(core.session.clone()),
        }),
        ..Host::default()
    };
    let client = Client::connect(host, Options { ssh_budget: LONG, ..quick() });
    let st = wait_for(&client, "connect or fail", LONG, |s| {
        matches!(s, ConnectionState::Connected { .. } | ConnectionState::Failed { .. })
    });
    let features = match st {
        ConnectionState::Connected { features, .. } => features,
        other => panic!("ssh did not connect: {other:?}"),
    };
    assert_eq!(transport(&client), Transport::Ssh);
    assert_eq!(features.core_id, core.core_id(), "the scratch core, over a real ssh");
    let address = shell(&client);
    until("the terminal in the list", LONG, || client.terminals().into_iter().find(|t| t.address == address));
    let att = client.attach_terminal(&address, attach_opts()).unwrap();
    let mut screen = Screen::new();
    screen.pump(&att, Duration::from_millis(300));
    type_keys(&att, "echo real-ssh-$((6*7))\r");
    screen.until(&att, "real-ssh-42", LONG);
    client.disconnect();
}
