use bytemuck::{Pod, Zeroable};
use memmap2::Mmap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;

pub const CSR_MAGIC: [u8; 8] = *b"UKGRCSR2";
const ADDRESS_SUPERNODE_DEGREE: u16 = 50;
const GENERIC_SUPERNODE_DEGREE: u16 = 250;

/// Fixed 80-byte binary header (zero implicit padding -> sound for bytemuck::Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct CsrHeader {
    pub magic: [u8; 8],
    pub node_count: u32,
    pub edge_count: u32,
    pub watermark_seq: i64,
    pub node_meta_byte: u64,
    pub out_offsets_byte: u64,
    pub out_targets_byte: u64,
    pub out_attrs_byte: u64,
    pub in_offsets_byte: u64,
    pub in_sources_byte: u64,
    pub in_attrs_byte: u64,
}

/// Bit-packed 32-bit node metadata:
/// - bits  0..4  : node kind (1=company, 2=person, 3=address)
/// - bits  4..16 : risk & status bitflags
/// - bits 16..32 : saturated total degree (in + out)
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct NodeMeta(pub u32);

impl NodeMeta {
    pub const KIND_COMPANY: u8 = 1;
    pub const KIND_PERSON: u8 = 2;
    pub const KIND_ADDRESS: u8 = 3;

    pub const FLAG_ACTIVE: u32 = 1 << 6;
    pub const FLAG_INSOLVENT: u32 = 1 << 7;
    pub const FLAG_SANCTIONED: u32 = 1 << 8;
    pub const FLAG_DISQUALIFIED: u32 = 1 << 9;
    pub const FLAG_SUPERNODE: u32 = 1 << 10;

    #[inline]
    pub const fn new(kind: u8, flags: u32, degree: u16) -> Self {
        Self(((kind as u32) & 0x0F) | (flags & 0x0000_FFF0) | ((degree as u32) << 16))
    }

    #[inline]
    pub const fn kind(self) -> u8 {
        (self.0 & 0x0F) as u8
    }

    #[inline]
    pub const fn flags(self) -> u32 {
        self.0 & 0x0000_FFF0
    }

    #[inline]
    pub const fn degree(self) -> u16 {
        (self.0 >> 16) as u16
    }

    #[inline]
    pub const fn is_active(self) -> bool {
        (self.0 & Self::FLAG_ACTIVE) != 0
    }

    #[inline]
    pub const fn is_insolvent(self) -> bool {
        (self.0 & Self::FLAG_INSOLVENT) != 0
    }

    #[inline]
    pub const fn is_sanctioned(self) -> bool {
        (self.0 & Self::FLAG_SANCTIONED) != 0
    }

    #[inline]
    pub const fn is_disqualified(self) -> bool {
        (self.0 & Self::FLAG_DISQUALIFIED) != 0
    }

    #[inline]
    pub const fn is_supernode(self) -> bool {
        (self.0 & Self::FLAG_SUPERNODE) != 0
    }
}

/// Bit-packed 32-bit edge attribute:
/// - bits  0..4  : edge_kind (1=officer_of, 2=psc_of, 3=registered_at, 4=possible_match)
/// - bits  4..8  : flags (bit0=active, bit1=corporate)
/// - bits  8..16 : confidence (0..=100)
/// - bits 16..24 : from_year_off (year - 1900, 0=unknown)
/// - bits 24..32 : to_year_off   (year - 1900, 0=none/unknown)
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Pod, Zeroable)]
pub struct PackedEdgeAttr(pub u32);

impl PackedEdgeAttr {
    pub const KIND_OFFICER_OF: u8 = 1;
    pub const KIND_PSC_OF: u8 = 2;
    pub const KIND_REGISTERED_AT: u8 = 3;
    pub const KIND_POSSIBLE_MATCH: u8 = 4;

    pub const FLAG_ACTIVE: u8 = 1 << 0;
    pub const FLAG_CORPORATE: u8 = 1 << 1;

    #[inline]
    pub const fn new(
        kind: u8,
        flags: u8,
        confidence: u8,
        from_year_off: u8,
        to_year_off: u8,
    ) -> Self {
        Self(
            ((kind as u32) & 0x0F)
                | (((flags as u32) & 0x0F) << 4)
                | ((confidence as u32) << 8)
                | ((from_year_off as u32) << 16)
                | ((to_year_off as u32) << 24),
        )
    }

    #[inline]
    pub const fn kind(self) -> u8 {
        (self.0 & 0x0F) as u8
    }

    #[inline]
    pub const fn is_active(self) -> bool {
        ((self.0 >> 4) & 1) != 0
    }

    #[inline]
    pub const fn is_corporate(self) -> bool {
        ((self.0 >> 5) & 1) != 0
    }

    #[inline]
    pub const fn confidence(self) -> u8 {
        ((self.0 >> 8) & 0xFF) as u8
    }

    #[inline]
    pub const fn from_year_opt(self) -> Option<u16> {
        let off = ((self.0 >> 16) & 0xFF) as u16;
        if off == 0 { None } else { Some(1900 + off) }
    }

    #[inline]
    pub const fn to_year_opt(self) -> Option<u16> {
        let off = ((self.0 >> 24) & 0xFF) as u16;
        if off == 0 { None } else { Some(1900 + off) }
    }
}

/// Zero-copy memory-mapped CSR + reverse CSC graph snapshot.
pub struct MmapCsr {
    pub header: CsrHeader,
    mmap: Mmap,
}

impl MmapCsr {
    /// Reads only the 80-byte header without mapping the full graph file.
    pub fn read_header(path: &Path) -> io::Result<CsrHeader> {
        let mut file = File::open(path)?;
        let mut buf = [0u8; std::mem::size_of::<CsrHeader>()];
        file.read_exact(&mut buf)?;
        let header: CsrHeader = *bytemuck::from_bytes(&buf);
        if header.magic != CSR_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid CSR header magic in {}", path.display()),
            ));
        }
        Ok(header)
    }

    /// Maps an immutable CSR binary read-only into virtual address space.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        // SAFETY: Snapshot files are written to a temp file and atomically renamed;
        // once published they are strictly immutable.
        let mmap = unsafe { Mmap::map(&file)? };
        if mmap.len() < std::mem::size_of::<CsrHeader>() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "CSR file smaller than 80-byte header",
            ));
        }
        let header: CsrHeader = *bytemuck::from_bytes(&mmap[..std::mem::size_of::<CsrHeader>()]);
        if header.magic != CSR_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid CSR magic in {}", path.display()),
            ));
        }
        Ok(Self { header, mmap })
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.header.node_count as usize
    }

    #[inline]
    pub fn edge_count(&self) -> usize {
        self.header.edge_count as usize
    }

    #[inline]
    pub fn node_meta(&self) -> &[NodeMeta] {
        let s = self.header.node_meta_byte as usize;
        bytemuck::cast_slice(&self.mmap[s..s + self.node_count() * 4])
    }

    #[inline]
    pub fn out_edges(&self, u: u32) -> (&[u32], &[PackedEdgeAttr]) {
        let (_, targets, attrs) = self.out_slice_with_base(u);
        (targets, attrs)
    }

    #[inline]
    pub fn in_edges(&self, u: u32) -> (&[u32], &[PackedEdgeAttr]) {
        let (_, sources, attrs) = self.in_slice_with_base(u);
        (sources, attrs)
    }

    #[inline]
    pub fn out_slice_with_base(&self, u: u32) -> (u32, &[u32], &[PackedEdgeAttr]) {
        let os = self.header.out_offsets_byte as usize;
        let offsets: &[u32] =
            bytemuck::cast_slice(&self.mmap[os..os + (self.node_count() + 1) * 4]);
        let start = offsets[u as usize];
        let end = offsets[u as usize + 1];
        let (ts, as_, ec) = (
            self.header.out_targets_byte as usize,
            self.header.out_attrs_byte as usize,
            self.edge_count(),
        );
        let targets: &[u32] = bytemuck::cast_slice(&self.mmap[ts..ts + ec * 4]);
        let attrs: &[PackedEdgeAttr] = bytemuck::cast_slice(&self.mmap[as_..as_ + ec * 4]);
        (start, &targets[start as usize..end as usize], &attrs[start as usize..end as usize])
    }

    #[inline]
    pub fn in_slice_with_base(&self, u: u32) -> (u32, &[u32], &[PackedEdgeAttr]) {
        let is = self.header.in_offsets_byte as usize;
        let offsets: &[u32] =
            bytemuck::cast_slice(&self.mmap[is..is + (self.node_count() + 1) * 4]);
        let start = offsets[u as usize];
        let end = offsets[u as usize + 1];
        let (ss, as_, ec) = (
            self.header.in_sources_byte as usize,
            self.header.in_attrs_byte as usize,
            self.edge_count(),
        );
        let sources: &[u32] = bytemuck::cast_slice(&self.mmap[ss..ss + ec * 4]);
        let attrs: &[PackedEdgeAttr] = bytemuck::cast_slice(&self.mmap[as_..as_ + ec * 4]);
        (start, &sources[start as usize..end as usize], &attrs[start as usize..end as usize])
    }
}

#[inline]
fn align8(offset: u64) -> u64 {
    (offset + 7) & !7
}

/// Compiles dense node metadata and directed edges into an immutable, 8-byte-aligned
/// CSR + reverse CSC binary file via atomic temp-file rename.
pub fn build_csr_file(
    out_path: &Path,
    node_count: usize,
    watermark_seq: i64,
    mut node_meta: Vec<NodeMeta>,
    edges: &[(u32, u32, PackedEdgeAttr)],
) -> io::Result<()> {
    assert_eq!(node_meta.len(), node_count);
    let edge_count = edges.len();

    let mut out_deg = vec![0u32; node_count];
    let mut in_deg = vec![0u32; node_count];
    for &(src, dst, _) in edges {
        out_deg[src as usize] += 1;
        in_deg[dst as usize] += 1;
    }

    // Stamp total degree into upper 16 bits and auto-flag virtual-office supernodes
    for u in 0..node_count {
        let total = out_deg[u].saturating_add(in_deg[u]).min(u16::MAX as u32) as u16;
        let m = node_meta[u];
        let mut flags = m.flags();
        let is_super = (m.kind() == NodeMeta::KIND_ADDRESS && total >= ADDRESS_SUPERNODE_DEGREE)
            || total >= GENERIC_SUPERNODE_DEGREE;
        if is_super {
            flags |= NodeMeta::FLAG_SUPERNODE;
        }
        node_meta[u] = NodeMeta::new(m.kind(), flags, total);
    }

    // Prefix sums for CSR (outgoing) and CSC (incoming)
    let mut out_offsets = vec![0u32; node_count + 1];
    let mut in_offsets = vec![0u32; node_count + 1];
    for u in 0..node_count {
        out_offsets[u + 1] = out_offsets[u] + out_deg[u];
        in_offsets[u + 1] = in_offsets[u] + in_deg[u];
    }

    let mut out_pairs = vec![(0u32, PackedEdgeAttr(0)); edge_count];
    let mut in_pairs = vec![(0u32, PackedEdgeAttr(0)); edge_count];
    let mut out_cursor = out_offsets[..node_count].to_vec();
    let mut in_cursor = in_offsets[..node_count].to_vec();

    for &(src, dst, attr) in edges {
        let op = out_cursor[src as usize] as usize;
        out_pairs[op] = (dst, attr);
        out_cursor[src as usize] += 1;

        let ip = in_cursor[dst as usize] as usize;
        in_pairs[ip] = (src, attr);
        in_cursor[dst as usize] += 1;
    }

    // Sort every adjacency slice by neighbor ID so DeltaOverlay binary search works
    for u in 0..node_count {
        let os = out_offsets[u] as usize;
        let oe = out_offsets[u + 1] as usize;
        out_pairs[os..oe].sort_unstable_by_key(|&(n, a)| (n, a.0));

        let is = in_offsets[u] as usize;
        let ie = in_offsets[u + 1] as usize;
        in_pairs[is..ie].sort_unstable_by_key(|&(n, a)| (n, a.0));
    }

    let out_targets: Vec<u32> = out_pairs.iter().map(|&(n, _)| n).collect();
    let out_attrs: Vec<PackedEdgeAttr> = out_pairs.iter().map(|&(_, a)| a).collect();
    let in_sources: Vec<u32> = in_pairs.iter().map(|&(n, _)| n).collect();
    let in_attrs: Vec<PackedEdgeAttr> = in_pairs.iter().map(|&(_, a)| a).collect();

    // Compute 8-byte aligned section offsets
    let node_meta_byte = align8(std::mem::size_of::<CsrHeader>() as u64);
    let out_offsets_byte = align8(node_meta_byte + (node_count * 4) as u64);
    let out_targets_byte = align8(out_offsets_byte + ((node_count + 1) * 4) as u64);
    let out_attrs_byte = align8(out_targets_byte + (edge_count * 4) as u64);
    let in_offsets_byte = align8(out_attrs_byte + (edge_count * 4) as u64);
    let in_sources_byte = align8(in_offsets_byte + ((node_count + 1) * 4) as u64);
    let in_attrs_byte = align8(in_sources_byte + (edge_count * 4) as u64);

    let header = CsrHeader {
        magic: CSR_MAGIC,
        node_count: node_count as u32,
        edge_count: edge_count as u32,
        watermark_seq,
        node_meta_byte,
        out_offsets_byte,
        out_targets_byte,
        out_attrs_byte,
        in_offsets_byte,
        in_sources_byte,
        in_attrs_byte,
    };

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = out_path.with_extension("csr.tmp");
    {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp_path)?);
        let mut pos = 0u64;

        let write_aligned = |w: &mut BufWriter<File>, pos: &mut u64, target: u64, bytes: &[u8]| -> io::Result<()> {
            if target > *pos {
                let pad = (target - *pos) as usize;
                w.write_all(&vec![0u8; pad])?;
                *pos = target;
            }
            w.write_all(bytes)?;
            *pos += bytes.len() as u64;
            Ok(())
        };

        write_aligned(&mut w, &mut pos, 0, bytemuck::bytes_of(&header))?;
        write_aligned(&mut w, &mut pos, node_meta_byte, bytemuck::cast_slice(&node_meta))?;
        write_aligned(&mut w, &mut pos, out_offsets_byte, bytemuck::cast_slice(&out_offsets))?;
        write_aligned(&mut w, &mut pos, out_targets_byte, bytemuck::cast_slice(&out_targets))?;
        write_aligned(&mut w, &mut pos, out_attrs_byte, bytemuck::cast_slice(&out_attrs))?;
        write_aligned(&mut w, &mut pos, in_offsets_byte, bytemuck::cast_slice(&in_offsets))?;
        write_aligned(&mut w, &mut pos, in_sources_byte, bytemuck::cast_slice(&in_sources))?;
        write_aligned(&mut w, &mut pos, in_attrs_byte, bytemuck::cast_slice(&in_attrs))?;
        w.flush()?;
    }

    fs::rename(&tmp_path, out_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_csr_build_and_mmap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.csr");

        let meta = vec![
            NodeMeta::new(NodeMeta::KIND_COMPANY, NodeMeta::FLAG_ACTIVE, 0),
            NodeMeta::new(NodeMeta::KIND_PERSON, NodeMeta::FLAG_DISQUALIFIED, 0),
            NodeMeta::new(NodeMeta::KIND_ADDRESS, 0, 0),
        ];
        let e1 = PackedEdgeAttr::new(PackedEdgeAttr::KIND_OFFICER_OF, PackedEdgeAttr::FLAG_ACTIVE, 100, 120, 0);
        let e2 = PackedEdgeAttr::new(PackedEdgeAttr::KIND_REGISTERED_AT, PackedEdgeAttr::FLAG_ACTIVE, 100, 0, 0);

        build_csr_file(&path, 3, 42, meta, &[(1, 0, e1), (0, 2, e2)]).unwrap();

        let header = MmapCsr::read_header(&path).unwrap();
        assert_eq!(header.watermark_seq, 42);

        let csr = MmapCsr::open(&path).unwrap();
        assert_eq!(csr.node_count(), 3);
        assert_eq!(csr.edge_count(), 2);
        assert_eq!(csr.node_meta()[0].degree(), 2);
        assert!(csr.node_meta()[1].is_disqualified());
        assert_eq!(csr.out_edges(0).0, &[2]);
        assert_eq!(csr.in_edges(0).0, &[1]);
    }
}