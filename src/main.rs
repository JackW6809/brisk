//! Brisk with no plugins. See `brisk::run` for the command line.

// A Windows build opens no console window; `brisk::run` joins the terminal
// it was started from, so the subcommands can still print.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    brisk::run(vec![])
}
