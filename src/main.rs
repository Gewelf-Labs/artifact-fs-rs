use std::process::ExitCode;

fn main() -> ExitCode {
    let code = artifact_fs::cli::run(
        std::env::args_os().skip(1),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    );
    ExitCode::from(code.clamp(0, 255) as u8)
}
