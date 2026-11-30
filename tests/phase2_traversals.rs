use mornoom::csr::{build_csr_file, MmapCsr, NodeMeta, PackedEdgeAttr};
use mornoom::overlay::DeltaOverlay;
use mornoom::phoenix::detect_phoenix_chains;
use mornoom::ppr::explain_top_contributors;
use mornoom::view::{GraphView, LiveGraphView};
use tempfile::tempdir;

/// Helper that finds the exact CSR outgoing slot (`out_base + idx`) for `(src -> dst)`
/// so tests can apply `DeltaOverlay::tombstone_out_edge(slot)` deterministically.
fn find_out_slot(csr: &MmapCsr, src: u32, dst: u32) -> u32 {
    let (base, targets, _) = csr.out_slice_with_base(src);
    let pos = targets
        .iter()
        .position(|&t| t == dst)
        .unwrap_or_else(|| panic!("expected outgoing edge {src} -> {dst} in CSR"));
    base + pos as u32
}

#[test]
fn overlay_tombstone_and_disqualified_flip_affect_contributors() {
    // Topology:
    //   0: Company A (target)
    //   1: Person X (initially clean; becomes FLAG_DISQUALIFIED via overlay)
    //   2: Person Y (initially FLAG_DISQUALIFIED; edge 2 -> 0 is tombstoned via overlay)
    //
    // Directed edges (src -> dst):
    //   1 -> 0 (officer_of)
    //   2 -> 0 (officer_of)
    let dir = tempdir().unwrap();
    let csr_path = dir.path().join("contributors.csr");

    let meta = vec![
        NodeMeta::new(NodeMeta::KIND_COMPANY, NodeMeta::FLAG_ACTIVE, 0),
        NodeMeta::new(NodeMeta::KIND_PERSON, 0, 0),
        NodeMeta::new(NodeMeta::KIND_PERSON, NodeMeta::FLAG_DISQUALIFIED, 0),
    ];

    let e_x = PackedEdgeAttr::new(
        PackedEdgeAttr::KIND_OFFICER_OF,
        PackedEdgeAttr::FLAG_ACTIVE,
        100,
        120, // 2020
        0,
    );
    let e_y = PackedEdgeAttr::new(
        PackedEdgeAttr::KIND_OFFICER_OF,
        PackedEdgeAttr::FLAG_ACTIVE,
        100,
        121, // 2021
        0,
    );

    build_csr_file(&csr_path, 3, 100, meta, &[(1, 0, e_x), (2, 0, e_y)]).unwrap();
    let csr = MmapCsr::open(&csr_path).unwrap();

    // Baseline (no overlay): only Person Y (node 2) is disqualified at 1 hop.
    let base_contribs = explain_top_contributors(&csr, 0, 6, 6);
    assert_eq!(base_contribs.len(), 1);
    assert_eq!(base_contribs[0].seed_node_id, 2);
    assert_eq!(base_contribs[0].hops, 1);
    assert_eq!(base_contribs[0].path_node_ids, vec![2, 0]);
    assert!((base_contribs[0].share_pct - 100.0).abs() < 1e-4);

    // Apply live overlay:
    // 1. Tombstone edge (2 -> 0) so Person Y no longer links to Company A.
    // 2. Flip FLAG_DISQUALIFIED on Person X (node 1).
    let mut overlay = DeltaOverlay::new(100, csr.node_count());
    let slot_2_to_0 = find_out_slot(&csr, 2, 0);
    overlay.tombstone_out_edge(slot_2_to_0);
    overlay.set_node_flags(1, NodeMeta::FLAG_DISQUALIFIED, 0);

    let live = LiveGraphView::new(&csr, &overlay);

    // Verify tombstone hides incoming edge 2 -> 0 and exposes flag flip on node 1.
    let in_to_0: Vec<u32> = {
        let mut v = Vec::new();
        live.for_each_in(0, |src, _| v.push(src));
        v
    };
    assert_eq!(in_to_0, vec![1]);
    assert!(live.node_meta(1).is_disqualified());

    // Assert exact contributor output after overlay mutations.
    let live_contribs = explain_top_contributors(&live, 0, 6, 6);
    assert_eq!(live_contribs.len(), 1);
    assert_eq!(live_contribs[0].seed_node_id, 1);
    assert_eq!(live_contribs[0].hops, 1);
    assert_eq!(live_contribs[0].path_node_ids, vec![1, 0]);
    assert!((live_contribs[0].share_pct - 100.0).abs() < 1e-4);
}


#[test]
fn detect_phoenix_chains_4_to_6_hops_and_continuity() {
    // Forward edges (src -> dst) so walking incoming edges (`for_each_in`)
    // backwards from target (4) reaches insolvent ancestor (0) in 4 hops:
    //   0 -> 1 (2016..2019 => offsets 116..119)
    //   1 -> 2 (2020..2023 => offsets 120..123; 2019 -> 2020 is 1-yr continuity)
    //   2 -> 3 (2021..0    => offsets 121..0)
    //   3 -> 4 (2022..0    => offsets 122..0)
    //
    // Reverse walk from 4: 4 <- 3 <- 2 <- 1 <- 0 (depth = 4, ancestor = 0)
    // Reversed path_node_ids = [0, 1, 2, 3, 4] (4 hops).
    let dir = tempdir().unwrap();
    let csr_path = dir.path().join("phoenix.csr");

    let meta = vec![
        NodeMeta::new(NodeMeta::KIND_COMPANY, NodeMeta::FLAG_INSOLVENT, 0),
        NodeMeta::new(NodeMeta::KIND_PERSON, NodeMeta::FLAG_ACTIVE, 0),
        NodeMeta::new(NodeMeta::KIND_COMPANY, NodeMeta::FLAG_ACTIVE, 0),
        NodeMeta::new(NodeMeta::KIND_ADDRESS, 0, 0),
        NodeMeta::new(NodeMeta::KIND_COMPANY, NodeMeta::FLAG_ACTIVE, 0),
    ];

    let e_0_1 = PackedEdgeAttr::new(
        PackedEdgeAttr::KIND_OFFICER_OF,
        0,
        100,
        116, // 2016
        119, // 2019
    );
    let e_1_2 = PackedEdgeAttr::new(
        PackedEdgeAttr::KIND_OFFICER_OF,
        PackedEdgeAttr::FLAG_ACTIVE,
        100,
        120, // 2020
        123, // 2023
    );
    let e_2_3 = PackedEdgeAttr::new(
        PackedEdgeAttr::KIND_REGISTERED_AT,
        PackedEdgeAttr::FLAG_ACTIVE,
        100,
        121, // 2021
        0,
    );
    let e_3_4 = PackedEdgeAttr::new(
        PackedEdgeAttr::KIND_REGISTERED_AT,
        PackedEdgeAttr::FLAG_ACTIVE,
        100,
        122, // 2022
        0,
    );

    build_csr_file(
        &csr_path,
        5,
        200,
        meta,
        &[(0, 1, e_0_1), (1, 2, e_1_2), (2, 3, e_2_3), (3, 4, e_3_4)],
    )
    .unwrap();

    let csr = MmapCsr::open(&csr_path).unwrap();
    let report = detect_phoenix_chains(&csr, 4, 6, 8);

    assert_eq!(report.distinct_distressed_ancestors, 1);
    assert_eq!(report.chains.len(), 1);

    let chain = &report.chains[0];
    assert_eq!(chain.ancestor_company_id, 0);
    assert_eq!(chain.hops, 4);
    assert_eq!(chain.path_node_ids, vec![0, 1, 2, 3, 4]);
    assert!(chain.boosted_score >= 1.0);
}