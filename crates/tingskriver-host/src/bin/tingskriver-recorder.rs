//! The recorder (issue #292): one meeting recording in a process of its own,
//! without a window. The app starts it from a copy outside the installed
//! folder and may be updated, restarted or killed while it runs. See
//! `tingskriver_core::recorder_process`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use tingskriver_core::audio::power::{CoreSession, PowerController};
use tingskriver_core::host::HostHandle;
use tingskriver_core::recorder_process::server::{CoreEngine, Options, Server};
use tingskriver_core::recorder_process::{state_dir, LOG_FILE};
use tingskriver_host::{power, Bridge};

fn main() {
    let Some((data_dir, instance)) = arguments(std::env::args_os().skip(1)) else {
        eprintln!("tingskriver-recorder startes af Tingskriver.");
        std::process::exit(2);
    };
    tingskriver_core::logging::init(LOG_FILE);
    log::info!("Recorder {} starting", env!("CARGO_PKG_VERSION"));
    if let Err(error) = run(data_dir, instance) {
        log::error!("Recorder could not run: {error}");
        std::process::exit(1);
    }
}

fn run(data_dir: PathBuf, instance: String) -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("tingskriver-core")
        .build()?;
    tingskriver_core::runtime::set_handle(runtime.handle().clone());
    let options = Options::new(state_dir(&data_dir), instance);
    let settings: HostHandle = Arc::new(Bridge::new(data_dir));
    let server = runtime.block_on(Server::bind(options, settings, Arc::new(CoreEngine)))?;

    // Sleep and logoff end the recording here: the app may be gone just then.
    let controller = Arc::new(PowerController::new(CoreSession::new(
        server.host(),
        runtime.handle().clone(),
    )));
    let events = controller.clone();
    power::watch(Arc::new(move |event| events.handle(event)));

    runtime.block_on(server.run(move || controller.is_waiting_for_resume()));
    // A driver that hangs must not keep the process alive.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    Ok(())
}

/// `--data-dir <folder> --instance <name>`, as `recorder_process::launch`
/// passes them.
fn arguments(args: impl Iterator<Item = std::ffi::OsString>) -> Option<(PathBuf, String)> {
    let (mut data_dir, mut instance) = (None, None);
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.to_str()? {
            "--data-dir" => data_dir = args.next().map(PathBuf::from),
            "--instance" => instance = args.next()?.into_string().ok(),
            _ => return None,
        }
    }
    // Part of a pipe or file name.
    let instance = instance
        .filter(|name| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric()))?;
    Some((data_dir?, instance))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_command_line_starts_a_recorder() {
        let parse = |args: &[&str]| arguments(args.iter().map(std::ffi::OsString::from));
        assert_eq!(
            parse(&["--data-dir", "/data", "--instance", "a1"]),
            Some((PathBuf::from("/data"), "a1".into()))
        );
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&["--data-dir", "/data"]), None);
        assert_eq!(parse(&["--data-dir", "/data", "--instance", "../x"]), None);
        assert_eq!(parse(&["--hidden"]), None);
    }
}
