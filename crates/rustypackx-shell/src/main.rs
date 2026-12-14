//! `rustypackx-shell`: command line interface, compatible with `repackinator.shell`.

mod actions;
mod context_menu;
mod opts;

use opts::{Opt, OptionError, flag, value};

const CONTRIBUTORS: &str = "HoRnEyDvL, Hazeno, Rocky5, navi, Fredr1kh, Natetronn, Incursion64, Zatchbot, Team Cerbios";
const EXE: &str = "rustypackx-shell";

const GLOBAL: [Opt; 3] = [
    value(
        &["a", "action"],
        "Action (Pack, Repack, Convert, Extract, Compare, Info, Checksum, XbeInfo, Register, Unregister)",
    ),
    flag(&["h", "help"], "show help"),
    flag(&["w", "wait"], "Wait on exit"),
];

fn banner() {
    println!("RustyPackX {}", rustypackx_core::VERSION);
    println!("Repackinator originally coded by EqUiNoX - Team Resurgent, original xbox utility.");
    println!("Rust port by MadMerlyn - Team Madmen.");
    println!("Credits go to {CONTRIBUTORS}.");
    println!();
}

fn main_help() {
    banner();
    println!("Usage: {EXE} -a=<action> [options]+\n");
    println!("Available Actions:\n");
    for action in actions::actions() {
        println!("  {:<15} {}", action.name, action.summary);
    }
    println!("\nGlobal Options:\n");
    print!("{}", opts::describe(&GLOBAL));
    println!("\nFor detailed help on a specific action, use:");
    println!("  {EXE} -a=<action> -h\n");
    println!("Examples:");
    println!("  {EXE} -a=pack -h          Show help for Pack action");
    println!("  {EXE} -a=convert -h        Show help for Convert action");
    println!("  {EXE} -a=repack -h         Show help for Repack action");
}

fn action_help(action: &actions::Action) {
    banner();
    println!("Usage: {EXE} --action={} [options]+\n", action.name);
    print!("{}", opts::describe(action.options));
}

fn show_error(error: &OptionError, action: Option<&actions::Action>) {
    println!("RustyPackX: {}", error.0);
    match action {
        Some(action) => {
            println!("\nShowing help for '{}' action:\n", action.name);
            action_help(action);
        }
        None => println!("Try `{EXE} --help' for more information."),
    }
}

/// "Press any key" when `-w` was given (used by the Explorer context menu).
pub fn wait_for_key(wait: bool) {
    if !wait {
        return;
    }
    print!("\nPress any key to continue.");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    #[cfg(windows)]
    {
        unsafe extern "C" {
            fn _getch() -> i32;
        }
        // SAFETY: _getch has no preconditions; it blocks until a key is pressed.
        unsafe { _getch() };
    }
    #[cfg(not(windows))]
    {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}

fn run(args: &[String]) -> i32 {
    let global = match opts::parse(args, &GLOBAL) {
        Ok(g) => g,
        Err(e) => {
            show_error(&e, None);
            return 1;
        }
    };
    let wait = global.flag("w");
    let name = global.get("a");
    if name.is_empty() {
        main_help();
        wait_for_key(wait);
        return 0;
    }
    let all = actions::actions();
    let Some(action) = all.iter().find(|a| a.name.eq_ignore_ascii_case(&name)) else {
        show_error(&OptionError(format!("Action '{name}' is not valid. Use -h to see available actions.")), None);
        wait_for_key(wait);
        return 1;
    };

    let code = match opts::parse(args, action.options) {
        Ok(parsed) if parsed.flag("h") => {
            action_help(action);
            0
        }
        Ok(parsed) => match (action.run)(&parsed) {
            Ok(code) => code,
            Err(e) => {
                show_error(&e, Some(action));
                1
            }
        },
        Err(e) => {
            show_error(&e, Some(action));
            1
        }
    };
    wait_for_key(wait);
    code
}
