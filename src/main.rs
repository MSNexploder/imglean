mod artifacts;
mod avif;
mod cli;
mod controller;
mod diagnostics;
mod image;
mod input;
mod jpeg;
mod limits;
mod output;
mod png;
mod process;
mod strategy;
mod webp;
mod worker;

use std::io::{self, Write};

fn main() {
    let arguments = std::env::args_os().collect::<Vec<_>>();
    if let Some(status) = worker::try_run(&arguments) {
        std::process::exit(status);
    }

    let status = match cli::parse(arguments) {
        Ok(cli::Parsed::Print(message)) => write_message(io::stdout().lock(), message, 0),
        Ok(cli::Parsed::Run(arguments)) => {
            #[cfg(unix)]
            if let Err(error) = process::install_interrupt_handler() {
                eprintln!("imglean: cannot monitor interrupts: {error}");
                std::process::exit(1);
            }
            let status = controller::run(arguments, io::stdout().lock(), io::stderr().lock());
            process::interrupt_status().unwrap_or(status)
        }
        Err(error) => {
            let message = format!(
                "imglean: {}\nTry 'imglean --help' for usage.\n",
                error.message()
            );
            write_message(io::stderr().lock(), &message, 2)
        }
    };

    std::process::exit(status);
}

fn write_message(mut writer: impl Write, message: &str, success_status: i32) -> i32 {
    if writer
        .write_all(message.as_bytes())
        .and_then(|()| writer.flush())
        .is_ok()
    {
        success_status
    } else {
        1
    }
}
