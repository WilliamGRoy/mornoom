use anyhow::{Context, Result};
use chrono::NaiveDate;
use clap::Parser;
use mornoom::csr::{build_csr_file, MmapCsr, NodeMeta, PackedEdgeAttr};
use mornoom::{normalize_address_key, normalize_uk_company_number};
use rustc_hash::FxHashMap;
use serde_json::Value;
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(about = "mornoom Phase 1 UK Companies House ingester (dev sampling, Postgres 18 COPY, and MmapCsr build)")]
struct Args {
    /// Path to BasicCompanyData CSV (or synthetic sample_companies.csv)
    #[arg(long)]
    companies_csv: PathBuf,

    /// Optional path to Companies House PSC snapshot NDJSON
    #[arg(long)]
    psc_ndjson: Option<PathBuf>,

    /// Cap ingested companies for fast local dev builds (e.g. --max-companies 50000)
    #[arg(long)]
    max_companies: Option<usize>,

    /// Optional postcode prefix filter for geographically dense dev graphs (e.g. NR or EC2)
    #[arg(long)]
    postcode_prefix: Option<String>,

    /// Output path for the compiled MmapCsr binary
    #[arg(long, default_value = "./dev-data/snapshots/dev/graph.csr")]
    out_csr: PathBuf,

    /// Optional PostgreSQL 18 connection string (e.g. postgres://mornoom_dev:devpassword@127.0.0.1:5432/mornoom)
    #[arg(long, env = "DATABASE_URL")]
    database_url: Option<String>,

    /// Truncate graph tables before loading (convenient for repeatable local dev runs)
    #[arg(long)]
    truncate: bool,
}

struct NodeRec {
    node_id: u32,
    node_kind: u8,
    external_key: String,
    status_flags: u32,
}

struct CompanyRec {
    node_id: u32,
    company_number: String,
    company_name: String,
    company_status: i16,
    incorporated_on: Option<NaiveDate>,
    dissolved_on: Option<NaiveDate>,
    sic_codes: Vec<i32>,
    postcode: Option<String>,
}

struct PersonRec {
    node_id: u32,
    display_name: String,
    dob_year: Option<i16>,
    dob_month: Option<i16>,
    nationality: Option<String>,
    idv_state: i16,
    idv_verified_on: Option<NaiveDate>,
}

struct EdgeRec {
    src_id: u32,
    dst_id: u32,
    edge_kind: u8,
    source_key: String,
    attr: PackedEdgeAttr,
}

struct GraphBuilder {
    nodes: Vec<NodeRec>,
    companies: Vec<CompanyRec>,
    persons: Vec<PersonRec>,
    edges: Vec<EdgeRec>,
    key_to_id: FxHashMap<(u8, String), u32>,
    co_num_to_id: FxHashMap<String, u32>,
}

impl GraphBuilder {
    fn new(est_companies: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(est_companies * 2),
            companies: Vec::with_capacity(est_companies),
            persons: Vec::new(),
            edges: Vec::with_capacity(est_companies * 2),
            key_to_id: FxHashMap::with_capacity_and_hasher(est_companies * 2, Default::default()),
            co_num_to_id: FxHashMap::with_capacity_and_hasher(est_companies, Default::default()),
        }
    }

    fn intern_node(&mut self, node_kind: u8, external_key: String, status_flags: u32) -> (u32, bool) {
        let map_key = (node_kind, external_key.clone());
        if let Some(&id) = self.key_to_id.get(&map_key) {
            self.nodes[id as usize].status_flags |= status_flags;
            return (id, false);
        }
        let id = self.nodes.len() as u32;
        self.nodes.push(NodeRec {
            node_id: id,
            node_kind,
            external_key,
            status_flags,
        });
        self.key_to_id.insert(map_key, id);
        (id, true)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let t0 = Instant::now();

    let est = args.max_companies.unwrap_or(500_000);
    let mut g = GraphBuilder::new(est);

    // 1. Pass 1: Companies House BasicCompanyData CSV -> Companies + Registered Address edges
    let postcode_filter = args
        .postcode_prefix
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase());

    ingest_companies_csv(
        &args.companies_csv,
        args.max_companies,
        postcode_filter.as_deref(),
        &mut g,
    )?;

    // 2. Optional Pass 2: PSC NDJSON filtered strictly to our sampled companies
// 2. Optional Pass 2: PSC NDJSON file OR directory of PSC snapshot parts
    if let Some(ref psc_path) = args.psc_ndjson {
        if psc_path.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(psc_path)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_file()
                        && matches!(
                            p.extension().and_then(|s| s.to_str()),
                            Some("txt" | "ndjson" | "json")
                        )
                })
                .collect();
            files.sort();
            for f in files {
                ingest_psc_ndjson(&f, &mut g)?;
            }
        } else {
            ingest_psc_ndjson(psc_path, &mut g)?;
        }
    }

    // 3. Deduplicate edges for both CSR compilation and Postgres PRIMARY KEY integrity
    g.edges.sort_unstable_by(|a, b| {
        (a.src_id, a.dst_id, a.edge_kind, &a.source_key)
            .cmp(&(b.src_id, b.dst_id, b.edge_kind, &b.source_key))
    });
    g.edges.dedup_by(|a, b| {
        a.src_id == b.src_id
            && a.dst_id == b.dst_id
            && a.edge_kind == b.edge_kind
            && a.source_key == b.source_key
    });

    // 4. Compile immutable MmapCsr binary
    let node_meta: Vec<NodeMeta> = g
        .nodes
        .iter()
        .map(|n| NodeMeta::new(n.node_kind, n.status_flags, 0))
        .collect();
    let csr_edges: Vec<(u32, u32, PackedEdgeAttr)> =
        g.edges.iter().map(|e| (e.src_id, e.dst_id, e.attr)).collect();

    build_csr_file(&args.out_csr, g.nodes.len(), 0, node_meta, &csr_edges)
        .with_context(|| format!("writing CSR to {}", args.out_csr.display()))?;

    // 5. Optional bulk COPY into local PostgreSQL 18 (mornoom)
    if let Some(ref db_url) = args.database_url {
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect(db_url)
            .await
            .context("connecting to mornoom PostgreSQL 18")?;
        load_into_postgres(&pool, &g, args.truncate).await?;
    }

    // 6. Immediately verify the compiled binary with zero-copy MmapCsr::open
    let csr = MmapCsr::open(&args.out_csr)?;
    let supernodes = csr.node_meta().iter().filter(|m| m.is_supernode()).count();
    let sample_co = g.companies.first().map(|c| {
        let (out_n, _) = csr.out_edges(c.node_id);
        let (in_n, _) = csr.in_edges(c.node_id);
        format!("{} ({}) -> out={} in={}", c.company_name, c.company_number, out_n.len(), in_n.len())
    });

    eprintln!(
        "[mornoom done in {:.2}s] CSR={} | nodes={} (companies={}, persons={}) | edges={} | supernodes={}",
        t0.elapsed().as_secs_f64(),
        args.out_csr.display(),
        csr.node_count(),
        g.companies.len(),
        g.persons.len(),
        csr.edge_count(),
        supernodes
    );
    if let Some(sample) = sample_co {
        eprintln!("[Verify MmapCsr] sample node: {sample}");
    }

    Ok(())
}

fn ingest_companies_csv(
    path: &Path,
    max_companies: Option<usize>,
    postcode_prefix: Option<&str>,
    g: &mut GraphBuilder,
) -> Result<()> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(BufReader::with_capacity(1 << 20, file));

let headers: Vec<String> = rdr
        .headers()?
        .iter()
        .map(|h| h.trim_start_matches('\u{feff}').trim().to_string())
        .collect();
    let col = |name: &str| headers.iter().position(|h| h.eq_ignore_ascii_case(name));

    let i_name = col("CompanyName").context("missing CompanyName header")?;
    let i_num = col("CompanyNumber").context("missing CompanyNumber header")?;
    let i_addr1 = col("RegAddress.AddressLine1");
    let i_pc = col("RegAddress.PostCode");
    let i_status = col("CompanyStatus");
    let i_inc = col("IncorporationDate");
    let i_dis = col("DissolutionDate");
    let sic_cols: Vec<usize> = [
        "SICCode.SicText_1",
        "SICCode.SicText_2",
        "SICCode.SicText_3",
        "SICCode.SicText_4",
    ]
    .into_iter()
    .filter_map(col)
    .collect();

    let mut rec = csv::StringRecord::new();
    let mut loaded = 0usize;

    while rdr.read_record(&mut rec)? {
        if let Some(cap) = max_companies {
            if loaded >= cap {
                break;
            }
        }

        let raw_pc = i_pc.and_then(|i| rec.get(i)).unwrap_or("").trim();
        if let Some(prefix) = postcode_prefix {
            if !raw_pc.to_ascii_uppercase().starts_with(prefix) {
                continue;
            }
        }

        let Some(co_num) = rec.get(i_num).and_then(normalize_uk_company_number) else {
            continue;
        };
        let co_name = rec.get(i_name).unwrap_or("").trim().to_string();
        if co_name.is_empty() {
            continue;
        }

        let status_str = i_status.and_then(|i| rec.get(i)).unwrap_or("").trim().to_ascii_lowercase();
let (status_code, status_flags) = if status_str.contains("receiver")
            || status_str.contains("administration")
        {
            (4i16, NodeMeta::FLAG_INSOLVENT)
        } else if status_str.contains("liquidation")
            || status_str.contains("insolvency")
            || status_str.contains("voluntary arrangement")
        {
            (3i16, NodeMeta::FLAG_INSOLVENT)
        } else if status_str.starts_with("active") {
            (1i16, NodeMeta::FLAG_ACTIVE)
        } else if status_str.contains("dissolved") {
            (2i16, 0)
        } else {
            (0i16, 0)
        };

        let (co_id, is_new) = g.intern_node(NodeMeta::KIND_COMPANY, format!("CH:{co_num}"), status_flags);
        if !is_new {
            continue;
        }
        g.co_num_to_id.insert(co_num.clone(), co_id);

        let inc_on = i_inc.and_then(|i| rec.get(i)).and_then(parse_ch_date);
        let dis_on = i_dis.and_then(|i| rec.get(i)).and_then(parse_ch_date);
        let sic_codes: Vec<i32> = sic_cols
            .iter()
            .filter_map(|&i| rec.get(i))
            .filter_map(parse_sic_code)
            .collect();

        let postcode_opt = (!raw_pc.is_empty()).then(|| raw_pc.to_ascii_uppercase());

        if let (Some(pc), Some(l1)) = (postcode_opt.as_deref(), i_addr1.and_then(|i| rec.get(i))) {
            if let Some(addr_key) = normalize_address_key(pc, l1) {
                let (addr_id, _) = g.intern_node(NodeMeta::KIND_ADDRESS, addr_key, 0);
                let attr = PackedEdgeAttr::new(
                    PackedEdgeAttr::KIND_REGISTERED_AT,
                    if (status_flags & NodeMeta::FLAG_ACTIVE) != 0 {
                        PackedEdgeAttr::FLAG_ACTIVE
                    } else {
                        0
                    },
                    100,
                    year_offset(inc_on),
                    year_offset(dis_on),
                );
                g.edges.push(EdgeRec {
                    src_id: co_id,
                    dst_id: addr_id,
                    edge_kind: PackedEdgeAttr::KIND_REGISTERED_AT,
                    source_key: format!("BCD_ADDR:{co_num}"),
                    attr,
                });
            }
        }

        g.companies.push(CompanyRec {
            node_id: co_id,
            company_number: co_num,
            company_name: co_name,
            company_status: status_code,
            incorporated_on: inc_on,
            dissolved_on: dis_on,
            sic_codes,
            postcode: postcode_opt,
        });
        loaded += 1;
    }

    eprintln!("[BasicCompanyData] loaded {loaded} companies");
    Ok(())
}

fn ingest_psc_ndjson(path: &Path, g: &mut GraphBuilder) -> Result<()> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let reader = BufReader::with_capacity(1 << 20, file);
    let mut linked = 0usize;

    for (line_no, line_res) in reader.lines().enumerate() {
        let line = line_res?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(co_num) = v.get("company_number").and_then(Value::as_str).and_then(normalize_uk_company_number) else {
            continue;
        };
        let Some(&co_id) = g.co_num_to_id.get(&co_num) else {
            continue;
        };

        let Some(data) = v.get("data") else { continue };
        let kind = data.get("kind").and_then(Value::as_str).unwrap_or("");
        let ceased = data.get("ceased_on").and_then(Value::as_str);
        let notified = data.get("notified_on").and_then(Value::as_str);
        let is_active = ceased.is_none();
        let source_key = data
            .pointer("/links/self")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("PSC:{co_num}:{line_no}"));

        if kind.starts_with("individual") {
            let name = data.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            let dob_y = data.pointer("/date_of_birth/year").and_then(Value::as_i64).map(|x| x as i16);
            let dob_m = data.pointer("/date_of_birth/month").and_then(Value::as_i64).map(|x| x as i16);
            let nationality = data.get("nationality").and_then(Value::as_str).map(|s| s.trim().to_owned());
            let (idv_state, idv_verified_on) = parse_eccta_idv(data);

            let person_key = match (dob_y, dob_m) {
                (Some(y), Some(m)) => format!("PSC_PERSON:{}|{y:04}{m:02}", name.to_ascii_uppercase()),
                _ => format!("PSC_UNRES:{source_key}"),
            };

            let (person_id, is_new) = g.intern_node(NodeMeta::KIND_PERSON, person_key, 0);
            if is_new {
                g.persons.push(PersonRec {
                    node_id: person_id,
                    display_name: name.to_owned(),
                    dob_year: dob_y,
                    dob_month: dob_m,
                    nationality,
                    idv_state,
                    idv_verified_on,
                });
            }

            let flags = if is_active { PackedEdgeAttr::FLAG_ACTIVE } else { 0 };
            let attr = PackedEdgeAttr::new(
                PackedEdgeAttr::KIND_PSC_OF,
                flags,
                95,
                year_offset_str(notified),
                year_offset_str(ceased),
            );
            g.edges.push(EdgeRec {
                src_id: person_id,
                dst_id: co_id,
                edge_kind: PackedEdgeAttr::KIND_PSC_OF,
                source_key,
                attr,
            });
            linked += 1;
        } else if kind.starts_with("corporate-entity") {
            let parent_reg = data
                .pointer("/identification/registration_number")
                .and_then(Value::as_str)
                .and_then(normalize_uk_company_number);
            let Some(parent_co) = parent_reg else { continue };
            let (parent_id, _) = g.intern_node(NodeMeta::KIND_COMPANY, format!("CH:{parent_co}"), 0);
            let flags = (if is_active { PackedEdgeAttr::FLAG_ACTIVE } else { 0 })
                | PackedEdgeAttr::FLAG_CORPORATE;
            let attr = PackedEdgeAttr::new(
                PackedEdgeAttr::KIND_PSC_OF,
                flags,
                100,
                year_offset_str(notified),
                year_offset_str(ceased),
            );
            g.edges.push(EdgeRec {
                src_id: parent_id,
                dst_id: co_id,
                edge_kind: PackedEdgeAttr::KIND_PSC_OF,
                source_key,
                attr,
            });
            linked += 1;
        }
    }

    eprintln!("[PSC NDJSON] linked {linked} PSC edges within sampled companies");
    Ok(())
}

async fn load_into_postgres(pool: &PgPool, g: &GraphBuilder, truncate: bool) -> Result<()> {
    sqlx::migrate!("./migrations")
        .run(pool)
        .await
        .context("running SQLx migrations")?;

    if truncate {
        sqlx::query("TRUNCATE graph_edges, canonical_persons, companies, graph_nodes, graph_delta_log RESTART IDENTITY CASCADE")
            .execute(pool)
            .await?;
    }

    let mut conn = pool.acquire().await?;

    // 1. COPY graph_nodes
    {
        let mut copy = conn
            .copy_in_raw("COPY graph_nodes (node_id, node_kind, external_key, status_flags) FROM STDIN (FORMAT csv)")
            .await?;
        let mut buf = String::with_capacity(1 << 20);
        for n in &g.nodes {
            let _ = write!(buf, "{},{},", n.node_id, n.node_kind);
            push_csv_str(&mut buf, &n.external_key);
            let _ = writeln!(buf, ",{}", n.status_flags as i32);
            if buf.len() >= 1 << 20 {
                copy.send(buf.as_bytes()).await?;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            copy.send(buf.as_bytes()).await?;
        }
        copy.finish().await?;
    }

    // 2. COPY companies
    {
        let mut copy = conn
            .copy_in_raw(
                "COPY companies (node_id, company_number, company_name, company_status, incorporated_on, dissolved_on, sic_codes, postcode) FROM STDIN (FORMAT csv)",
            )
            .await?;
        let mut buf = String::with_capacity(1 << 20);
        for c in &g.companies {
            let _ = write!(buf, "{},", c.node_id);
            push_csv_str(&mut buf, &c.company_number);
            buf.push(',');
            push_csv_str(&mut buf, &c.company_name);
            let _ = write!(buf, ",{},", c.company_status);
            if let Some(d) = c.incorporated_on {
                let _ = write!(buf, "{d}");
            }
            buf.push(',');
            if let Some(d) = c.dissolved_on {
                let _ = write!(buf, "{d}");
            }
            buf.push_str(",\"{");
            for (idx, sic) in c.sic_codes.iter().enumerate() {
                if idx > 0 {
                    buf.push(',');
                }
                let _ = write!(buf, "{sic}");
            }
            buf.push_str("}\",");
            if let Some(ref pc) = c.postcode {
                push_csv_str(&mut buf, pc);
            }
            buf.push('\n');
            if buf.len() >= 1 << 20 {
                copy.send(buf.as_bytes()).await?;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            copy.send(buf.as_bytes()).await?;
        }
        copy.finish().await?;
    }

    // 3. COPY canonical_persons
    if !g.persons.is_empty() {
        let mut copy = conn
            .copy_in_raw(
                "COPY canonical_persons (node_id, display_name, dob_year, dob_month, nationality, idv_state, idv_verified_on) FROM STDIN (FORMAT csv)",
            )
            .await?;
        let mut buf = String::with_capacity(1 << 20);
        for p in &g.persons {
            let _ = write!(buf, "{},", p.node_id);
            push_csv_str(&mut buf, &p.display_name);
            buf.push(',');
            if let Some(y) = p.dob_year { let _ = write!(buf, "{y}"); }
            buf.push(',');
            if let Some(m) = p.dob_month { let _ = write!(buf, "{m}"); }
            buf.push(',');
            if let Some(ref nat) = p.nationality { push_csv_str(&mut buf, nat); }
            let _ = write!(buf, ",{},", p.idv_state);
            if let Some(d) = p.idv_verified_on { let _ = write!(buf, "{d}"); }
            buf.push('\n');
            if buf.len() >= 1 << 20 {
                copy.send(buf.as_bytes()).await?;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            copy.send(buf.as_bytes()).await?;
        }
        copy.finish().await?;
    }

    // 4. COPY graph_edges
    {
        let mut copy = conn
            .copy_in_raw(
                "COPY graph_edges (src_id, dst_id, edge_kind, source_key, flags, confidence, from_year_off, to_year_off) FROM STDIN (FORMAT csv)",
            )
            .await?;
        let mut buf = String::with_capacity(1 << 20);
        for e in &g.edges {
            let flags = ((e.attr.0 >> 4) & 0x0F) as i16;
            let conf = e.attr.confidence() as i16;
            let f_off = ((e.attr.0 >> 16) & 0xFF) as i16;
            let t_off = ((e.attr.0 >> 24) & 0xFF) as i16;
            let _ = write!(buf, "{},{},{},", e.src_id, e.dst_id, e.edge_kind);
            push_csv_str(&mut buf, &e.source_key);
            let _ = writeln!(buf, ",{flags},{conf},{f_off},{t_off}");
            if buf.len() >= 1 << 20 {
                copy.send(buf.as_bytes()).await?;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            copy.send(buf.as_bytes()).await?;
        }
        copy.finish().await?;
    }

    // 5. Advance identity sequence past bulk-loaded node IDs & refresh pg_trgm planner stats
    sqlx::query(
        "SELECT setval(
            pg_get_serial_sequence('graph_nodes', 'node_id'),
            GREATEST((SELECT COALESCE(MAX(node_id), 0) FROM graph_nodes), 1),
            true
         )",
    )
    .execute(pool)
    .await?;

    sqlx::query("ANALYZE graph_nodes, companies, canonical_persons, graph_edges")
        .execute(pool)
        .await?;

    eprintln!("[Postgres] mornoom COPY load complete and sequence synced.");
    Ok(())
}

fn push_csv_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\0' => {}
            '"' => out.push_str("\"\""),
            '\r' | '\n' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out.push('"');
}

fn parse_ch_date(raw: &str) -> Option<NaiveDate> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    NaiveDate::parse_from_str(s, "%d/%m/%Y")
        .or_else(|_| NaiveDate::parse_from_str(s, "%Y-%m-%d"))
        .ok()
}

fn parse_sic_code(raw: &str) -> Option<i32> {
    let token = raw.trim().split_whitespace().next()?;
    let digits: String = token.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 4 { digits.parse::<i32>().ok() } else { None }
}

fn parse_eccta_idv(data: &Value) -> (i16, Option<NaiveDate>) {
    let Some(idv) = data.get("identity_verification_details") else {
        return (0, None);
    };
    let verified_on = idv
        .get("identity_verified_on")
        .or_else(|| idv.get("appointment_verification_start_on"))
        .and_then(Value::as_str)
        .and_then(parse_ch_date);
    if idv.get("appointment_verification_end_on").and_then(Value::as_str).is_some() {
        (2, verified_on)
    } else if verified_on.is_some() {
        (1, verified_on)
    } else {
        (0, None)
    }
}

fn year_offset(d: Option<NaiveDate>) -> u8 {
    d.map(|dt| (chrono::Datelike::year(&dt) - 1900).clamp(0, 255) as u8)
        .unwrap_or(0)
}

fn year_offset_str(raw: Option<&str>) -> u8 {
    raw.and_then(|s| s.get(0..4))
        .and_then(|y| y.parse::<i32>().ok())
        .map(|y| (y - 1900).clamp(0, 255) as u8)
        .unwrap_or(0)
}