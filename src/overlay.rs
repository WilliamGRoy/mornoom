use crate::csr::{NodeMeta, PackedEdgeAttr};
use roaring::RoaringBitmap;
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DynamicEdge {
    pub src: u32,
    pub dst: u32,
    pub attr: PackedEdgeAttr,
}

/// Live in-memory mutations layered on top of an immutable `MmapCsr` snapshot.
#[derive(Debug, Default)]
pub struct DeltaOverlay {
    pub last_applied_seq: i64,
    /// CSR outgoing edge indices (`out_offset + i`) marked as tombstoned/deleted.
    pub deleted_out_edges: RoaringBitmap,
    /// Per-node flag delta: `(clear_mask, set_mask)` applied over base `NodeMeta::flags()`.
    pub node_flag_deltas: FxHashMap<u32, (u32, u32)>,
    /// Extra nodes allocated after snapshot build (IDs start at `base_node_count`).
    pub extra_node_meta: Vec<NodeMeta>,
    pub extra_key_to_id: FxHashMap<(u8, String), u32>,
    /// Extra directed edges added since snapshot build.
    pub extra_out_edges: FxHashMap<u32, Vec<(u32, PackedEdgeAttr)>>,
    pub extra_in_edges: FxHashMap<u32, Vec<(u32, PackedEdgeAttr)>>,
}

impl DeltaOverlay {
pub fn new(watermark_seq: i64, _base_node_count: usize) -> Self {
        Self {
            last_applied_seq: watermark_seq,
            deleted_out_edges: RoaringBitmap::new(),
            node_flag_deltas: FxHashMap::default(),
            extra_node_meta: Vec::new(),
            extra_key_to_id: FxHashMap::default(),
            extra_out_edges: FxHashMap::default(),
            extra_in_edges: FxHashMap::default(),
        }
    }

    pub fn tombstone_out_edge(&mut self, csr_out_slot: u32) {
        self.deleted_out_edges.insert(csr_out_slot);
    }

    pub fn set_node_flags(&mut self, node_id: u32, set_mask: u32, clear_mask: u32) {
        let entry = self.node_flag_deltas.entry(node_id).or_insert((0, 0));
        entry.0 = (entry.0 | clear_mask) & !set_mask;
        entry.1 = (entry.1 | set_mask) & !clear_mask;
    }

    pub fn ensure_extra_node(&mut self, base_node_count: u32, kind: u8, key: &str, flags: u32) -> u32 {
        let map_key = (kind, key.to_string());
        if let Some(&existing) = self.extra_key_to_id.get(&map_key) {
            self.set_node_flags(existing, flags, 0);
            return existing;
        }
        let id = base_node_count + self.extra_node_meta.len() as u32;
        self.extra_node_meta.push(NodeMeta::new(kind, flags, 0));
        self.extra_key_to_id.insert(map_key, id);
        id
    }

    pub fn add_edge(&mut self, src: u32, dst: u32, attr: PackedEdgeAttr) {
        self.extra_out_edges.entry(src).or_default().push((dst, attr));
        self.extra_in_edges.entry(dst).or_default().push((src, attr));
    }
}

/// Lock-free atomic cursor shared by background tailers to track latest observed `graph_delta_log.seq`.
#[derive(Debug, Default)]
pub struct AtomicSeqWatermark(AtomicU32);

impl AtomicSeqWatermark {
    pub fn store_low32(&self, seq: i64) {
        self.0.store(seq.max(0) as u32, Ordering::Release);
    }

    pub fn load_low32(&self) -> u32 {
        self.0.load(Ordering::Acquire)
    }
}