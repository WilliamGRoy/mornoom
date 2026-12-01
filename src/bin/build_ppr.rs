use anyhow::{Context, Result};
use clap::Parser;
use mornoom::csr::MmapCsr;
use mornoom::ppr::{compute_6hop_ppr_scores, write_ppr_file, MmapPprScores};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(about = "Compute 6-hop PPR risk diffusion scores from graph.csr and emit zero-copy ppr.bin")]
struct Args {
    /// Input MmapCsr binary produced by ingest_ch
    #[arg(long, default_value = "./dev-data/snapshots/dev/graph.csr")]
    csr: PathBuf,

    /// Output MmapPprScores binary
    #[arg(long, default_value = "./dev-data/snapshots/dev/ppr.bin")]
    out_ppr: PathBuf,

    /// Snapshot watermark sequence stored in PprHeader
    #[arg(long, default_value_t = 0)]
    watermark_seq: i64,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let t0 = Instant::now();

    let csr = MmapCsr::open(&args.csr)
        .with_context(|| format!("opening CSR at {}", args.csr.display()))?;

    let scores = compute_6hop_ppr_scores(&csr);
    let non_zero = scores.iter().filter(|s| **s > 0.0).count();

    write_ppr_file(&args.out_ppr, args.watermark_seq, &scores)
        .with_context(|| format!("writing PPR scores to {}", args.out_ppr.display()))?;

    let ppr = MmapPprScores::open(&args.out_ppr)
        .with_context(|| format!("verifying PPR binary at {}", args.out_ppr.display()))?;

    let mut top: Vec<(u32, f32)> = ppr
        .scores_0_to_100()
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(id, s)| (s > 0.0).then_some((id as u32, s)))
        .collect();
    top.sort_by(|a, b| b.1.total_cmp(&a.1));
    top.truncate(5);

    eprintln!(
        "[build_ppr done in {:.2}s] out={} | nodes={} | non_zero={} | max_score={:.2}",
        t0.elapsed().as_secs_f64(),
        args.out_ppr.display(),
        ppr.header.node_count,
        non_zero,
        ppr.header.max_score
    );
    eprintln!("[Verify MmapPprScores] top 5 (node_id, score): {top:?}");

    Ok(())
}