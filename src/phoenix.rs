use crate::csr::{NodeMeta, PackedEdgeAttr};
use crate::view::GraphView;

#[derive(Clone, Debug, PartialEq)]
pub struct PhoenixChain {
    pub ancestor_company_id: u32,
    pub hops: u8,
    pub boosted_score: f32,
    pub path_node_ids: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhoenixReport {
    pub distinct_distressed_ancestors: usize,
    pub chains: Vec<PhoenixChain>,
}

/// Detects 4-to-6 hop chains connecting `target_company` to distressed/insolvent companies.
pub fn detect_phoenix_chains<G: GraphView>(
    view: &G,
    target_company: u32,
    max_hops: u8,
    limit: usize,
) -> PhoenixReport {
    let max_h = max_hops.clamp(4, 6);
    let mut chains: Vec<PhoenixChain> = Vec::new();
    let mut stack: Vec<u32> = vec![target_company];

    fn dfs<G: GraphView>(
        view: &G,
        target: u32,
        curr: u32,
        depth: u8,
        max_h: u8,
        continuity_hits: u8,
        last_to_year: Option<u16>,
        stack: &mut Vec<u32>,
        out: &mut Vec<PhoenixChain>,
    ) {
        if depth >= max_h {
            return;
        }
        let next_depth = depth + 1;

        view.for_each_in(curr, |prev, attr: PackedEdgeAttr| {
            if stack.contains(&prev) {
                return;
            }
            let prev_meta = view.node_meta(prev);
            if prev_meta.is_supernode() && next_depth > 2 {
                return;
            }

            let prev_year = attr.from_year_opt().or_else(|| attr.to_year_opt());
            let mut next_cont = continuity_hits;
            if let (Some(curr_end), Some(p_yr)) = (last_to_year, prev_year) {
                if p_yr <= curr_end && curr_end.saturating_sub(p_yr) <= 5 {
                    next_cont = next_cont.saturating_add(1);
                }
            }

            stack.push(prev);

            if next_depth >= 4
                && prev != target
                && prev_meta.kind() == NodeMeta::KIND_COMPANY
                && prev_meta.is_insolvent()
            {
                let base = 1.0f32 + (next_cont as f32) * 0.35;
                let hop_decay = 1.0f32 / (1.0f32 + 0.08 * (next_depth as f32 - 4.0));
                out.push(PhoenixChain {
                    ancestor_company_id: prev,
                    hops: next_depth,
                    boosted_score: (base * hop_decay * 100.0).round() / 100.0,
                    path_node_ids: stack.iter().copied().rev().collect(),
                });
            }

            dfs(
                view,
                target,
                prev,
                next_depth,
                max_h,
                next_cont,
                attr.to_year_opt().or(attr.from_year_opt()),
                stack,
                out,
            );

            stack.pop();
        });
    }

    dfs(
        view,
        target_company,
        target_company,
        0,
        max_h,
        0,
        None,
        &mut stack,
        &mut chains,
    );

    chains.sort_by(|a, b| {
        b.boosted_score
            .total_cmp(&a.boosted_score)
            .then_with(|| a.hops.cmp(&b.hops))
    });
    chains.truncate(limit.max(1));

    let mut distinct = Vec::new();
    for ch in &chains {
        if !distinct.contains(&ch.ancestor_company_id) {
            distinct.push(ch.ancestor_company_id);
        }
    }

    PhoenixReport {
        distinct_distressed_ancestors: distinct.len(),
        chains,
    }
}