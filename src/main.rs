use std::process::ExitCode;
#[cfg(unix)]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(unix)]
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn record_shutdown_signal(_signal: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
}

#[cfg(unix)]
fn start_signal_monitor(
    context: artifact_fs::model::OpContext,
) -> std::io::Result<(Arc<AtomicBool>, std::thread::JoinHandle<()>)> {
    SHUTDOWN_REQUESTED.store(false, Ordering::Release);
    unsafe {
        if libc::signal(
            libc::SIGINT,
            record_shutdown_signal as *const () as libc::sighandler_t,
        ) == libc::SIG_ERR
            || libc::signal(
                libc::SIGTERM,
                record_shutdown_signal as *const () as libc::sighandler_t,
            ) == libc::SIG_ERR
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    let done = Arc::new(AtomicBool::new(false));
    let monitor_done = done.clone();
    let thread = std::thread::spawn(move || {
        while !monitor_done.load(Ordering::Acquire) {
            if SHUTDOWN_REQUESTED.swap(false, Ordering::AcqRel) {
                context.cancel();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    });
    Ok((done, thread))
}

#[cfg(all(unix, test))]
mod tests {
    #[test]
    fn signal_monitor_is_scoped_to_daemon_commands() {
        assert!(super::needs_shutdown_signals(&["daemon".into()]));
        assert!(!super::needs_shutdown_signals(&["status".into()]));
        assert!(!super::needs_shutdown_signals(&[]));
    }

    #[test]
    fn shutdown_signal_cancels_the_daemon_context() {
        let context = artifact_fs::model::OpContext::background();
        let (done, monitor) = super::start_signal_monitor(context.clone()).unwrap();
        super::record_shutdown_signal(libc::SIGTERM);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while context.check().is_ok() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        done.store(true, std::sync::atomic::Ordering::Release);
        monitor.join().unwrap();
        assert!(context.check().unwrap_err().is_cancelled());
    }
}

#[cfg(unix)]
fn needs_shutdown_signals(args: &[std::ffi::OsString]) -> bool {
    args.first().is_some_and(|command| command == "daemon")
}

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    #[cfg(unix)]
    if needs_shutdown_signals(&args) {
        let context = artifact_fs::model::OpContext::background();
        let (monitor_done, monitor) = match start_signal_monitor(context.clone()) {
            Ok(monitor) => monitor,
            Err(error) => {
                eprintln!("failed to install shutdown signal handlers: {error}");
                return ExitCode::FAILURE;
            }
        };
        let code = artifact_fs::cli::run_with_context(
            args,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
            &context,
        );
        monitor_done.store(true, Ordering::Release);
        let _ = monitor.join();
        return ExitCode::from(code.clamp(0, 255) as u8);
    }
    let code = artifact_fs::cli::run(
        args,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    );
    ExitCode::from(code.clamp(0, 255) as u8)
}
