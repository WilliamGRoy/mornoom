pub mod csr;

// Uncomment as you implement Phases 2-5:
pub mod overlay;
pub mod view;
//pub mod algo;
pub mod ppr;
pub mod phoenix;
// pub mod gazette;
// pub mod svg_graph;
// pub mod snapshot_store;
// pub mod api;

/// Normalizes UK company numbers to uppercase 8-character zero-padded strings
/// (e.g. `"445790"` -> `"00445790"`, `"sc123456"` -> `"SC123456"`).
pub fn normalize_uk_company_number(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.is_empty() || cleaned.len() > 8 {
        return None;
    }
    if cleaned.bytes().all(|b| b.is_ascii_digit()) {
        Some(format!("{:0>8}", cleaned))
    } else {
        Some(cleaned)
    }
}

/// Strips whitespace and uppercases a UK postcode (`"nr1 3ef"` -> `"NR13EF"`).
pub fn normalize_postcode_compact(raw: &str) -> Option<String> {
    let compact: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if compact.len() < 4 || compact.len() > 8 {
        return None;
    }
    Some(compact)
}

/// Canonicalizes an address line for deterministic address-node deduplication.
pub fn normalize_address_key(postcode: &str, line1: &str) -> Option<String> {
    let pc = normalize_postcode_compact(postcode)?;
    let l1: String = line1
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .take(32)
        .collect();
    if l1.is_empty() {
        return None;
    }
    Some(format!("ADDR:{pc}|{l1}"))
}