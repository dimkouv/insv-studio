mod export;
mod inspect;
mod stitch;
mod trim;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "insv", about = "Insta360 .insv tools (part of INSV Studio)", version = insv::VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print tracks, trailer records, metadata, calibration and IMU stats.
    Inspect {
        file: PathBuf,
        /// Also dump the raw metadata protobuf.
        #[arg(long)]
        raw_meta: bool,
    },
    /// Stitch a single frame to an equirectangular image (CPU reference path).
    Stitch {
        file: PathBuf,
        /// Time in seconds.
        #[arg(short, long, default_value_t = 0.0)]
        time: f64,
        /// Output width; height is half of it.
        #[arg(short, long, default_value_t = 3840)]
        width: u32,
        #[arg(short, long, default_value = "stitched.jpg")]
        out: PathBuf,
    },
    /// Losslessly cut segments into separate .insv files (still editable in Insta360 Studio).
    Trim {
        file: PathBuf,
        /// Segment as START-END in seconds or m:ss (e.g. 12.5-20, 1:05-1:30). Repeatable.
        #[arg(short, long = "range", required = true)]
        ranges: Vec<String>,
        /// Output directory (default: "trimmed" next to the input).
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Render videos (9:16, or 16:9 with --wide): one per segment, joined with --merge. Without -r, the segments marked in the app.
    Export(export::Args),
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Inspect { file, raw_meta } => inspect::run(&file, raw_meta),
        Command::Stitch { file, time, width, out } => stitch::run(&file, time, width, &out),
        Command::Trim { file, ranges, out } => trim::run(&file, &ranges, out),
        Command::Export(args) => export::run(args),
    }
}
