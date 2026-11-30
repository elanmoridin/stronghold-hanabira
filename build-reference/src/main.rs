//! Build `reference.db` (SQLite + FTS5) from the seed JSON files.
//! Phase 4 step 2 — CLI skeleton only; the actual builder lands next session.

use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "hanabira-build-reference",
    about = "Build reference.db from seed JSON (replaces the 7 seed scripts)"
)]
struct Args {
    /// Directory containing the seed JSON files (backend/express/json_data)
    #[arg(long)]
    seed_dir: Option<std::path::PathBuf>,

    /// Output path for reference.db
    #[arg(long)]
    out: Option<std::path::PathBuf>,
}

fn main() {
    let args = Args::parse();
    println!(
        "hanabira-build-reference stub: builder not implemented yet (Phase 4 step 2). seed_dir={:?} out={:?}",
        args.seed_dir, args.out
    );
}
