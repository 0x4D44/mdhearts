#![cfg_attr(all(not(test), windows), windows_subsystem = "windows")]
#![cfg_attr(windows, deny(warnings))]

use std::backtrace::Backtrace;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Once;
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
#[cfg(windows)]
use windows::core::{PCWSTR, w};

mod bot;
mod cli;
mod controller;
mod dataset;
mod debug;
mod endgame_export;
mod platform;
mod telemetry;

fn write_panic_log(entry: &str) -> Option<PathBuf> {
    let primary = current_log_path();
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&primary)
        && writeln!(file, "{entry}").is_ok()
    {
        return Some(primary);
    }
    let fallback = PathBuf::from("mdhearts-panic.log");
    if fallback != primary
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&fallback)
        && writeln!(file, "{entry}").is_ok()
    {
        return Some(fallback);
    }
    None
}

#[cfg(windows)]
fn install_panic_hook() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let thread = std::thread::current();
            let thread_name = thread.name().unwrap_or("unknown");
            let mut message = format!("Thread '{thread_name}' panicked");
            if let Some(loc) = info.location() {
                message.push_str(&format!(
                    " at {}:{}:{}",
                    loc.file(),
                    loc.line(),
                    loc.column()
                ));
            }
            let detail = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                String::from("(no panic payload)")
            };
            let backtrace = Backtrace::force_capture();
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let entry = format!(
                "[{secs}.{nanos:09}] {message}\n{detail}\n{backtrace}",
                secs = timestamp.as_secs(),
                nanos = timestamp.subsec_nanos(),
            );
            let display = match write_panic_log(&entry) {
                Some(log_path) => format!(
                    "{message}\n\n{detail}\n\nDetails saved to: {}",
                    log_path.display()
                ),
                None => format!("{message}\n\n{detail}\n\nFailed to write panic log."),
            };
            let wide: Vec<u16> = display.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                MessageBoxW(
                    Some(HWND::default()),
                    PCWSTR(wide.as_ptr()),
                    w!("MDHearts Panic"),
                    MB_ICONERROR | MB_OK,
                );
            }
        }));
    });
}

#[cfg(not(windows))]
fn install_panic_hook() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let current = std::thread::current();
            let thread_name = current.name().unwrap_or("unknown");
            let mut message = format!("Thread '{thread_name}' panicked");
            if let Some(loc) = info.location() {
                message.push_str(&format!(
                    " at {}:{}:{}",
                    loc.file(),
                    loc.line(),
                    loc.column()
                ));
            }
            let detail = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                String::from("(no panic payload)")
            };
            let backtrace = Backtrace::force_capture();
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let entry = format!(
                "[{secs}.{nanos:09}] {message}\n{detail}\n{backtrace}",
                secs = timestamp.as_secs(),
                nanos = timestamp.subsec_nanos(),
            );
            match write_panic_log(&entry) {
                Some(log_path) => eprintln!(
                    "{message}\n\n{detail}\n\nDetails saved to: {}",
                    log_path.display()
                ),
                None => eprintln!("{message}\n\n{detail}\n\nFailed to write panic log."),
            }
        }));
    });
}
fn current_log_path() -> PathBuf {
    match std::env::current_exe() {
        Ok(mut exe) => {
            exe.set_file_name("mdhearts-panic.log");
            exe
        }
        Err(_) => PathBuf::from("mdhearts-panic.log"),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    install_panic_hook();
    match cli::run_cli() {
        Ok(cli::CliOutcome::Handled) => Ok(()),
        Ok(cli::CliOutcome::NotHandled) => {
            #[cfg(windows)]
            {
                platform::run()?;
            }
            #[cfg(not(windows))]
            {
                platform::run()?;
            }
            Ok(())
        }
        Err(err) => {
            cli::show_error_box(&format!("{}", err));
            std::process::exit(1);
        }
    }
}
