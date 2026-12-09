use normie_bench::{CliAction, format_human_report, parse_cli_args, run_bench};
use std::process::ExitCode;

fn print_help() {
    println!(
        "normie-bench — 100k-message performance benchmark and budget checker\n\n\
         USAGE:\n\
         \tnormie-bench [OPTIONS]\n\n\
         OPTIONS:\n\
         \t--db <path>                  SQLite store path (default: bench/.fixtures/store-100k.sqlite)\n\
         \t--smoke                      Run against an in-temp seeded synthetic store (CI mode)\n\
         \t--generate-synthetic <path>  Seed a synthetic SQLite store at <path> and benchmark a copy\n\
         \t--messages <count>           Synthetic message count (default: 1500)\n\
         \t--cold-start-iters <n>       Number of cold-start iterations\n\
         \t--json                       Emit JSON report to stdout\n\
         \t-h, --help                   Show this help"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let action = match parse_cli_args(&args) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("[normie-bench] error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let tag = match action {
        CliAction::Help => {
            print_help();
            return ExitCode::SUCCESS;
        }
        CliAction::Run(tag) => tag,
    };

    let config = tag.into_config();
    let json_output = config.json;
    let report = match run_bench(&config) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("[normie-bench] FAILED: {err}");
            return ExitCode::FAILURE;
        }
    };

    if json_output {
        match report.to_json_pretty() {
            Ok(json) => println!("{json}"),
            Err(err) => {
                eprintln!("[normie-bench] failed to serialize json: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("{}", format_human_report(&report));
    }

    if report.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
