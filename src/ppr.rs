use crate::csr::NodeMeta;
use crate::view::GraphView;
use bytemuck::{Pod, Zeroable};
use memmap2::Mmap;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use serde::Serialize;

pub const PPR_MAGIC: [u8; 8] = *b"UKGRPPR1";

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct PprHeader {
    pub watermark_seq: i64,
    pub node_count: u32,
    pub max_score: f32,
    pub magic: [u8; 8],
    pub _reserved: [u8; 8],
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskContributor {
    pub seed_node_id: u32,
    pub hops: u8,
    pub share_pct: f32,
    pub path_node_ids: Vec<u32>,
}

/// Zero-copy memory-mapped risk diffusion scores (`0.0..=100.0`).
pub struct MmapPprScores {
    pub header: PprHeader,
    mmap: Mmap,
}

impl MmapPprScores {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let mmap = unsafe { Mmap::map(&file)? };
        if mmap.len() < std::mem::size_of::<PprHeader>() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "PPR file too small"));
        }
        let header: PprHeader = *bytemuck::from_bytes(&mmap[..std::mem::size_of::<PprHeader>()]);
        if header.magic != PPR_MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid PPR magic"));
        }
        Ok(Self { header, mmap })
    }

    pub fn scores_0_to_100(&self) -> &[f32] {
        let start = std::mem::size_of::<PprHeader>();
        let n = self.header.node_count as usize;
        bytemuck::cast_slice(&self.mmap[start..start + n * 4])
    }

    #[inline]
    pub fn score_0_to_100(&self, node_id: u32) -> f32 {
        let s = self.scores_0_to_100();
        s.get(node_id as usize).copied().unwrap_or(0.0)
    }
}

/// Computes normalized 0..=100 risk diffusion scores over 6 hops from risk-seeded nodes.
pub fn compute_6hop_ppr_scores<G: GraphView>(view: &G) -> Vec<f32> {
    let n = view.node_count() as usize;
    if n == 0 {
        return Vec::new();
    }

    let mut out_deg = vec![0u32; n];
    let mut seeds = vec![0.0f32; n];
    let mut seed_sum = 0.0f64;

    for u in 0..n {
        let uid = u as u32;
        let mut deg = 0u32;
        view.for_each_out(uid, |_dst, _attr| deg += 1);
        out_deg[u] = deg;

        let meta = view.node_meta(uid);
        let mut w = 0.0f32;
        if meta.is_sanctioned() {
            w += 1.0;
        }
        if meta.is_disqualified() {
            w += 0.7;
        }
        if meta.is_insolvent() {
            w += 0.5;
        }
        if w > 0.0 {
            seeds[u] = w;
            seed_sum += w as f64;
        }
    }

    if seed_sum <= 0.0 {
        return vec![0.0; n];
    }

    // Normalize initial restart distribution so total mass = 1.0
    for w in &mut seeds {
        *w = (*w as f64 / seed_sum) as f32;
    }

    let alpha: f32 = 0.25; // Teleport / restart weight toward risk seeds
    let mut rank = seeds.clone();

    for _hop in 0..6 {
        let next: Vec<f32> = (0..n)
            .into_par_iter()
            .map(|v| {
                let vid = v as u32;
                let mut incoming_mass = 0.0f64;
                view.for_each_in(vid, |src, _attr| {
                    let s_deg = out_deg[src as usize];
                    if s_deg > 0 {
                        incoming_mass += (rank[src as usize] as f64) / (s_deg as f64);
                    }
                });
                alpha * seeds[v] + (1.0 - alpha) * (incoming_mass as f32)
            })
            .collect();
        rank = next;
    }

    let max_val = rank.iter().copied().fold(0.0f32, f32::max);
    if max_val <= 0.0 {
        return vec![0.0; n];
    }

    rank.into_iter()
        .map(|v| ((v / max_val) * 100.0).clamp(0.0, 100.0))
        .collect()
}

pub fn write_ppr_file(
    out_path: &Path,
    watermark_seq: i64,
    scores_0_to_100: &[f32],
) -> io::Result<()> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let max_score = scores_0_to_100.iter().copied().fold(0.0f32, f32::max);
let header = PprHeader {
        watermark_seq,
        node_count: scores_0_to_100.len() as u32,
        max_score,
        magic: PPR_MAGIC,
        _reserved: [0u8; 8],
    };

    let tmp_path = out_path.with_extension("bin.tmp");
    {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp_path)?);
        w.write_all(bytemuck::bytes_of(&header))?;
        w.write_all(bytemuck::cast_slice(scores_0_to_100))?;
        w.flush()?;
    }
    fs::rename(&tmp_path, out_path)?;
    Ok(())
}

/// Traces incoming paths up to `max_hops` (default 6) from `target` to high-risk seed nodes,
/// returning ranked contributors with exact `path_node_ids` ordered `seed -> ... -> target`.
pub fn explain_top_contributors<G: GraphView>(
    view: &G,
    target: u32,
    max_hops: u8,
    limit: usize,
) -> Vec<RiskContributor> {
    let limit = limit.max(1);
    let max_h = max_hops.clamp(1, 6);

    // Reverse BFS from `target` along incoming edges `src -> curr`
    let mut visited_dist: FxHashMap<u32, u8> = FxHashMap::default();
    let mut parent: FxHashMap<u32, u32> = FxHashMap::default();
    let mut queue = VecDeque::new();

    visited_dist.insert(target, 0);
    queue.push_back((target, 0u8));

    let mut raw_hits: Vec<(u32, u8, f32)> = Vec::new();

    while let Some((curr, dist)) = queue.pop_front() {
        if dist >= max_h {
            continue;
        }
        let next_dist = dist + 1;
        view.for_each_in(curr, |src, _attr| {
            let meta = view.node_meta(src);
            if meta.is_supernode() && dist >= 2 {
                return; // Suppress virtual-office fan-out past 2 hops
            }
            if !visited_dist.contains_key(&src) {
                visited_dist.insert(src, next_dist);
                parent.insert(src, curr);
                queue.push_back((src, next_dist));

                let weight = seed_weight(meta);
                if weight > 0.0 {
                    // Attenuate by distance so closer risk nodes score higher
                    let score = weight / (next_dist as f32);
                    raw_hits.push((src, next_dist, score));
                }
            }
        });
    }

    if raw_hits.is_empty() {
        return Vec::new();
    }

    raw_hits.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    raw_hits.truncate(limit);

    let total_weight: f32 = raw_hits.iter().map(|h| h.2).sum::<f32>().max(f32::EPSILON);

    raw_hits
        .into_iter()
        .map(|(seed, hops, score)| {
            let mut path = vec![seed];
            let mut cursor = seed;
            while cursor != target {
                if let Some(&nxt) = parent.get(&cursor) {
                    path.push(nxt);
                    cursor = nxt;
                } else {
                    break;
                }
            }
            RiskContributor {
                seed_node_id: seed,
                hops,
                share_pct: (score / total_weight) * 100.0,
                path_node_ids: path,
            }
        })
        .collect()
}

#[inline]
fn seed_weight(meta: NodeMeta) -> f32 {
    let mut w = 0.0f32;
    if meta.is_sanctioned() {
        w += 1.0;
    }
    if meta.is_disqualified() {
        w += 0.7;
    }
    if meta.is_insolvent() {
        w += 0.5;
    }
    w
}