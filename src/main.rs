use std::io::Write;
use std::process::ExitCode;

use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use att::cli::{
    Commands, default_tracing_filter, error_data_for_command, execute_cli,
    format_human_error_details, format_human_warnings, mark_cancelled_runs, parse_from_args,
};
use att::error::{EXIT_CANCELLED, EXIT_SUCCESS, JsonEnvelope};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = match parse_from_args(std::env::args_os()) {
        Ok(cli) => cli,
        Err(code) => return ExitCode::from(code as u8),
    };

    init_tracing(cli.quiet, cli.verbose, &cli.command);

    let cancel = CancellationToken::new();
    spawn_signal_listener(cancel.clone());

    let command_name = cli.command.as_str();
    let result = execute_cli(&cli, cancel).await;

    match result {
        Ok(output) => {
            if cli.json {
                let env = JsonEnvelope::success(command_name, output.data, output.warnings);
                match serde_json::to_string(&env) {
                    Ok(line) => println!("{line}"),
                    Err(err) => {
                        eprintln!("failed to serialize JSON response: {err}");
                        return ExitCode::from(1);
                    }
                }
            } else if !cli.quiet {
                if !output.human_text.is_empty() {
                    println!("{}", output.human_text);
                }
                if !output.warnings.is_empty() {
                    let _ = std::io::stdout().flush();
                    for line in format_human_warnings(&output.warnings) {
                        eprintln!("{line}");
                    }
                }
            }
            ExitCode::from(EXIT_SUCCESS as u8)
        }
        Err(err) => {
            if err.exit_code() == EXIT_CANCELLED {
                mark_cancelled_runs(&cli.db);
            }
            if cli.json {
                let data = error_data_for_command(command_name, &err);
                let env = JsonEnvelope::failure(command_name, &err, data, Vec::new());
                match serde_json::to_string(&env) {
                    Ok(line) => println!("{line}"),
                    Err(ser_err) => {
                        eprintln!("failed to serialize JSON error: {ser_err}");
                        return ExitCode::from(1);
                    }
                }
            } else {
                eprintln!("error [{}]: {err}", err.error_code());
                if let Some(details) = err.details() {
                    for line in format_human_error_details(details) {
                        eprintln!("{line}");
                    }
                }
            }
            ExitCode::from(err.exit_code() as u8)
        }
    }
}

fn init_tracing(quiet: bool, verbose: u8, command: &Commands) {
    let level = default_tracing_filter(quiet, verbose, command);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(level));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn spawn_signal_listener(cancel: CancellationToken) {
    tokio::spawn(async move {
        #[cfg(windows)]
        {
            let mut ctrl_break = tokio::signal::windows::ctrl_break().ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    cancel.cancel();
                }
                _ = async {
                    if let Some(ref mut stream) = ctrl_break {
                        let _ = stream.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    cancel.cancel();
                }
            }
        }
        #[cfg(not(windows))]
        {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        }
    });
}
