#[cfg(windows)]
mod codex_args;

fn main() -> std::process::ExitCode {
    let mut input = std::env::args_os().skip(1).peekable();
    #[cfg(windows)]
    if input.peek().is_some_and(|a| a == "--codex-cmd") {
        return match codex_args::args() {
            Ok(args) => fastfs::run_cli(&args).into(),
            Err(e) => {
                eprintln!("fastfs: {e}");
                2.into()
            }
        };
    }
    let args = input
        .map(|a| a.into_string())
        .collect::<Result<Vec<_>, _>>();
    match args {
        Ok(args) => fastfs::run_cli(&args).into(),
        Err(_) => {
            eprintln!("fastfs: argument is not valid Unicode");
            2.into()
        }
    }
}
