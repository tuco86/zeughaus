//! `zeughausd serve --service <name>`: the daemon as a Windows service under
//! LocalSystem, serving every user `zeughausd.toml` maps.
//!
//! Stop and Shutdown stop it as Ctrl-C stops a daemon; the control code
//! [`RESTART_CONTROL`] (`sc.exe control zeughausd 128`) restarts it as
//! `SIGUSR1` restarts a unix daemon, and so does the updater once it
//! installed a new build. A restart saves the workspaces, reports the
//! service stopped with the exit code [`RESTARTING`] and ends the process;
//! the service's failure actions start the binary again 5 s later. The
//! users' workers and shims are not in the service's process tree and
//! outlive it, and park again at the next start.
//!
//! The service's errors go to `zeughausd.log` in its state directory.

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};
use windows_sys::Win32::Foundation::ERROR_SERVICE_DOES_NOT_EXIST;

use super::{Controls, Serve, Signal};

/// The control code that restarts the service.
pub const RESTART_CONTROL: u32 = 128;

/// The service-specific exit code of a stop for a restart: a failure to the
/// service manager, whose failure actions start the service again.
const RESTARTING: u32 = 1;

/// The service-specific exit code of a daemon that could not serve.
const FAILED: u32 = 2;

/// How long after a failure the service manager starts the service again.
const RESTART_DELAY: Duration = Duration::from_secs(5);

/// How long a stopping service may take before `install` gives up on it.
const STOP_WAIT: Duration = Duration::from_secs(60);

/// What `main` parsed, for the service's thread.
static SERVE: OnceLock<Serve> = OnceLock::new();

define_windows_service!(ffi_service_main, service_main);

/// Hands this process to the service manager, which runs the service on a
/// thread of its own; returns once the service stopped.
pub fn run(serve: Serve) -> ExitCode {
    let name = serve.name.clone();
    if SERVE.set(serve).is_err() {
        eprintln!("[daemon] the service runs already in this process");
        return ExitCode::FAILURE;
    }
    match service_dispatcher::start(&name, ffi_service_main) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!(
                "[daemon] cannot run as the service {name}: {e}; the service manager starts it \
                 (sc.exe start {name})"
            );
            ExitCode::FAILURE
        }
    }
}

fn service_main(_arguments: Vec<OsString>) {
    let Some(serve) = SERVE.get() else {
        return;
    };
    // Its state directory is the one place the service's errors can go.
    let logged = super::create_state_dir(&serve.state_dir, true)
        .and_then(|()| super::log::redirect_stderr(&serve.state_dir.join(super::log::LOG)));
    let (asked, controls) = tokio::sync::mpsc::unbounded_channel();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = asked.send(Signal::Stop);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::UserEvent(code) if code.to_raw() == RESTART_CONTROL => {
            let _ = asked.send(Signal::Restart);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = match service_control_handler::register(&serve.name, handler) {
        Ok(status) => status,
        Err(e) => {
            eprintln!("[daemon] cannot take the controls of {}: {e}", serve.name);
            return;
        }
    };
    if let Err(e) = logged {
        report(
            &status,
            ServiceState::Stopped,
            ServiceExitCode::ServiceSpecific(FAILED),
        );
        // Nowhere to say it but to whoever runs the service by hand.
        eprintln!("[daemon] {e}");
        return;
    }
    report(&status, ServiceState::Running, ServiceExitCode::Win32(0));
    let exit = match super::run(serve, Controls::Service(controls)) {
        Ok(Signal::Stop) => ServiceExitCode::Win32(0),
        Ok(Signal::Restart) => {
            eprintln!("[daemon] restarting");
            ServiceExitCode::ServiceSpecific(RESTARTING)
        }
        Err(e) => {
            eprintln!("[daemon] {e}");
            ServiceExitCode::ServiceSpecific(FAILED)
        }
    };
    report(&status, ServiceState::Stopped, exit);
}

/// Tells the service manager the service's state.
fn report(status: &ServiceStatusHandle, state: ServiceState, exit_code: ServiceExitCode) {
    let controls_accepted = if state == ServiceState::Running {
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
    } else {
        ServiceControlAccept::empty()
    };
    let reported = status.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted,
        exit_code,
        checkpoint: 0,
        wait_hint: Duration::ZERO,
        process_id: None,
    });
    if let Err(e) = reported {
        eprintln!("[daemon] cannot report the service {state:?}: {e}");
    }
}

/// The service's name as `services.msc` lists it.
fn display_name(name: &str) -> String {
    if name == zeughaus_route::client::SERVICE {
        "Zeughaus host daemon".to_owned()
    } else {
        format!("Zeughaus host daemon ({name})")
    }
}

/// Registers the service `name`, or updates it: `exe serve --service
/// <name>` as LocalSystem, started at boot, started again 5 s after it
/// stopped with an error or for a restart.
pub fn register(name: &str, exe: &Path) -> Result<(), String> {
    let failed = |what: &str, e: windows_service::Error| format!("service {name}: {what}: {e}");
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(|e| failed("the service manager", e))?;
    let info = ServiceInfo {
        name: name.into(),
        display_name: display_name(name).into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.to_owned(),
        launch_arguments: ["serve", "--service", name].map(OsString::from).to_vec(),
        dependencies: Vec::new(),
        // LocalSystem.
        account_name: None,
        account_password: None,
    };
    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::CHANGE_CONFIG;
    let service = match manager.open_service(name, access) {
        Ok(service) => {
            service
                .change_config(&info)
                .map_err(|e| failed("change", e))?;
            service
        }
        Err(windows_service::Error::Winapi(e))
            if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            manager
                .create_service(&info, access)
                .map_err(|e| failed("create", e))?
        }
        Err(e) => return Err(failed("open", e)),
    };
    let again = ServiceAction {
        action_type: ServiceActionType::Restart,
        delay: RESTART_DELAY,
    };
    service
        .update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 60 * 60)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![again.clone(), again.clone(), again]),
        })
        .map_err(|e| failed("failure actions", e))?;
    // A stop for a restart is a clean exit with an exit code of its own.
    service
        .set_failure_actions_on_non_crash_failures(true)
        .map_err(|e| failed("failure actions", e))?;
    service
        .set_description(
            "Serves the terminals, workers and workspaces of the users zeughausd.toml maps.",
        )
        .map_err(|e| failed("description", e))?;
    Ok(())
}

/// Starts the service `name`, stopping it first when it runs, so it runs
/// the binary just installed. Answers what it did.
pub fn restart(name: &str) -> Result<&'static str, String> {
    let failed = |what: &str, e: windows_service::Error| format!("service {name}: {what}: {e}");
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| failed("the service manager", e))?;
    let service = manager
        .open_service(
            name,
            ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP,
        )
        .map_err(|e| failed("open", e))?;
    let state = || {
        service
            .query_status()
            .map(|status| status.current_state)
            .map_err(|e| failed("status", e))
    };
    let running = state()? != ServiceState::Stopped;
    if running {
        if state()? == ServiceState::Running {
            service.stop().map_err(|e| failed("stop", e))?;
        }
        let deadline = Instant::now() + STOP_WAIT;
        while state()? != ServiceState::Stopped {
            if Instant::now() > deadline {
                return Err(format!(
                    "service {name} did not stop within {} s",
                    STOP_WAIT.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    service.start::<&str>(&[]).map_err(|e| failed("start", e))?;
    Ok(if running { "restarted" } else { "started" })
}
