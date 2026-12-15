#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]
#![cfg_attr(target_family = "wasm", no_main)]
#![deny(clippy::let_underscore_must_use, clippy::let_underscore_future)]

//! Native executable and WebAssembly browser entry point.

#[cfg(not(target_family = "wasm"))]
use mimalloc::MiMalloc;

#[cfg(not(target_family = "wasm"))]
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

mod desktop;

#[cfg(target_family = "wasm")]
fn web_data_root_mode() -> aeris_platform_runtime::DataRootMode {
    let is_local_validation = web_sys::window().is_some_and(|window| {
        let location = window.location();
        let host = location.hostname().unwrap_or_default();
        let search = location.search().unwrap_or_default();
        matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1")
            && search
                .trim_start_matches('?')
                .split('&')
                .any(|pair| pair == "aeris_validation=1")
    });
    if is_local_validation {
        aeris_platform_runtime::DataRootMode::Validation {
            root: std::path::PathBuf::from("/aeris/web/validation"),
        }
    } else {
        aeris_platform_runtime::DataRootMode::Production
    }
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    gpui_platform::web_init();
    let mode = web_data_root_mode();
    let data_root = match aeris_platform_runtime::initialize_data_root(mode) {
        Ok(root) => root,
        Err(error) => {
            aeris_observability::diagnostic!("Aeris web data root failed: {error}");
            return;
        }
    };
    let instance_lock = match aeris_platform_runtime::InstanceLock::acquire(data_root) {
        Ok(lock) => lock,
        Err(error) => {
            aeris_observability::diagnostic!("Aeris web instance lock failed: {error}");
            return;
        }
    };
    desktop::run(Vec::new(), instance_lock);
}

#[cfg(not(target_family = "wasm"))]
fn startup_error(message: &str, code: i32) -> ! {
    aeris_observability::diagnostic!("{message}");
    if let Err(error) = aeris_platform_runtime::message_box("Aeris Terminal", message) {
        aeris_observability::diagnostic!("Aeris startup dialog failed: {error}");
    }
    desktop::flush_diagnostics_before_exit();
    std::process::exit(code);
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    let parsed = aeris_platform_runtime::parse_data_root_arguments(std::env::args_os().skip(1))
        .unwrap_or_else(|error| {
            startup_error(&format!("Aeris startup arguments are invalid: {error}"), 2)
        });
    let readiness = parsed
        .command_arguments
        .iter()
        .any(|argument| argument == "--desktop-readiness");
    let data_root =
        aeris_platform_runtime::initialize_data_root(parsed.mode).unwrap_or_else(|error| {
            startup_error(
                &format!("Aeris diagnostics path is unavailable: {error}"),
                1,
            )
        });
    let Some(instance_lock) = acquire_instance(data_root, readiness) else {
        return;
    };
    let data_root = data_root.path().to_path_buf();
    let logs_directory = data_root.join("logs");
    let log_path = logs_directory.join("aeris.log");
    let _log_guard = match aeris_observability::install_log_sink(&log_path) {
        Ok(guard) => guard,
        Err(error) => {
            let message = format!(
                "Aeris diagnostics could not start: {error}\n\nLog path: {}",
                log_path.display()
            );
            aeris_observability::diagnostic!("{message}");
            if let Err(error) = aeris_platform_runtime::message_box("Aeris Terminal", &message) {
                aeris_observability::diagnostic!(
                    "Aeris diagnostics startup dialog failed: {error}"
                );
            }
            return;
        }
    };
    let release = aeris_release_lifecycle::current_release_identity();
    report_startup(
        &logs_directory,
        &release.release_identity,
        release.install_generation,
    );
    let _diagnostics_uploader = aeris_platform_runtime::start_diagnostics_uploader(
        aeris_platform_runtime::DiagnosticsUploaderConfig::for_desktop(
            logs_directory,
            log_path,
            env!("CARGO_PKG_VERSION"),
            release.release_identity,
            release.install_generation,
            readiness,
        ),
    );

    desktop::run(parsed.command_arguments, instance_lock);
}

#[cfg(not(target_family = "wasm"))]
fn acquire_instance(
    data_root: &aeris_platform_runtime::DataRoot,
    readiness: bool,
) -> Option<aeris_platform_runtime::InstanceLock> {
    match aeris_platform_runtime::InstanceLock::acquire(data_root) {
        Ok(lock) => Some(lock),
        Err(aeris_platform_runtime::DataRootError::AlreadyRunning) if !readiness => {
            if let Err(error) = aeris_platform_runtime::message_box(
                "Aeris Terminal",
                "Aeris is already running for this data folder",
            ) {
                aeris_observability::diagnostic!("Aeris already-running dialog failed: {error}");
            }
            None
        }
        Err(error) => {
            aeris_observability::diagnostic!("Aeris instance lock failed: {error}");
            desktop::flush_diagnostics_before_exit();
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn report_startup(logs_directory: &std::path::Path, identity: &str, generation: u64) {
    aeris_observability::diagnostic!(
        "Aeris desktop {} started: release={} install_generation={} platform={}-{} pid={}",
        env!("CARGO_PKG_VERSION"),
        identity,
        generation,
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::process::id()
    );
    if let Err(error) =
        aeris_observability::install_panic_hook(logs_directory, identity.to_owned(), generation)
    {
        aeris_observability::diagnostic!("Aeris crash diagnostics could not start: {error}");
    }
}
