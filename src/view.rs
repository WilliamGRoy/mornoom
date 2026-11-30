use crate::csr::{MmapCsr, NodeMeta, PackedEdgeAttr};
use crate::overlay::DeltaOverlay;

/// Zero-allocation traversal view over a snapshot plus optional live overlay.
pub trait GraphView: Sync {
    fn node_count(&self) -> u32;
    fn node_meta(&self, u: u32) -> NodeMeta;

    /// Visits every active outgoing edge `(dst, attr)` from `u`.
    fn for_each_out<F>(&self, u: u32, f: F)
    where
        F: FnMut(u32, PackedEdgeAttr);

    /// Visits every active incoming edge `(src, attr)` into `u`.
    fn for_each_in<F>(&self, u: u32, f: F)
    where
        F: FnMut(u32, PackedEdgeAttr);
}

impl GraphView for MmapCsr {
    #[inline]
    fn node_count(&self) -> u32 {
        self.header.node_count
    }

    #[inline]
    fn node_meta(&self, u: u32) -> NodeMeta {
        self.node_meta()[u as usize]
    }

    #[inline]
    fn for_each_out<F>(&self, u: u32, mut f: F)
    where
        F: FnMut(u32, PackedEdgeAttr),
    {
        let (targets, attrs) = self.out_edges(u);
        for (&dst, &attr) in targets.iter().zip(attrs.iter()) {
            f(dst, attr);
        }
    }

    #[inline]
    fn for_each_in<F>(&self, u: u32, mut f: F)
    where
        F: FnMut(u32, PackedEdgeAttr),
    {
        let (sources, attrs) = self.in_edges(u);
        for (&src, &attr) in sources.iter().zip(attrs.iter()) {
            f(src, attr);
        }
    }
}

/// Combines immutable `MmapCsr` with live `DeltaOverlay` mutations.
pub struct LiveGraphView<'a> {
    pub csr: &'a MmapCsr,
    pub overlay: &'a DeltaOverlay,
}

impl<'a> LiveGraphView<'a> {
    pub fn new(csr: &'a MmapCsr, overlay: &'a DeltaOverlay) -> Self {
        Self { csr, overlay }
    }

    fn base_or_extra_meta(&self, u: u32) -> NodeMeta {
        let base_n = self.csr.node_count() as u32;
        if u < base_n {
            self.csr.node_meta()[u as usize]
        } else {
            let idx = (u - base_n) as usize;
            self.overlay.extra_node_meta.get(idx).copied().unwrap_or_default()
        }
    }
}

impl<'a> GraphView for LiveGraphView<'a> {
    #[inline]
    fn node_count(&self) -> u32 {
        self.csr.node_count() as u32 + self.overlay.extra_node_meta.len() as u32
    }

    #[inline]
    fn node_meta(&self, u: u32) -> NodeMeta {
        let base = self.base_or_extra_meta(u);
        let mut flags = base.flags();
        if let Some(&(clear_mask, set_mask)) = self.overlay.node_flag_deltas.get(&u) {
            flags = (flags & !clear_mask) | set_mask;
        }
        NodeMeta::new(base.kind(), flags, base.degree())
    }

    #[inline]
    fn for_each_out<F>(&self, u: u32, mut f: F)
    where
        F: FnMut(u32, PackedEdgeAttr),
    {
        if (u as usize) < self.csr.node_count() {
            let (start, targets, attrs) = self.csr.out_slice_with_base(u);
            for (i, (&dst, &attr)) in targets.iter().zip(attrs.iter()).enumerate() {
                let slot = start + i as u32;
                if !self.overlay.deleted_out_edges.contains(slot) {
                    f(dst, attr);
                }
            }
        }
        if let Some(extras) = self.overlay.extra_out_edges.get(&u) {
            for &(dst, attr) in extras {
                f(dst, attr);
            }
        }
    }

    #[inline]
    fn for_each_in<F>(&self, u: u32, mut f: F)
    where
        F: FnMut(u32, PackedEdgeAttr),
    {
        if (u as usize) < self.csr.node_count() {
            let (sources, attrs) = self.csr.in_edges(u);
            for (&src, &attr) in sources.iter().zip(attrs.iter()) {
                // Check if `(src -> u)` was tombstoned in `deleted_out_edges`
                let (src_start, src_targets, _) = self.csr.out_slice_with_base(src);
                let is_deleted = src_targets
                    .binary_search(&u)
                    .ok()
                    .is_some_and(|pos| self.overlay.deleted_out_edges.contains(src_start + pos as u32));
                if !is_deleted {
                    f(src, attr);
                }
            }
        }
        if let Some(extras) = self.overlay.extra_in_edges.get(&u) {
            for &(src, attr) in extras {
                f(src, attr);
            }
        }
    }
}