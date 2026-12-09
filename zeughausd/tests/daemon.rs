//! The host daemon through the built binary, in user mode: it starts its
//! user's worker, starts a terminal's shim as a run asks it to, masks the
//! run's secrets in the log, answers the run's end, and routes a viewer to
//! the shim and a client to the worker.

/// Tests that touch the filesystem, network, processes or real time: the
/// integration tier (`.config/nextest.toml`).
#[cfg(unix)]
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
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            // The worker and the shims run detached from the daemon, and a
            // shim of a terminal nobody closed outlives a failed test. Each
            // names the directory in its arguments, percent-encoding leaves
            // the name as it is, and no other process carries it.
            if let Some(name) = self.dir.file_name().and_then(|n| n.to_str()) {
                let _ = Command::new("pkill").args(["-f", name]).status();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn start(tag: &str) -> Host {
        // Short: a unix socket path is at most 107 bytes.
        let dir = PathBuf::from(format!("/tmp/zhd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let daemon = Command::new(env!("CARGO_BIN_EXE_zeughausd"))
            .args(["serve", "--state-dir"])
            .arg(dir.join("zeughausd"))
            // The worker's state directory is the user's, which this names.
            .env("ZEUGHAUS_STATE_DIR", &dir)
            .stdin(Stdio::null())
            .spawn()
            .expect("start the daemon");
        Host { dir, daemon }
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
        let host = start("restart");
        let info = local_info(&host.dir);
        let runtime = Runtime::new(RuntimeConfig::default()).unwrap();
        let requester = connect(&runtime, &info).await;
        let SpawnReply { terminal } = call(
            &requester,
            DAEMON_SPAWN_PATH,
            &SpawnRequest {
                kind: ActivityKind::Job,
                label: "long".to_owned(),
                program: "/bin/sh".to_owned(),
                args: vec!["-c".to_owned(), "echo before-restart; sleep 60".to_owned()],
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

        let pid = host.daemon.id().to_string();
        assert!(
            Command::new("kill")
                .args(["-USR1", &pid])
                .status()
                .unwrap()
                .success()
        );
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

        let SpawnReply { terminal } = call(
            &requester,
            DAEMON_SPAWN_PATH,
            &SpawnRequest {
                kind: ActivityKind::Job,
                label: "e2e".to_owned(),
                program: "/bin/sh".to_owned(),
                args: vec!["-c".to_owned(), "echo \"x $S y\"; exit 3".to_owned()],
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
