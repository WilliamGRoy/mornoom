use anyhow::{Context, Result};
use arc_swap::{ArcSwap, ArcSwapOption};
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{
        sse::{Event, Sse},
        IntoResponse,
    },
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use clap::Parser;
use futures_util::stream::Stream;
use mornoom::csr::{MmapCsr, NodeMeta, PackedEdgeAttr};
use mornoom::normalize_uk_company_number;
use mornoom::overlay::DeltaOverlay;
use mornoom::phoenix::{detect_phoenix_chains, PhoenixChain};
use mornoom::ppr::{compute_6hop_ppr_scores, explain_top_contributors, MmapPprScores, RiskContributor};
use mornoom::view::{GraphView, LiveGraphView};
use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{
    postgres::{PgListener, PgPoolOptions},
    PgPool,
};
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(about = "mornoom local Axum API for company search and multi-hop risk dossiers")]
struct Args {
    /// PostgreSQL 18 connection string
    #[arg(
        long,
        env = "DATABASE_URL",
        default_value = "postgres://mornoom_dev:devpassword@127.0.0.1:5432/mornoom"
    )]
    database_url: String,

    /// Path to compiled MmapCsr binary
    #[arg(long, env = "CSR_PATH", default_value = "./dev-data/snapshots/dev/graph.csr")]
    csr_path: PathBuf,

    /// Optional path to precomputed MmapPprScores binary; if missing, computes on startup
    #[arg(long, env = "PPR_PATH", default_value = "./dev-data/snapshots/dev/ppr.bin")]
    ppr_path: PathBuf,

    /// Local bind address
    #[arg(long, env = "API_BIND_ADDR", default_value = "127.0.0.1:8080")]
    bind_addr: SocketAddr,

    /// Path to Typst dossier template
    #[arg(
        long,
        env = "DOSSIER_TEMPLATE_PATH",
        default_value = "./templates/uk_dossier.typ"
    )]
    dossier_template_path: PathBuf,

    /// Typst CLI executable name or full path
    #[arg(long, env = "TYPST_BIN", default_value = "typst")]
    typst_bin: String,

    #[arg(long, env = "INTERNAL_API_TOKEN")]
    internal_api_token: Option<String>,
}

struct GraphSnapshot {
    csr: MmapCsr,
    ppr_scores: Vec<f32>,
    ppr_file: Option<MmapPprScores>,
    live_ppr_scores: ArcSwapOption<Vec<f32>>,
    delta: RwLock<DeltaOverlay>,
}

impl GraphSnapshot {
    fn score_0_to_100(&self, node_id: u32) -> f32 {
        if let Some(live) = self.live_ppr_scores.load().as_ref() {
            return live.get(node_id as usize).copied().unwrap_or(0.0);
        }
        if let Some(ref ppr) = self.ppr_file {
            ppr.score_0_to_100(node_id)
        } else {
            self.ppr_scores.get(node_id as usize).copied().unwrap_or(0.0)
        }
    }
}

struct AppState {
    db: PgPool,
    snapshot: Arc<ArcSwap<GraphSnapshot>>,
    csr_path: PathBuf,
    ppr_path: PathBuf,
    dossier_template_path: PathBuf,
    typst_bin: String,
    internal_api_token: Option<String>,
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }

    fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: msg.into(),
        }
    }

    fn internal(err: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: err.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (self.status, self.message).into_response()
    }
}

fn load_graph_snapshot(csr_path: &FsPath, ppr_path: &FsPath) -> Result<GraphSnapshot> {
    let csr = MmapCsr::open(csr_path)
        .with_context(|| format!("opening CSR snapshot at {}", csr_path.display()))?;

    let (ppr_file, ppr_scores) = if ppr_path.exists() {
        let pf = MmapPprScores::open(ppr_path)
            .with_context(|| format!("opening PPR file at {}", ppr_path.display()))?;

        let matches_csr = pf.header.node_count as usize == csr.node_count()
            && pf.header.watermark_seq == csr.header.watermark_seq;

        if matches_csr {
            (Some(pf), Vec::new())
        } else {
            eprintln!(
                "[warn] Stale PPR file {} (nodes={}, watermark={}) != CSR (nodes={}, watermark={}); recomputing in-memory",
                ppr_path.display(),
                pf.header.node_count,
                pf.header.watermark_seq,
                csr.node_count(),
                csr.header.watermark_seq,
            );
            let overlay = DeltaOverlay::new(csr.header.watermark_seq, csr.node_count());
            let view = LiveGraphView::new(&csr, &overlay);
            (None, compute_6hop_ppr_scores(&view))
        }
    } else {
        let overlay = DeltaOverlay::new(csr.header.watermark_seq, csr.node_count());
        let view = LiveGraphView::new(&csr, &overlay);
        (None, compute_6hop_ppr_scores(&view))
    };

    let delta = RwLock::new(DeltaOverlay::new(csr.header.watermark_seq, csr.node_count()));
    Ok(GraphSnapshot {
        csr,
        ppr_scores,
        ppr_file,
        live_ppr_scores: ArcSwapOption::empty(),
        delta,
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let db = PgPoolOptions::new()
        .max_connections(8)
        .connect(&args.database_url)
        .await
        .context("connecting to mornoom PostgreSQL 18")?;

    let csr = MmapCsr::open(&args.csr_path)
        .with_context(|| format!("opening CSR snapshot at {}", args.csr_path.display()))?;

    let (ppr_file, ppr_scores) = if args.ppr_path.exists() {
        let pf = MmapPprScores::open(&args.ppr_path)
            .with_context(|| format!("opening PPR file at {}", args.ppr_path.display()))?;
        (Some(pf), Vec::new())
    } else {
        let overlay = DeltaOverlay::new(csr.header.watermark_seq, csr.node_count());
        let view = LiveGraphView::new(&csr, &overlay);
        let computed = compute_6hop_ppr_scores(&view);
        (None, computed)
    };

    let delta = RwLock::new(DeltaOverlay::new(csr.header.watermark_seq, csr.node_count()));
    let initial_snapshot = load_graph_snapshot(&args.csr_path, &args.ppr_path)?;
    let snapshot = Arc::new(ArcSwap::from_pointee(initial_snapshot));

    let state = Arc::new(AppState {
        db,
        snapshot,
        csr_path: args.csr_path,
        ppr_path: args.ppr_path,
        dossier_template_path: args.dossier_template_path,
        typst_bin: args.typst_bin,
        internal_api_token: args.internal_api_token,
    });

    let app = Router::new()
        .route("/api/v1/companies/search", get(search_companies))
        .route("/api/v1/companies/{number}/dossier", get(get_company_dossier))
        .route(
            "/api/v1/companies/{number}/dossier/export.pdf",
            get(export_dossier_pdf),
        )
        .route("/api/v1/companies/{number}/exports", get(list_dossier_exports))
        .route("/api/v1/watchlist", get(list_watchlist))
        .route(
            "/api/v1/watchlist/{number}/toggle",
            post(toggle_watchlist_company),
        )
        .route("/api/v1/alerts", get(list_alerts))
        .route("/api/v1/alerts/stream", get(stream_alerts_sse))
        .route("/api/v1/alerts/{id}/read", post(mark_alert_read))
        .route("/api/v1/internal/delta/flag", post(apply_delta_flag))
        .route("/api/v1/internal/snapshot/reload", post(reload_snapshot))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(args.bind_addr)
        .await
        .with_context(|| format!("binding Axum server to {}", args.bind_addr))?;

    println!("mornoom_api listening on http://{}", args.bind_addr);
    axum::serve(listener, app).await.context("running Axum server")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 1. GET /api/v1/companies/search?q=...&limit=...
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchQuery {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
}

fn default_search_limit() -> i64 {
    10
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompanySearchHitDto {
    node_id: u32,
    company_number: String,
    company_name: String,
    postcode: Option<String>,
    active: bool,
    insolvent: bool,
    sanctioned: bool,
    ppr_score_100: f32,
}

#[derive(sqlx::FromRow)]
struct SearchRow {
    node_id: i32,
    company_number: String,
    company_name: String,
    postcode: Option<String>,
}

async fn search_companies(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Vec<CompanySearchHitDto>>, ApiError> {
    let term = query.q.trim();
    if term.len() < 2 {
        return Ok(Json(Vec::new()));
    }
    let limit = query.limit.clamp(1, 25);

    let cleaned_num: String = term
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let looks_like_number = cleaned_num.len() <= 8
        && cleaned_num.chars().filter(|c| c.is_ascii_digit()).count() >= 4;

    let rows: Vec<SearchRow> = if looks_like_number {
        let num_prefix = format!("{cleaned_num}%");
        let padded_exact = if cleaned_num.bytes().all(|b| b.is_ascii_digit()) {
            format!("{:0>8}", cleaned_num)
        } else {
            cleaned_num.clone()
        };

        sqlx::query_as(
            "SELECT c.node_id, c.company_number, c.company_name, c.postcode
             FROM companies c
             WHERE c.company_number = $1 OR c.company_number LIKE $2
             ORDER BY (c.company_number = $1) DESC, c.company_number ASC
             LIMIT $3",
        )
        .bind(&padded_exact)
        .bind(&num_prefix)
        .bind(limit)
        .fetch_all(&state.db)
        .await
        .map_err(ApiError::internal)?
    } else {
        let mut tx = state.db.begin().await.map_err(ApiError::internal)?;
        sqlx::query("SET LOCAL pg_trgm.word_similarity_threshold = 0.35")
            .execute(&mut *tx)
            .await
            .map_err(ApiError::internal)?;

        let prefix = format!("{}%", escape_like(term));
        let hits = sqlx::query_as::<_, SearchRow>(
            "SELECT c.node_id, c.company_number, c.company_name, c.postcode
             FROM companies c
             WHERE c.company_name ILIKE $1 OR $2 <% c.company_name
             ORDER BY (c.company_name ILIKE $1) DESC,
                      word_similarity($2, c.company_name) DESC,
                      c.company_name ASC
             LIMIT $3",
        )
        .bind(&prefix)
        .bind(term)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(ApiError::internal)?;

        tx.commit().await.map_err(ApiError::internal)?;
        hits
    };

    let snap = state.snapshot.load_full();
    let delta = snap.delta.read();
    let view = LiveGraphView::new(&snap.csr, &delta);

    let results = rows
        .into_iter()
        .filter_map(|r| {
            let uid = u32::try_from(r.node_id).ok()?;
            let meta = view.node_meta(uid);
            Some(CompanySearchHitDto {
                node_id: uid,
                company_number: r.company_number,
                company_name: r.company_name,
                postcode: r.postcode,
                active: meta.is_active(),
                insolvent: meta.is_insolvent(),
                sanctioned: meta.is_sanctioned(),
                ppr_score_100: snap.score_0_to_100(uid),
            })
        })
        .collect();

    Ok(Json(results))
}

// ---------------------------------------------------------------------------
// 2. GET /api/v1/companies/{number}/dossier?maxHops=...&includePhoenix=...
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DossierQuery {
    #[serde(default = "default_max_hops", alias = "hops")]
    max_hops: u8,
    #[serde(default = "default_include_phoenix")]
    include_phoenix: bool,
    #[serde(default = "default_max_nodes", alias = "max_nodes")]
    max_nodes: usize,
    #[serde(default = "default_skip_supernodes", alias = "skip_supernodes")]
    skip_supernodes: bool,
}

fn default_max_hops() -> u8 {
    3
}

fn default_include_phoenix() -> bool {
    true
}

fn default_max_nodes() -> usize {
    500
}

fn default_skip_supernodes() -> bool {
    true
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RiskBand {
    Low,
    Elevated,
    High,
    Critical,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RiskSummaryDto {
    network_ppr_score_100: f32,
    risk_band: RiskBand,
    nearest_risk_hops: Option<u8>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompanyDetailDto {
    company_number: String,
    postcode: Option<String>,
    incorporated_on: Option<NaiveDate>,
    dissolved_on: Option<NaiveDate>,
    sic_codes: Vec<i32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersonDetailDto {
    dob_year: Option<i16>,
    dob_month: Option<i16>,
    nationality: Option<String>,
    idv_state: &'static str,
    idv_verified_on: Option<NaiveDate>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EntityFlagsDto {
    active: bool,
    insolvent: bool,
    sanctioned: bool,
    disqualified: bool,
    supernode: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DossierEntityDto {
    node_id: u32,
    kind: &'static str,
    external_key: String,
    label: String,
    degree: u16,
    flags: EntityFlagsDto,
    company: Option<CompanyDetailDto>,
    person: Option<PersonDetailDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DossierEdgeDto {
    src: u32,
    dst: u32,
    kind: &'static str,
    active: bool,
    corporate: bool,
    confidence: u8,
    from_year: Option<u16>,
    to_year: Option<u16>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PhoenixChainDto {
    ancestor_company_id: u32,
    hops: u8,
    boosted_score: f32,
    path_node_ids: Vec<u32>,
    sic_division_match: bool,
    postcode_prefix_match: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PhoenixSummaryDto {
    distinct_distressed_ancestors: usize,
    chains: Vec<PhoenixChainDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProvenanceDto {
    traversal_ms: f64,
    snapshot_watermark_seq: i64,
    generated_at: DateTime<Utc>,
    truncated: bool,
    supernodes_skipped: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompanyRiskDossierDto {
    target_node_id: u32,
    risk_summary: RiskSummaryDto,
    nearest_risk_path: Option<Vec<u32>>,
    ppr_contributors: Vec<RiskContributor>,
    phoenix: Option<PhoenixSummaryDto>,
    entities: HashMap<String, DossierEntityDto>,
    edges: Vec<DossierEdgeDto>,
    provenance: ProvenanceDto,
}

struct TraversalResult {
    target_node_id: u32,
    ppr_score_100: f32,
    nearest_risk_path: Option<Vec<u32>>,
    nearest_risk_hops: Option<u8>,
    ppr_contributors: Vec<RiskContributor>,
    phoenix_chains: Vec<PhoenixChain>,
    distinct_distressed_ancestors: usize,
    subgraph_node_ids: Vec<u32>,
    subgraph_edges: Vec<(u32, u32, PackedEdgeAttr)>,
    watermark_seq: i64,
    traversal_ms: f64,
    truncated: bool,
    supernodes_skipped: usize,
}

#[derive(sqlx::FromRow)]
struct BaseNodeRow {
    node_id: i32,
    node_kind: i16,
    external_key: String,
}

#[derive(sqlx::FromRow)]
struct CompanyInfoRow {
    node_id: i32,
    company_number: String,
    company_name: String,
    incorporated_on: Option<NaiveDate>,
    dissolved_on: Option<NaiveDate>,
    sic_codes: Vec<i32>,
    postcode: Option<String>,
}

#[derive(sqlx::FromRow)]
struct PersonInfoRow {
    node_id: i32,
    display_name: String,
    dob_year: Option<i16>,
    dob_month: Option<i16>,
    nationality: Option<String>,
    idv_state: i16,
    idv_verified_on: Option<NaiveDate>,
}

async fn get_company_dossier(
    State(state): State<Arc<AppState>>,
    Path(raw_number): Path<String>,
    Query(query): Query<DossierQuery>,
) -> Result<Json<CompanyRiskDossierDto>, ApiError> {
    let dossier = build_company_dossier(
        &state,
        &raw_number,
        query.max_hops,
        query.include_phoenix,
        query.max_nodes,
        query.skip_supernodes,
    )
    .await?;
    Ok(Json(dossier))
}
async fn build_company_dossier(
    state: &AppState,
    raw_number: &str,
    max_hops: u8,
    include_phoenix: bool,
    max_nodes: usize,
    skip_supernodes: bool,
) -> Result<CompanyRiskDossierDto, ApiError> {
    let company_number = normalize_uk_company_number(raw_number)
        .ok_or_else(|| ApiError::bad_request("invalid UK company number"))?;

    let target_node_id_i32: i32 = sqlx::query_scalar(
        "SELECT node_id FROM companies WHERE company_number = $1",
    )
    .bind(&company_number)
    .fetch_optional(&state.db)
    .await
    .map_err(ApiError::internal)?
    .ok_or_else(|| ApiError::not_found(format!("company {company_number} not found")))?;
let max_hops = max_hops.clamp(1, 10);
    let max_nodes = max_nodes.clamp(10, 5_000);
    let snap = state.snapshot.load_full();
    let target_node_id = u32::try_from(target_node_id_i32)
        .map_err(|_| ApiError::internal("invalid node_id"))?;

    let max_hops = max_hops.clamp(1, 6);
    let snap = state.snapshot.load_full();

    let trav = tokio::task::spawn_blocking(move || -> Result<TraversalResult, ApiError> {
        let t0 = Instant::now();
        let delta = snap.delta.read();
        let view = LiveGraphView::new(&snap.csr, &delta);

        if target_node_id >= view.node_count() {
            return Err(ApiError::not_found(
                "company node_id exceeds active CSR snapshot; run daily rebuild or delta sync",
            ));
        }

        let ppr_score_100 = snap.score_0_to_100(target_node_id);
        let ppr_contributors = explain_top_contributors(&view, target_node_id, 6, 6);

        let phoenix_report = if include_phoenix {
            Some(detect_phoenix_chains(&view, target_node_id, 6, 8))
        } else {
            None
        };

        // Undirected hop expansion up to `max_hops` (skipping supernodes past hop 2)
        let mut hop_of: FxHashMap<u32, u8> = FxHashMap::default();
        let mut parent: FxHashMap<u32, u32> = FxHashMap::default();
        let mut queue = VecDeque::new();
        hop_of.insert(target_node_id, 0);
        queue.push_back((target_node_id, 0u8));

        let mut nearest_risk_path: Option<Vec<u32>> = None;
        let mut nearest_risk_hops: Option<u8> = None;

let mut truncated = false;
        let mut supernodes_skipped: usize = 0;

        while let Some((curr, d)) = queue.pop_front() {
            if d >= max_hops {
                continue;
            }
            // Keep supernodes (e.g. virtual offices) visible as leaf nodes without fanning out
            if skip_supernodes && curr != target_node_id && view.node_meta(curr).is_supernode() {
                supernodes_skipped += 1;
                continue;
            }
            let next_d = d + 1;
            let mut visit_nbr = |nbr: u32| {
                if hop_of.contains_key(&nbr) {
                    return;
                }
                let n_meta = view.node_meta(nbr);
                if skip_supernodes && n_meta.is_supernode() && next_d > 2 {
                    supernodes_skipped += 1;
                    return;
                }
                if hop_of.len() >= max_nodes {
                    truncated = true;
                    return;
                }
                hop_of.insert(nbr, next_d);
                parent.insert(nbr, curr);
                queue.push_back((nbr, next_d));

                if nbr != target_node_id
                    && (n_meta.is_sanctioned() || n_meta.is_disqualified())
                    && nearest_risk_hops.is_none()
                {
                    nearest_risk_hops = Some(next_d);
                    let mut p = Vec::new();
                    let mut c = Some(nbr);
                    while let Some(node) = c {
                        p.push(node);
                        c = parent.get(&node).copied();
                    }
                    p.reverse();
                    nearest_risk_path = Some(p);
                }
            };

            view.for_each_out(curr, |dst, _| visit_nbr(dst));
            view.for_each_in(curr, |src, _| visit_nbr(src));

            if truncated {
                break;
            }
        }

        // Collect all nodes participating in the local subgraph, contributors, or phoenix chains
        let mut node_set: FxHashSet<u32> = hop_of.keys().copied().collect();
        for c in &ppr_contributors {
            for &id in &c.path_node_ids {
                node_set.insert(id);
            }
        }
        if let Some(ref pr) = phoenix_report {
            for ch in &pr.chains {
                for &id in &ch.path_node_ids {
                    node_set.insert(id);
                }
            }
        }

        // Collect deduplicated edges within the subgraph node set
        let mut seen_edges: FxHashSet<(u32, u32, u32)> = FxHashSet::default();
        let mut subgraph_edges: Vec<(u32, u32, PackedEdgeAttr)> = Vec::new();
        for &u in &node_set {
            view.for_each_out(u, |v, attr| {
                if node_set.contains(&v) && seen_edges.insert((u, v, attr.0)) {
                    subgraph_edges.push((u, v, attr));
                }
            });
        }

        let subgraph_node_ids: Vec<u32> = node_set.into_iter().collect();

        Ok(TraversalResult {
            target_node_id,
            ppr_score_100,
            nearest_risk_path,
            nearest_risk_hops,
            ppr_contributors,
            phoenix_chains: phoenix_report.as_ref().map(|r| r.chains.clone()).unwrap_or_default(),
            distinct_distressed_ancestors: phoenix_report
                .map(|r| r.distinct_distressed_ancestors)
                .unwrap_or(0),
            subgraph_node_ids,
            subgraph_edges,
            watermark_seq: snap.csr.header.watermark_seq,
            traversal_ms: t0.elapsed().as_secs_f64() * 1000.0,
            truncated,
            supernodes_skipped, 
        })
    })
    .await
    .map_err(ApiError::internal)??;

    // Batched PostgreSQL hydration in concurrent queries
    let id_slice: Vec<i32> = trav
        .subgraph_node_ids
        .iter()
        .filter_map(|&id| i32::try_from(id).ok())
        .collect();

    let (base_nodes, company_rows, person_rows) = tokio::try_join!(
        sqlx::query_as::<_, BaseNodeRow>(
            "SELECT node_id, node_kind, external_key FROM graph_nodes WHERE node_id = ANY($1)"
        )
        .bind(&id_slice)
        .fetch_all(&state.db),
        sqlx::query_as::<_, CompanyInfoRow>(
            "SELECT node_id, company_number, company_name, incorporated_on, dissolved_on, sic_codes, postcode
             FROM companies WHERE node_id = ANY($1)"
        )
        .bind(&id_slice)
        .fetch_all(&state.db),
        sqlx::query_as::<_, PersonInfoRow>(
            "SELECT node_id, display_name, dob_year, dob_month, nationality, idv_state, idv_verified_on
             FROM canonical_persons WHERE node_id = ANY($1)"
        )
        .bind(&id_slice)
        .fetch_all(&state.db),
    )
    .map_err(ApiError::internal)?;

    let mut base_map: FxHashMap<u32, BaseNodeRow> = FxHashMap::default();
    for b in base_nodes {
        if let Ok(uid) = u32::try_from(b.node_id) {
            base_map.insert(uid, b);
        }
    }

    let mut co_map: FxHashMap<u32, CompanyInfoRow> = FxHashMap::default();
    for c in company_rows {
        if let Ok(uid) = u32::try_from(c.node_id) {
            co_map.insert(uid, c);
        }
    }

    let mut person_map: FxHashMap<u32, PersonInfoRow> = FxHashMap::default();
    for p in person_rows {
        if let Ok(uid) = u32::try_from(p.node_id) {
            person_map.insert(uid, p);
        }
    }

    let snap = state.snapshot.load_full();
    let delta = snap.delta.read();
    let view = LiveGraphView::new(&snap.csr, &delta);

    let mut entities: HashMap<String, DossierEntityDto> =
        HashMap::with_capacity(trav.subgraph_node_ids.len());
    for &uid in &trav.subgraph_node_ids {
        let meta = view.node_meta(uid);
        let base = base_map.get(&uid);
        let co = co_map.get(&uid);
        let person = person_map.get(&uid);

        let kind_str = match co
            .is_some()
            .then_some(1)
            .or_else(|| person.is_some().then_some(2))
            .unwrap_or_else(|| base.map(|b| b.node_kind).unwrap_or(meta.kind() as i16))
        {
            1 => "company",
            2 => "person",
            3 => "address",
            _ => "other",
        };

        let external_key = base
            .map(|b| b.external_key.clone())
            .or_else(|| co.map(|c| format!("CH:{}", c.company_number)))
            .unwrap_or_else(|| format!("NODE:{uid}"));

        let label = co
            .map(|c| c.company_name.clone())
            .or_else(|| person.map(|p| p.display_name.clone()))
            .unwrap_or_else(|| external_key.clone());

        let company_dto = co.map(|c| CompanyDetailDto {
            company_number: c.company_number.clone(),
            postcode: c.postcode.clone(),
            incorporated_on: c.incorporated_on,
            dissolved_on: c.dissolved_on,
            sic_codes: c.sic_codes.clone(),
        });

        let person_dto = person.map(|p| PersonDetailDto {
            dob_year: p.dob_year,
            dob_month: p.dob_month,
            nationality: p.nationality.clone(),
            idv_state: match p.idv_state {
                1 => "verification_shown",
                2 => "verification_ended",
                _ => "no_info_returned",
            },
            idv_verified_on: p.idv_verified_on,
        });

        entities.insert(
            uid.to_string(),
            DossierEntityDto {
                node_id: uid,
                kind: kind_str,
                external_key,
                label,
                degree: meta.degree(),
                flags: EntityFlagsDto {
                    active: meta.is_active(),
                    insolvent: meta.is_insolvent(),
                    sanctioned: meta.is_sanctioned(),
                    disqualified: meta.is_disqualified(),
                    supernode: meta.is_supernode(),
                },
                company: company_dto,
                person: person_dto,
            },
        );
    }

    let edges: Vec<DossierEdgeDto> = trav
        .subgraph_edges
        .into_iter()
        .map(|(src, dst, attr)| DossierEdgeDto {
            src,
            dst,
            kind: match attr.kind() {
                PackedEdgeAttr::KIND_OFFICER_OF => "officer_of",
                PackedEdgeAttr::KIND_PSC_OF => "psc_of",
                PackedEdgeAttr::KIND_REGISTERED_AT => "registered_at",
                PackedEdgeAttr::KIND_POSSIBLE_MATCH => "possible_match",
                _ => "link",
            },
            active: attr.is_active(),
            corporate: attr.is_corporate(),
            confidence: attr.confidence(),
            from_year: attr.from_year_opt(),
            to_year: attr.to_year_opt(),
        })
        .collect();

    let target_co = co_map.get(&trav.target_node_id);
    let target_sic_divs: FxHashSet<i32> = target_co
        .map(|c| c.sic_codes.iter().map(|s| s / 1000).collect())
        .unwrap_or_default();
    let target_pc_prefix: Option<String> = target_co
        .and_then(|c| c.postcode.as_deref())
        .and_then(|pc| pc.split_whitespace().next())
        .map(|s| s.to_ascii_uppercase());

    let phoenix_dto = include_phoenix.then(|| {
        let chains = trav
            .phoenix_chains
            .into_iter()
            .map(|ch| {
                let anc = co_map.get(&ch.ancestor_company_id);
                let sic_division_match = anc
                    .map(|a| {
                        a.sic_codes
                            .iter()
                            .any(|s| target_sic_divs.contains(&(s / 1000)))
                    })
                    .unwrap_or(false);
                let anc_prefix = anc
                    .and_then(|a| a.postcode.as_deref())
                    .and_then(|pc| pc.split_whitespace().next())
                    .map(|s| s.to_ascii_uppercase());
                let postcode_prefix_match = match (&target_pc_prefix, anc_prefix) {
                    (Some(t), Some(a)) => t == &a,
                    _ => false,
                };

                PhoenixChainDto {
                    ancestor_company_id: ch.ancestor_company_id,
                    hops: ch.hops,
                    boosted_score: ch.boosted_score,
                    path_node_ids: ch.path_node_ids,
                    sic_division_match,
                    postcode_prefix_match,
                }
            })
            .collect();

        PhoenixSummaryDto {
            distinct_distressed_ancestors: trav.distinct_distressed_ancestors,
            chains,
        }
    });

    let target_meta = view.node_meta(trav.target_node_id);
    let risk_band = compute_risk_band(
        target_meta,
        trav.ppr_score_100,
        trav.nearest_risk_hops,
        trav.distinct_distressed_ancestors,
    );

    Ok(CompanyRiskDossierDto {
        target_node_id: trav.target_node_id,
        risk_summary: RiskSummaryDto {
            network_ppr_score_100: trav.ppr_score_100,
            risk_band,
            nearest_risk_hops: trav.nearest_risk_hops,
        },
        nearest_risk_path: trav.nearest_risk_path,
        ppr_contributors: trav.ppr_contributors,
        phoenix: phoenix_dto,
        entities,
        edges,
provenance: ProvenanceDto {
            traversal_ms: trav.traversal_ms,
            snapshot_watermark_seq: trav.watermark_seq,
            generated_at: Utc::now(),
            truncated: trav.truncated,
            supernodes_skipped: trav.supernodes_skipped,
        },
    })
}

fn compute_risk_band(
    meta: NodeMeta,
    ppr_100: f32,
    nearest_hops: Option<u8>,
    phoenix_ancestors: usize,
) -> RiskBand {
    if meta.is_sanctioned() || ppr_100 >= 75.0 || nearest_hops == Some(1) {
        RiskBand::Critical
    } else if meta.is_disqualified() || meta.is_insolvent() || ppr_100 >= 45.0 || phoenix_ancestors >= 2
    {
        RiskBand::High
    } else if ppr_100 >= 15.0 || phoenix_ancestors >= 1 || nearest_hops == Some(2) {
        RiskBand::Elevated
    } else {
        RiskBand::Low
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

// ---------------------------------------------------------------------------
// 3. Typst PDF/A-2u Dossier Export + SHA-256 Audit Log
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportDossierQuery {
    #[serde(default = "default_max_hops")]
    max_hops: u8,
    #[serde(default = "default_include_phoenix")]
    include_phoenix: bool,
    pdf_standard: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DossierExportPayload {
    export_id: String,
    generated_at_utc: String,
    pdf_standard: String,
    snapshot_watermark: i64,
    delta_seq: i64,
    company_number: String,
    company_name: String,
    company_status: String,
    postcode: Option<String>,
    ppr_score_100: f32,
    max_hops: u8,
    include_phoenix: bool,
    node_count: usize,
    edge_count: usize,
    contributors: Vec<ExportContributor>,
    phoenix_chains: Vec<ExportPhoenixChain>,
    entities: Vec<ExportEntityRow>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportContributor {
    seed_node_id: u32,
    seed_label: String,
    hops: u8,
    share_pct: f32,
    path_summary: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportPhoenixChain {
    ancestor_label: String,
    hops: u8,
    boosted_score: f32,
    path_summary: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportEntityRow {
    kind: String,
    label: String,
    flags_summary: String,
    idv_state: String,
    ppr_score_100: f32,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct ExportAuditRecord {
    export_id: String,
    company_number: String,
    company_name: String,
    max_hops: i16,
    include_phoenix: bool,
    ppr_score_100: f32,
    snapshot_watermark: i64,
    delta_seq: i64,
    pdf_standard: String,
    payload_sha256: String,
    pdf_sha256: String,
    pdf_size_bytes: i32,
    requested_by: String,
    created_at: DateTime<Utc>,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sanitize_pdf_standard(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or("a-2u").trim().to_ascii_lowercase().as_str() {
        "a-2b" => "a-2b",
        "a-2u" => "a-2u",
        "a-3b" => "a-3b",
        "a-3u" => "a-3u",
        "1.7" => "1.7",
        _ => "a-2u",
    }
}

fn format_entity_flags(f: &EntityFlagsDto) -> String {
    let mut parts = Vec::new();
    if f.sanctioned {
        parts.push("Sanctioned");
    }
    if f.disqualified {
        parts.push("Disqualified");
    }
    if f.insolvent {
        parts.push("Insolvent");
    }
    if f.supernode {
        parts.push("Supernode");
    }
    if f.active {
        parts.push("Active");
    }
    if parts.is_empty() {
        "None".to_string()
    } else {
        parts.join(", ")
    }
}

async fn compile_dossier_pdf(
    typst_bin: String,
    template_path: PathBuf,
    export_id: String,
    pdf_standard: &'static str,
    payload_json: Vec<u8>,
) -> Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let work_dir = std::env::temp_dir().join(format!("mornoom_export_{export_id}"));
        std::fs::create_dir_all(&work_dir)
            .with_context(|| format!("creating temp work dir {}", work_dir.display()))?;
        let _guard = TempDirGuard(work_dir.clone());

        let local_tpl = work_dir.join("uk_dossier.typ");
        let local_json = work_dir.join("payload.json");
        let local_pdf = work_dir.join("dossier.pdf");

        std::fs::copy(FsPath::new(&template_path), &local_tpl)
            .with_context(|| format!("copying Typst template {}", template_path.display()))?;
        std::fs::write(&local_json, &payload_json)
            .with_context(|| format!("writing payload {}", local_json.display()))?;

        let output = std::process::Command::new(&typst_bin)
            .arg("compile")
            .arg("--root")
            .arg(&work_dir)
            .arg("--pdf-standard")
            .arg(pdf_standard)
            .arg("--input")
            .arg("data_file=payload.json")
            .arg(&local_tpl)
            .arg(&local_pdf)
            .output()
            .with_context(|| format!("spawning Typst CLI `{typst_bin}`"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("typst compile failed ({}): {}", output.status, stderr.trim());
        }

        let pdf_bytes = std::fs::read(&local_pdf)
            .with_context(|| format!("reading compiled PDF {}", local_pdf.display()))?;
        Ok(pdf_bytes)
    })
    .await
    .context("Typst worker task panicked")?
}

async fn export_dossier_pdf(
    State(state): State<Arc<AppState>>,
    Path(raw_number): Path<String>,
    Query(query): Query<ExportDossierQuery>,
) -> Result<impl IntoResponse, ApiError> {
let max_hops = query.max_hops.clamp(1, 10);
    let include_phoenix = query.include_phoenix;
    let pdf_standard = sanitize_pdf_standard(query.pdf_standard.as_deref());

    let dossier =
        build_company_dossier(&state, &raw_number, max_hops, include_phoenix, 120, true).await?;

    // Mint a time-ordered UUIDv7 natively in PostgreSQL 18
    let export_id: String = sqlx::query_scalar("SELECT uuidv7()::text")
        .fetch_one(&state.db)
        .await
        .map_err(ApiError::internal)?;

    let target_entity = dossier.entities.get(&dossier.target_node_id.to_string());
    let company_number = target_entity
        .and_then(|e| e.company.as_ref())
        .map(|c| c.company_number.clone())
        .or_else(|| normalize_uk_company_number(&raw_number))
        .unwrap_or_else(|| raw_number.clone());
    let company_name = target_entity
        .map(|e| e.label.clone())
        .unwrap_or_else(|| company_number.clone());
    let company_status = target_entity
        .map(|e| {
            if e.flags.insolvent {
                "Insolvent / Liquidation".to_string()
            } else if e.flags.active {
                "Active".to_string()
            } else {
                "Dissolved / Inactive".to_string()
            }
        })
        .unwrap_or_else(|| "Unknown".to_string());
    let postcode = target_entity
        .and_then(|e| e.company.as_ref())
        .and_then(|c| c.postcode.clone());

    let entity_label = |id: u32| -> String {
        dossier
            .entities
            .get(&id.to_string())
            .map(|e| e.label.clone())
            .unwrap_or_else(|| format!("Node #{id}"))
    };
    let fmt_path = |ids: &[u32]| -> String {
        ids.iter()
            .map(|&id| entity_label(id))
            .collect::<Vec<_>>()
            .join(" -> ")
    };

    let contributors: Vec<ExportContributor> = dossier
        .ppr_contributors
        .iter()
        .map(|c| ExportContributor {
            seed_node_id: c.seed_node_id,
            seed_label: entity_label(c.seed_node_id),
            hops: c.hops,
            share_pct: c.share_pct,
            path_summary: fmt_path(&c.path_node_ids),
        })
        .collect();

    let phoenix_chains: Vec<ExportPhoenixChain> = dossier
        .phoenix
        .as_ref()
        .map(|p| {
            p.chains
                .iter()
                .map(|ch| {
                    let mut tags = Vec::new();
                    if ch.sic_division_match {
                        tags.push("SIC match");
                    }
                    if ch.postcode_prefix_match {
                        tags.push("Postcode match");
                    }
                    let path_str = fmt_path(&ch.path_node_ids);
                    let path_summary = if tags.is_empty() {
                        path_str
                    } else {
                        format!("{path_str} [{}]", tags.join(", "))
                    };
                    ExportPhoenixChain {
                        ancestor_label: entity_label(ch.ancestor_company_id),
                        hops: ch.hops,
                        boosted_score: ch.boosted_score,
                        path_summary,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let snap = state.snapshot.load_full();
    let mut entity_rows: Vec<(bool, f32, u32, ExportEntityRow)> = dossier
        .entities
        .values()
        .map(|e| {
            let score = snap.score_0_to_100(e.node_id);
            let row = ExportEntityRow {
                kind: e.kind.to_string(),
                label: e.label.clone(),
                flags_summary: format_entity_flags(&e.flags),
                idv_state: e
                    .person
                    .as_ref()
                    .map(|p| p.idv_state.to_string())
                    .unwrap_or_else(|| "—".to_string()),
                ppr_score_100: score,
            };
            (e.node_id == dossier.target_node_id, score, e.node_id, row)
        })
        .collect();

    // Put target entity first, then highest PPR score, then ascending node_id
    entity_rows.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let entities: Vec<ExportEntityRow> = entity_rows
        .into_iter()
        .take(40)
        .map(|(_, _, _, row)| row)
        .collect();

    let snapshot_watermark = dossier.provenance.snapshot_watermark_seq;
    // Update to read the live DeltaOverlay sequence once streaming delta writes are wired
    let delta_seq = snap.delta.read().last_applied_seq;

    let payload = DossierExportPayload {
        export_id: export_id.clone(),
        generated_at_utc: dossier
            .provenance
            .generated_at
            .to_rfc3339_opts(SecondsFormat::Secs, true),
        pdf_standard: pdf_standard.to_string(),
        snapshot_watermark,
        delta_seq,
        company_number: company_number.clone(),
        company_name: company_name.clone(),
        company_status,
        postcode,
        ppr_score_100: dossier.risk_summary.network_ppr_score_100,
        max_hops,
        include_phoenix,
        node_count: dossier.entities.len(),
        edge_count: dossier.edges.len(),
        contributors,
        phoenix_chains,
        entities,
    };

    let payload_bytes = serde_json::to_vec(&payload).map_err(ApiError::internal)?;
    let payload_sha256 = sha256_hex(&payload_bytes);

    let pdf_bytes = compile_dossier_pdf(
        state.typst_bin.clone(),
        state.dossier_template_path.clone(),
        export_id.clone(),
        pdf_standard,
        payload_bytes,
    )
    .await
    .map_err(ApiError::internal)?;

    let pdf_sha256 = sha256_hex(&pdf_bytes);
    let pdf_size_bytes = i32::try_from(pdf_bytes.len()).unwrap_or(i32::MAX);

    sqlx::query(
        r#"
        INSERT INTO dossier_export_audit (
            export_id, company_number, company_name, max_hops, include_phoenix,
            ppr_score_100, snapshot_watermark, delta_seq, pdf_standard,
            payload_sha256, pdf_sha256, pdf_size_bytes, requested_by
        )
        VALUES (($1::text)::uuid, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
        "#,
    )
    .bind(&export_id)
    .bind(&company_number)
    .bind(&company_name)
    .bind(max_hops as i16)
    .bind(include_phoenix)
    .bind(dossier.risk_summary.network_ppr_score_100)
    .bind(snapshot_watermark)
    .bind(delta_seq)
    .bind(pdf_standard)
    .bind(&payload_sha256)
    .bind(&pdf_sha256)
    .bind(pdf_size_bytes)
    .bind("local_dev")
    .execute(&state.db)
    .await
    .map_err(ApiError::internal)?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/pdf"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "attachment; filename=\"mornoom-dossier-{company_number}.pdf\""
        ))
        .map_err(ApiError::internal)?,
    );
    headers.insert(
        "x-mornoom-export-id",
        HeaderValue::from_str(&export_id).map_err(ApiError::internal)?,
    );
    headers.insert(
        "x-mornoom-sha256",
        HeaderValue::from_str(&pdf_sha256).map_err(ApiError::internal)?,
    );
    headers.insert(
        "x-mornoom-payload-sha256",
        HeaderValue::from_str(&payload_sha256).map_err(ApiError::internal)?,
    );

    Ok((headers, pdf_bytes))
}

async fn list_dossier_exports(
    State(state): State<Arc<AppState>>,
    Path(raw_number): Path<String>,
) -> Result<Json<Vec<ExportAuditRecord>>, ApiError> {
    let company_number = normalize_uk_company_number(&raw_number)
        .ok_or_else(|| ApiError::bad_request("invalid UK company number"))?;

    let rows = sqlx::query_as::<_, ExportAuditRecord>(
        r#"
        SELECT
            export_id::text AS export_id,
            company_number, company_name, max_hops, include_phoenix,
            ppr_score_100, snapshot_watermark, delta_seq, pdf_standard,
            payload_sha256, pdf_sha256, pdf_size_bytes, requested_by, created_at
        FROM dossier_export_audit
        WHERE company_number = $1
        ORDER BY created_at DESC
        LIMIT 25
        "#,
    )
    .bind(&company_number)
    .fetch_all(&state.db)
    .await
    .map_err(ApiError::internal)?;

    Ok(Json(rows))
}

// ---------------------------------------------------------------------------
// 4. Watchlist & Live Alerts (SSE)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WatchlistItemDto {
    company_number: String,
    company_name: String,
    node_id: u32,
    ppr_score_100: f32,
    note: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToggleWatchlistResponseDto {
    company_number: String,
    watched: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToggleWatchlistBody {
    note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct RiskAlertDto {
    #[sqlx(rename = "alert_id")]
    alert_id: i64,
    #[sqlx(rename = "company_number")]
    company_number: String,
    #[sqlx(rename = "company_name")]
    company_name: String,
    severity: String,
    title: String,
    detail: String,
    #[sqlx(rename = "ppr_score_100")]
    ppr_score_100: f32,
    #[sqlx(rename = "is_read")]
    is_read: bool,
    #[sqlx(rename = "created_at")]
    created_at: DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlertsQuery {
    #[serde(default = "default_alerts_limit")]
    limit: i64,
}

fn default_alerts_limit() -> i64 {
    25
}

async fn list_watchlist(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<WatchlistItemDto>>, ApiError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        company_number: String,
        company_name: String,
        node_id: i32,
        note: Option<String>,
        created_at: DateTime<Utc>,
    }

    let rows = sqlx::query_as::<_, Row>(
        "SELECT w.company_number, c.company_name, w.node_id, w.note, w.created_at
         FROM watched_companies w
         JOIN companies c ON c.company_number = w.company_number
         ORDER BY w.created_at DESC",
    )
    .fetch_all(&state.db)
    .await
    .map_err(ApiError::internal)?;

    let snap = state.snapshot.load_full();
    let items = rows
        .into_iter()
        .filter_map(|r| {
            let uid = u32::try_from(r.node_id).ok()?;
            Some(WatchlistItemDto {
                company_number: r.company_number,
                company_name: r.company_name,
                node_id: uid,
                ppr_score_100: snap.score_0_to_100(uid),
                note: r.note,
                created_at: r.created_at,
            })
        })
        .collect();

    Ok(Json(items))
}

async fn toggle_watchlist_company(
    State(state): State<Arc<AppState>>,
    Path(raw_number): Path<String>,
    body: Option<Json<ToggleWatchlistBody>>,
) -> Result<Json<ToggleWatchlistResponseDto>, ApiError> {
    let company_number = normalize_uk_company_number(&raw_number)
        .ok_or_else(|| ApiError::bad_request("invalid UK company number"))?;

    let node_id: i32 = sqlx::query_scalar(
        "SELECT node_id FROM companies WHERE company_number = $1",
    )
    .bind(&company_number)
    .fetch_optional(&state.db)
    .await
    .map_err(ApiError::internal)?
    .ok_or_else(|| ApiError::not_found(format!("company {company_number} not found")))?;

    let deleted = sqlx::query(
        "DELETE FROM watched_companies WHERE company_number = $1",
    )
    .bind(&company_number)
    .execute(&state.db)
    .await
    .map_err(ApiError::internal)?;

    if deleted.rows_affected() > 0 {
        return Ok(Json(ToggleWatchlistResponseDto {
            company_number,
            watched: false,
        }));
    }

    let note = body.and_then(|b| b.note.clone());
    sqlx::query(
        "INSERT INTO watched_companies (company_number, node_id, note)
         VALUES ($1, $2, $3)
         ON CONFLICT (company_number) DO UPDATE SET note = EXCLUDED.note",
    )
    .bind(&company_number)
    .bind(node_id)
    .bind(note)
    .execute(&state.db)
    .await
    .map_err(ApiError::internal)?;

    Ok(Json(ToggleWatchlistResponseDto {
        company_number,
        watched: true,
    }))
}

async fn list_alerts(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AlertsQuery>,
) -> Result<Json<Vec<RiskAlertDto>>, ApiError> {
    let limit = query.limit.clamp(1, 100);
    let rows = sqlx::query_as::<_, RiskAlertDto>(
        "SELECT alert_id, company_number, company_name, severity, title, detail, ppr_score_100, is_read, created_at
         FROM risk_alerts
         ORDER BY alert_id DESC
         LIMIT $1",
    )
    .bind(limit)
    .fetch_all(&state.db)
    .await
    .map_err(ApiError::internal)?;

    Ok(Json(rows))
}

async fn mark_alert_read(
    State(state): State<Arc<AppState>>,
    Path(alert_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    sqlx::query("UPDATE risk_alerts SET is_read = TRUE WHERE alert_id = $1")
        .bind(alert_id)
        .execute(&state.db)
        .await
        .map_err(ApiError::internal)?;

    Ok(StatusCode::NO_CONTENT)
}

async fn stream_alerts_sse(
    State(state): State<Arc<AppState>>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let mut listener = PgListener::connect_with(&state.db)
        .await
        .map_err(ApiError::internal)?;
    listener
        .listen("mornoom_alerts")
        .await
        .map_err(ApiError::internal)?;

    let stream = async_stream::stream! {
        loop {
            match tokio::time::timeout(Duration::from_secs(20), listener.recv()).await {
                Ok(Ok(notif)) => {
                    yield Ok(Event::default().event("risk_alert").data(notif.payload()));
                }
                Ok(Err(_)) => {
                    yield Ok(Event::default().event("error").data("{\"message\":\"pg_listener_error\"}"));
                    break;
                }
                Err(_) => {
                    // Periodic keep-alive comment prevents idle proxy/browser timeouts
                    yield Ok(Event::default().comment("keepalive"));
                }
            }
        }
    };

    Ok(Sse::new(stream).keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}

// ---------------------------------------------------------------------------
// 5. Phase 4: Live DeltaOverlay Mutations & Zero-Downtime Snapshot Reload
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeltaFlagRequest {
    node_id: u32,
    /// One of: "disqualified", "sanctioned", "insolvent", "active"
    flag: String,
    #[serde(default = "default_flag_enabled")]
    enabled: bool,
    reason: Option<String>,
}

fn default_flag_enabled() -> bool {
    true
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeltaFlagResponseDto {
    node_id: u32,
    entity_label: String,
    flag: String,
    enabled: bool,
    delta_seq: i64,
    recompute_ms: f64,
    impacted_watched_count: usize,
    alerts_emitted: Vec<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotReloadResponseDto {
    reloaded: bool,
    node_count: usize,
    watermark_seq: i64,
    used_mmap_ppr: bool,
}

fn check_internal_token(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    if let Some(ref expected) = state.internal_api_token {
        let provided = headers
            .get("x-mornoom-internal-token")
            .and_then(|v| v.to_str().ok());
        if provided != Some(expected.as_str()) {
            return Err(ApiError {
                status: StatusCode::UNAUTHORIZED,
                message: "missing or invalid x-mornoom-internal-token".into(),
            });
        }
    }
    Ok(())
}

async fn apply_delta_flag(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DeltaFlagRequest>,
) -> Result<Json<DeltaFlagResponseDto>, ApiError> {
    check_internal_token(&state, &headers)?;

    let flag_key = req.flag.trim().to_ascii_lowercase();
    let flag_bit = match flag_key.as_str() {
        "disqualified" => NodeMeta::FLAG_DISQUALIFIED,
        "sanctioned" => NodeMeta::FLAG_SANCTIONED,
        "insolvent" => NodeMeta::FLAG_INSOLVENT,
        "active" => NodeMeta::FLAG_ACTIVE,
        _ => {
            return Err(ApiError::bad_request(
                "flag must be one of: disqualified, sanctioned, insolvent, active",
            ));
        }
    };

    let snap = state.snapshot.load_full();
    let snap_for_task = Arc::clone(&snap);
    let node_id = req.node_id;
    let enabled = req.enabled;

    let (delta_seq, reachable_hops, recompute_ms) =
        tokio::task::spawn_blocking(move || -> Result<(i64, FxHashMap<u32, u8>, f64), ApiError> {
            let t0 = Instant::now();

            // 1. Mutate DeltaOverlay in memory and advance delta_seq
            let new_seq = {
                let mut delta = snap_for_task.delta.write();
                let total_nodes = snap_for_task.csr.node_count() + delta.extra_node_meta.len();
                if (node_id as usize) >= total_nodes {
                    return Err(ApiError::not_found(format!(
                        "node {node_id} does not exist in active snapshot"
                    )));
                }
                if enabled {
                    delta.set_node_flags(node_id, flag_bit, 0);
                } else {
                    delta.set_node_flags(node_id, 0, flag_bit);
                }
                delta.last_applied_seq += 1;
                delta.last_applied_seq
            };

            // 2. Recompute live 6-hop PPR and find impacted nodes within 4 hops (skipping supernode fan-out)
            let (new_scores, hop_of) = {
                let delta = snap_for_task.delta.read();
                let view = LiveGraphView::new(&snap_for_task.csr, &delta);
                let scores = compute_6hop_ppr_scores(&view);

                let mut hops: FxHashMap<u32, u8> = FxHashMap::default();
                let mut queue = VecDeque::new();
                hops.insert(node_id, 0);
                queue.push_back((node_id, 0u8));

                while let Some((curr, d)) = queue.pop_front() {
                    if d >= 4 {
                        continue;
                    }
                    if curr != node_id && view.node_meta(curr).is_supernode() {
                        continue;
                    }
                    let next_d = d + 1;
                    let mut visit = |nbr: u32| {
                        if !hops.contains_key(&nbr) {
                            hops.insert(nbr, next_d);
                            queue.push_back((nbr, next_d));
                        }
                    };
                    view.for_each_out(curr, |dst, _| visit(dst));
                    view.for_each_in(curr, |src, _| visit(src));
                }

                (scores, hops)
            };

            // 3. Publish recomputed PPR scores lock-free
            snap_for_task
                .live_ppr_scores
                .store(Some(Arc::new(new_scores)));

            Ok((new_seq, hop_of, t0.elapsed().as_secs_f64() * 1000.0))
        })
        .await
        .map_err(ApiError::internal)??;

    let entity_label: String = sqlx::query_scalar(
        "SELECT COALESCE(
            (SELECT display_name FROM canonical_persons WHERE node_id = $1),
            (SELECT company_name FROM companies WHERE node_id = $1),
            (SELECT external_key FROM graph_nodes WHERE node_id = $1),
            'Node #' || $1::text
        )",
    )
    .bind(node_id as i32)
    .fetch_one(&state.db)
    .await
    .map_err(ApiError::internal)?;

    let reachable_i32: Vec<i32> = reachable_hops
        .keys()
        .filter_map(|&id| i32::try_from(id).ok())
        .collect();

    #[derive(sqlx::FromRow)]
    struct WatchedRow {
        company_number: String,
        company_name: String,
        node_id: i32,
    }

    let watched_rows = sqlx::query_as::<_, WatchedRow>(
        "SELECT w.company_number, c.company_name, w.node_id
         FROM watched_companies w
         JOIN companies c ON c.company_number = w.company_number
         WHERE w.node_id = ANY($1)",
    )
    .bind(&reachable_i32)
    .fetch_all(&state.db)
    .await
    .map_err(ApiError::internal)?;

    let mut alerts_emitted = Vec::new();
    let is_risk_flag = matches!(flag_key.as_str(), "disqualified" | "sanctioned" | "insolvent");

    if enabled && is_risk_flag {
        for w in &watched_rows {
            let Ok(uid) = u32::try_from(w.node_id) else {
                continue;
            };
            let hops = reachable_hops.get(&uid).copied().unwrap_or(0);
            let new_ppr = snap.score_0_to_100(uid);

            let severity = if matches!(flag_key.as_str(), "sanctioned" | "disqualified")
                && (hops <= 1 || new_ppr >= 75.0)
            {
                "critical"
            } else if hops <= 2 || new_ppr >= 45.0 {
                "high"
            } else {
                "elevated"
            };

            let title = format!(
                "{} flagged {} ({} hop{})",
                entity_label,
                flag_key.to_ascii_uppercase(),
                hops,
                if hops == 1 { "" } else { "s" }
            );
            let reason_suffix = req
                .reason
                .as_deref()
                .map(|r| format!(" — {r}"))
                .unwrap_or_default();
            let detail = format!(
                "Live DeltaOverlay seq #{delta_seq}: {entity_label} (node #{node_id}) marked {flag_key} at {hops} hop(s) from {} ({}). Recomputed PPR: {new_ppr:.1}/100.{reason_suffix}",
                w.company_name, w.company_number
            );

            // Insert triggers trg_notify_mornoom_alert -> pg_notify('mornoom_alerts') -> SSE
            let alert_id: i64 = sqlx::query_scalar(
                "INSERT INTO risk_alerts (company_number, company_name, severity, title, detail, ppr_score_100)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 RETURNING alert_id",
            )
            .bind(&w.company_number)
            .bind(&w.company_name)
            .bind(severity)
            .bind(&title)
            .bind(&detail)
            .bind(new_ppr)
            .fetch_one(&state.db)
            .await
            .map_err(ApiError::internal)?;

            alerts_emitted.push(alert_id);
        }
    }

    Ok(Json(DeltaFlagResponseDto {
        node_id,
        entity_label,
        flag: flag_key,
        enabled,
        delta_seq,
        recompute_ms,
        impacted_watched_count: watched_rows.len(),
        alerts_emitted,
    }))
}

async fn reload_snapshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<SnapshotReloadResponseDto>, ApiError> {
    check_internal_token(&state, &headers)?;

    let csr_path = state.csr_path.clone();
    let ppr_path = state.ppr_path.clone();

    let new_snap = tokio::task::spawn_blocking(move || load_graph_snapshot(&csr_path, &ppr_path))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;

    let resp = SnapshotReloadResponseDto {
        reloaded: true,
        node_count: new_snap.csr.node_count(),
        watermark_seq: new_snap.csr.header.watermark_seq,
        used_mmap_ppr: new_snap.ppr_file.is_some(),
    };

    state.snapshot.store(Arc::new(new_snap));
    Ok(Json(resp))
}