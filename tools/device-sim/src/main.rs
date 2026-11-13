//! `device-sim` binary: parses arguments, binds the listen address, prints
//! it and serves sessions until killed. See the `device_sim` library docs
//! for the behaviour.

use std::net::TcpListener;
use std::process::ExitCode;

use device_sim::args::{parse_args, Command, USAGE};

fn main() -> ExitCode {
    let cfg = match parse_args(std::env::args().skip(1)) {
        Ok(Command::Run(cfg)) => cfg,
        Ok(Command::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("device-sim: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let listener = match TcpListener::bind(cfg.addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("device-sim: cannot listen on {}: {e}", cfg.addr);
            return ExitCode::FAILURE;
        }
    };
    let shown = listener.local_addr().unwrap_or(cfg.addr);
    println!("device-sim listening on ws://{shown}/ws");
    println!("allowed origins: {}", cfg.allowed_origins.join(", "));
    match device_sim::serve(listener, cfg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("device-sim: {e}");
            ExitCode::FAILURE
        }
    }
}
