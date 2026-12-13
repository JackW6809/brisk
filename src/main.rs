//! Brisk with no plugins. See `brisk::run` for the command line.

fn main() -> anyhow::Result<()> {
    brisk::run(vec![])
}
