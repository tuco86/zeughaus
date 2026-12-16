//! The host daemon through the built binary, in user mode (`--user-mode`,
//! also where the tests run as root, as in a container): it starts its
//! user's worker, starts a terminal's shim as a run asks it to, masks the
//! run's secrets in the log, answers the run's end, and routes a viewer to
//! the shim and a client to the worker. On unix over its socket, on Windows
//! over its pipe.

/// Tests that touch the filesystem, network, processes or real time: the
/// integration tier (`.config/nextest.toml`).
mod io {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use kraxn_weida::{Access, Down, View};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use weida::{Runtime, RuntimeConfig, Trust};
    use zeughaus_link::activity::ActivityKind;
    use zeughaus_link::daemon::{
        self, CloseRequest, DAEMON_CLOSE_PATH, DAEMON_SPAWN_PATH, DAEMON_WAIT_PATH, Placement,
        RunExit, SecretDocs, SizePolicy, SpawnReply, SpawnRequest, WaitRequest,
    };
    use zeughaus_link::route::{Address, Open, ROUTE_MAJOR, ROUTE_OPEN_PATH, Service};
    use zeughaus_route::client::LocalInfo;
    use zeughaus_route::{Duplex, OpenDial};

    /// A daemon on a state directory of its own, ended with the test.
    struct Host {
        dir: PathBuf,
        daemon: Child,
        /// Every daemon this host started: the roots of what to end.
        #[cfg_attr(unix, allow(dead_code))]
        started: Vec<u32>,
    }

    impl Drop for Host {
        fn drop(&mut self) {
            // The worker and the shims run detached from the daemon, and a
            // shim of a terminal nobody closed outlives a failed test.
            #[cfg(windows)]
            end_descendants(&self.started);
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            // Each names the directory in its arguments, percent-encoding
            // leaves the name as it is, and no other process carries it.
            #[cfg(unix)]
            if let Some(name) = self.dir.file_name().and_then(|n| n.to_str()) {
                let _ = Command::new("pkill").args(["-f", name]).status();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Host {
        /// Restarts the daemon with its shims running: `SIGUSR1` makes a
        /// unix daemon save and `exec` itself; on Windows, where the
        /// service manager starts the service again, it is ended and
        /// started again.
        fn restart(&mut self) {
            #[cfg(unix)]
            assert!(
                Command::new("kill")
                    .args(["-USR1", &self.daemon.id().to_string()])
                    .status()
                    .unwrap()
                    .success()
            );
            #[cfg(windows)]
            {
                self.daemon.kill().unwrap();
                self.daemon.wait().unwrap();
                self.daemon = daemon(&self.dir);
                self.started.push(self.daemon.id());
            }
        }
    }

    /// Ends every process descended from `roots`, which are left alone: the
    /// workers and shims the daemons started and what runs in them. A
    /// process keeps its parent's id after the parent is gone.
    #[cfg(windows)]
    fn end_descendants(roots: &[u32]) {
        use std::collections::BTreeSet;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_TERMINATE, TerminateProcess,
        };

        // SAFETY: a snapshot of every process, closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut parents = Vec::new();
        // SAFETY: `entry` is sized as the walk requires.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while more {
            parents.push((entry.th32ProcessID, entry.th32ParentProcessID));
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: the snapshot is closed once.
        unsafe { CloseHandle(snapshot) };
        let mut tree: BTreeSet<u32> = roots.iter().copied().collect();
        loop {
            let before = tree.len();
            for (pid, parent) in &parents {
                if tree.contains(parent) {
                    tree.insert(*pid);
                }
            }
            if tree.len() == before {
                break;
            }
        }
        for pid in tree.into_iter().filter(|pid| !roots.contains(pid)) {
            // SAFETY: a process handle opened for terminating, closed once.
            unsafe {
                let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if !process.is_null() {
                    TerminateProcess(process, 1);
                    CloseHandle(process);
                }
            }
        }
    }

    /// A daemon serving the state directory `dir` for the user the test runs
    /// as, whose worker keeps its state in `dir` too.
    fn daemon(dir: &Path) -> Child {
        Command::new(env!("CARGO_BIN_EXE_zeughausd"))
            .args(["serve", "--user-mode", "--state-dir"])
            .arg(dir.join("zeughausd"))
            // The worker's state directory is the user's, which this names.
            .env("ZEUGHAUS_STATE_DIR", dir)
            .stdin(Stdio::null())
            .spawn()
            .expect("start the daemon")
    }

    fn start(tag: &str) -> Host {
        // Short: a unix socket path is at most 107 bytes.
        #[cfg(unix)]
        let dir = PathBuf::from(format!("/tmp/zhd-{tag}-{}", std::process::id()));
        #[cfg(windows)]
        let dir = std::env::temp_dir().join(format!("zhd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let daemon = daemon(&dir);
        Host {
            started: vec![daemon.id()],
            dir,
            daemon,
        }
    }

    /// A shell command line as the platform's shell takes it.
    fn shell(script: &str) -> (String, Vec<String>) {
        #[cfg(unix)]
        return (
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), script.to_owned()],
        );
        #[cfg(windows)]
        return (
            "cmd.exe".to_owned(),
            vec!["/d".to_owned(), "/c".to_owned(), script.to_owned()],
        );
    }

    fn local_info(dir: &Path) -> LocalInfo {
        let path = dir.join("zeughausd").join("local.json");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(bytes) = std::fs::read(&path)
                && let Ok(info) = serde_json::from_slice(&bytes)
            {
                return info;
            }
            assert!(Instant::now() < deadline, "no local.json within 20 s");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    async fn open(
        requester: &weida::Requester,
        service: Service,
        path: &str,
    ) -> Result<Duplex, zeughaus_route::Refused> {
        zeughaus_route::open(
            requester,
            &Open {
                major: ROUTE_MAJOR,
                node: None,
                to: Address {
                    user: None,
                    service,
                },
                path: path.to_owned(),
            },
        )
        .await
    }

    async fn call<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
        requester: &weida::Requester,
        path: &str,
        request: &Req,
    ) -> Result<Resp, String> {
        let Duplex { mut to, mut from } = open(requester, Service::Daemon, path)
            .await
            .map_err(|(reason, message)| format!("{reason}: {message}"))?;
        daemon::write(&mut to, request).await?;
        to.shutdown().await.map_err(|e| e.to_string())?;
        daemon::read::<_, Result<Resp, String>>(&mut from)
            .await?
            .ok_or("no answer")?
    }

    /// A requester on the daemon's socket, once the daemon serves it.
    async fn connect(runtime: &Runtime, info: &LocalInfo) -> Arc<weida::Requester> {
        let url = format!(
            "{}{ROUTE_OPEN_PATH}",
            zeughaus_route::client::base(&info.socket)
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let requester = runtime.requester(Trust::by_address());
            match requester.connect(&url).await {
                Ok(()) => return Arc::new(requester),
                Err(e) => assert!(Instant::now() < deadline, "the daemon's socket: {e}"),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The screen a viewer of `terminal` restores.
    async fn screen(
        runtime: &Runtime,
        requester: &Arc<weida::Requester>,
        terminal: u64,
    ) -> Result<String, String> {
        let dial = OpenDial {
            requester: Arc::clone(requester),
            open: Open {
                major: ROUTE_MAJOR,
                node: None,
                to: Address {
                    user: None,
                    service: Service::Session(terminal),
                },
                path: "/kraxn/view".to_owned(),
            },
        };
        let mut view = View::join(
            runtime,
            &dial,
            &terminal.to_string(),
            kraxn::Target::NATIVE,
            100,
            None,
            Access::View,
        )
        .await
        .map_err(|e| e.to_string())?;
        match view.next().await {
            Some(Down::Restore { bytes, .. }) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            other => Err(format!("the first frame was {other:?}")),
        }
    }

    /// `SIGUSR1` makes the daemon save and `exec` itself; the terminal's
    /// shim outlives it, parks again and is the same terminal afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_terminal_outlives_the_daemons_restart() {
        let mut host = start("restart");
        let info = local_info(&host.dir);
        let runtime = Runtime::new(RuntimeConfig::default()).unwrap();
        let requester = connect(&runtime, &info).await;
        let (program, args) = if cfg!(windows) {
            shell("echo before-restart& ping -n 60 127.0.0.1 >nul")
        } else {
            shell("echo before-restart; sleep 60")
        };
        let SpawnReply { terminal } = call(
            &requester,
            DAEMON_SPAWN_PATH,
            &SpawnRequest {
                kind: ActivityKind::Job,
                label: "long".to_owned(),
                program,
                args,
                cwd: None,
                env: Vec::new(),
                cols: 80,
                rows: 24,
                size: SizePolicy::Fixed,
                placement: Placement::Detached,
                masks: Vec::new(),
                archive: None,
                secrets: SecretDocs::None,
            },
        )
        .await
        .expect("the daemon starts the terminal");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !screen(&runtime, &requester, terminal)
            .await
            .is_ok_and(|s| s.contains("before-restart"))
        {
            assert!(Instant::now() < deadline, "no output within 20 s");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        host.restart();
        let requester = connect(&runtime, &info).await;
        let deadline = Instant::now() + Duration::from_secs(20);
        let after = loop {
            match screen(&runtime, &requester, terminal).await {
                Ok(screen) => break screen,
                Err(e) => {
                    assert!(Instant::now() < deadline, "not back within 20 s: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        };
        assert!(after.contains("before-restart"), "{after:?}");
        snapshot(&requester).await;
        let closed: Result<(), String> =
            call(&requester, DAEMON_CLOSE_PATH, &CloseRequest { terminal }).await;
        closed.expect("the terminal closes after the restart");
    }

    /// The worker's graph snapshot: its exchange parked at the daemon.
    async fn snapshot(requester: &weida::Requester) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let body = loop {
            match open(requester, Service::Worker, zeughaus_link::SNAPSHOT_PATH).await {
                Ok(Duplex { mut to, mut from }) => {
                    to.shutdown().await.unwrap();
                    let mut body = Vec::new();
                    from.read_to_end(&mut body).await.unwrap();
                    break body;
                }
                Err((reason, message)) => {
                    assert!(
                        Instant::now() < deadline,
                        "no worker within 20 s: {reason}: {message}"
                    );
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        };
        assert!(zeughaus_link::Snapshot::decode(&body).is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_run_is_recorded_masked_and_ended_and_the_worker_is_reached() {
        let host = start("run");
        let info = local_info(&host.dir);
        let runtime = Runtime::new(RuntimeConfig::default()).unwrap();
        let requester = connect(&runtime, &info).await;

        let (program, args) = if cfg!(windows) {
            shell("echo x %S% y& exit 3")
        } else {
            shell("echo \"x $S y\"; exit 3")
        };
        let SpawnReply { terminal } = call(
            &requester,
            DAEMON_SPAWN_PATH,
            &SpawnRequest {
                kind: ActivityKind::Job,
                label: "e2e".to_owned(),
                program,
                args,
                cwd: None,
                env: vec![("S".to_owned(), "s3cr3t-value".to_owned())],
                cols: 80,
                rows: 24,
                size: SizePolicy::Fixed,
                placement: Placement::Detached,
                masks: vec!["s3cr3t-value".to_owned()],
                archive: None,
                secrets: SecretDocs::None,
            },
        )
        .await
        .expect("the daemon starts the terminal");
        let exit: RunExit = tokio::time::timeout(
            Duration::from_secs(20),
            call(&requester, DAEMON_WAIT_PATH, &WaitRequest { terminal }),
        )
        .await
        .expect("the run ends within 20 s")
        .expect("the daemon knows its end");
        assert_eq!(
            exit,
            RunExit {
                code: Some(3),
                killed: false
            }
        );

        // The shim keeps the ended log until the terminal is closed.
        let screen = screen(&runtime, &requester, terminal)
            .await
            .expect("a viewer joins the shim");
        assert!(screen.contains("x ************ y"), "{screen:?}");
        assert!(!screen.contains("s3cr3t"), "{screen:?}");
        snapshot(&requester).await;

        let closed: Result<(), String> =
            call(&requester, DAEMON_CLOSE_PATH, &CloseRequest { terminal }).await;
        closed.expect("the terminal closes");
    }
}
